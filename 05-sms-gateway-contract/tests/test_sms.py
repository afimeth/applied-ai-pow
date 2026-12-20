"""new4.sms/1 gateway tests against the mock phone (CONTRACT §8). No real phone, no real SMS.

Run: python3 -m unittest -v tests/test_sms.py   (from ~/Projects/new4-sms)
"""
import glob
import json
import os
import shutil
import socket
import sys
import tempfile
import threading
import time
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "gateway"))
sys.path.insert(0, os.path.join(ROOT, "mock"))

import jsonschema  # noqa: E402

from mock_phone import MockPhone  # noqa: E402
from n4sms import common as C  # noqa: E402
from n4sms.common import SmsError  # noqa: E402
from n4sms.daemon import dispatch, serve, validate  # noqa: E402
from n4sms.gateway import Gateway  # noqa: E402
from n4sms.phone import PhoneClient  # noqa: E402

SCHEMAS = {n: json.load(open(os.path.join(ROOT, "schemas", n + ".schema.json")))
           for n in ("outbound-receipt", "inbound-event", "status", "sms-feed")}
OWNER = {"pid": 1, "uid": os.getuid(), "tty": "/dev/pts/7"}
AGENT = {"pid": 2, "uid": os.getuid(), "tty": None}
NUM = "+905321234567"
NUM2 = "+905329876543"
TEXT = "n4 test: merhaba, bu bir deneme mesajidir 7"
OTP_BODY = "Dogrulama kodunuz: 482913. Kimseyle paylasmayin."
OTP_FROM = "+905551112233"
PIN = "owner-pin-4711"


class Clock:
    def __init__(self):
        self.off = 0.0

    def __call__(self):
        return time.time() + self.off


class FakeAdb:
    def __init__(self):
        self.serial = "mock-serial"
        self.installed = True
        self.enabled = True
        self.forwards = 0

    def ensure_forward(self):
        self.forwards += 1
        return True

    def pick(self):
        return self.serial

    def app_installed(self):
        return self.installed

    def app_enabled(self):
        return self.enabled

    def sentbox_count(self, lo, hi):
        return 0

    def remove_forward(self):
        pass


def wait_for(fn, timeout=8.0, step=0.02):
    end = time.time() + timeout
    while time.time() < end:
        v = fn()
        if v:
            return v
        time.sleep(step)
    return fn()


class Base(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="n4sms-test-")
        self.cfg = os.path.join(self.tmp, "config")
        self.state = os.path.join(self.tmp, "state")
        self.clock = Clock()
        self.mp = MockPhone(os.path.join(self.tmp, "phone.json"), token="tok-good", clock=self.clock, pin=PIN)
        self.url = self.mp.start()
        self.adb = FakeAdb()
        self.gw = self.make_gw()

    def make_gw(self, token="tok-good", **over):
        o = {"inbox_wait_s": 1, "op_wait_s": 1, **over}
        g = Gateway(self.cfg, self.state, phone=PhoneClient(self.url, token, send_timeout=1), adb=self.adb,
                    clock=self.clock, tty_check=lambda p: bool(p and p.get("tty")), overrides=o)
        return g

    def tearDown(self):
        try:
            self.gw.stop()
        except Exception:
            pass
        self.mp.stop()
        if os.environ.get("N4SMS_KEEP"):
            print("kept", self.tmp)
        else:
            shutil.rmtree(self.tmp, ignore_errors=True)

    # helpers
    def approved(self, to=NUM, text=TEXT, gw=None):
        gw = gw or self.gw
        i = gw.intent(to, text, "test")
        shown = gw.show_intent(i["intent_id"], OWNER)
        gw.approve(i["intent_id"], to[-4:], "yes", shown["binding"], OWNER, PIN)
        return i["intent_id"]

    def op_state(self, op_id, gw=None):
        return (gw or self.gw).receipt(op_id)["state"]

    def wait_state(self, op_id, want, gw=None, timeout=8):
        return wait_for(lambda: self.op_state(op_id, gw) == want, timeout)

    def all_state_bytes(self):
        blob = b""
        for p in glob.glob(os.path.join(self.state, "**", "*"), recursive=True):
            if os.path.isfile(p):
                blob += open(p, "rb").read()
        return blob

    def receipts(self):
        p = os.path.join(self.state, "receipts.jsonl")
        return [json.loads(x) for x in open(p)] if os.path.exists(p) else []


# ====================================================================== schema
class TestSchema(Base):
    def test_request_schema(self):
        bad = [None, [], {}, {"cmd": "nope"}, {"cmd": "submit", "intent_id": "x"},
               {"cmd": "submit", "intent_id": "x", "operation_id": 5},
               {"cmd": "status", "extra": 1}, {"cmd": "events", "after": True}]
        for b in bad:
            with self.assertRaises(SmsError) as e:
                validate(b)
            self.assertEqual(e.exception.code, "schema", b)
        self.assertEqual(validate({"cmd": "events"}), "events")

    def test_output_schemas(self):
        st = self.gw.status()
        jsonschema.validate(st, SCHEMAS["status"])
        iid = self.approved()
        r = self.gw.submit(iid, "op-schema-0001")
        jsonschema.validate(r, SCHEMAS["outbound-receipt"])
        self.wait_state("op-schema-0001", "sent")
        jsonschema.validate(self.gw.receipt("op-schema-0001"), SCHEMAS["outbound-receipt"])
        self.gw.inbox_once()  # first start: cursor init
        self.mp.broadcast_sms(NUM2, "selam")
        self.gw.inbox_once()
        for ev in self.gw.events():
            jsonschema.validate(ev, SCHEMAS["inbound-event"])
        for line in open(os.path.join(self.state, "events.jsonl")):
            jsonschema.validate(json.loads(line), SCHEMAS["inbound-event"])
        jsonschema.validate(json.load(open(os.path.join(self.state, "sms.json"))), SCHEMAS["sms-feed"])
        for row in self.receipts():
            self.assertEqual(row["v"], C.V)
            self.assertIn("kind", row)
            self.assertIn("at", row)
            if row["kind"] == "outbound":
                jsonschema.validate(row, SCHEMAS["outbound-receipt"])

    def test_intent_policy_refusals(self):
        cases = {"4440333": "short_code", "+90 444 0 333": "premium_or_special_rate",
                 "+908501234567": "premium_or_special_rate", "+909001234567": "premium_or_special_rate",
                 NUM + "," + NUM2: "list_not_allowed", NUM + " " + NUM2: "list_not_allowed",
                 "TURKCELL": "alphanumeric", "+902121234567": "not_mobile", "+4915112345678": "country_not_allowed",
                 "05321234567": "not_e164"}
        for to, why in cases.items():
            with self.assertRaises(SmsError) as e:
                self.gw.intent(to, "x", "t")
            self.assertEqual((e.exception.code, e.exception.message), ("refused", why), to)
        for text, why in {"a" * 161: "multipart_not_allowed", "ş" * 71: "multipart_not_allowed",
                          "  ": "empty_text", "a\x07b": "control_chars"}.items():
            with self.assertRaises(SmsError) as e:
                self.gw.intent(NUM, text, "t")
            self.assertEqual(e.exception.message, why)
        self.assertEqual(self.gw.intent(NUM, "a" * 160, "t")["encoding"], "gsm7")
        self.assertEqual(self.gw.intent(NUM, "ş" * 70, "t")["encoding"], "ucs2")
        self.assertEqual(self.gw.intent("+90 (532) 123-45-67", "x", "t")["recipient_hint"], "+90••••••••67")


# ====================================================================== auth
class TestAuth(Base):
    def test_bad_token(self):
        gw = self.make_gw(token="tok-WRONG")
        st = gw.status()
        self.assertFalse(st["reachable"])
        self.assertIn("phone_auth", st["reasons"])
        self.assertFalse(st["send_ready"])
        iid = self.approved()  # approved through the good gateway (same state dir)
        with self.assertRaises(SmsError) as e:
            self.approved(gw=gw)  # the phone checks the PIN; with a bad token it is not even asked
        self.assertEqual(e.exception.code, "unreachable")
        r = gw.submit(iid, "op-auth-00001")
        self.assertEqual((r["state"], r["error"]), ("failed", "phone_auth"))
        self.assertEqual(self.mp.radio_calls, [])

    def test_missing_token(self):
        gw = self.make_gw(token="")
        self.assertIn("phone_auth", gw.status()["reasons"])

    def test_approve_requires_tty(self):
        i = self.gw.intent(NUM, TEXT, "t")
        with self.assertRaises(SmsError) as e:
            self.gw.show_intent(i["intent_id"], AGENT)
        self.assertEqual(e.exception.code, "tty_required")
        with self.assertRaises(SmsError) as e:
            self.gw.approve(i["intent_id"], NUM[-4:], "yes", i["binding"], AGENT, PIN)
        self.assertEqual(e.exception.code, "tty_required")
        with self.assertRaises(SmsError) as e:
            self.gw.submit(i["intent_id"], "op-notauth-01")
        self.assertEqual(e.exception.code, "not_authorized")

    def test_wrong_last4_and_no_yes(self):
        i = self.gw.intent(NUM, TEXT, "t")
        for last4, conf, code in (("0000", "yes", "last4_mismatch"), (NUM[-4:], "y", "not_confirmed")):
            with self.assertRaises(SmsError) as e:
                self.gw.approve(i["intent_id"], last4, conf, i["binding"], OWNER, PIN)
            self.assertEqual(e.exception.code, code)

    def test_socket_real_peer_check(self):
        """Over the real unix socket the daemon inspects the caller's stdin. This test process has no tty."""
        path = os.path.join(self.tmp, "run", "s.sock")
        srv = serve(self.gw, path)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        try:
            self.assertEqual(oct(os.stat(path).st_mode & 0o777), "0o600")
            self.assertEqual(oct(os.stat(os.path.dirname(path)).st_mode & 0o777), "0o700")

            def call(req):
                s = socket.socket(socket.AF_UNIX)
                s.connect(path)
                s.sendall((json.dumps(req) + "\n").encode())
                r = json.loads(s.makefile().readline())
                s.close()
                return r
            self.assertTrue(call({"cmd": "status"})["ok"])
            i = call({"cmd": "intent", "to": NUM, "text": TEXT, "reason": "t"})["data"]
            if os.isatty(0):
                self.skipTest("test runner has a tty; run with </dev/null")
            r = call({"cmd": "show", "intent_id": i["intent_id"]})
            self.assertEqual(r["error"], "tty_required")
            r = call({"cmd": "approve", "intent_id": i["intent_id"], "last4": NUM[-4:], "confirm": "yes",
                      "binding": i["binding"], "pin": PIN})
            self.assertEqual(r["error"], "tty_required")
            self.assertEqual(call({"cmd": "bogus"})["error"], "schema")
        finally:
            srv.shutdown()
            srv.server_close()


# ====================================================================== idempotency + binding
class TestIdempotency(Base):
    def test_same_op_twice_replays(self):
        iid = self.approved()
        r1 = self.gw.submit(iid, "op-idem-00001")
        self.assertIn(r1["state"], ("accepted", "sent"))
        self.wait_state("op-idem-00001", "sent")
        r2 = self.gw.submit(iid, "op-idem-00001")
        self.assertTrue(r2["replayed"])
        self.assertEqual(r2["state"], "sent")
        self.assertEqual(len(self.mp.radio_calls), 1)

    def test_id_conflict_and_intent_consumed(self):
        a = self.approved()
        self.gw.submit(a, "op-idem-00002")
        self.wait_state("op-idem-00002", "sent")
        b = self.approved(to=NUM2)
        with self.assertRaises(SmsError) as e:
            self.gw.submit(b, "op-idem-00002")  # same op id, other intent
        self.assertEqual(e.exception.code, "id_conflict")
        with self.assertRaises(SmsError) as e:
            self.gw.submit(a, "op-idem-00003")  # same intent, new op id
        self.assertEqual(e.exception.code, "intent_consumed")
        self.assertEqual(len(self.mp.radio_calls), 1)

    def test_phone_layer_idempotency(self):
        cl = PhoneClient(self.url, "tok-good")
        iid = C.new_intent_id()
        cl.approve(iid, NUM, C.sha256_hex("x"), PIN, 600)
        st1, p1 = cl.send("op-phone-0001", iid, NUM, "x")
        st2, p2 = cl.send("op-phone-0001", iid, NUM, "x")
        self.assertEqual((st1, st2), (202, 200))
        self.assertTrue(p2["replayed"])
        with self.assertRaises(Exception) as e:
            cl.send("op-phone-0001", iid, NUM, "different")
        self.assertEqual(e.exception.code, "id_conflict")
        self.assertEqual(len(self.mp.radio_calls), 1)

    def test_bad_op_id(self):
        iid = self.approved()
        for bad in ("short", "has space 123", "x" * 101, "semi;colon99"):
            with self.assertRaises(SmsError) as e:
                self.gw.submit(iid, bad)
            self.assertEqual(e.exception.code, "operation_id")

    def test_changed_text_or_recipient_rejected(self):
        # 1) approval shows binding B; the row is altered before approve -> refused
        i = self.gw.intent(NUM, TEXT, "t")
        shown = self.gw.show_intent(i["intent_id"], OWNER)
        self.gw.store.q("UPDATE intents SET text=? WHERE intent_id=?", (TEXT + " CHANGED", i["intent_id"]))
        with self.assertRaises(SmsError) as e:
            self.gw.approve(i["intent_id"], NUM[-4:], "yes", shown["binding"], OWNER, PIN)
        self.assertEqual(e.exception.code, "binding_mismatch")
        # 2) approved, then recipient altered before submit -> refused, nothing sent
        iid = self.approved()
        self.gw.store.q("UPDATE intents SET recipient=? WHERE intent_id=?", (NUM2, iid))
        with self.assertRaises(SmsError) as e:
            self.gw.submit(iid, "op-bind-00001")
        self.assertEqual(e.exception.code, "binding_mismatch")
        # 3) the CLI passes the binding it displayed; a different one is refused
        j = self.gw.intent(NUM, TEXT, "t")
        with self.assertRaises(SmsError) as e:
            self.gw.approve(j["intent_id"], NUM[-4:], "yes", "sha256:" + "0" * 64, OWNER, PIN)
        self.assertEqual(e.exception.code, "binding_mismatch")
        self.assertEqual(self.mp.radio_calls, [])

    def test_expiry(self):
        i = self.gw.intent(NUM, TEXT, "t")
        self.clock.off += 16 * 60
        with self.assertRaises(SmsError) as e:
            self.gw.approve(i["intent_id"], NUM[-4:], "yes", i["binding"], OWNER, PIN)
        self.assertEqual((e.exception.code, e.exception.message), ("bad_state", "expired"))
        iid = self.approved()
        self.clock.off += 11 * 60
        with self.assertRaises(SmsError) as e:
            self.gw.submit(iid, "op-exp-000001")
        self.assertEqual((e.exception.code, e.exception.message), ("not_authorized", "expired"))
        row = self.gw.store.one("SELECT recipient,text FROM intents WHERE intent_id=?", (iid,))
        self.assertEqual(row, {"recipient": None, "text": None})


# ====================================================================== unknown sends
class TestUnknown(Base):
    def test_drop_after_radio_is_unknown_never_retried(self):
        self.mp.send_mode = "drop_after_radio"
        iid = self.approved()
        r = self.gw.submit(iid, "op-unk-000001")
        self.assertEqual(r["state"], "unknown")
        self.assertEqual(r["phase"], "intent")
        self.assertEqual(len(self.mp.radio_calls), 1)
        self.mp.send_mode = "ok"
        with self.assertRaises(SmsError) as e:
            self.gw.submit(iid, "op-unk-000001")
        self.assertEqual(e.exception.code, "outcome_unknown")
        with self.assertRaises(SmsError) as e:
            self.gw.submit(iid, "op-unk-000002")
        self.assertEqual(e.exception.code, "intent_consumed")
        # a fresh approved intent to the same person is still blocked until the owner reconciles
        iid2 = self.approved()
        with self.assertRaises(SmsError) as e:
            self.gw.submit(iid2, "op-unk-000003")
        self.assertEqual(e.exception.code, "unreconciled_unknown")
        time.sleep(1.5)
        self.assertEqual(len(self.mp.radio_calls), 1, "unknown must never be retried")
        with self.assertRaises(SmsError) as e:
            self.gw.reconcile("op-unk-000001", AGENT)
        self.assertEqual(e.exception.code, "tty_required")
        # the phone does get its sentIntent eventually (the app clears its own in-flight slot)
        self.mp.sent_intent("op-unk-000001", True)
        rec = self.gw.reconcile("op-unk-000001", OWNER)
        self.assertEqual(rec["state"], "unknown")
        self.assertEqual(rec["reconciled_to"], "sent")
        self.assertEqual(self.gw.receipt("op-unk-000001")["state"], "unknown")  # original row kept
        self.gw.submit(iid2, "op-unk-000003")  # now allowed (new intent + new approval)
        self.assertEqual(len(self.mp.radio_calls), 2)

    def test_drop_before_radio_reconciles_to_not_sent(self):
        self.mp.send_mode = "drop_before_radio"
        iid = self.approved()
        self.assertEqual(self.gw.submit(iid, "op-unk-000010")["state"], "unknown")
        self.assertEqual(self.mp.radio_calls, [])
        self.assertEqual(self.gw.reconcile("op-unk-000010", OWNER)["reconciled_to"], "not_sent_by_app")

    def test_timeout_is_unknown(self):
        self.mp.send_mode = "timeout"
        self.mp.timeout_sleep = 2
        iid = self.approved()
        r = self.gw.submit(iid, "op-unk-000020")
        self.assertEqual((r["state"], r["error"]), ("unknown", "transport:transport"))
        self.assertEqual(len(self.mp.radio_calls), 1)

    def test_refusal_is_failed_not_unknown(self):
        self.mp.send_mode = "refuse_no_service"
        iid = self.approved()
        r = self.gw.submit(iid, "op-ref-000001")
        self.assertEqual((r["state"], r["error"]), ("failed", "no_service"))
        self.assertEqual(self.mp.radio_calls, [])

    def test_accepted_without_sent_intent_times_out_to_unknown(self):
        self.mp.auto_sent = False
        gw = self.make_gw(accepted_timeout_s=1)
        self.gw.stop()
        self.gw = gw
        iid = self.approved()
        self.assertEqual(gw.submit(iid, "op-unk-000030")["state"], "accepted")
        self.assertTrue(self.wait_state("op-unk-000030", "unknown", timeout=6))
        self.assertEqual(gw.receipt("op-unk-000030")["error"], "no_sent_intent")
        self.mp.sent_intent("op-unk-000030", True)  # late sentIntent: recorded on phone, gateway stays unknown
        time.sleep(1.2)
        self.assertEqual(self.op_state("op-unk-000030"), "unknown")
        self.assertEqual(gw.reconcile("op-unk-000030", OWNER)["reconciled_to"], "sent")
        self.assertEqual(len(self.mp.radio_calls), 1)

    def test_delivery_report_and_failure(self):
        self.mp.auto_deliver = True
        iid = self.approved()
        self.gw.submit(iid, "op-dlv-000001")
        self.assertTrue(self.wait_state("op-dlv-000001", "delivered"))
        r = self.gw.receipt("op-dlv-000001")
        self.assertIsNotNone(r["verified"]["sent_at"])
        self.assertIsNotNone(r["verified"]["delivered_at"])
        self.assertEqual(r["authorized"]["by"], "owner-pin")
        self.mp.auto_sent = False
        iid = self.approved(to=NUM2)
        self.gw.submit(iid, "op-dlv-000002")
        self.mp.sent_intent("op-dlv-000002", ok=False, error="radio_off")
        self.assertTrue(self.wait_state("op-dlv-000002", "failed"))
        self.assertEqual(self.gw.receipt("op-dlv-000002")["error"], "radio_off")


# ====================================================================== restart recovery
class TestRestart(Base):
    def test_gateway_crash_mid_submit_becomes_unknown(self):
        iid = self.approved()

        class Crash(BaseException):
            pass

        def boom(*a, **k):
            raise Crash()
        self.gw.phone.send = boom
        with self.assertRaises(Crash):
            self.gw.submit(iid, "op-rst-000001")
        self.gw.stop()
        gw2 = self.make_gw()
        gw2.start(inbox=False)
        self.gw = gw2
        r = gw2.receipt("op-rst-000001")
        self.assertEqual((r["state"], r["error"]), ("unknown", "gateway_restart"))
        self.assertEqual(self.mp.radio_calls, [])
        with self.assertRaises(SmsError) as e:
            gw2.submit(iid, "op-rst-000002")
        self.assertEqual(e.exception.code, "intent_consumed")

    def test_gateway_restart_resumes_watch(self):
        self.mp.auto_sent = False
        iid = self.approved()
        self.assertEqual(self.gw.submit(iid, "op-rst-000010")["state"], "accepted")
        self.gw.stop()
        self.mp.sent_intent("op-rst-000010", True)
        gw2 = self.make_gw()
        gw2.start(inbox=False)
        self.gw = gw2
        self.assertTrue(self.wait_state("op-rst-000010", "sent"))
        self.assertEqual(len(self.mp.radio_calls), 1)

    def test_phone_restart_accepted_becomes_unknown(self):
        self.mp.auto_sent = False
        iid = self.approved()
        self.gw.submit(iid, "op-rst-000020")
        self.mp.restart()
        self.assertTrue(self.wait_state("op-rst-000020", "unknown"))
        self.assertEqual(self.gw.receipt("op-rst-000020")["error"], "app_restarted")
        self.assertEqual(len(self.mp.radio_calls), 1)

    def test_state_persisted_across_restart(self):
        iid = self.approved()
        self.gw.submit(iid, "op-rst-000030")
        self.wait_state("op-rst-000030", "sent")
        self.gw.inbox_once()
        self.mp.broadcast_sms(NUM2, "bir")
        self.gw.inbox_once()
        self.gw.stop()
        gw2 = self.make_gw()
        self.gw = gw2
        self.assertEqual(gw2.receipt("op-rst-000030")["state"], "sent")
        r = gw2.submit(iid, "op-rst-000030")
        self.assertTrue(r["replayed"])
        self.assertEqual(len(gw2.events()), 1)
        self.assertEqual(gw2.rate_budget()["hour_left"], 2)


# ====================================================================== inbound
class TestInbound(Base):
    def test_no_replay_of_old_inbox(self):
        self.mp.broadcast_sms(NUM2, "eski mesaj 1")
        self.mp.broadcast_sms(NUM2, "eski mesaj 2")
        self.assertEqual(self.gw.inbox_once(), 0)
        self.assertEqual(self.gw.events(), [])
        self.mp.broadcast_sms(NUM2, "yeni")
        self.assertEqual(self.gw.inbox_once(), 1)
        self.assertEqual(len(self.gw.events()), 1)

    def test_duplicate_broadcast_deduped(self):
        self.gw.inbox_once()
        e1, new1 = self.mp.broadcast_sms(NUM2, "ayni", smsc_ts=1764590000000)
        e2, new2 = self.mp.broadcast_sms(NUM2, "ayni", smsc_ts=1764590000000)
        self.assertEqual(e1, e2)
        self.assertEqual((new1, new2), (True, False))
        self.gw.inbox_once()
        # second layer: the same batch replayed by a buggy phone/forward is ignored by UNIQUE(event_id)
        batch = self.mp.s["events"][-1:]
        dup = {"events": [{k: v for k, v in batch[0].items() if not k.startswith("_")} | {"seq": 99}],
               "oldest_seq": 1}
        self.assertEqual(self.gw.ingest(dup), 0)
        self.assertEqual(len(self.gw.events()), 1)

    def test_seq_gap_flagged(self):
        self.gw.inbox_once()
        self.mp.broadcast_sms(NUM2, "a")
        self.gw.inbox_once()
        self.mp.broadcast_sms(NUM2, "b")
        self.mp.broadcast_sms(NUM2, "c")
        self.mp.prune_events(1)  # ring buffer dropped "b" before the gateway saw it
        self.gw.inbox_once()
        evs = self.gw.events()
        self.assertEqual([e["seq"] for e in evs], [1, 3])
        self.assertEqual([e["gap"] for e in evs], [False, True])

    def test_disconnect_reconnect_mid_longpoll(self):
        self.gw.inbox_once()
        self.gw.start()
        time.sleep(0.3)  # loop is now inside a long-poll
        self.mp.down = True
        with self.mp.cond:
            self.mp.cond.notify_all()
        time.sleep(0.5)
        self.mp.broadcast_sms(NUM2, "kopukken geldi")
        time.sleep(0.5)
        self.mp.down = False
        self.assertTrue(wait_for(lambda: len(self.gw.events()) == 1, 15))
        self.mp.broadcast_sms(NUM2, "baglanti sonrasi")
        self.assertTrue(wait_for(lambda: len(self.gw.events()) == 2, 10))
        kinds = [(r["kind"], r.get("state")) for r in self.receipts()]
        self.assertIn(("link", "down"), kinds)
        self.assertIn(("link", "up"), kinds)
        self.assertGreaterEqual(self.adb.forwards, 2)
        self.assertEqual(len({e["event_id"] for e in self.gw.events()}), 2)

    def test_phone_store_reset_no_replay(self):
        self.gw.inbox_once()
        self.mp.broadcast_sms(NUM2, "x")
        self.gw.inbox_once()
        # reinstall: new store id, seq restarts
        os.unlink(self.mp.state_file)
        self.mp._load()
        self.mp.broadcast_sms(NUM2, "eski-yeni-store")
        self.gw.inbox_once()
        self.assertEqual(len(self.gw.events()), 1)
        self.assertIn(("cursor", "store_reset"), [(r["kind"], r.get("state")) for r in self.receipts()])

    def test_events_follow_stream(self):
        path = os.path.join(self.tmp, "run2", "s.sock")
        srv = serve(self.gw, path)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        self.gw.inbox_once()
        self.gw.start()
        try:
            s = socket.socket(socket.AF_UNIX)
            s.connect(path)
            s.sendall(b'{"cmd":"events_follow","after":0}\n')
            f = s.makefile()
            self.mp.broadcast_sms(NUM2, "takip")
            ev = json.loads(f.readline())
            self.assertEqual(ev["kind"], "inbound")
            self.assertNotIn("takip", json.dumps(ev))
            s.close()
        finally:
            srv.shutdown()
            srv.server_close()


# ====================================================================== privacy
class TestPrivacy(Base):
    def test_otp_sensitive_and_absent_everywhere(self):
        self.gw.inbox_once()
        eid, _ = self.mp.broadcast_sms(OTP_FROM, OTP_BODY)
        self.mp.broadcast_sms(NUM2, "Aksam yemege geliyor musun")
        self.gw.inbox_once()
        evs = {e["event_id"]: e for e in self.gw.events()}
        self.assertTrue(evs[eid]["sensitive"])
        with self.assertRaises(SmsError) as e:
            self.gw.read_body(eid, OWNER, PIN)
        self.assertEqual(e.exception.code, "sensitive")
        st, _ = PhoneClient(self.url, "tok-good")._req("POST", "/v1/inbox/%s/body" % eid, {"pin": PIN})
        self.assertEqual(st, 403)
        other = [k for k in evs if k != eid][0]
        with self.assertRaises(SmsError) as e:
            self.gw.read_body(other, AGENT, PIN)
        self.assertEqual(e.exception.code, "tty_required")
        # the token alone (what an agent can read from ~/.config/new4/sms/token) reads no body
        cl = PhoneClient(self.url, "tok-good")
        self.assertEqual(cl._req("GET", "/v1/inbox/%s/body" % other)[0], 404)
        self.assertEqual(cl._req("POST", "/v1/inbox/%s/body" % other, {})[1]["error"], "owner_auth")
        with self.assertRaises(SmsError) as e:
            self.gw.read_body(other, OWNER, "wrong-pin")
        self.assertEqual(e.exception.code, "owner_auth")
        self.assertEqual(self.gw.read_body(other, OWNER, PIN)["body"], "Aksam yemege geliyor musun")
        # outbound too
        iid = self.approved()
        self.gw.submit(iid, "op-priv-00001")
        self.wait_state("op-priv-00001", "sent")
        blob = self.all_state_bytes()
        for needle in (OTP_BODY, "482913", OTP_FROM, OTP_FROM[1:], "Aksam yemege", NUM, NUM[1:], NUM2, TEXT, PIN):
            self.assertNotIn(needle.encode(), blob, needle)
        for needle in ("482913", "Aksam"):
            self.assertNotIn(needle, json.dumps(self.gw.write_feed()))

    def test_ingest_strips_unknown_fields(self):
        self.gw.inbox_once()
        n = self.gw.ingest({"events": [{"seq": 1, "event_id": "a" * 32, "received_at": None, "smsc_at": None,
                                        "sender_ref": "hmac:" + "b" * 32, "sender_kind": "mobile", "segments": 1,
                                        "sensitive": False, "sub_id": 1, "body": "LEAKED BODY",
                                        "address": "+905000000000"}]})
        self.assertEqual(n, 1)
        self.assertNotIn(b"LEAKED BODY", self.all_state_bytes())
        self.assertNotIn(b"+905000000000", self.all_state_bytes())

    def test_classifier_vectors(self):
        from n4sms.classify import is_sensitive
        for v in json.load(open(os.path.join(ROOT, "vectors", "classifier.json"))):
            self.assertEqual(is_sensitive(v["body"], v["addr"]), v["sensitive"], v["body"])


# ====================================================================== limits + kill
class TestLimits(Base):
    def send_ok(self, to, op):
        iid = self.approved(to=to)
        self.gw.submit(iid, op)
        self.assertTrue(self.wait_state(op, "sent"))

    def test_rate_limits(self):
        nums = ["+90532000%04d" % i for i in range(20)]
        for k in range(3):
            self.send_ok(nums[k], "op-rate-%05d" % k)
        iid = self.approved(to=nums[3])
        with self.assertRaises(SmsError) as e:
            self.gw.submit(iid, "op-rate-00003")
        self.assertEqual(e.exception.code, "rate_limited")
        self.assertIn("rate_limited", self.gw.status()["reasons"])
        self.assertFalse(self.gw.status()["send_ready"])
        n = 3
        for hour in range(1, 4):
            self.clock.off += 3601
            for _ in range(3):
                if n >= 10:
                    break
                self.send_ok(nums[n], "op-rate-%05d" % (n + 100))
                n += 1
        self.assertEqual(n, 10)
        self.clock.off += 3601
        iid = self.approved(to=nums[11])
        with self.assertRaises(SmsError) as e:
            self.gw.submit(iid, "op-rate-00999")
        self.assertEqual(e.exception.code, "rate_limited")
        self.assertEqual(self.gw.rate_budget()["day_left"], 0)
        self.assertEqual(len(self.mp.radio_calls), 10)

    def test_per_recipient_limit(self):
        for k in range(3):
            self.clock.off += 3601
            self.send_ok(NUM, "op-rcpt-%05d" % k)
        self.clock.off += 3601
        iid = self.approved()
        with self.assertRaises(SmsError) as e:
            self.gw.submit(iid, "op-rcpt-00009")
        self.assertEqual(e.exception.code, "rate_limited")

    def test_one_in_flight(self):
        self.mp.auto_sent = False
        self.gw.submit(self.approved(), "op-flt-000001")
        with self.assertRaises(SmsError) as e:
            self.gw.submit(self.approved(to=NUM2), "op-flt-000002")
        self.assertEqual(e.exception.code, "in_flight")

    def test_kill_switch_level1(self):
        iid = self.approved()
        open(os.path.join(self.cfg, "KILL"), "w").write("owner\n")
        for fn in (lambda: self.gw.intent(NUM, TEXT, "t"),
                   lambda: self.gw.approve(iid, NUM[-4:], "yes", "x", OWNER, PIN),
                   lambda: self.gw.submit(iid, "op-kill-00001")):
            with self.assertRaises(SmsError) as e:
                fn()
            self.assertEqual(e.exception.code, "kill_switch")
        st = self.gw.status()
        self.assertTrue(st["kill_switch"])
        self.assertFalse(st["send_ready"])
        self.assertIn("kill_switch", st["reasons"])
        # inbound metadata keeps flowing while killed
        self.gw.inbox_once()
        self.mp.broadcast_sms(NUM2, "killed but receiving")
        self.assertEqual(self.gw.inbox_once(), 1)
        # the KILL file was pushed to the phone: deleting the file (what any dnd process can do) is not enough
        self.assertTrue(self.mp.s["killed"])
        os.unlink(os.path.join(self.cfg, "KILL"))
        self.assertTrue(self.gw.status()["kill_switch"])
        with self.assertRaises(SmsError) as e:
            self.gw.unkill("not-the-pin")
        self.assertEqual(e.exception.code, "owner_auth")
        self.assertTrue(self.gw.status()["kill_switch"])
        self.gw.unkill(PIN)
        self.assertFalse(self.gw.status()["kill_switch"])
        ks = [r["state"] for r in self.receipts() if r["kind"] == "kill_switch"]
        self.assertEqual(ks[0], "on")
        self.assertEqual(ks[-1], "off")
        self.assertEqual(self.mp.radio_calls, [])

    def test_kill_between_persist_and_send(self):
        iid = self.approved()
        real = self.gw.killed
        calls = {"n": 0}

        def flip():
            calls["n"] += 1
            return calls["n"] >= 2 or real()  # first check passes, the pre-send check sees KILL
        self.gw.killed = flip
        r = self.gw.submit(iid, "op-kill-00002")
        self.assertEqual((r["state"], r["error"]), ("failed", "kill_switch"))
        self.assertEqual(self.mp.radio_calls, [])

    def test_kill_levels_2_and_3_visible_in_status(self):
        # level 2: daemon stopped -> the CLI cannot reach it
        import subprocess
        p = subprocess.run([sys.executable, "-c", "import sys;sys.path.insert(0,%r);from n4sms.cli import main;"
                            "main(['status'])" % os.path.join(ROOT, "gateway")],
                           env={**os.environ, "N4_SMS_SOCK": os.path.join(self.tmp, "nope.sock")},
                           capture_output=True, text=True)
        self.assertEqual(p.returncode, 3)
        self.assertIn("daemon_down", p.stdout)
        # level 3: app disabled on the phone -> unreachable + app_disabled
        self.mp.down = True
        self.adb.enabled = False
        st = self.gw.status()
        self.assertEqual(st["reasons"][:2], ["unreachable", "app_disabled"])
        self.adb.installed = False
        self.assertIn("app_missing", self.gw.status()["reasons"])


# ====================================================================== review 2026-12-01 regressions
AGENT_PTY = r'''
import os, sys, json, socket, pty
m, s = pty.openpty(); os.dup2(s, 0)          # fake "owner TTY": stdin is now /dev/pts/N
def call(r):
    c = socket.socket(socket.AF_UNIX); c.connect(sys.argv[1]); c.sendall((json.dumps(r) + "\n").encode())
    return json.loads(c.makefile().readline())
num = sys.argv[2]
i = call({"cmd": "intent", "to": num, "text": "agent-chosen text", "reason": "x"})["data"]
out = {"show": call({"cmd": "show", "intent_id": i["intent_id"]}).get("ok")}
for pin in ("", "000000", "123456", "password"):
    out["approve:" + pin] = call({"cmd": "approve", "intent_id": i["intent_id"], "last4": num[-4:],
                                  "confirm": "yes", "binding": i["binding"], "pin": pin}).get("error")
out["submit"] = call({"cmd": "submit", "intent_id": i["intent_id"], "operation_id": "agentop-0001"}).get("error")
out["unkill"] = call({"cmd": "unkill", "pin": "123456"}).get("error")
print(json.dumps(out))
'''


class TestReview(Base):
    def test_agent_with_fake_pty_cannot_approve(self):
        """Finding 1 (blocker): the reviewer PoC. Default tty_check, real socket, agent opens its own pty."""
        import subprocess
        gw = Gateway(os.path.join(self.tmp, "c2"), os.path.join(self.tmp, "s2"),
                     phone=PhoneClient(self.url, "tok-good", send_timeout=1), clock=self.clock,
                     overrides={"inbox_wait_s": 1, "op_wait_s": 1})  # production tty_check
        path = os.path.join(self.tmp, "r2", "s.sock")
        srv = serve(gw, path)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        try:
            p = subprocess.run([sys.executable, "-c", AGENT_PTY, path, NUM], stdin=subprocess.DEVNULL,
                               capture_output=True, text=True, timeout=60)
            out = json.loads(p.stdout.strip().splitlines()[-1])
        finally:
            srv.shutdown()
            srv.server_close()
            gw.stop()
        self.assertTrue(out["show"])  # the pty fools the UX guard, as the review showed ...
        self.assertEqual(out["approve:"], "owner_auth")   # ... but the phone wants the owner PIN
        for k in ("approve:000000", "approve:123456", "approve:password"):
            self.assertEqual(out[k], "owner_auth", k)
        self.assertEqual(out["submit"], "not_authorized")
        self.assertEqual(out["unkill"], "owner_auth")
        self.assertEqual(self.mp.radio_calls, [])

    def test_token_holder_cannot_send_direct(self):
        """Finding 2 (blocker): POST /v1/send with only the bearer token (adb forward + token file)."""
        cl = PhoneClient(self.url, "tok-good")
        iid = C.new_intent_id()
        for to, text, code in ((NUM, "hi", "not_approved:missing"), ("+4915112345678", "hi", "refused"),
                               ("+909001234567", "hi", "refused"), ("4440333", "hi", "refused")):
            with self.assertRaises(Exception) as e:
                cl.send("op-direct-%s" % code[:3] + to[-4:], iid, to, text)
            self.assertEqual(e.exception.code, code, to)
        # approving on the phone needs the PIN, also for a token holder
        with self.assertRaises(Exception) as e:
            cl.approve(iid, NUM, C.sha256_hex("hi"), "", 600)
        self.assertEqual(e.exception.code, "owner_auth")
        # an approval binds intent+recipient+text and is single use
        cl.approve(iid, NUM, C.sha256_hex("hi"), PIN, 600)
        with self.assertRaises(Exception) as e:
            cl.send("op-direct-other1", iid, NUM, "hi but changed")
        self.assertEqual(e.exception.code, "not_approved:missing")
        with self.assertRaises(Exception) as e:
            cl.send("op-direct-other2", iid, NUM2, "hi")
        self.assertEqual(e.exception.code, "not_approved:missing")
        self.assertEqual(cl.send("op-direct-ok001", iid, NUM, "hi")[0], 202)
        self.mp.sent_intent("op-direct-ok001", True) if self.mp.s["ops"]["op-direct-ok001"]["state"] != "sent" else None
        with self.assertRaises(Exception) as e:
            cl.send("op-direct-again", iid, NUM, "hi")
        self.assertEqual(e.exception.code, "not_approved:used")
        # approvals expire on the phone too
        j = C.new_intent_id()
        cl.approve(j, NUM2, C.sha256_hex("later"), PIN, 60)
        self.clock.off += 61
        with self.assertRaises(Exception) as e:
            cl.send("op-direct-late1", j, NUM2, "later")
        self.assertEqual(e.exception.code, "not_approved:expired")
        self.assertEqual(len(self.mp.radio_calls), 1)

    def test_phone_enforces_rate_and_kill(self):
        cl = PhoneClient(self.url, "tok-good")
        nums = ["+90532000%04d" % i for i in range(5)]
        for k in range(4):
            iid = C.new_intent_id()
            cl.approve(iid, nums[k], C.sha256_hex("m"), PIN, 600)
            if k < 3:
                self.assertEqual(cl.send("op-prate-%05d" % k, iid, nums[k], "m")[0], 202)
                self.assertTrue(wait_for(lambda: self.mp.s["ops"]["op-prate-%05d" % k]["state"] == "sent"))
            else:
                with self.assertRaises(Exception) as e:
                    cl.send("op-prate-%05d" % k, iid, nums[k], "m")
                self.assertEqual(e.exception.code, "rate_limited")
        self.clock.off += 3601
        cl.kill()  # token is enough to STOP
        iid = C.new_intent_id()
        cl.approve(iid, nums[4], C.sha256_hex("m"), PIN, 600)
        with self.assertRaises(Exception) as e:
            cl.send("op-pkill-00001", iid, nums[4], "m")
        self.assertEqual(e.exception.code, "kill_switch")
        with self.assertRaises(Exception) as e:
            cl.unkill("wrong-pin")  # ... but not to resume
        self.assertEqual(e.exception.code, "owner_auth")
        cl.unkill(PIN)
        self.assertEqual(cl.send("op-pkill-00002", iid, nums[4], "m")[0], 202)
        self.assertEqual(len(self.mp.radio_calls), 4)

    def test_pin_lockout_and_unset(self):
        i = self.gw.intent(NUM, TEXT, "t")
        sh = self.gw.show_intent(i["intent_id"], OWNER)
        for _ in range(5):
            with self.assertRaises(SmsError) as e:
                self.gw.approve(i["intent_id"], NUM[-4:], "yes", sh["binding"], OWNER, "guess-000")
            self.assertEqual(e.exception.code, "owner_auth")
        with self.assertRaises(SmsError) as e:  # locked: even the right PIN is refused now
            self.gw.approve(i["intent_id"], NUM[-4:], "yes", sh["binding"], OWNER, PIN)
        self.assertEqual(e.exception.code, "owner_locked")
        self.assertIn("owner_locked", self.gw.status()["reasons"])
        self.clock.off += 16 * 60  # the first lock is 15 min
        j = self.gw.intent(NUM, TEXT, "t")
        sj = self.gw.show_intent(j["intent_id"], OWNER)
        self.gw.approve(j["intent_id"], NUM[-4:], "yes", sj["binding"], OWNER, PIN)
        refused = [r for r in self.receipts() if r["kind"] == "owner_auth"]
        self.assertEqual(len(refused), 6)
        self.assertNotIn(b"guess-000", self.all_state_bytes())
        # fresh phone without a PIN: not send-ready, approvals impossible, first set is TOFU, then old PIN needed
        mp2 = MockPhone(os.path.join(self.tmp, "phone2.json"), token="tok-good", clock=self.clock)
        url2 = mp2.start()
        try:
            gw2 = Gateway(os.path.join(self.tmp, "c3"), os.path.join(self.tmp, "s3"),
                          phone=PhoneClient(url2, "tok-good"), clock=self.clock,
                          tty_check=lambda p: bool(p and p.get("tty")))
            st = gw2.status()
            self.assertFalse(st["send_ready"])
            self.assertIn("owner_pin_unset", st["reasons"])
            k = gw2.intent(NUM, TEXT, "t")
            with self.assertRaises(SmsError) as e:
                gw2.approve(k["intent_id"], NUM[-4:], "yes", k["binding"], OWNER, PIN)
            self.assertEqual(e.exception.code, "no_pin")
            with self.assertRaises(SmsError) as e:
                gw2.set_pin("12345")
            self.assertEqual(e.exception.code, "pin_too_short")
            gw2.set_pin("first-pin-1")
            with self.assertRaises(SmsError) as e:
                gw2.set_pin("agent-pin-1")  # no old PIN -> refused
            self.assertEqual(e.exception.code, "owner_auth")
            gw2.set_pin("second-pin-2", "first-pin-1")
            self.assertTrue(gw2.status()["owner"]["pin_set"])
            gw2.stop()
        finally:
            mp2.stop()

    def test_delivery_pendingintent_is_mutable(self):
        """Finding 3: fill-in extras (pdu/format/errorCode) are dropped on immutable PendingIntents."""
        src = open(os.path.join(ROOT, "android", "src", "n4", "sms", "SmsService.java")).read()
        code = "\n".join(l.split("//")[0] for l in src.splitlines())
        self.assertNotIn("FLAG_IMMUTABLE", code)
        man = open(os.path.join(ROOT, "android", "AndroidManifest.xml")).read()
        self.assertIn('targetSdkVersion="29"', man)  # below 31: no flag = mutable
        self.assertIn('android:debuggable="false"', man)

    def test_alnum_otp_vectors(self):
        """Finding 5: alphanumeric one-time codes."""
        from n4sms.classify import is_sensitive
        for body, addr in (("Doğrulama kodunuz: X7K9QF", "GARANTI BBVA"), ("Tek kullanımlık şifreniz 7Q4M2Z", "ISBANK"),
                           ("Your verification code is AB12CD", NUM2), ("Your Steam Guard code: 5TK9P", "Steam"),
                           ("Your login code is QWERTZ", NUM2)):
            self.assertTrue(is_sensitive(body, addr), body)
        self.gw.inbox_once()
        eid, _ = self.mp.broadcast_sms("ISBANK", "Tek kullanımlık şifreniz 7Q4M2Z")
        self.gw.inbox_once()
        self.assertTrue(self.gw.events()[-1]["sensitive"])
        with self.assertRaises(SmsError) as e:
            self.gw.read_body(eid, OWNER, PIN)
        self.assertEqual(e.exception.code, "sensitive")


# ====================================================================== status matrix
class TestStatus(Base):
    def test_ready_matrix(self):
        st = self.gw.status()
        self.assertTrue(st["send_ready"] and st["receive_ready"], st["reasons"])
        self.mp.registration = "searching"
        st = self.gw.status()
        self.assertEqual((st["send_ready"], st["receive_ready"]), (False, False))
        self.assertIn("sim_not_registered", st["reasons"])
        self.mp.registration = "in_service"
        self.mp.perms["send_sms"] = False
        st = self.gw.status()
        self.assertEqual((st["send_ready"], st["receive_ready"]), (False, True))
        self.mp.perms["send_sms"] = True
        self.mp.perms["receive_sms"] = False
        st = self.gw.status()
        self.assertEqual((st["send_ready"], st["receive_ready"]), (True, False))
        self.mp.sim_present = False
        self.assertIn("no_sim", self.gw.status()["reasons"])
        self.mp.down = True
        st = self.gw.status()
        self.assertEqual((st["reachable"], st["send_ready"]), (False, False))
        self.assertIn("unreachable", st["reasons"])
        self.assertNotIn(NUM, json.dumps(st))

    def test_feed_shape(self):
        self.gw.inbox_once()
        for k in range(25):
            self.mp.broadcast_sms(NUM2, "m%d" % k)
        self.gw.inbox_once()
        feed = self.gw.write_feed()
        jsonschema.validate(feed, SCHEMAS["sms-feed"])
        self.assertEqual(len(feed["items"]), 20)
        self.assertGreaterEqual(feed["items"][0]["seen_at"], feed["items"][-1]["seen_at"])


if __name__ == "__main__":
    unittest.main()
