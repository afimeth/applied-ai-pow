#!/usr/bin/env node
// tunnel-replay.mjs — replay the JSON-RPC frame sequence that OpenAI tunnel-client 0.0.20
// writes to a stdio MCP server per ChatGPT call, against any stdio target, and check it.
//
// Reconstructed from mini-node's new4-fabric-tunnel journal (12-16..12-18, 127 ChatGPT calls)
// and from frames captured with bench/tunnel-capture.sh (tunnel-client `dev proxy` + stdio-tee):
//   per ChatGPT call ("session"), on ONE long-lived child whose stdin stays open:
//     {"id":"openai-mcp-discover","method":"server/discover"}      -> router: -32601 method_not_found
//     {"id":0,"method":"initialize",...}                            (variant 3/127: id -1, call id 0)
//     {"method":"notifications/initialized"}                        (no response)
//     {"id":1,"method":"tools/call"|"tools/list",...}
//   ids are NOT rewritten by tunnel-client and repeat across sessions; tunnel-client writes the
//   next frame only after the previous response (one request in flight, observed even with
//   MCP_MAX_CONCURRENT_REQUESTS=10). --overlap K>1 goes beyond 0.0.20 (robustness test).
//
// usage: node bench/tunnel-replay.mjs [opts] -- CMD [ARGS...]
//   --label L          name in the report (default: basename of CMD)
//   --calls N          sessions (default 12)
//   --overlap K        sessions in flight at once (default 1 = faithful to 0.0.20)
//   --ids prod|unique  prod = 0/1 like tunnel-client (default); unique = s<k>-0/s<k>-1
//   --tools LIST       comma list cycled per session: list,node_list,status:<node>,shell:<node>
//                      (default list,node_list,status:workstation,shell:workstation)
//   --variant-every M  every M-th session uses the id -1/0 variant (default 10, 0 = never)
//   --protocol V       initialize protocolVersion (default 2025-11-25; ChatGPT's value not logged)
//   --idle-ms MS       after the first initialize, wait MS and count spawned children (default 1500)
//   --timeout-ms MS    per-frame timeout (default 70000)
//   --json FILE        write the full report as JSON
//   --strict-fanout 1  fail when a re-initialize spawns any child process (spec: no fan-out)
// Op ids for shell calls are bench-eff-tun-<epoch>-<n>. Exit 0 = all checks pass, 1 = a check failed.
import {spawn} from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';

const argv = process.argv.slice(2);
const dd = argv.indexOf('--');
if (dd < 0 || dd === argv.length - 1) { console.error('usage: tunnel-replay.mjs [opts] -- CMD [ARGS...]'); process.exit(2); }
const opt = {}; for (let i = 0; i < dd; i += 2) opt[argv[i].replace(/^--/, '')] = argv[i + 1];
const [cmd, ...cargs] = argv.slice(dd + 1);
const label = opt.label || path.basename(cmd);
const N = +(opt.calls || 12), K = Math.max(1, +(opt.overlap || 1)), IDS = opt.ids || 'prod';
const TOOLS = (opt.tools || 'list,node_list,status:workstation,shell:workstation').split(',');
const VAR_EVERY = +(opt['variant-every'] ?? 10), PROTO = opt.protocol || '2025-11-25';
const IDLE_MS = +(opt['idle-ms'] || 1500), TMO = +(opt['timeout-ms'] || 70000);
const RUN = Date.now();
const STRICT_FANOUT = opt['strict-fanout'] === '1';
// Overlap with production ids (0/1 reused by every session) is ambiguous for ANY server:
// two in-flight requests share an id, so a response cannot be tied to its request. Then only
// the id multiset is checked (every request id answered exactly once, nothing stray).
const AMBIG = K > 1 && IDS === 'prod';
let ambiguous = 0;

// ---- process-tree sampler: counts every distinct descendant (ssh, node, ...) ever seen ----
function children(pid) {
  // children of every thread: the Rust core spawns peers from worker threads.
  let tasks = []; try { tasks = fs.readdirSync(`/proc/${pid}/task`); } catch { return []; }
  const out = [];
  for (const t of tasks) { try { out.push(...fs.readFileSync(`/proc/${pid}/task/${t}/children`, 'utf8').trim().split(/\s+/).filter(Boolean).map(Number)); } catch {} }
  return out;
}
function comm(pid) { try { return fs.readFileSync(`/proc/${pid}/comm`, 'utf8').trim(); } catch { return '?'; } }
const seen = new Map(); // pid -> {comm, t}
function sample(root) {
  const st = [root];
  while (st.length) { const p = st.pop(); for (const c of children(p)) { if (!seen.has(c)) seen.set(c, {comm: comm(c), t: performance.now()}); st.push(c); } }
}
const spawnedSince = (t, f = () => true) => [...seen.values()].filter(x => x.t >= t && f(x.comm)).length;

// ---- target ----
const t0 = performance.now();
const p = spawn(cmd, cargs, {stdio: ['pipe', 'pipe', 'pipe']});
const sampler = setInterval(() => sample(p.pid), 10);
const waiters = new Map(); // key -> [resolve...] FIFO (duplicate ids allowed)
const unsolicited = [], stray = [], stderrEv = [];
let exited = null;
readline.createInterface({input: p.stdout, crlfDelay: Infinity}).on('line', line => {
  const t = performance.now();
  let m; try { m = JSON.parse(line); } catch { stray.push({t, line: line.slice(0, 200)}); return; }
  if (m.method && m.id === undefined) { unsolicited.push({t, method: m.method}); return; }
  const k = JSON.stringify(m.id ?? null), q = waiters.get(k);
  if (!q || !q.length) { stray.push({t, id: m.id ?? null, line: line.slice(0, 200)}); return; }
  q.shift()({m, t, bytes: Buffer.byteLength(line)});
});
readline.createInterface({input: p.stderr, crlfDelay: Infinity}).on('line', l => {
  try { const e = JSON.parse(l); stderrEv.push({t: performance.now(), event: e.event, node: e.node}); } catch {}
});
p.on('exit', (code, signal) => { exited = {code, signal}; });

function send(frame) {
  const line = JSON.stringify(frame);
  const tSend = performance.now();
  if (frame.id === undefined) { p.stdin.write(line + '\n'); return Promise.resolve(null); }
  const k = JSON.stringify(frame.id);
  return new Promise(res => {
    let done = false;
    const timer = setTimeout(() => { if (done) return; done = true; const q = waiters.get(k); const i = q.indexOf(r); if (i >= 0) q.splice(i, 1); res({timeout: true, ms: performance.now() - tSend}); }, TMO);
    const r = x => { if (done) return; done = true; clearTimeout(timer); res({...x, ms: x.t - tSend}); };
    if (!waiters.has(k)) waiters.set(k, []);
    waiters.get(k).push(r);
    p.stdin.write(line + '\n');
  });
}

function toolCall(spec, n) {
  const [kind, node] = spec.split(':');
  if (kind === 'list') return {method: 'tools/list', params: {}};
  if (kind === 'node_list') return {method: 'tools/call', params: {name: 'new4_node_list', arguments: {}}};
  if (kind === 'status') return {method: 'tools/call', params: {name: 'new4_node_status', arguments: {node_id: node}}};
  if (kind === 'shell') return {method: 'tools/call', params: {name: 'new4_shell_exec', arguments: {node_id: node, command: 'uptime', operation_id: `bench-eff-tun-${RUN}-${n}`, timeout_ms: 10000}}};
  if (kind === 'echo') return {method: 'tools/call', params: {name: 'echo', arguments: {text: `s${n}`}}};
  if (kind === 'sleep') return {method: 'tools/call', params: {name: 'sleep', arguments: {ms: +node || 200}}};
  throw Error('unknown tool spec ' + spec);
}

const frames = []; // {session, kind, id, ms, ok, why}
const fails = [];
const fail = (s, why) => fails.push(`session ${s}: ${why}`);
let firstInitDone = null;

async function session(n) {
  const variant = VAR_EVERY > 0 && n % VAR_EVERY === VAR_EVERY - 1;
  const ids = IDS === 'unique' ? {disc: `s${n}-discover`, init: `s${n}-0`, call: `s${n}-1`}
    : variant ? {disc: 'openai-mcp-discover', init: -1, call: 0} : {disc: 'openai-mcp-discover', init: 0, call: 1};
  const rec = (kind, id, r, ok, why) => { if (!ok && AMBIG && why !== 'timeout') { ambiguous++; ok = true; why = 'ambiguous: ' + why; } frames.push({session: n, kind, id, ms: r && +r.ms.toFixed(2), ok, why}); if (!ok) fail(n, `${kind}: ${why}`); };
  // 1. discover probe: must be answered with the router's shape (-32601 method_not_found).
  let r = await send({jsonrpc: '2.0', id: ids.disc, method: 'server/discover', params: {}});
  if (r.timeout) rec('discover', ids.disc, r, false, 'timeout');
  else {
    const e = r.m.error;
    const ok = JSON.stringify(r.m.id) === JSON.stringify(ids.disc) && !('result' in r.m) && e && e.code === -32601 && e.message === 'method_not_found';
    rec('discover', ids.disc, r, ok, ok ? '' : 'shape ' + JSON.stringify(r.m).slice(0, 160));
  }
  // 2. initialize, every call.
  r = await send({jsonrpc: '2.0', id: ids.init, method: 'initialize', params: {protocolVersion: PROTO, capabilities: {}, clientInfo: {name: 'openai-mcp', version: '1.0.0'}}});
  if (r.timeout) rec('initialize', ids.init, r, false, 'timeout');
  else {
    const res = r.m.result;
    const ok = JSON.stringify(r.m.id) === JSON.stringify(ids.init) && res && typeof res.protocolVersion === 'string' && res.capabilities?.tools && res.serverInfo?.name;
    rec('initialize', ids.init, r, !!ok, ok ? '' : 'shape ' + JSON.stringify(r.m).slice(0, 160));
    if (ok && res.protocolVersion !== PROTO) rec('initialize', ids.init, r, false, `protocolVersion ${res.protocolVersion} != requested ${PROTO}`);
  }
  if (firstInitDone === null) firstInitDone = performance.now();
  // 3. initialized notification (must not produce a response; checked via stray[]).
  await send({jsonrpc: '2.0', method: 'notifications/initialized'});
  // 4. the call.
  const spec = TOOLS[n % TOOLS.length];
  const c = toolCall(spec, n);
  r = await send({jsonrpc: '2.0', id: ids.call, ...c});
  if (r.timeout) { rec(spec, ids.call, r, false, 'timeout'); return; }
  const m = r.m;
  let ok = JSON.stringify(m.id) === JSON.stringify(ids.call), why = ok ? '' : 'id mismatch';
  if (ok && c.method === 'tools/list') { ok = Array.isArray(m.result?.tools) && m.result.tools.length > 0; why = ok ? '' : 'no tools'; }
  else if (ok) { ok = !!m.result && Array.isArray(m.result.content); why = ok ? (m.result.isError ? 'isError(result)' : '') : 'no result: ' + JSON.stringify(m.error || m).slice(0, 160); }
  if (!ok && AMBIG) { ambiguous++; ok = true; why = 'ambiguous: ' + why; }
  frames.push({session: n, kind: spec, id: ids.call, ms: +r.ms.toFixed(2), ok, why, bytes: r.bytes, isError: !!m.result?.isError});
  if (!ok) fail(n, `${spec}: ${why}`);
}

const pct = (a, q) => { if (!a.length) return null; const s = [...a].sort((x, y) => x - y); return +s[Math.min(s.length - 1, Math.floor(q * s.length))].toFixed(2); };

(async () => {
  // Phase A: handshake only (discover, initialize, initialized), then idle; twice.
  // A0 = cold (fresh process), A1 = re-initialize like every later ChatGPT call.
  async function handshakeProbe() {
    const tA = performance.now();
    const d = await send({jsonrpc: '2.0', id: 'openai-mcp-discover', method: 'server/discover', params: {}});
    const i = await send({jsonrpc: '2.0', id: 0, method: 'initialize', params: {protocolVersion: PROTO, capabilities: {}, clientInfo: {name: 'openai-mcp', version: '1.0.0'}}});
    if (firstInitDone === null) firstInitDone = performance.now();
    await send({jsonrpc: '2.0', method: 'notifications/initialized'});
    await new Promise(res => setTimeout(res, IDLE_MS));
    sample(p.pid);
    return {children: spawnedSince(tA), ssh: spawnedSince(tA, c => c === 'ssh'), discover_ms: d.timeout ? 'timeout' : +d.ms.toFixed(2),
      initialize_ms: i.timeout ? 'timeout' : +i.ms.toFixed(2), peer_events: stderrEv.filter(e => e.t >= tA && e.event !== 'call').map(e => `${e.event}:${e.node ?? ''}`)};
  }
  const initFanout = {idle_ms: IDLE_MS, cold: await handshakeProbe(), reinit: await handshakeProbe()};
  // Phase B: N sessions, K in flight.
  const tB = performance.now();
  let next = 0;
  const workers = Array.from({length: Math.min(K, N)}, async () => { while (next < N) { const n = next++; await session(n).catch(e => fail(n, String(e))); } });
  await Promise.all(workers);
  const wall = performance.now() - tB;
  await new Promise(res => setTimeout(res, 300));
  sample(p.pid);
  clearInterval(sampler);
  const noReinitFanout = initFanout.reinit.children === 0;
  if (STRICT_FANOUT && !noReinitFanout) fails.push(`re-initialize spawned ${initFanout.reinit.children} children (${initFanout.reinit.peer_events.join(' ')})`);
  // stray responses (to notifications, duplicates, unknown ids) are failures.
  for (const s of stray) fails.push(`stray frame: ${JSON.stringify(s).slice(0, 200)}`);
  const byKind = {};
  for (const f of frames) (byKind[f.kind] ||= []).push(f.ms);
  const kinds = Object.fromEntries(Object.entries(byKind).map(([k, v]) => [k, {n: v.length, p50: pct(v, .5), p95: pct(v, .95), max: pct(v, 1)}]));
  const sess = {};
  for (const f of frames) sess[f.session] = (sess[f.session] || 0) + (f.ms || 0);
  const sessMs = Object.values(sess);
  const report = {
    label, target: [cmd, ...cargs].join(' '), at: new Date().toISOString(), sessions: N, overlap: K, ids: IDS, tools: TOOLS, protocol: PROTO,
    checks: {pass: fails.length === 0, failures: fails.slice(0, 40), failure_count: fails.length,
      id_mismatch_or_stray: stray.length, no_reinit_fanout: noReinitFanout, ambiguous_overlap_frames: ambiguous, timeouts: frames.filter(f => f.why === 'timeout').length, isError_results: frames.filter(f => f.isError).length},
    init_fanout: initFanout,
    total_children_spawned: seen.size, children_by_comm: [...seen.values()].reduce((a, x) => (a[x.comm] = (a[x.comm] || 0) + 1, a), {}),
    frame_ms: kinds, session_target_ms: {p50: pct(sessMs, .5), p95: pct(sessMs, .95)}, wall_ms: +wall.toFixed(1),
    unsolicited_notifications: unsolicited.map(u => u.method), target_exited: exited,
    startup_ms: +(firstInitDone - t0).toFixed(1),
  };
  try { p.stdin.end(); } catch {}
  await new Promise(res => { if (exited) return res(); const t = setTimeout(() => { p.kill('SIGTERM'); res(); }, 4000); p.once('exit', () => { clearTimeout(t); res(); }); });
  if (opt.json) fs.writeFileSync(opt.json, JSON.stringify(report, null, 1) + '\n');
  const k = report.frame_ms;
  console.log(`# ${label}: ${report.checks.pass ? 'PASS' : 'FAIL'} (${N} sessions, overlap ${K}, ids ${IDS}); no_reinit_fanout=${noReinitFanout}${AMBIG ? `; ambiguous frames ${ambiguous} (duplicate in-flight ids, multiset-only check)` : ''}`);
  const fo = initFanout;
  console.log(`handshake-only fan-out (${IDLE_MS} ms idle): cold children ${fo.cold.children} (ssh ${fo.cold.ssh}), re-init children ${fo.reinit.children} (ssh ${fo.reinit.ssh}); total children over run ${report.total_children_spawned} ${JSON.stringify(report.children_by_comm)}`);
  console.log(`  cold discover ${fo.cold.discover_ms} ms, initialize ${fo.cold.initialize_ms} ms; re-init discover ${fo.reinit.discover_ms} ms, initialize ${fo.reinit.initialize_ms} ms`);
  for (const [n, v] of Object.entries(k)) console.log(`  ${n.padEnd(22)} n=${String(v.n).padStart(3)} p50=${v.p50} p95=${v.p95} max=${v.max} ms`);
  console.log(`session (target time only) p50=${report.session_target_ms.p50} p95=${report.session_target_ms.p95} ms; wall ${report.wall_ms} ms; stray ${stray.length}; isError ${report.checks.isError_results}`);
  if (fails.length) console.log('failures:\n  ' + fails.slice(0, 20).join('\n  '));
  process.exit(report.checks.pass ? 0 : 1);
})();
