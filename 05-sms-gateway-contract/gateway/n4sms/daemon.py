"""n4-smsd: unix-socket control surface for the new4.sms/1 gateway. No TCP listener.

Protocol: one JSON request line per connection -> one JSON response line
({"ok":true,"data":...} or {"ok":false,"error":code,"message":...}). `events_follow` streams JSONL.
The peer is identified with SO_PEERCRED; peers with another uid are refused. show/approve/reconcile/read
also require the peer's stdin to be a terminal. That TTY check is a UX guard ONLY: any process of the
same uid can open a pty. The real owner checks are the owner PIN, verified on the phone, for approve,
read and unkill (CONTRACT §2.2, §4). PINs are passed through to the phone and never stored or logged here.
"""
import json
import os
import socket
import socketserver
import struct
import sys
import threading
import time

from .common import SmsError
from .gateway import Gateway
from .phone import Adb


def socket_path():
    run = os.environ.get("XDG_RUNTIME_DIR") or "/run/user/%d" % os.getuid()
    return os.path.join(run, "new4-sms", "n4-smsd.sock")


def peer_of(sock):
    creds = sock.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("3i"))
    pid, uid, gid = struct.unpack("3i", creds)
    tty = None
    try:
        t = os.readlink("/proc/%d/fd/0" % pid)
        if t.startswith("/dev/pts/") or (t.startswith("/dev/tty") and t[8:].isdigit()):
            tty = t
    except OSError:
        pass
    return {"pid": pid, "uid": uid, "tty": tty}


SCHEMA = {
    "status": {},
    "intent": {"to": str, "text": str, "reason": str},
    "show": {"intent_id": str},
    "approve": {"intent_id": str, "last4": str, "confirm": str, "binding": str, "pin": str},
    "cancel": {"intent_id": str},
    "submit": {"intent_id": str, "operation_id": str},
    "receipt": {"operation_id": str},
    "reconcile": {"operation_id": str},
    "events": {"after": (int, float), "limit": int},
    "events_follow": {"after": (int, float)},
    "read": {"event_id": str, "pin": str},
    "feed": {},
    "kill": {},
    "unkill": {"pin": str},
    "set_pin": {"pin": str, "old_pin": str},
}


def validate(req):
    if not isinstance(req, dict) or not isinstance(req.get("cmd"), str):
        raise SmsError("schema", "request must be an object with a cmd")
    cmd = req["cmd"]
    if cmd not in SCHEMA:
        raise SmsError("schema", "unknown cmd")
    spec = SCHEMA[cmd]
    extra = set(req) - set(spec) - {"cmd"}
    if extra:
        raise SmsError("schema", "unexpected fields: " + ",".join(sorted(extra)))
    optional = {"reason", "after", "limit", "old_pin"}
    for k, t in spec.items():
        if k not in req:
            if k in optional:
                continue
            raise SmsError("schema", "missing field: " + k)
        if not isinstance(req[k], t) or isinstance(req[k], bool):
            raise SmsError("schema", "bad type: " + k)
    return cmd


def dispatch(gw, req, peer):
    cmd = validate(req)
    if cmd == "status":
        return gw.status()
    if cmd == "intent":
        return gw.intent(req["to"], req["text"], req.get("reason", ""))
    if cmd == "show":
        return gw.show_intent(req["intent_id"], peer)
    if cmd == "approve":
        return gw.approve(req["intent_id"], req["last4"], req["confirm"], req["binding"], peer, req["pin"])
    if cmd == "cancel":
        return gw.cancel(req["intent_id"])
    if cmd == "submit":
        return gw.submit(req["intent_id"], req["operation_id"])
    if cmd == "receipt":
        return gw.receipt(req["operation_id"])
    if cmd == "reconcile":
        return gw.reconcile(req["operation_id"], peer)
    if cmd == "events":
        return gw.events(req.get("after", 0), req.get("limit", 50))
    if cmd == "read":
        return gw.read_body(req["event_id"], peer, req["pin"])
    if cmd == "feed":
        return gw.write_feed()
    if cmd == "kill":
        return gw.kill()
    if cmd == "unkill":
        return gw.unkill(req["pin"])
    if cmd == "set_pin":
        return gw.set_pin(req["pin"], req.get("old_pin"))
    raise SmsError("schema", "unknown cmd")


class Handler(socketserver.StreamRequestHandler):
    def handle(self):
        gw = self.server.gw
        peer = peer_of(self.request)
        if peer["uid"] != os.getuid():
            self._send({"ok": False, "error": "forbidden"})
            return
        if self.server.peer_override is not None:
            peer = self.server.peer_override(peer)
        line = self.rfile.readline(65536)
        try:
            req = json.loads(line.decode() or "null")
        except ValueError:
            self._send({"ok": False, "error": "schema", "message": "bad json"})
            return
        try:
            if isinstance(req, dict) and req.get("cmd") == "events_follow":
                validate(req)
                self._follow(gw, req.get("after", 0))
                return
            self._send({"ok": True, "data": dispatch(gw, req, peer)})
        except SmsError as e:
            self._send({"ok": False, "error": e.code, "message": e.message})
        except Exception as e:  # never echo request contents
            self._send({"ok": False, "error": "internal", "message": type(e).__name__})

    def _send(self, obj):
        self.wfile.write((json.dumps(obj, ensure_ascii=False) + "\n").encode())
        self.wfile.flush()

    def _follow(self, gw, after):
        last = float(after)
        while not gw.stop_evt.is_set():
            for ev in gw.events(last, 200):
                self._send(ev)
                last = max(last, _seen_epoch(ev))
            with gw.ev_cond:
                woke = gw.ev_cond.wait(timeout=30)
            if not woke:
                try:
                    self._send({"kind": "heartbeat", "at": time.time()})
                except OSError:
                    return


def _seen_epoch(ev):
    import datetime as dt
    return dt.datetime.fromisoformat(ev["seen_at"].replace("Z", "+00:00")).timestamp()


class Server(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
    daemon_threads = True
    allow_reuse_address = True


def serve(gw, path, peer_override=None):
    os.makedirs(os.path.dirname(path), mode=0o700, exist_ok=True)
    os.chmod(os.path.dirname(path), 0o700)
    try:
        os.unlink(path)
    except FileNotFoundError:
        pass
    old = os.umask(0o177)
    try:
        srv = Server(path, Handler)
    finally:
        os.umask(old)
    srv.gw = gw
    srv.peer_override = peer_override
    return srv


def main():
    gw = Gateway(adb=None)
    gw.adb = Adb(gw.cfg["serials"])
    gw.start()
    path = os.environ.get("N4_SMS_SOCK") or socket_path()
    srv = serve(gw, path)
    print("n4-smsd new4.sms/1 on unix:%s" % path, file=sys.stderr, flush=True)
    import signal

    def _term(*_):
        threading.Thread(target=srv.shutdown, daemon=True).start()

    signal.signal(signal.SIGTERM, _term)
    signal.signal(signal.SIGINT, _term)
    try:
        srv.serve_forever()
    finally:
        gw.stop()
        try:
            os.unlink(path)
        except FileNotFoundError:
            pass


if __name__ == "__main__":
    main()
