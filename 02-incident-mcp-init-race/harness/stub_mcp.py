"""Stateful stdio MCP stub for the tunnel-client guard harness (no network, no fleet access).
Answers initialize instantly, tools/call after CALL_MS; logs every received message."""
import json, os, sys, threading, time
CALL_MS = int(os.environ.get("STUB_CALL_MS", "300"))
INIT_MS = int(os.environ.get("STUB_INIT_MS", "0"))
LOG = os.environ.get("STUB_LOG", "stub.log")
lock = threading.Lock()
def out(obj):
    with lock:
        sys.stdout.write(json.dumps(obj) + "\n"); sys.stdout.flush()
def log(msg):
    with open(LOG, "a") as f: f.write("%.3f %s\n" % (time.time(), msg))
def work(rid):
    time.sleep(CALL_MS / 1000.0)
    out({"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": "ok"}]}})
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    m = json.loads(line); meth = m.get("method"); rid = m.get("id")
    log("%s id=%s" % (meth, rid))
    if meth == "initialize":
        time.sleep(INIT_MS / 1000.0)
        out({"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": "2025-11-25", "capabilities": {"tools": {}}, "serverInfo": {"name": "stub", "version": "0"}}})
    elif meth == "tools/list":
        out({"jsonrpc": "2.0", "id": rid, "result": {"tools": [{"name": "echo", "description": "echo", "inputSchema": {"type": "object"}}]}})
    elif meth == "tools/call":
        threading.Thread(target=work, args=(rid,), daemon=True).start()
    elif rid is not None:
        out({"jsonrpc": "2.0", "id": rid, "result": {}})
