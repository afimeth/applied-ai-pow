#!/usr/bin/env node
// Integration test of the staged pieces: MCP server (core or router) -> peer workstation =
// patched realmdoor.mjs --stdio -> PRIVATE stage daemon (stage/integ, port from its node.json).
// Usage: node bench/integ.mjs [--router] [--n 30]
// Never talks to a live gateway; never prints the stage token.
import fs from 'node:fs';
import path from 'node:path';
import crypto from 'node:crypto';
import {McpClient} from './mcp-client.mjs';
const R = path.resolve(path.dirname(new URL(import.meta.url).pathname), '..');
const argv = process.argv.slice(2);
const useRouter = argv.includes('--router');
const N = Number(argv[argv.indexOf('--n') + 1]) || 30;
const CFG = process.env.INTEG_CFG || path.join(R, 'stage/router-stage.json');
const STAGE = process.env.INTEG_STAGE || path.join(R, 'stage/integ');
const LEDGER = path.join(STAGE, 'state/realmdoor/receipts.jsonl');
const cmd = useRouter ? '/usr/bin/node' : path.join(R, 'core/target/release/n4-mcp-core');
const args = useRouter
  ? [path.join(process.env.HOME, '.local/share/new4/fabric/src/fabric-router.mjs'), CFG]
  : ['--config', CFG, '--health-cache', path.join(STAGE, 'peer-health.json'), '--inference-config', path.join(R, 'state/inference.json')];
const c = new McpClient(cmd, args);
const opid = () => 'bench-eff-' + crypto.randomBytes(6).toString('hex');
const now = () => performance.now();
const r1 = x => Math.round(x * 10) / 10;
const stats = a => { const s = [...a].sort((x, y) => x - y); const q = p => s[Math.min(s.length - 1, Math.ceil(p * s.length) - 1)]; return {n: s.length, p50: r1(q(.5)), p95: r1(q(.95)), min: r1(s[0]), max: r1(s.at(-1))}; };
const payload = res => { const t = res?.content?.find(x => x.type === 'text')?.text; try { return JSON.parse(t); } catch { return t ?? null; } };
async function call(name, a, timeout) {
  const t0 = now(); const r = await c.request('tools/call', {name, arguments: a}, timeout); const ms = now() - t0;
  const res = r.msg.result ?? {rpc_error: r.msg.error};
  return {ms, bytes: r.rawBytes, isError: !!res.isError, structured: !!res.structuredContent, p: payload(res), raw: res};
}
const lastLedgerRow = () => { const t = fs.readFileSync(LEDGER, 'utf8').trimEnd(); return JSON.parse(t.slice(t.lastIndexOf('\n') + 1)); };
const out = {target: useRouter ? 'fabric-router (live code, stage config)' : 'n4-mcp-core ' + 'release', at: new Date().toISOString()};
let t0 = now();
const init = await c.request('initialize', {protocolVersion: '2025-11-25', capabilities: {}, clientInfo: {name: 'bench-eff-integ', version: '0'}});
c.notify('notifications/initialized', {});
out.server = init.msg.result?.serverInfo; out.init_ms = r1(now() - t0);
const tl = await c.request('tools/list', {}); out.tools = tl.msg.result?.tools?.length;

// 1. shell_exec true xN (2 warm-up)
{
  const t = []; let last;
  for (let i = 0; i < N + 2; i++) { const r = await call('new4_shell_exec', {node_id: 'workstation', command: 'true', operation_id: opid()}); if (r.isError) throw new Error(JSON.stringify(r.p)); if (i >= 2) t.push(r.ms); last = r; }
  out.shell_true = {...stats(t), result_bytes: last.bytes, structured: last.structured};
}
// 2. new4_fleet status+inference (core only)
if (!useRouter) {
  const r = await call('new4_fleet', {checks: ['status', 'inference']});
  const inf = r.p?.inference ?? r.p?.data?.inference;
  out.fleet = {ms: r1(r.ms), bytes: r.bytes, isError: r.isError, structured: r.structured, keys: r.p && typeof r.p === 'object' ? Object.keys(r.p) : typeof r.p, inference_states: Array.isArray(inf) ? inf.reduce((m, e) => (m[e.state] = (m[e.state] || 0) + 1, m), {}) : inf?.summary ?? null};
  const w = await call('new4_fleet', {checks: ['status', 'inference']}); out.fleet.warm_ms = r1(w.ms);
} else {
  const r = await call('new4_fabric_status', {}); out.fabric_status = {ms: r1(r.ms), bytes: r.bytes, isError: r.isError};
}
// 3. unknown receipt on the PRIVATE daemon
{
  const id = 'bench-eff-missing-' + crypto.randomBytes(6).toString('hex');
  const r = await call('new4_operation_receipt', {node_id: 'workstation', operation_id: id});
  const row = lastLedgerRow();
  out.unknown_receipt = {ms: r1(r.ms), isError: r.isError, payload: r.p, ledger_last: {operation: row.operation, operation_id_matches: row.operation_id === id || JSON.stringify(row).includes(id), phase: row.phase, ok: row.ok}};
}
// 4. receipts tail
{
  const t = []; let last;
  for (let i = 0; i < 12; i++) { const r = await call('new4_receipts', {node_id: 'workstation', limit: 20}); if (i >= 2) t.push(r.ms); last = r; }
  const d = last.p?.data ?? last.p; out.receipts_tail = {...stats(t), bytes: last.bytes, isError: last.isError, rows: d?.receipts?.length ?? d?.rows?.length ?? null};
}
// 5. 4 concurrent shell calls (proxy concurrency)
{
  const t = now();
  const rs = await Promise.all(Array.from({length: 4}, () => call('new4_shell_exec', {node_id: 'workstation', command: 'sleep 0.25', operation_id: opid()})));
  out.concurrent4_sleep250 = {wall_ms: r1(now() - t), each_ms: rs.map(r => r1(r.ms)), errors: rs.filter(r => r.isError).length};
}
// 6. 1 MiB+ output truncation
{
  const r = await call('new4_shell_exec', {node_id: 'workstation', command: "head -c 1200000 /dev/zero | tr '\\0' a", operation_id: opid()});
  const d = r.p?.data ?? r.p; const so = typeof d?.stdout === 'string' ? d.stdout : '';
  out.big_output = {ms: r1(r.ms), result_bytes: r.bytes, isError: r.isError, stdout_chars: so.length, truncated: d?.truncated ?? d?.stdout_truncated ?? null, keys: d && typeof d === 'object' ? Object.keys(d) : null};
}
// 7. PATH resolution under bash -c
{
  const r = await call('new4_shell_exec', {node_id: 'workstation', command: 'shopt -q login_shell && echo login || echo nonlogin; command -v new4-gate n4ware cargo; printf %s "$PATH" | tr : "\\n" | head -2', operation_id: opid()});
  const d = r.p?.data ?? r.p; out.path_probe = {isError: r.isError, lines: String(d?.stdout ?? '').trim().split('\n').map(l => l.replace(process.env.HOME, '~'))};
}
await c.close();
console.log(JSON.stringify(out, null, 1));
