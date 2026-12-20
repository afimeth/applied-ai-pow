#!/usr/bin/env node
// tunnel-http-drive.mjs URL_JSON [sessions] [tools]
// Drives a `tunnel-client dev proxy` MCP URL (url.json from --url-file) with the per-call
// sequence ChatGPT sends through tunnel-client 0.0.20: discover probe, initialize (id 0),
// notifications/initialized, one call (id 1). So the real dispatcher (initialization guard,
// serialization, id pass-through) sits between this driver and the stdio target.
// tools: comma list of list | node_list | status:<node> | shell:<node> (op ids bench-eff-tunhttp-*)
import fs from 'node:fs';
const [urlFile, nArg, toolsArg] = process.argv.slice(2);
const url = JSON.parse(fs.readFileSync(urlFile, 'utf8')).mcp_url;
const N = +(nArg || 6), TOOLS = (toolsArg || 'list,status:workstation,shell:workstation').split(',');
const RUN = Date.now();
async function post(body) {
  const t = performance.now();
  const r = await fetch(url, {method: 'POST', headers: {'content-type': 'application/json', accept: 'application/json, text/event-stream'}, body: JSON.stringify(body)});
  const text = await r.text();
  return {status: r.status, ms: performance.now() - t, body: text ? JSON.parse(text) : null, bytes: text.length};
}
const call = (spec, n) => {
  const [k, node] = spec.split(':');
  if (k === 'list') return {method: 'tools/list', params: {}};
  if (k === 'node_list') return {method: 'tools/call', params: {name: 'new4_node_list', arguments: {}}};
  if (k === 'status') return {method: 'tools/call', params: {name: 'new4_node_status', arguments: {node_id: node}}};
  if (k === 'shell') return {method: 'tools/call', params: {name: 'new4_shell_exec', arguments: {node_id: node, command: 'uptime', operation_id: `bench-eff-tunhttp-${RUN}-${n}`, timeout_ms: 10000}}};
  throw Error(spec);
};
const rows = []; let fails = 0;
for (let n = 0; n < N; n++) {
  const d = await post({jsonrpc: '2.0', id: 'openai-mcp-discover', method: 'server/discover', params: {}});
  const i = await post({jsonrpc: '2.0', id: 0, method: 'initialize', params: {protocolVersion: '2025-11-25', capabilities: {}, clientInfo: {name: 'openai-mcp', version: '1.0.0'}}});
  const z = await post({jsonrpc: '2.0', method: 'notifications/initialized'});
  const spec = TOOLS[n % TOOLS.length];
  const c = await post({jsonrpc: '2.0', id: 1, ...call(spec, n)});
  const ok = d.body?.id === 'openai-mcp-discover' && d.body?.error?.code === -32601 && i.body?.id === 0 && i.body?.result?.serverInfo
    && z.status >= 200 && z.status < 300 && c.body?.id === 1 && (c.body?.result?.tools || c.body?.result?.content) && !c.body?.result?.isError;
  if (!ok) fails++;
  rows.push({n, spec, ok: !!ok, discover_ms: +d.ms.toFixed(1), init_ms: +i.ms.toFixed(1), notif_ms: +z.ms.toFixed(1), notif_status: z.status, call_ms: +c.ms.toFixed(1), call_bytes: c.bytes,
    discover_err: d.body?.error, server: i.body?.result?.serverInfo?.name, err: ok ? undefined : JSON.stringify([d.body, i.body, c.body?.error]).slice(0, 300)});
}
for (const r of rows) console.log(JSON.stringify(r));
const med = a => { const s = [...a].sort((x, y) => x - y); return s[Math.floor(s.length / 2)]; };
console.log(JSON.stringify({summary: true, sessions: N, fails, session_ms_p50: +med(rows.map(r => r.discover_ms + r.init_ms + r.notif_ms + r.call_ms)).toFixed(1)}));
process.exit(fails ? 1 : 0);
