import json,sys
from datetime import datetime
def ts(s): return datetime.fromisoformat(s[:26]+s[-6:]).timestamp()
E=[]
for l in open(sys.argv[1]):
    d=json.loads(l); m=d.get('msg','')
    if d.get('msg','').startswith('stdio MCP command'): E.append((ts(d['time']),'R',d['msg'])); continue
    if not d.get('cmd_request_id') or 'dispatcher' not in m: continue
    r=d.get('rpc_request_id'); k='N' if 'notification' in m else ('D' if r=='openai-mcp-discover' else 'I' if r==0 else 'C')
    E.append((ts(d['time']),k,d['cmd_request_id'][-4:]))
E.sort()
last=None; viol=[]; ok=0
for t,k,x in E:
    if k in 'IN': last=(t,k)
    elif k=='R': last=(t,'R')
    elif k=='C':
        if last and last[1]=='N': ok+=1
        else: viol.append((datetime.fromtimestamp(t).isoformat(timespec='milliseconds'),x,last and last[1]))
print('calls whose latest global lifecycle event was initialized:',ok,' otherwise:',len(viol)); print(viol[:20])
