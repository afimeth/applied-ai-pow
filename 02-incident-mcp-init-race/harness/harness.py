import os
"""Concurrent logical sessions against a local `tunnel-client dev proxy` ingress.
Each session: initialize -> (delay) notifications/initialized -> (delay) tools/call, like the ChatGPT connector."""
import json, sys, threading, time, urllib.request, urllib.error, statistics
URL = sys.argv[1]; CONC = int(sys.argv[2]); TRIALS = int(sys.argv[3])
NOTIF_DELAY = float(sys.argv[4]) if len(sys.argv) > 4 else 0.45
CALL_DELAY = float(sys.argv[5]) if len(sys.argv) > 5 else 0.8
STAGGER = float(sys.argv[6]) if len(sys.argv) > 6 else 0.25
def post(body, sid=None):
    h = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream", "MCP-Protocol-Version": "2025-11-25"}
    if sid: h["Mcp-Session-Id"] = sid
    req = urllib.request.Request(URL, data=json.dumps(body).encode(), headers=h, method="POST")
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            return r.status, r.headers.get("Mcp-Session-Id"), r.read().decode()
    except urllib.error.HTTPError as e:
        return e.code, None, e.read().decode()
def parse(txt):
    for ln in txt.splitlines():
        if ln.startswith("data:"): txt = ln[5:]
    try: return json.loads(txt)
    except Exception: return {}
res = []
T0 = time.time()
TL = []
def mark(i, what): TL.append((round(time.time()-T0,3), i, what))
import random
RND = random.Random(int(os.environ.get("SEED","1"))) if os.environ.get("RANDOM") else None
import os
def session(i, plan=None):
    st0, nd, cd = plan or (i * STAGGER, NOTIF_DELAY, CALL_DELAY)
    time.sleep(st0)
    mark(i,"init>"); st, sid, body = post({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "harness", "version": "0"}}})
    mark(i,"init<"); time.sleep(nd)
    mark(i,"notif>")
    post({"jsonrpc": "2.0", "method": "notifications/initialized"}, sid)
    time.sleep(cd)
    mark(i,"call>"); t0 = time.time()
    st, _, body = post({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "echo", "arguments": {}}}, sid)
    j = parse(body); err = j.get("error") or {}
    mark(i,"call<%s" % (err.get("code") or st))
    res.append({"status": st, "code": err.get("code"), "etype": (err.get("data") or {}).get("error_type"), "ms": (time.time() - t0) * 1000})
for t in range(TRIALS):
    plans = [(RND.uniform(0,1.2), RND.uniform(0.35,0.6), RND.uniform(0.2,1.5)) if RND else None for i in range(CONC)]
    th = [threading.Thread(target=session, args=(i, plans[i])) for i in range(CONC)]
    [x.start() for x in th]; [x.join() for x in th]
ok = [r for r in res if r["status"] == 200 and r["code"] is None]
rej = [r for r in res if r["code"] == -32002]
lat = sorted(r["ms"] for r in ok) or [0]
import os
if os.environ.get("TL"): [print(*x) for x in sorted(TL)]
print(json.dumps({"conc": CONC, "trials": TRIALS, "calls": len(res), "ok": len(ok), "rejected_32002": len(rej), "other_err": len(res) - len(ok) - len(rej),
  "p50_ms": round(lat[len(lat)//2], 1), "p95_ms": round(lat[min(len(lat)-1, int(len(lat)*0.95))], 1), "statuses": sorted(set(r["status"] for r in res))}))
