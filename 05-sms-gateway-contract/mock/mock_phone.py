"""Mock of the n4.sms phone API (CONTRACT §6) with fault injection. Mirrors android/src/n4/sms/*.

The fake radio counts every SmsManager.sendTextMessage call in `radio_calls`, so tests can prove
that nothing is ever sent twice. State is persisted to a JSON file so restart() behaves like an
app restart (submitting/accepted ops become `unknown`, seq and store_id survive).
"""
import hashlib
import hmac
import json
import os
import re
import secrets
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "gateway"))
from n4sms.classify import is_sensitive, sender_kind  # noqa: E402
from n4sms.common import segment_info  # noqa: E402

TR_MOBILE = re.compile(r"^\+905\d{9}$")
IID = re.compile(r"^[a-z2-7]{26}$")
HOUR_CAP, DAY_CAP, RCPT_DAY_CAP = 3, 10, 3
PIN_ITER = 2000  # the app uses 120k; the mock only needs the same semantics


def sha(x):
    return hashlib.sha256(x.encode()).hexdigest()


def iso(t):
    return time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(t)) + ".%03dZ" % int((t % 1) * 1000)


class MockPhone:
    def __init__(self, state_file, token="tok-test", ref_key=b"k" * 32, clock=time.time, pin=None):
        self.clock = clock  # rate windows, approval expiry, PIN lockout (tests move it forward)
        self.state_file = state_file
        self.token = token
        self.ref_key = ref_key
        self.cond = threading.Condition()
        # fault knobs
        self.down = False            # connection closed without any response
        self.send_mode = "ok"        # ok | drop_after_radio | drop_before_radio | timeout | refuse_no_service
        self.auto_sent = True        # deliver sentIntent RESULT_OK right after the radio call
        self.auto_deliver = False    # deliver deliveryIntent right after sent
        self.registration = "in_service"
        self.sim_present = True
        self.perms = {"send_sms": True, "receive_sms": True, "read_phone_state": True}
        self.receiver_enabled = True
        self.radio_calls = []        # every fake sendTextMessage call: (op_id, to)
        self.timeout_sleep = 3
        self.debuggable = False
        self._load()
        self.srv = None
        if pin and not self.s.get("pin_hash"):
            self.set_pin(pin)

    # --------------------------------------------------------- persistence
    def _load(self):
        try:
            with open(self.state_file) as f:
                s = json.load(f)
        except FileNotFoundError:
            s = {"store_id": secrets.token_hex(8), "seq": 0, "ops": {}, "events": [], "device_key": secrets.token_hex(32)}
        for k, v in (("approvals", {}), ("killed", False), ("pin_hash", None), ("pin_salt", None),
                     ("pin_fail", 0), ("pin_locked_until", 0), ("pin_set_at", 0)):
            s.setdefault(k, v)
        self.s = s

    # --------------------------------------------------------- owner PIN (mirror of Owner.java)
    def _derive(self, pin, salt):
        return hashlib.pbkdf2_hmac("sha256", pin.encode(), bytes.fromhex(salt), PIN_ITER).hex()

    def set_pin(self, pin, old_pin=None):
        with self.cond:
            if not isinstance(pin, str) or not 6 <= len(pin) <= 128:
                return "pin_too_short"
            if self.s["pin_hash"]:
                v = self.verify(old_pin)
                if v != "ok":
                    return v
            salt = secrets.token_hex(16)
            self.s.update(pin_salt=salt, pin_hash=self._derive(pin, salt), pin_fail=0, pin_locked_until=0,
                          pin_set_at=self.clock())
            self._save()
            return "ok"

    def verify(self, pin):
        with self.cond:
            if not self.s["pin_hash"]:
                return "no_pin"
            now = self.clock()
            if self.s["pin_locked_until"] > now:
                return "owner_locked"
            if isinstance(pin, str) and pin and hmac.compare_digest(self._derive(pin, self.s["pin_salt"]),
                                                                    self.s["pin_hash"]):
                self.s["pin_fail"] = 0
                self._save()
                return "ok"
            self.s["pin_fail"] += 1
            f = self.s["pin_fail"]
            if f >= 5:
                self.s["pin_locked_until"] = now + min(15 << min(f - 5, 7), 1440) * 60
            self._save()
            return "owner_auth"

    def _save(self):
        tmp = self.state_file + ".tmp"
        with open(tmp, "w") as f:
            json.dump(self.s, f)
        os.replace(tmp, self.state_file)

    def restart(self):
        """App process restart: reload from disk; anything mid-send becomes unknown (never resent)."""
        with self.cond:
            self._load()
            for op in self.s["ops"].values():
                if op["state"] in ("submitting", "accepted"):
                    op["state"] = "unknown"
                    op["error"] = "app_restarted"
            self._save()
            self.cond.notify_all()

    # --------------------------------------------------------- radio events
    def sent_intent(self, op_id, ok=True, error="generic_failure"):
        with self.cond:
            op = self.s["ops"][op_id]
            if op["state"] == "unknown":
                op["late_state"] = "sent" if ok else "failed"
            elif op["state"] in ("submitting", "accepted"):
                op["state"] = "sent" if ok else "failed"
                if ok:
                    op["sent_at_epoch"] = time.time()
                else:
                    op["error"] = error
            self._save()
            self.cond.notify_all()

    def delivery_intent(self, op_id, ok=True):
        with self.cond:
            op = self.s["ops"][op_id]
            if op["state"] == "sent":
                op["state"] = "delivered" if ok else "delivery_failed"
                op["delivered_at_epoch"] = time.time()
            self._save()
            self.cond.notify_all()

    def broadcast_sms(self, addr, body, smsc_ts=None, sub_id=1):
        """SMS_RECEIVED broadcast. Duplicate broadcasts (same pdu) produce the same event_id -> dropped."""
        smsc_ts = smsc_ts if smsc_ts is not None else int(time.time() * 1000)
        key = bytes.fromhex(self.s["device_key"])
        eid = hmac.new(key, ("%d|%s|%d|%s" % (sub_id, addr, smsc_ts, body)).encode(), hashlib.sha256).hexdigest()[:32]
        with self.cond:
            if any(e["event_id"] == eid for e in self.s["events"]):
                return eid, False
            self.s["seq"] += 1
            t = time.time()
            self.s["events"].append({
                "seq": self.s["seq"], "event_id": eid, "received_at": iso(t), "smsc_at": iso(smsc_ts / 1000),
                "sender_ref": "hmac:" + hmac.new(self.ref_key, addr.encode(), hashlib.sha256).hexdigest()[:32],
                "sender_kind": sender_kind(addr), "segments": 1, "sensitive": is_sensitive(body, addr),
                "sub_id": sub_id, "_body": body, "_from": addr, "_t": t})
            self.s["events"] = self.s["events"][-500:]
            self._save()
            self.cond.notify_all()
        return eid, True

    def prune_events(self, keep):
        with self.cond:
            self.s["events"] = self.s["events"][-keep:] if keep else []
            self._save()

    # --------------------------------------------------------- http
    def start(self):
        mp = self

        class H(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *a):
                pass

            def _j(self, code, obj):
                b = json.dumps(obj).encode()
                self.send_response(code)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(b)))
                self.end_headers()
                self.wfile.write(b)

            def _drop(self):
                self.close_connection = True
                try:
                    self.connection.shutdown(2)
                except OSError:
                    pass

            def _auth(self):
                if self.headers.get("Authorization") != "Bearer " + mp.token:
                    self._j(401, {"error": "auth"})
                    return False
                return True

            def do_GET(self):
                if mp.down:
                    return self._drop()
                if not self._auth():
                    return
                u = urlparse(self.path)
                qs = {k: v[0] for k, v in parse_qs(u.query).items()}
                if u.path == "/v1/health":
                    return self._j(200, {"version": "mock-1.0", "service_running": True,
                                         "store_id": mp.s["store_id"], "inbox_seq": mp.s["seq"]})
                if u.path == "/v1/status":
                    return self._j(200, {"sim": {"present": mp.sim_present, "state": "LOADED" if mp.sim_present else "ABSENT",
                                                 "home_mccmnc": "28603", "registration": mp.registration,
                                                 "sms_over_ims": False},
                                         "permissions": dict(mp.perms), "receiver_enabled": mp.receiver_enabled,
                                         "idle_whitelisted": True, "kill_switch": mp.s["killed"],
                                         "debuggable": mp.debuggable, "last_update_epoch": 0.0,
                                         "owner": {"pin_set": bool(mp.s["pin_hash"]),
                                                   "pin_set_at_epoch": mp.s["pin_set_at"],
                                                   "failures": mp.s["pin_fail"],
                                                   "locked_until_epoch": mp.s["pin_locked_until"]}})
                m = re.match(r"^/v1/send/([A-Za-z0-9._-]+)$", u.path)
                if m:
                    op_id, wait = m.group(1), min(int(qs.get("wait", 0)), 60)
                    end = time.time() + wait
                    known = qs.get("known", "")
                    with mp.cond:
                        op = mp.s["ops"].get(op_id)
                        while op and op["state"] == known and time.time() < end and not mp.down:
                            mp.cond.wait(timeout=max(0.01, end - time.time()))
                            op = mp.s["ops"].get(op_id)
                    if mp.down:
                        return self._drop()
                    if not op:
                        return self._j(404, {"error": "not_found"})
                    return self._j(200, {k: v for k, v in op.items() if k not in ("fp", "rcpt")})
                if u.path == "/v1/inbox":
                    after, wait = int(qs.get("after", 0)), min(int(qs.get("wait", 0)), 60)
                    limit = min(int(qs.get("limit", 50)), 50)
                    end = time.time() + wait
                    with mp.cond:
                        while mp.s["seq"] <= after and time.time() < end and not mp.down:
                            mp.cond.wait(timeout=max(0.01, end - time.time()))
                        evs = [{k: v for k, v in e.items() if not k.startswith("_")}
                               for e in mp.s["events"] if e["seq"] > after][:limit]
                        oldest = mp.s["events"][0]["seq"] if mp.s["events"] else mp.s["seq"] + 1
                    if mp.down:
                        return self._drop()
                    return self._j(200, {"events": evs, "head_seq": mp.s["seq"], "oldest_seq": oldest,
                                         "app": "n4.sms mock-1.0"})
                return self._j(404, {"error": "no_route"})  # 2.0: body reads are POST + owner PIN

            def do_POST(self):
                if mp.down:
                    return self._drop()
                n = int(self.headers.get("Content-Length", 0))
                raw = self.rfile.read(n)
                if not self._auth():
                    return
                path = urlparse(self.path).path
                try:
                    req = json.loads(raw or b"{}")
                    if not isinstance(req, dict):
                        raise TypeError
                except (ValueError, TypeError):
                    return self._j(400, {"error": "schema"})
                if path == "/v1/kill":
                    with mp.cond:
                        mp.s["killed"] = True
                        mp._save()
                    return self._j(200, {"kill_switch": True})
                if path == "/v1/unkill":
                    v = mp.verify(req.get("pin"))
                    if v != "ok":
                        return self._j(403, {"error": v})
                    with mp.cond:
                        mp.s["killed"] = False
                        mp._save()
                    return self._j(200, {"kill_switch": False})
                if path == "/v1/owner/pin":
                    v = mp.set_pin(req.get("pin"), req.get("old_pin"))
                    return self._j(200, {"pin_set": True}) if v == "ok" else self._j(403, {"error": v})
                if path == "/v1/approve":
                    iid, to, tsha = req.get("intent_id", ""), req.get("to", ""), req.get("text_sha256", "")
                    if not IID.match(str(iid)) or not re.fullmatch(r"[0-9a-f]{64}", str(tsha)):
                        return self._j(400, {"error": "schema"})
                    if not TR_MOBILE.match(str(to)):
                        return self._j(400, {"error": "refused"})
                    v = mp.verify(req.get("pin"))
                    if v != "ok":
                        return self._j(403, {"error": v})
                    ttl = max(1, min(int(req.get("ttl_s", 600)), 900))
                    with mp.cond:
                        mp.s["approvals"][sha("%s\0%s\0%s" % (iid, to, tsha))] = {"exp": mp.clock() + ttl,
                                                                                 "used_by": None}
                        mp._save()
                    return self._j(200, {"approved": True, "expires_at_epoch": mp.clock() + ttl})
                m = re.match(r"^/v1/inbox/([0-9a-f]+)/body$", path)
                if m:
                    e = next((e for e in mp.s["events"] if e["event_id"] == m.group(1)), None)
                    if not e:
                        return self._j(404, {"error": "not_found"})
                    if e["sensitive"]:
                        return self._j(403, {"error": "sensitive"})
                    v = mp.verify(req.get("pin"))
                    if v != "ok":
                        return self._j(403, {"error": v})
                    return self._j(200, {"body": e["_body"], "from": e["_from"]})
                if path != "/v1/send":
                    return self._j(404, {"error": "no_route"})
                try:
                    op_id, iid, to, text = req["op_id"], req["intent_id"], req["to"], req["text"]
                except KeyError:
                    return self._j(400, {"error": "schema"})
                if not IID.match(str(iid)):
                    return self._j(400, {"error": "schema"})
                fp = sha("%s\0%s\0%s" % (iid, to, text))
                rcpt = sha("rcpt\0" + to)
                with mp.cond:
                    old = mp.s["ops"].get(op_id)
                    if old:
                        if old["fp"] != fp:
                            return self._j(409, {"error": "id_conflict"})
                        return self._j(200, {k: v for k, v in old.items() if k not in ("fp", "rcpt")}
                                       | {"replayed": True})
                    if mp.s["killed"]:
                        return self._j(403, {"error": "kill_switch"})
                    if not TR_MOBILE.match(to) or not text or segment_info(text)[0] != 1:
                        return self._j(400, {"error": "refused"})
                    if mp.registration != "in_service":
                        return self._j(503, {"error": "no_service"})
                    if any(o["state"] in ("submitting", "accepted") for o in mp.s["ops"].values()):
                        return self._j(429, {"error": "in_flight"})
                    now = mp.clock()
                    ops = list(mp.s["ops"].values())
                    if (sum(o["t"] > now - 3600 for o in ops) >= HOUR_CAP
                            or sum(o["t"] > now - 86400 for o in ops) >= DAY_CAP
                            or sum(o["t"] > now - 86400 and o.get("rcpt") == rcpt for o in ops) >= RCPT_DAY_CAP):
                        return self._j(429, {"error": "rate_limited"})
                    if mp.send_mode == "refuse_no_service":
                        return self._j(503, {"error": "no_service"})
                    a = mp.s["approvals"].get(sha("%s\0%s\0%s" % (iid, to, sha(text))))
                    why = "missing" if not a else "used" if a["used_by"] else "expired" if a["exp"] < now else None
                    if why:
                        return self._j(403, {"error": "not_approved:" + why})
                    if mp.send_mode == "drop_before_radio":
                        return self._drop()
                    # consume the approval + persist BEFORE the radio call
                    a["used_by"] = op_id
                    mp.s["ops"][op_id] = {"op_id": op_id, "fp": fp, "rcpt": rcpt, "state": "submitting",
                                          "error": None, "t": now}
                    mp._save()
                    mp.radio_calls.append((op_id, to))
                    mp.s["ops"][op_id]["state"] = "accepted"
                    mp._save()
                if mp.send_mode == "drop_after_radio":
                    return self._drop()
                if mp.send_mode == "timeout":
                    time.sleep(mp.timeout_sleep)
                    return self._drop()
                self._j(202, {"op_id": op_id, "state": "accepted"})
                if mp.auto_sent:
                    mp.sent_intent(op_id, True)
                    if mp.auto_deliver:
                        mp.delivery_intent(op_id, True)

        self.srv = ThreadingHTTPServer(("127.0.0.1", 0), H)
        self.srv.daemon_threads = True
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()
        return "http://127.0.0.1:%d" % self.srv.server_address[1]

    def stop(self):
        if self.srv:
            self.down = True
            with self.cond:
                self.cond.notify_all()
            self.srv.shutdown()
            self.srv.server_close()


if __name__ == "__main__":
    mp = MockPhone(sys.argv[1] if len(sys.argv) > 1 else "/tmp/mock-phone.json")
    print(mp.start(), flush=True)
    threading.Event().wait()
