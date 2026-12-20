"""n4-smsd core: new4.sms/1 control plane (intents, owner approval, submit, receipts, inbound, feed).

AUTHORIZED != VERIFIED: `authorized` is the owner's consent to one binding, proven by the owner PIN
that only the phone can check; `verified` is evidence from the phone (sentIntent / deliveryIntent).
They are separate fields and never merged.

Trust boundary (2.0): everything on workstation runs as uid dnd, the same uid agents use, so nothing on workstation is
an authority. The TTY check here is only a UX guard. The phone (non-debuggable app, app-private
storage) holds the owner PIN verifier, the single-use approvals, the send policy and the kill switch.
"""
import json
import os
import threading
import time

from . import common as C
from .common import SmsError, V, now_iso
from .phone import PhoneAuth, PhoneClient, PhoneError, PhoneRefused, PhoneUnknown
from .store import Store

DEFAULTS = {
    "phone_url": "http://127.0.0.1:18091",
    "serials": ["SERIAL0001", "100.64.0.10:5555"],
    "allowed_cc": ["90"],
    "limit_hour": 3,
    "limit_day": 10,
    "limit_recipient_day": 3,
    "intent_ttl_s": 900,
    "approval_ttl_s": 600,
    "accepted_timeout_s": 120,
    "delivery_watch_s": 3600,
    "inbox_wait_s": 60,
    "retention_days": 90,
    "feed_items": 20,
    "device": "PHONE-MODEL",
}

RANK = {"submitting": 0, "accepted": 1, "sent": 2, "delivered": 3}
TERMINAL = {"failed", "delivery_failed", "unknown", "delivered"}
EVENT_FIELDS = ("event_id", "seq", "received_at", "smsc_at", "sender_ref", "sender_kind", "segments",
                "sensitive", "sub_id")
REASONS = ("unreachable", "phone_auth", "app_missing", "app_disabled", "service_down", "no_sim",
           "sim_not_registered", "perm_send_sms", "perm_receive_sms", "receiver_disabled", "kill_switch",
           "rate_limited", "owner_pin_unset", "owner_locked", "app_debuggable")
OWNER_ERRORS = ("owner_auth", "owner_locked", "no_pin", "pin_too_short")


def default_paths():
    home = os.path.expanduser("~")
    return (os.path.join(home, ".config/new4/sms"), os.path.join(home, ".local/state/new4/sms"))


class Gateway:
    def __init__(self, config_dir=None, state_dir=None, phone=None, adb=None, clock=time.time,
                 tty_check=None, overrides=None):
        cd, sd = default_paths()
        self.config_dir = config_dir or cd
        self.state_dir = state_dir or sd
        os.makedirs(self.config_dir, mode=0o700, exist_ok=True)
        self.cfg = dict(DEFAULTS)
        try:
            with open(os.path.join(self.config_dir, "config.json")) as f:
                self.cfg.update(json.load(f))
        except FileNotFoundError:
            pass
        self.cfg.update(overrides or {})
        self.clock = clock
        self.store = Store(self.state_dir)
        self.key = C.load_or_create_secret(os.path.join(self.config_dir, "hmac.key"))
        if phone is None:
            token = self._read_token()
            phone = PhoneClient(self.cfg["phone_url"], token)
        self.phone = phone
        self.adb = adb
        self.tty_check = tty_check or (lambda peer: bool(peer and peer.get("tty")))
        self.submit_lock = threading.Lock()
        self.ev_cond = threading.Condition()
        self.stop_evt = threading.Event()
        self.threads = []
        self.watchers = {}
        self.reachable = False
        self.last_phone_status = None
        self.phone_killed = None  # last kill state reported by the phone (authoritative)

    def _read_token(self):
        try:
            with open(os.path.join(self.config_dir, "token")) as f:
                return f.read().strip()
        except FileNotFoundError:
            return ""

    def now(self):
        return self.clock()

    # ================================================================== kill switch
    def _kill_file(self):
        return os.path.exists(os.path.join(self.config_dir, "KILL"))

    def killed(self):
        """Killed if the local KILL file exists OR the phone says so. The phone flag is the real one:
        any dnd process can delete the file, but only the owner PIN clears the phone flag. A KILL file
        is pushed to the phone as soon as it is reachable (one direction only: file -> phone)."""
        f = self._kill_file()
        if f and self.phone_killed is not True:
            try:
                self.phone.kill()
                self.phone_killed = True
                self.store.receipt(kind="kill_switch", state="on", level="phone", via="kill_file")
            except Exception:
                pass
        k = f or bool(self.phone_killed)
        prev = self.store.meta_get("kill_state")
        if prev is None or bool(prev) != k:
            self.store.meta_set("kill_state", k)
            if prev is not None or k:
                self.store.receipt(kind="kill_switch", state="on" if k else "off", level=1,
                                   file=f, phone=self.phone_killed)
        return k

    def kill(self):
        """Anyone may stop sending: writes KILL and sets the phone flag (token is enough for ON)."""
        C.atomic_write(os.path.join(self.config_dir, "KILL"), "killed\n", mode=0o600)
        phone = None
        try:
            self.phone.kill()
            self.phone_killed = phone = True
        except Exception:
            phone = "unreachable: pushed on next contact"
        self.store.receipt(kind="kill_switch", state="on", level="phone+file", phone=phone)
        self.killed()
        return {"kill_switch": True, "phone": phone}

    def unkill(self, pin):
        """Only the owner PIN (checked on the phone) turns sending back on."""
        try:
            self.phone.unkill(pin)
        except PhoneRefused as e:
            self.store.receipt(kind="owner_auth", state="refused", action="unkill", error=e.code)
            raise SmsError(e.code if e.code in OWNER_ERRORS else "refused", "phone refused unkill")
        except PhoneError as e:
            raise SmsError("unreachable", "phone must be reachable to unkill")
        self.phone_killed = False
        try:
            os.unlink(os.path.join(self.config_dir, "KILL"))
        except FileNotFoundError:
            pass
        self.store.receipt(kind="kill_switch", state="off", level="phone+file", by="owner-pin")
        self.killed()
        return {"kill_switch": False}

    def set_pin(self, pin, old_pin=None):
        try:
            self.phone.set_pin(pin, old_pin)
        except PhoneRefused as e:
            self.store.receipt(kind="owner_auth", state="refused", action="set_pin", error=e.code)
            raise SmsError(e.code if e.code in OWNER_ERRORS else "refused")
        except PhoneError:
            raise SmsError("unreachable")
        self.store.receipt(kind="owner_pin", state="set")
        return {"pin_set": True}

    def _require_alive(self):
        if self.killed():
            raise SmsError("kill_switch", "kill switch is on (phone or KILL file)")

    # ================================================================== rate
    def rate_budget(self, recipient_ref=None):
        t = self.now()
        h = self.store.one("SELECT COUNT(*) n FROM ops WHERE submitted_at>?", (t - 3600,))["n"]
        d = self.store.one("SELECT COUNT(*) n FROM ops WHERE submitted_at>?", (t - 86400,))["n"]
        out = {"hour_left": max(0, self.cfg["limit_hour"] - h), "day_left": max(0, self.cfg["limit_day"] - d)}
        if recipient_ref:
            r = self.store.one("SELECT COUNT(*) n FROM ops WHERE submitted_at>? AND recipient_ref=?",
                               (t - 86400, recipient_ref))["n"]
            out["recipient_day_left"] = max(0, self.cfg["limit_recipient_day"] - r)
        return out

    # ================================================================== status
    def status(self):
        reasons = []
        rb = self.rate_budget()
        app = {"installed": None, "enabled": None, "version": None, "service_running": False,
               "idle_whitelisted": None}
        sim = {"present": None, "state": None, "home_mccmnc": None, "registration": None, "sms_over_ims": None}
        perms = {"send_sms": None, "receive_sms": None, "read_phone_state": None}
        receiver_enabled = None
        reachable = False
        owner = {"pin_set": None, "locked_until_epoch": None, "failures": None}
        try:
            h = self.phone.health()
            st = self.phone.status()
            reachable = True
            app.update({"installed": True, "enabled": True, "version": h.get("version"),
                        "service_running": bool(h.get("service_running", True)),
                        "idle_whitelisted": st.get("idle_whitelisted")})
            for k in sim:
                sim[k] = st.get("sim", {}).get(k)
            for k in perms:
                perms[k] = st.get("permissions", {}).get(k)
            receiver_enabled = st.get("receiver_enabled")
            if "kill_switch" in st:
                self.phone_killed = bool(st["kill_switch"])
            o = st.get("owner") or {}
            owner = {"pin_set": o.get("pin_set"), "locked_until_epoch": o.get("locked_until_epoch"),
                     "failures": o.get("failures")}
            app["debuggable"] = st.get("debuggable")
            app["last_update_epoch"] = st.get("last_update_epoch")
        except PhoneAuth:
            reasons.append("phone_auth")
        except PhoneError:
            reasons.append("unreachable")
            if self.adb is not None:
                inst = self.adb.app_installed()
                app["installed"] = inst
                if inst is False:
                    reasons.append("app_missing")
                elif inst:
                    en = self.adb.app_enabled()
                    app["enabled"] = en
                    reasons.append("app_disabled" if en is False else "service_down")
        self.reachable = reachable
        kill = self.killed()
        if reachable:
            if owner["pin_set"] is False:
                reasons.append("owner_pin_unset")
            if (owner["locked_until_epoch"] or 0) > time.time():
                reasons.append("owner_locked")
            if app.get("debuggable"):
                reasons.append("app_debuggable")
            if not app["service_running"]:
                reasons.append("service_down")
            if sim["present"] is False:
                reasons.append("no_sim")
            elif sim["registration"] != "in_service" and not sim["sms_over_ims"]:
                reasons.append("sim_not_registered")
            if not perms["send_sms"]:
                reasons.append("perm_send_sms")
            if not perms["receive_sms"]:
                reasons.append("perm_receive_sms")
            if receiver_enabled is False:
                reasons.append("receiver_disabled")
        if kill:
            reasons.append("kill_switch")
        if rb["hour_left"] <= 0 or rb["day_left"] <= 0:
            reasons.append("rate_limited")
        radio_ok = reachable and sim["present"] is True and (sim["registration"] == "in_service" or bool(sim["sms_over_ims"]))
        send_ready = bool(radio_ok and app["service_running"] and perms["send_sms"] and not kill
                          and rb["hour_left"] > 0 and rb["day_left"] > 0 and owner["pin_set"] is True)
        receive_ready = bool(radio_ok and receiver_enabled is not False and perms["receive_sms"])
        out = {"v": V, "generated_at": now_iso(self.now()), "reachable": reachable, "app": app, "sim": sim,
               "permissions": perms, "receiver_enabled": receiver_enabled, "kill_switch": kill,
               "owner": owner,
               "rate_budget": rb, "send_ready": send_ready, "receive_ready": receive_ready,
               "reasons": [r for r in REASONS if r in reasons],
               "transport": {"serial": getattr(self.adb, "serial", None), "device": self.cfg["device"]}}
        self.last_phone_status = out
        return out

    # ================================================================== intents
    def _expire(self):
        t = self.now()
        rows = self.store.all("SELECT intent_id FROM intents WHERE (state='drafted' AND expires_at<?) "
                              "OR (state='authorized' AND auth_expires_at<?)", (t, t))
        for r in rows:
            with self.store.tx():
                self.store.q("UPDATE intents SET state='expired', recipient=NULL, text=NULL WHERE intent_id=?",
                             (r["intent_id"],))
            self.store.receipt(kind="intent", intent_id=r["intent_id"], state="expired")

    def intent(self, to, text, reason=""):
        self._require_alive()
        recipient = C.check_recipient(to, tuple(self.cfg["allowed_cc"]))
        segs, enc = C.check_text(text)
        if not isinstance(reason, str) or len(reason) > 200:
            raise SmsError("schema", "reason must be a string <= 200 chars")
        iid = C.new_intent_id()
        t = self.now()
        b = C.binding(iid, recipient, text)
        rref = C.hmac_ref(self.key, recipient)
        row = dict(intent_id=iid, state="drafted", created_at=t, expires_at=t + self.cfg["intent_ttl_s"],
                   recipient=recipient, text=text, recipient_ref=rref, recipient_hint=C.recipient_hint(recipient),
                   text_ref=C.hmac_ref(self.key, text), segments=segs, encoding=enc, reason=reason, binding=b)
        with self.store.tx():
            self.store.q("INSERT INTO intents(%s) VALUES(%s)" % (",".join(row), ",".join("?" * len(row))),
                         tuple(row.values()))
        self.store.receipt(kind="intent", intent_id=iid, state="drafted", recipient_ref=rref,
                           recipient_hint=row["recipient_hint"], text_ref=row["text_ref"], segments=segs,
                           encoding=enc, binding=b)
        return {"v": V, "intent_id": iid, "state": "drafted", "binding": b, "segments": segs, "encoding": enc,
                "recipient_hint": row["recipient_hint"], "expires_at": now_iso(row["expires_at"]),
                "next": "owner runs on a TTY: n4-sms approve %s" % iid}

    def _get_intent(self, iid):
        if not isinstance(iid, str) or not C.INTENT_ID_RE.match(iid):
            raise SmsError("schema", "bad intent_id")
        self._expire()
        r = self.store.one("SELECT * FROM intents WHERE intent_id=?", (iid,))
        if not r:
            raise SmsError("not_found", "intent")
        return r

    def show_intent(self, iid, peer):
        """Returns full recipient + text so the owner sees exactly what they approve. The TTY check is a
        UX guard only (an agent can fake a pty); the agent drafted this intent and knows its content anyway."""
        if not self.tty_check(peer):
            raise SmsError("tty_required", "approval needs an interactive owner terminal")
        r = self._get_intent(iid)
        if r["state"] != "drafted":
            raise SmsError("bad_state", r["state"])
        return {"intent_id": iid, "recipient": r["recipient"], "text": r["text"], "segments": r["segments"],
                "encoding": r["encoding"], "reason": r["reason"], "binding": r["binding"]}

    def approve(self, iid, last4, confirm, binding_seen, peer, pin=None):
        """The security check is the owner PIN, verified ON THE PHONE, which then records a single-use
        approval for exactly (intent_id, recipient, sha256(text)). last4/yes/TTY are UX guards."""
        self._require_alive()
        if not self.tty_check(peer):
            raise SmsError("tty_required", "approval needs an interactive owner terminal")
        r = self._get_intent(iid)
        if r["state"] != "drafted":
            raise SmsError("bad_state", r["state"])
        if confirm != "yes":
            raise SmsError("not_confirmed")
        if binding_seen != r["binding"]:
            raise SmsError("binding_mismatch", "intent changed since it was shown")
        if not isinstance(last4, str) or r["recipient"][-4:] != last4:
            raise SmsError("last4_mismatch")
        # re-verify binding against stored recipient/text (detects tampering of the row)
        if C.binding(iid, r["recipient"], r["text"]) != r["binding"]:
            raise SmsError("binding_mismatch", "stored intent does not match its binding")
        if not isinstance(pin, str) or not pin:
            raise SmsError("owner_auth", "owner PIN required")
        try:
            self.phone.approve(iid, r["recipient"], C.sha256_hex(r["text"]), pin, self.cfg["approval_ttl_s"])
        except PhoneRefused as e:
            self.store.receipt(kind="owner_auth", state="refused", action="approve", intent_id=iid, error=e.code)
            raise SmsError(e.code if e.code in OWNER_ERRORS else "refused", "phone refused the approval")
        except PhoneError as e:
            raise SmsError("unreachable", "the phone checks the owner PIN; it must be reachable")
        t = self.now()
        with self.store.tx():
            self.store.q("UPDATE intents SET state='authorized', authorized_by='owner-pin', authorized_at=?, "
                         "auth_tty=?, auth_expires_at=? WHERE intent_id=? AND state='drafted'",
                         (t, peer.get("tty"), t + self.cfg["approval_ttl_s"], iid))
        self.store.receipt(kind="intent", intent_id=iid, state="authorized",
                           authorized={"by": "owner-pin", "at": now_iso(t), "checked_by": "phone",
                                       "binding": r["binding"]})
        return {"intent_id": iid, "state": "authorized", "valid_until": now_iso(t + self.cfg["approval_ttl_s"])}

    def cancel(self, iid):
        r = self._get_intent(iid)
        if r["state"] not in ("drafted", "authorized"):
            raise SmsError("bad_state", r["state"])
        with self.store.tx():
            self.store.q("UPDATE intents SET state='cancelled', recipient=NULL, text=NULL WHERE intent_id=?", (iid,))
        self.store.receipt(kind="intent", intent_id=iid, state="cancelled")
        return {"intent_id": iid, "state": "cancelled"}

    # ================================================================== submit
    def _receipt_view(self, op, intent=None, replayed=False):
        intent = intent or self.store.one("SELECT * FROM intents WHERE intent_id=?", (op["intent_id"],)) or {}
        out = {"v": V, "kind": "outbound", "operation_id": op["op_id"], "intent_id": op["intent_id"],
               "state": op["state"], "phase": op["phase"], "at": now_iso(op["updated_at"]),
               "recipient_ref": op["recipient_ref"], "recipient_hint": intent.get("recipient_hint"),
               "text_ref": intent.get("text_ref"), "segments": intent.get("segments"),
               "encoding": intent.get("encoding"),
               "authorized": {"by": intent.get("authorized_by"),
                              "at": now_iso(intent["authorized_at"]) if intent.get("authorized_at") else None,
                              "binding": intent.get("binding")},
               "verified": {"sent_at": now_iso(op["sent_at"]) if op.get("sent_at") else None,
                            "delivered_at": now_iso(op["delivered_at"]) if op.get("delivered_at") else None,
                            "source": "android-phone/n4.sms sentIntent" if op.get("sent_at") else None},
               "error": op["error"], "reconciled_to": op.get("reconciled_to"),
               "transport": {"device": self.cfg["device"], "serial": getattr(self.adb, "serial", None)}}
        if replayed:
            out["replayed"] = True
        return out

    def _op_receipt(self, op_id):
        op = self.store.one("SELECT * FROM ops WHERE op_id=?", (op_id,))
        row = self._receipt_view(op)
        row.pop("v")
        row.pop("at")
        row["fingerprint"] = op["fingerprint"]
        self.store.receipt(**row)

    def submit(self, iid, op_id):
        if not isinstance(op_id, str) or not C.OP_ID_RE.match(op_id):
            raise SmsError("operation_id", "use a unique 8..100 char [a-zA-Z0-9._-] id")
        if not isinstance(iid, str) or not C.INTENT_ID_RE.match(iid):
            raise SmsError("schema", "bad intent_id")
        with self.submit_lock:
            existing = self.store.one("SELECT * FROM ops WHERE op_id=?", (op_id,))
            if existing:
                fp = existing["fingerprint"]
                intent = self.store.one("SELECT * FROM intents WHERE intent_id=?", (iid,))
                want = C.fingerprint({"intent_id": iid, "binding": intent["binding"] if intent else None})
                if fp != want:
                    raise SmsError("id_conflict", "operation_id already used with other arguments")
                if existing["phase"] != "result":
                    raise SmsError("outcome_unknown", "prior intent has no result; inspect, never retry")
                return self._receipt_view(existing, replayed=True)
            self._require_alive()
            r = self._get_intent(iid)
            if r["consumed_by"] or r["state"] == "consumed":
                raise SmsError("intent_consumed", "an intent is submitted at most once; draft a new one")
            if r["state"] != "authorized":
                raise SmsError("not_authorized", r["state"])
            if C.binding(iid, r["recipient"], r["text"]) != r["binding"]:
                raise SmsError("binding_mismatch")
            inflight = self.store.one("SELECT COUNT(*) n FROM ops WHERE state IN ('submitting','accepted')")["n"]
            if inflight:
                raise SmsError("in_flight", "one outbound send at a time")
            unrec = self.store.one("SELECT COUNT(*) n FROM ops WHERE state='unknown' AND reconciled_to IS NULL "
                                   "AND recipient_ref=?", (r["recipient_ref"],))["n"]
            if unrec:
                raise SmsError("unreconciled_unknown", "owner must reconcile the earlier unknown send first")
            rb = self.rate_budget(r["recipient_ref"])
            if rb["hour_left"] <= 0 or rb["day_left"] <= 0 or rb["recipient_day_left"] <= 0:
                raise SmsError("rate_limited", json.dumps(rb))
            fp = C.fingerprint({"intent_id": iid, "binding": r["binding"]})
            t = self.now()
            recipient, text = r["recipient"], r["text"]
            # 1) persist intent phase BEFORE any network call; consume the intent and wipe the plaintext
            with self.store.tx():
                self.store.q("INSERT INTO ops(op_id,intent_id,fingerprint,phase,state,submitted_at,updated_at,"
                             "recipient_ref) VALUES(?,?,?,?,?,?,?,?)",
                             (op_id, iid, fp, "intent", "submitting", t, t, r["recipient_ref"]))
                self.store.q("UPDATE intents SET state='consumed', consumed_by=?, recipient=NULL, text=NULL "
                             "WHERE intent_id=?", (op_id, iid))
            self._op_receipt(op_id)
            # 2) one attempt, no retry
            try:
                if self.killed():
                    raise PhoneRefused("kill_switch", None)
                _, p = self.phone.send(op_id, iid, recipient, text)
                ph_state = p.get("state", "accepted")
                self._apply_phone(op_id, p, result=True)
                if ph_state not in TERMINAL:
                    self._watch(op_id)
            except PhoneAuth:
                self._set_op(op_id, "failed", "phone_auth", result=True)
            except PhoneRefused as e:
                self._set_op(op_id, "failed", e.code if e.code else "refused", result=True)
            except PhoneUnknown as e:
                self._set_op(op_id, "unknown", "transport:" + e.code, result=False)
            finally:
                recipient = text = None
            op = self.store.one("SELECT * FROM ops WHERE op_id=?", (op_id,))
            return self._receipt_view(op)

    def _set_op(self, op_id, state, error=None, result=None, **ts):
        t = self.now()
        sets = ["state=?", "error=?", "updated_at=?"]
        args = [state, error, t]
        if result:
            sets.append("phase='result'")
        for k, v in ts.items():
            sets.append("%s=COALESCE(%s,?)" % (k, k))
            args.append(v)
        with self.store.tx():
            self.store.q("UPDATE ops SET %s WHERE op_id=?" % ",".join(sets), (*args, op_id))
        self._op_receipt(op_id)

    def _apply_phone(self, op_id, p, result=False):
        """Merge phone op state into ours. Monotonic; terminal states never move (except sent->delivered)."""
        op = self.store.one("SELECT * FROM ops WHERE op_id=?", (op_id,))
        cur = op["state"]
        new = p.get("state")
        if new is None or cur in TERMINAL:
            return cur
        if cur == "sent" and new not in ("delivered", "delivery_failed"):
            return cur
        if new in RANK and cur in RANK and RANK[new] <= RANK[cur] and not (result and op["phase"] != "result"):
            return cur
        ts = {}
        if new in ("accepted", "sent", "delivered"):
            ts["accepted_at"] = self.now()
        if new in ("sent", "delivered", "delivery_failed"):
            ts["sent_at"] = p.get("sent_at_epoch") or self.now()
        if new == "delivered":
            ts["delivered_at"] = p.get("delivered_at_epoch") or self.now()
        err = p.get("error")
        if new == "unknown" and not err:
            err = "phone_unknown"
        self._set_op(op_id, new, err, result=True, **ts)
        return new

    def _watch(self, op_id):
        if op_id in self.watchers or self.stop_evt.is_set():
            return
        th = threading.Thread(target=self._watch_loop, args=(op_id,), daemon=True, name="watch-" + op_id)
        self.watchers[op_id] = th
        th.start()

    def _watch_loop(self, op_id, wait=None):
        wait = self.cfg.get("op_wait_s", 30) if wait is None else wait
        backoff = 1
        try:
            while not self.stop_evt.is_set():
                op = self.store.one("SELECT * FROM ops WHERE op_id=?", (op_id,))
                if op["state"] in TERMINAL:
                    return
                if op["state"] == "sent" and self.now() - (op["sent_at"] or self.now()) > self.cfg["delivery_watch_s"]:
                    return  # stays `sent`: no delivery report from the carrier in the window
                if op["state"] in ("accepted", "submitting") and \
                        self.now() - (op["accepted_at"] or op["submitted_at"]) > self.cfg["accepted_timeout_s"]:
                    self._set_op(op_id, "unknown", "no_sent_intent", result=True)
                    return
                try:
                    p = self.phone.op(op_id, wait=wait, known=op["state"])
                    backoff = 1
                    if p is None:
                        # the phone has no record although we got an ack: treat as unknown, never resend
                        self._set_op(op_id, "unknown", "phone_lost_op", result=True)
                        return
                    self._apply_phone(op_id, p)
                except PhoneError:
                    self.stop_evt.wait(backoff)
                    backoff = min(backoff * 2, 30)
        finally:
            self.watchers.pop(op_id, None)

    def receipt(self, op_id):
        if not isinstance(op_id, str) or not C.OP_ID_RE.match(op_id):
            raise SmsError("operation_id")
        op = self.store.one("SELECT * FROM ops WHERE op_id=?", (op_id,))
        if not op:
            raise SmsError("receipt_missing")
        view = self._receipt_view(op)
        if op["phase"] != "result":
            view["outcome_unknown"] = True
        return view

    def reconcile(self, op_id, peer):
        """Owner TTY only. Reads the phone's own op table (persist-before-send) and optionally sent-box
        metadata. Records reconciled_to; the original `unknown` row is kept. Never resends."""
        if not self.tty_check(peer):
            raise SmsError("tty_required", "reconcile is owner-only")
        op = self.store.one("SELECT * FROM ops WHERE op_id=?", (op_id,))
        if not op:
            raise SmsError("receipt_missing")
        if op["state"] != "unknown":
            raise SmsError("bad_state", op["state"])
        evidence = {}
        try:
            p = self.phone.op(op_id, wait=0)
        except PhoneError as e:
            raise SmsError("unreachable", e.code)
        if p is None:
            to = "not_sent_by_app"  # the app persists op_id before SmsManager; absent => never called
        else:
            to = p.get("late_state") or p.get("state")
            evidence["phone_state"] = p.get("state")
            evidence["phone_late_state"] = p.get("late_state")
        if self.adb is not None:
            lo = int((op["submitted_at"] - 60) * 1000)
            hi = int((op["submitted_at"] + 600) * 1000)
            evidence["sentbox_rows_in_window"] = self.adb.sentbox_count(lo, hi)
        t = self.now()
        with self.store.tx():
            self.store.q("UPDATE ops SET reconciled_to=?, reconciled_at=? WHERE op_id=?", (to, t, op_id))
        self.store.receipt(kind="reconcile", operation_id=op_id, state="unknown", reconciled_to=to,
                           evidence=evidence, by="owner-tty")
        return {"operation_id": op_id, "state": "unknown", "reconciled_to": to, "evidence": evidence}

    # ================================================================== inbound
    def _first_start(self, h):
        sid = h.get("store_id")
        head = int(h.get("inbox_seq", 0))
        known = self.store.meta_get("phone_store_id")
        if known is None:
            self.store.meta_set("phone_store_id", sid)
            self.store.meta_set("cursor", head)
            self.store.meta_set("first_start", self.now())
            self.store.receipt(kind="cursor", state="init", seq=head, note="no inbox replay")
        elif known != sid:
            self.store.meta_set("phone_store_id", sid)
            self.store.meta_set("cursor", head)
            self.store.receipt(kind="cursor", state="store_reset", seq=head, note="phone store changed; no replay")

    def ingest(self, batch):
        """Apply one /v1/inbox response. Returns number of new events."""
        cursor = int(self.store.meta_get("cursor", 0))
        oldest = batch.get("oldest_seq")
        new = 0
        prev = cursor
        for raw in sorted(batch.get("events", []), key=lambda e: e["seq"]):
            seq = int(raw["seq"])
            if seq <= cursor:
                continue
            ev = {k: raw.get(k) for k in EVENT_FIELDS}  # allowlist: body/address can never pass
            gap = seq != prev + 1 or (oldest is not None and prev + 1 < int(oldest) and prev == cursor)
            prev = seq
            seen = self.now()
            prov = {"device": self.cfg["device"], "serial": getattr(self.adb, "serial", None),
                    "sub_id": ev.get("sub_id"), "app": batch.get("app", "n4.sms")}
            with self.store.tx():
                cur = self.store.q("INSERT OR IGNORE INTO events(event_id,seq,received_at,smsc_at,seen_at,sender_ref,"
                                   "sender_kind,segments,sensitive,gap,provenance) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
                                   (ev["event_id"], seq, ev["received_at"], ev["smsc_at"], seen, ev["sender_ref"],
                                    ev["sender_kind"], ev["segments"], 1 if ev["sensitive"] else 0, int(gap),
                                    json.dumps(prov)))
                inserted = cur.rowcount == 1
                self.store.meta_set("cursor", seq)
            cursor = seq
            if inserted:
                new += 1
                self.store.event_row(self._event_view(self.store.one("SELECT * FROM events WHERE event_id=?",
                                                                     (ev["event_id"],))))
        if new:
            self.write_feed()
            with self.ev_cond:
                self.ev_cond.notify_all()
        return new

    def _event_view(self, r):
        return {"v": V, "kind": "inbound", "event_id": r["event_id"], "seq": r["seq"],
                "received_at": r["received_at"], "smsc_at": r["smsc_at"], "seen_at": now_iso(r["seen_at"]),
                "sender_ref": r["sender_ref"], "sender_kind": r["sender_kind"], "segments": r["segments"],
                "sensitive": bool(r["sensitive"]), "body_on_device": True, "gap": bool(r["gap"]),
                "provenance": json.loads(r["provenance"] or "{}")}

    def events(self, after_seen=0.0, limit=50):
        rows = self.store.all("SELECT * FROM events WHERE seen_at>? ORDER BY seen_at, seq LIMIT ?",
                              (after_seen, min(int(limit), 500)))
        return [self._event_view(r) for r in rows]

    def _link_up(self):
        if getattr(self, "link_down", False):
            self.link_down = False
            self.store.receipt(kind="link", state="up")

    def inbox_once(self):
        h = self.phone.health()
        self._link_up()
        self._first_start(h)
        if not self.reachable or self.last_phone_status is None:
            self.status()  # link (re)established: refresh readiness for the feed
            self.write_feed()
        cursor = int(self.store.meta_get("cursor", 0))
        batch = self.phone.inbox(cursor, wait=self.cfg["inbox_wait_s"])
        self.reachable = True
        return self.ingest(batch)

    def _inbox_loop(self):
        backoff = 1
        while not self.stop_evt.is_set():
            try:
                self.killed()  # logs kill-state changes even when idle
                self.inbox_once()
                backoff = 1
            except PhoneError:
                if self.reachable and not getattr(self, "link_down", False):
                    self.link_down = True
                    self.store.receipt(kind="link", state="down")
                self.reachable = False
                self.write_feed()
                if self.adb is not None:
                    self.adb.ensure_forward()
                    if backoff >= 4 and hasattr(self.adb, "start_service") and self.adb.start_service():
                        self.store.receipt(kind="link", state="service_start_requested")
                self.stop_evt.wait(backoff)
                backoff = min(backoff * 2, 30)
                if not self.stop_evt.is_set():
                    try:
                        self.phone.health()
                        self._link_up()
                    except PhoneError:
                        pass

    def read_body(self, event_id, peer, pin=None):
        if not self.tty_check(peer):
            raise SmsError("tty_required", "bodies are shown only on the owner's terminal")
        r = self.store.one("SELECT * FROM events WHERE event_id=?", (event_id,))
        if not r:
            raise SmsError("not_found")
        if r["sensitive"]:
            raise SmsError("sensitive", "read this one on the phone")
        if not isinstance(pin, str) or not pin:
            raise SmsError("owner_auth", "owner PIN required")
        try:
            p = self.phone.body(event_id, pin)
        except PhoneRefused as e:
            if e.code in OWNER_ERRORS:
                self.store.receipt(kind="owner_auth", state="refused", action="read", event_id=event_id,
                                   error=e.code)
            raise SmsError(e.code)
        except PhoneError as e:
            raise SmsError("unreachable", e.code)
        self.store.receipt(kind="read", event_id=event_id, by="owner-pin")
        return {"event_id": event_id, "body": p.get("body"), "from": p.get("from")}  # never persisted

    # ================================================================== feed
    def write_feed(self):
        first = self.store.meta_get("first_start", 0) or 0
        rows = self.store.all("SELECT * FROM events WHERE seen_at>=? ORDER BY seen_at DESC, seq DESC LIMIT ?",
                              (first, self.cfg["feed_items"]))
        st = self.last_phone_status or {}
        feed = {"v": 1, "source": "android-phone-sms", "generated_at": round(self.now(), 3), "reachable": self.reachable,
                "receive_ready": bool(st.get("receive_ready")),
                "items": [{"id": r["event_id"][:16], "seen_at": round(r["seen_at"], 3),
                           "when": _iso_to_epoch(r["received_at"]) or round(r["seen_at"], 3), "kind": "sms",
                           "sender_kind": r["sender_kind"], "sensitive": bool(r["sensitive"])} for r in rows]}
        C.atomic_write(os.path.join(self.state_dir, "sms.json"), json.dumps(feed, separators=(",", ":")), mode=0o644)
        return feed

    # ================================================================== lifecycle
    def recover(self):
        """Restart recovery. In-flight ops with no phone ack become `unknown` (never resent);
        acked non-terminal ops get their watcher back."""
        for op in self.store.all("SELECT * FROM ops WHERE phase='intent'"):
            self._set_op(op["op_id"], "unknown", "gateway_restart", result=True)
        for op in self.store.all("SELECT * FROM ops WHERE state IN ('accepted','sent') AND phase='result'"):
            self._watch(op["op_id"])
        self._expire()
        self.store.prune(self.cfg["retention_days"])

    def start(self, inbox=True):
        self.store.receipt(kind="daemon", state="start")
        if self.adb is not None:
            self.adb.ensure_forward()
        self.recover()
        self.killed()
        self.write_feed()
        if inbox:
            th = threading.Thread(target=self._inbox_loop, daemon=True, name="inbox")
            th.start()
            self.threads.append(th)

    def stop(self):
        self.stop_evt.set()
        with self.ev_cond:
            self.ev_cond.notify_all()
        for th in self.threads + list(self.watchers.values()):
            th.join(timeout=5)
        self.store.receipt(kind="daemon", state="stop")


def _iso_to_epoch(s):
    if not s:
        return None
    import datetime as dt
    try:
        return round(dt.datetime.fromisoformat(s.replace("Z", "+00:00")).timestamp(), 3)
    except ValueError:
        return None
