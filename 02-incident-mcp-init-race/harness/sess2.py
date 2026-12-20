import json,sys
from datetime import datetime
def ts(s): return datetime.fromisoformat(s[:26]+s[-6:]).timestamp()
ev={}
for l in open(sys.argv[1]):
    d=json.loads(l); m=d.get('msg',''); cr=d.get('cmd_request_id')
    if not cr or 'dispatcher' not in m: continue
    r=d.get('rpc_request_id'); k='N' if 'notification' in m else ('D' if r=='openai-mcp-discover' else 'I' if r==0 else 'C')
    ev.setdefault(cr,[]).append((ts(d['time']),k))
G=[]
for sid,es in ev.items():
    es.sort(); cur=None
    for t,k in es:
        if k=='D' or cur is None: cur={'sid':sid,'ev':[]}; G.append(cur)
        cur['ev'].append((t,k))
for g in G:
    d={k:t for t,k in g['ev']}; g.update(I=d.get('I'),N=d.get('N'),C=d.get('C'),kinds=''.join(k for _,k in g['ev']))
win=[(g['I'],g['N'],id(g)) for g in G if g['I'] and g['N']]
fmt=lambda t: datetime.fromtimestamp(t).isoformat(timespec='milliseconds')
print('groups',len(G)); 
from collections import Counter; print(Counter(g['kinds'] for g in G))
ins=out=0; hits=[]
for g in G:
    if g['C']:
        w=[1 for a,b,o in win if o!=id(g) and a<g['C']<b]
        if w: ins+=1; hits.append((fmt(g['C']),g['sid'][-4:]))
        else: out+=1
print('forwarded calls inside foreign init->initialized window:',ins,'outside:',out, hits[:10])
for g in G:
    if g['N'] and not g['C']:
        cont=[(fmt(a),fmt(b)) for a,b,o in win if o!=id(g) and a<g['N']+3 and b>g['N']]
        print('NO-CALL group',g['sid'][-4:],g['kinds'],'ready',fmt(g['N']),'foreign pending windows after ready:',cont)
lat=sorted(g['C']-g['N'] for g in G if g['C'] and g['N']); import statistics
print('notif->call gap s: p50 %.2f p95 %.2f max %.2f'%(lat[len(lat)//2],lat[int(len(lat)*.95)],lat[-1]))
