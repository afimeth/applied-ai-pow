"""n4-sms: CLI for n4-smsd (new4.sms/1). Talks only to the local unix socket.

  n4-sms status [--json]
  n4-sms intent --to +905XXXXXXXXX --text-file msg.txt [--reason TEXT]
  n4-sms set-pin                          # owner: set (first time) or change the owner PIN on the phone
  n4-sms approve <intent_id>              # owner: shows the exact message, asks last4 + yes + owner PIN
  n4-sms cancel <intent_id>
  n4-sms submit <intent_id> --operation-id <op_id>
  n4-sms receipt <op_id>
  n4-sms reconcile <op_id>                # owner, interactive terminal only
  n4-sms events [--follow] [--json]       # metadata only
  n4-sms read <event_id>                  # owner PIN; refused for sensitive events
  n4-sms kill                             # anyone: stop sending (KILL file + phone flag)
  n4-sms unkill                           # owner PIN: resume sending

The owner PIN is checked on the phone only. Never give it to an agent, never put it in a file/env/argv.
"""
import getpass
import argparse
import json
import os
import socket
import sys

from .daemon import socket_path
from .gateway import default_paths


def call(req, path=None, stream=False):
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        s.connect(path or os.environ.get("N4_SMS_SOCK") or socket_path())
    except OSError:
        print(json.dumps({"ok": False, "error": "daemon_down",
                          "message": "n4-smsd not running (systemctl --user start n4-smsd)"}))
        sys.exit(3)
    s.sendall((json.dumps(req) + "\n").encode())
    f = s.makefile("r")
    if stream:
        return f
    line = f.readline()
    s.close()
    return json.loads(line)


def out(resp, as_json=True):
    print(json.dumps(resp, indent=None if as_json else 2, ensure_ascii=False))
    if not resp.get("ok"):
        sys.exit(2)


def need_tty():
    if not (sys.stdin.isatty() and sys.stdout.isatty()):
        print(json.dumps({"ok": False, "error": "tty_required",
                          "message": "run this yourself in an interactive terminal"}))
        sys.exit(2)


def main(argv=None):
    ap = argparse.ArgumentParser(prog="n4-sms", description="new4.sms/1 client")
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("status")
    p.add_argument("--json", action="store_true")
    p = sub.add_parser("intent")
    p.add_argument("--to", required=True)
    p.add_argument("--text-file", required=True)
    p.add_argument("--reason", default="")
    for name in ("approve", "cancel"):
        sub.add_parser(name).add_argument("intent_id")
    p = sub.add_parser("submit")
    p.add_argument("intent_id")
    p.add_argument("--operation-id", required=True)
    sub.add_parser("receipt").add_argument("operation_id")
    sub.add_parser("reconcile").add_argument("operation_id")
    p = sub.add_parser("events")
    p.add_argument("--follow", action="store_true")
    p.add_argument("--json", action="store_true")
    p.add_argument("--after", type=float, default=0)
    sub.add_parser("read").add_argument("event_id")
    sub.add_parser("kill")
    sub.add_parser("unkill")
    sub.add_parser("set-pin")
    a = ap.parse_args(argv)

    if a.cmd == "status":
        return out(call({"cmd": "status"}))
    if a.cmd == "intent":
        with open(a.text_file, encoding="utf-8") as f:
            text = f.read()
        if text.endswith("\n"):
            text = text[:-1]
        return out(call({"cmd": "intent", "to": a.to, "text": text, "reason": a.reason}))
    if a.cmd == "approve":
        need_tty()
        r = call({"cmd": "show", "intent_id": a.intent_id})
        if not r.get("ok"):
            return out(r)
        d = r["data"]
        print("\n  n4-sms APPROVAL (new4.sms/1)\n  recipient : %s\n  segments  : %d (%s)\n  reason    : %s\n"
              "  ---- exact text ----\n%s\n  --------------------\n  binding   : %s\n"
              % (d["recipient"], d["segments"], d["encoding"], d["reason"] or "-", d["text"], d["binding"]))
        last4 = input("  type the LAST 4 DIGITS of the recipient: ").strip()
        confirm = input("  type yes to authorize exactly this one message: ").strip()
        pin = getpass.getpass("  owner PIN (checked on the phone): ")
        return out(call({"cmd": "approve", "intent_id": a.intent_id, "last4": last4, "confirm": confirm,
                         "binding": d["binding"], "pin": pin}))
    if a.cmd == "cancel":
        return out(call({"cmd": "cancel", "intent_id": a.intent_id}))
    if a.cmd == "submit":
        return out(call({"cmd": "submit", "intent_id": a.intent_id, "operation_id": a.operation_id}))
    if a.cmd == "receipt":
        return out(call({"cmd": "receipt", "operation_id": a.operation_id}))
    if a.cmd == "reconcile":
        need_tty()
        return out(call({"cmd": "reconcile", "operation_id": a.operation_id}))
    if a.cmd == "events":
        if a.follow:
            f = call({"cmd": "events_follow", "after": a.after}, stream=True)
            for line in f:
                ev = json.loads(line)
                if ev.get("kind") == "heartbeat":
                    continue
                print(json.dumps(ev, ensure_ascii=False), flush=True)
            return
        r = call({"cmd": "events", "after": a.after, "limit": 200})
        if not r.get("ok"):
            return out(r)
        for ev in r["data"]:
            print(json.dumps(ev, ensure_ascii=False))
        return
    if a.cmd == "read":
        need_tty()
        r = call({"cmd": "read", "event_id": a.event_id, "pin": getpass.getpass("owner PIN: ")})
        if not r.get("ok"):
            return out(r)
        print("from: %s\n%s" % (r["data"]["from"], r["data"]["body"]))
        return
    if a.cmd == "kill":
        # works even with the daemon down: the file is pushed to the phone on the daemon's next contact
        cd, _ = default_paths()
        os.makedirs(cd, mode=0o700, exist_ok=True)
        with open(os.path.join(cd, "KILL"), "w") as f:
            f.write("killed\n")
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            s.connect(os.environ.get("N4_SMS_SOCK") or socket_path())
            s.close()
            return out(call({"cmd": "kill"}))
        except OSError:
            print(json.dumps({"ok": True, "kill_switch": True, "phone": "daemon down: file only, pushed later"}))
            return
    if a.cmd == "unkill":
        need_tty()
        return out(call({"cmd": "unkill", "pin": getpass.getpass("owner PIN: ")}))
    if a.cmd == "set-pin":
        need_tty()
        old = getpass.getpass("current owner PIN (empty if none set yet): ")
        new = getpass.getpass("new owner PIN (>= 6 chars; a passphrase is better): ")
        if new != getpass.getpass("repeat new PIN: "):
            print(json.dumps({"ok": False, "error": "pin_mismatch"}))
            sys.exit(2)
        req = {"cmd": "set_pin", "pin": new}
        if old:
            req["old_pin"] = old
        return out(call(req))


if __name__ == "__main__":
    main()
