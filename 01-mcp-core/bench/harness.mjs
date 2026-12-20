#!/usr/bin/env node
// n4-mcp-eff baseline harness: drives an MCP stdio server with fixed, read-only workloads
// and records per-call latency and payload size as JSONL.
//
//   node bench/harness.mjs [--target '<json array argv>' | --target '<cmd> <args...>']
//                          [--label baseline] [--out results/baseline-raw.jsonl]
//                          [--only W1,W2,...] [--skip W8,...] [--n 10] [--warmup-ms 10000] [--cold 3]
//                          [--target router|core] [--catalog compact|full] [--detail full] [--n-w8 2]
//
// --target router = the default below; --target core = core/target/release/n4-mcp-core
// --config <router.json> [--catalog full]. --detail full adds detail:"full" to every call
// the core shapes (native tools and new4_fleet; not android/rag/fabric_status/new4_capture).
// Extra workloads: W4F (one new4_fleet call over all nodes; N/A when the target has no
// new4_fleet), W7c (fresh process: laptop-node node_status first + repeated), W4Fc (fresh process:
// first new4_fleet). Each call's JSON-RPC result (image data blanked) goes to <label>-results.jsonl
// for tokenizer counts in summarize.mjs. W8 (unknown receipt, shows FAILED on the office sign)
// is capped at --n-w8 (default min(n,2)).
//
// Default target = exactly what Claude Code runs (~/.claude.json mcpServers.new4):
//   /usr/bin/node ~/.local/share/new4/fabric/src/fabric-router.mjs
// Everything is sequential: one request in flight at a time (the router's own
// initialize warm-up pings fan out to its peers; that is server behaviour, not ours).
// Commands are read-only. operation_ids (prefix bench-eff-) are used only where the
// schema requires one (new4_shell_exec) and only for read-only commands.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import crypto from 'node:crypto';
import {execFileSync} from 'node:child_process';
import {McpClient} from './mcp-client.mjs';

const HOME = os.homedir();
const argv = process.argv.slice(2);
const opt = (k, d) => { const i = argv.indexOf('--' + k); return i >= 0 ? argv[i + 1] : d; };
const DEFAULT_TARGET = ['/usr/bin/node', path.join(HOME, '.local/share/new4/fabric/src/fabric-router.mjs')];
const CORE_BIN = path.resolve(path.dirname(new URL(import.meta.url).pathname), '..', 'core', 'target', 'release', 'n4-mcp-core');
const ROUTER_CFG = opt('router-config', opt('config', path.join(HOME, '.local/share/new4/fabric/config/router.json')));
const CATALOG = opt('catalog', 'compact');
const DETAIL = opt('detail', null);
const targetRaw = opt('target');
const target = !targetRaw || targetRaw === 'router' ? DEFAULT_TARGET
  : targetRaw === 'core' ? [CORE_BIN, '--config', ROUTER_CFG, ...(CATALOG === 'full' ? ['--catalog', 'full'] : [])]
  : targetRaw.trim().startsWith('[') ? JSON.parse(targetRaw) : targetRaw.trim().split(/\s+/);
const TARGET_KIND = /n4-mcp-core$/.test(target[0]) ? 'core' : target.some(a => /fabric-router\.mjs$/.test(a)) ? 'router' : 'custom';
const LABEL = opt('label', 'baseline');
const OUT = path.resolve(opt('out', path.join(path.dirname(new URL(import.meta.url).pathname), '..', 'results', LABEL + '-raw.jsonl')));
const ONLY = opt('only') ? new Set(opt('only').split(',')) : null;
const N = Number(opt('n', 10));
const WARMUP_MS = Number(opt('warmup-ms', 10000));
const COLD = Number(opt('cold', 3));
const COLD_NODE = opt('cold-node', 'gpu-node');
const N_W8 = Number(opt('n-w8', Math.min(N, 2)));
const SKIP = new Set((opt('skip') || '').split(',').filter(Boolean));
const RUN_ID = Date.now().toString(36) + crypto.randomBytes(3).toString('hex');
const want = w => (!ONLY || ONLY.has(w)) && !SKIP.has(w);

fs.mkdirSync(path.dirname(OUT), {recursive: true});
const out = fs.createWriteStream(OUT, {flags: 'w'});
const emit = rec => out.write(JSON.stringify({run_id: RUN_ID, label: LABEL, ...rec}) + '\n');
// Sidecar: the exact JSON-RPC result (or error) per call, image base64 blanked, for tokenizer counts.
const RES_OUT = OUT.replace(/(-raw)?\.jsonl$/, '') + '-results.jsonl';
const resOut = fs.createWriteStream(RES_OUT, {flags: 'w'});
function blankImages(msg) {
  const body = msg.error ? {error: msg.error} : msg.result;
  if (!body || !Array.isArray(body.content) || !body.content.some(c => c.type === 'image')) return {json: JSON.stringify(body ?? null), images_blanked: 0};
  let n = 0;
  const copy = {...body, content: body.content.map(c => c.type === 'image' ? (n++, {...c, data: ''}) : c)};
  return {json: JSON.stringify(copy), images_blanked: n};
}
const emitResult = rec => resOut.write(JSON.stringify({run_id: RUN_ID, label: LABEL, ...rec}) + '\n');
// detail:"full" only where the core shapes results.
const wantsDetail = tool => DETAIL && TARGET_KIND === 'core' && !/^new4_(android|rag)_/.test(tool) && tool !== 'new4_capture' && tool !== 'new4_fabric_status';
const sleep = ms => new Promise(r => setTimeout(r, ms));
const round = x => x == null ? null : Math.round(x * 10) / 10;

// ---------- result analysis ----------
const stable = v => Array.isArray(v) ? v.map(stable)
  : v && typeof v === 'object' ? Object.fromEntries(Object.keys(v).sort().map(k => [k, stable(v[k])])) : v;
const B = s => Buffer.byteLength(s);
function analyze(msg) {
  const a = {jsonrpc_error: null, is_error: null, result_bytes: 0, text_bytes: 0, text_items: 0, image_b64_bytes: 0,
    image_items: 0, structured_bytes: 0, text_dup_structured: null, envelope: null, error_class: null};
  if (msg.error) {
    a.jsonrpc_error = {code: msg.error.code, message: String(msg.error.message).slice(0, 160)};
    a.error_class = 'rpc:' + String(msg.error.message).split(/[:\s]/)[0];
    a.result_bytes = B(JSON.stringify(msg.error));
    return a;
  }
  const r = msg.result || {};
  a.result_bytes = B(JSON.stringify(r));
  a.is_error = r.isError === true;
  const texts = [];
  for (const c of r.content || []) {
    if (c.type === 'text') { a.text_items++; a.text_bytes += B(c.text || ''); texts.push(c.text || ''); }
    else if (c.type === 'image') { a.image_items++; a.image_b64_bytes += (c.data || '').length; }
  }
  if (r.structuredContent !== undefined) {
    a.structured_bytes = B(JSON.stringify(r.structuredContent));
    const sc = JSON.stringify(stable(r.structuredContent));
    a.text_dup_structured = texts.some(t => { try { return JSON.stringify(stable(JSON.parse(t))) === sc; } catch { return false; } });
  }
  // Gateway envelope breakdown: text is JSON {ok,data,receipt[,route_receipt,via]}
  let parsed = null;
  try { parsed = texts.length ? JSON.parse(texts[0]) : null; } catch {}
  if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
    const keys = Object.keys(parsed);
    const env = {keys};
    if (parsed.receipt) env.receipt_bytes = B(JSON.stringify(parsed.receipt));
    if (parsed.route_receipt) env.route_receipt_bytes = B(JSON.stringify(parsed.route_receipt));
    if (parsed.data !== undefined) env.data_bytes = B(JSON.stringify(parsed.data));
    const d = parsed.data;
    if (d && typeof d.stdout === 'string') { env.stdout_bytes = B(d.stdout); env.stderr_bytes = B(d.stderr || ''); env.exit_code = d.exit_code; }
    if (texts[0] && texts[0] !== JSON.stringify(parsed)) env.text_pretty_overhead_bytes = B(texts[0]) - B(JSON.stringify(parsed));
    a.envelope = env;
    if (a.is_error) a.error_class = 'tool:' + ((typeof parsed.error === 'object' ? parsed.error?.class : parsed.error) || parsed.code || 'unknown');
  } else if (a.is_error) a.error_class = 'tool:text:' + (texts[0] || '').slice(0, 60);
  return a;
}

// ---------- process sampling (read-only /proc) ----------
function procInfo(pid) {
  try {
    const st = fs.readFileSync(`/proc/${pid}/status`, 'utf8');
    const g = k => (st.match(new RegExp('^' + k + ':\\s*(.+)$', 'm')) || [])[1];
    const cmd = fs.readFileSync(`/proc/${pid}/cmdline`, 'utf8').split('\0').filter(Boolean);
    return {pid, ppid: Number(g('PPid')), comm: g('Name'), rss_kb: parseInt(g('VmRSS') || '0'), threads: Number(g('Threads')),
      cmd: cmd.map(x => x.replace(HOME, '~')).join(' ').slice(0, 160)};
  } catch { return null; }
}
function descendants(root) {
  const all = fs.readdirSync('/proc').filter(x => /^\d+$/.test(x)).map(Number).map(procInfo).filter(Boolean);
  const res = [], q = [root];
  while (q.length) { const p = q.shift(); for (const c of all) if (c.ppid === p) { res.push(c); q.push(c.pid); } }
  return res;
}
function sampleProcs(client, when) {
  const router = procInfo(client.pid);
  const kids = descendants(client.pid);
  let gw = null;
  try {
    const pid = Number(execFileSync('systemctl', ['--user', 'show', 'new4-realmdoor', '-p', 'MainPID', '--value'], {encoding: 'utf8'}).trim());
    if (pid > 0) gw = {...procInfo(pid), unit: 'new4-realmdoor', descendants: descendants(pid)};
  } catch {}
  const total = [router, ...kids].filter(Boolean).reduce((s, p) => ({rss_kb: s.rss_kb + p.rss_kb, threads: s.threads + p.threads}), {rss_kb: 0, threads: 0});
  emit({type: 'proc', when, router, children: kids, router_tree_total: total, gateway_service: gw});
  return total;
}

// ---------- one call ----------
let seq = 0;
async function call(client, wl, iter, tool, args, {timeoutMs = 90000, batch} = {}) {
  seq++;
  if (wantsDetail(tool)) args = {...args, detail: DETAIL};
  const rec = {type: 'call', seq, workload: wl, iter, ...(batch !== undefined ? {batch} : {}), tool, args_summary: summarizeArgs(args), at: new Date().toISOString()};
  try {
    const r = await client.request('tools/call', {name: tool, arguments: args}, timeoutMs);
    rec.wall_ms = round(r.tRecv - r.tSend);
    rec.req_bytes = r.reqBytes;
    rec.line_bytes = r.rawBytes;
    Object.assign(rec, analyze(r.msg));
    const ev = await client.callEvent(tool, r.tSend);
    rec.router_ms = ev ? ev.ms : null;
    rec.router_node = ev ? ev.node : null;
    rec.router_ok = ev ? ev.ok : null;
    rec._full = r.msg;
    rec.snippet = snippet(tool, r.msg);
    const bl = blankImages(r.msg);
    emitResult({type: 'result', seq, workload: wl, iter, tool, images_blanked: bl.images_blanked, json: bl.json});
  } catch (e) {
    rec.wall_ms = round(e.ms ?? null);
    rec.error_class = e.cls || ('client:' + e.message);
  }
  rec.tok_est_result = Math.round((rec.result_bytes || 0) / 4);
  rec.tok_est_text = Math.round((rec.text_bytes || 0) / 4);
  const full = rec._full; delete rec._full;
  emit(rec);
  const tag = rec.error_class ? ' ERR ' + rec.error_class : '';
  process.stderr.write(`[${wl}#${iter}] ${tool} ${rec.args_summary} ${rec.wall_ms}ms ${rec.result_bytes}B${tag}\n`);
  return {rec, full};
}
function snippet(tool, msg) {
  try {
    if (msg.error) return {rpc_error: String(msg.error.message).slice(0, 200)};
    const r = msg.result;
    if (tool === 'new4_fabric_status') return {nodes: r.structuredContent?.nodes, catalog: r.structuredContent?.catalog};
    if (tool === 'new4_fleet') { const sc = r.structuredContent ?? JSON.parse(r.content?.find(c => c.type === 'text')?.text);
      return {summary: sc?.summary, nodes: (sc?.nodes || []).map(n => ({node: n.node, state: n.state, ms: n.ms, error: n.error?.class ?? n.error?.code ?? (n.error ? 'error' : null)}))}; }
    const t = r.content?.find(c => c.type === 'text')?.text; const j = JSON.parse(t);
    if (r.isError) return {error: typeof j.error === 'object' ? j.error?.class : j.error, message: String(j.message || j.error?.detail || '').slice(0, 300)};
    if (j.found === false || r.structuredContent?.found === false) return {found: false};
    if (tool === 'new4_node_status') return {connected: j.data?.connected, hostname: j.data?.hostname, runtime: j.data?.runtime, via: j.via || null};
    if (tool === 'new4_node') return {version: j.data?.version, node_id: j.data?.node_id, via: j.via || null};
    if (tool === 'new4_shell_exec') return {exit_code: j.data?.exit_code, stdout: String(j.data?.stdout || '').trim().slice(0, 120)};
    if (/capture/.test(tool)) return {width: j.width ?? j.data?.width, height: j.height ?? j.data?.height, bytes: j.data?.bytes ?? null};
  } catch {}
  return null;
}
function summarizeArgs(a) {
  const s = {...a};
  if (s.operation_id) s.operation_id = s.operation_id.replace(RUN_ID, '<run>');
  return JSON.stringify(s).slice(0, 140);
}

// ---------- workloads ----------
const cfg = JSON.parse(fs.readFileSync(ROUTER_CFG, 'utf8'));
const PEERS = Object.keys(cfg.peers);
const op = (wl, i, extra = '') => `bench-eff-${RUN_ID}-${wl}${extra}-${i}`;
const WORK_FILE = 'new4://owner/workstation/file/work/e2e-20261110T212618-2cdb.txt';
const WORK_FILE_MED = 'new4://owner/workstation/file/work/chatgpt-plugin/new4-fabric/skills/new4-executor/SKILL.md';

const WORKLOADS = [
  {id: 'W1', desc: 'new4_fabric_status', n: N, run: (c, i) => call(c, 'W1', i, 'new4_fabric_status', {})},
  {id: 'W2', desc: 'new4_shell_exec workstation uptime', n: N,
    run: (c, i) => call(c, 'W2', i, 'new4_shell_exec', {node_id: 'workstation', command: 'uptime', timeout_ms: 5000, operation_id: op('W2', i)})},
  {id: 'W3m', desc: 'new4_shell_exec gpu-node uptime', n: N,
    run: (c, i) => call(c, 'W3m', i, 'new4_shell_exec', {node_id: 'gpu-node', command: 'uptime', timeout_ms: 5000, operation_id: op('W3m', i)})},
  {id: 'W3b', desc: 'new4_shell_exec mini-node uptime', n: N,
    run: (c, i) => call(c, 'W3b', i, 'new4_shell_exec', {node_id: 'mini-node', command: 'uptime', timeout_ms: 5000, operation_id: op('W3b', i)})},
  {id: 'W4', desc: `new4_node_status x${PEERS.length} sequential (${PEERS.join(',')})`, n: Number(opt('n-w4', 5)), batch: true,
    run: async (c, i) => {
      const t0 = performance.now(); const recs = [];
      for (const node of PEERS) recs.push((await call(c, 'W4', i, 'new4_node_status', {node_id: node}, {batch: i})).rec);
      emit({type: 'batch', workload: 'W4', iter: i, calls: recs.length, wall_ms: round(performance.now() - t0),
        result_bytes: recs.reduce((s, r) => s + (r.result_bytes || 0), 0), errors: recs.filter(r => r.error_class).map(r => r.args_summary + ' ' + r.error_class)});
    }},
  {id: 'W5a', desc: 'new4_file_metadata workstation (71 B file)', n: N, run: (c, i) => call(c, 'W5a', i, 'new4_file_metadata', {uri: WORK_FILE})},
  {id: 'W5b', desc: 'new4_file_read workstation (71 B file)', n: N, run: (c, i) => call(c, 'W5b', i, 'new4_file_read', {node_id: 'workstation', uri: WORK_FILE})},
  {id: 'W5c', desc: 'new4_file_read workstation (SKILL.md, few KB)', n: N, run: (c, i) => call(c, 'W5c', i, 'new4_file_read', {node_id: 'workstation', uri: WORK_FILE_MED})},
  {id: 'W6a', desc: 'new4_android_capture tv-box (passive adb screencatch)', n: 3, run: (c, i) => call(c, 'W6a', i, 'new4_android_capture', {device: 'tv-box'})},
  {id: 'W6b', desc: 'new4_screen_capture gpu-node desktop (passive)', n: 3,
    run: (c, i) => call(c, 'W6b', i, 'new4_screen_capture', {node_id: 'gpu-node', uri: 'new4://owner/gpu-node/screen/desktop'})},
  {id: 'W7', desc: 'new4_node_status laptop-node (offline probe)', n: Number(opt('n-w7', 3)), run: (c, i) => call(c, 'W7', i, 'new4_node_status', {node_id: 'laptop-node'})},
  {id: 'W4F', desc: `new4_fleet one call over all ${PEERS.length} nodes`, n: Number(opt('n-w4', 5)), needsTool: 'new4_fleet',
    run: (c, i) => call(c, 'W4F', i, 'new4_fleet', {})},
  {id: 'W8', desc: 'new4_operation_receipt workstation unknown id', n: N_W8,
    run: (c, i) => call(c, 'W8', i, 'new4_operation_receipt', {node_id: 'workstation', operation_id: 'bench-eff-unknown-' + crypto.randomBytes(8).toString('hex')})},
];

async function handshake(c) {
  const init = await c.request('initialize', {protocolVersion: '2025-11-25', capabilities: {}, clientInfo: {name: 'n4-mcp-eff-bench', version: '0.1'}}, 30000);
  c.notify('notifications/initialized');
  return init;
}

async function coldStart(k) {
  const c = new McpClient(target[0], target.slice(1));
  const rec = {type: 'cold', iter: k};
  try {
    const init = await handshake(c);
    rec.initialize_ms = round(init.tRecv - c.t0);
    const tl = await c.request('tools/list', undefined, 30000);
    rec.tools_list_ms = round(tl.tRecv - c.t0);
    rec.tools_count = tl.msg.result?.tools?.length ?? null;
    rec.tools_list_bytes = tl.rawBytes;
    const rc = await c.request('tools/call', {name: 'new4_node_status', arguments: {node_id: COLD_NODE}}, 90000);
    rec.first_remote_node = COLD_NODE;
    rec.first_remote_ms = round(rc.tRecv - c.t0);
    rec.first_remote_call_ms = round(rc.tRecv - rc.tSend);
    rec.first_remote_error = rc.msg.error ? rc.msg.error.message : rc.msg.result?.isError ? 'isError' : null;
  } catch (e) { rec.error_class = e.cls || e.message; }
  rec.exit = await c.close();
  emit(rec);
  process.stderr.write(`[W9#${k}] cold init=${rec.initialize_ms} tools/list=${rec.tools_list_ms} first_remote=${rec.first_remote_ms}\n`);
}

// Fresh server process: initialize, tools/list, then body(); samples the process tree at the end.
async function freshProcess(id, body) {
  await sleep(2000);
  const c = new McpClient(target[0], target.slice(1));
  try {
    await handshake(c);
    const tl = await c.request('tools/list', undefined, 30000);
    await body(c, tl.msg.result?.tools || []);
    sampleProcs(c, 'end-' + id);
  } catch (e) { emit({type: 'fresh_error', workload: id, error: e.cls || e.message}); }
  emit({type: 'fresh_exit', workload: id, exit: await c.close()});
}

// ---------- main ----------
function sha256(f) { try { return crypto.createHash('sha256').update(fs.readFileSync(f)).digest('hex'); } catch { return null; } }
function versions() {
  const files = [...target.filter(a => /\.(mjs|js)$/.test(a)), ...(opt('hash-files') || '').split(',').filter(Boolean)];
  if (TARGET_KIND === 'core') files.push(target[0]);
  const n4 = path.join(HOME, '.local/share/new4');
  if (!opt('hash-files')) for (const f of ['fabric/src/fabric-router.mjs', 'fabric/src/android-adapter.mjs', 'fabric/src/rag-proxy.mjs',
    'gateway/src/realmdoor.mjs', 'gateway/src/native-commander.mjs', 'gateway/src/signed-client.mjs', 'fabric/config/router.json']) files.push(path.join(n4, f));
  const git = dir => { try { return {sha: execFileSync('git', ['-C', dir, 'rev-parse', 'HEAD'], {encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore']}).trim(),
    dirty_files: execFileSync('git', ['-C', dir, 'status', '--porcelain', '--untracked-files=no'], {encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore']}).split('\n').filter(Boolean).map(l => l.slice(3))}; } catch { return null; } };
  return {files: Object.fromEntries([...new Set(files)].map(f => [f.replace(HOME, '~'), sha256(f)])), git_new4: git(n4), git_bench: git(path.dirname(new URL(import.meta.url).pathname))};
}

async function main() {
  emit({type: 'meta', started_at: new Date().toISOString(), target, target_kind: TARGET_KIND, catalog: CATALOG, detail: DETAIL, host: os.hostname(), node_version: process.version, argv,
    n: N, warmup_ms: WARMUP_MS, peers: PEERS, versions: versions()});
  const c = new McpClient(target[0], target.slice(1));
  const init = await handshake(c);
  emit({type: 'init', initialize_ms: round(init.tRecv - c.t0), server_info: init.msg.result?.serverInfo, protocol: init.msg.result?.protocolVersion});
  await sleep(WARMUP_MS);
  const tl = await c.request('tools/list', undefined, 30000);
  const tools = tl.msg.result?.tools || [];
  emit({type: 'tools_list', ms: round(tl.tRecv - tl.tSend), bytes: tl.rawBytes, tok_est: Math.round(tl.rawBytes / 4), count: tools.length,
    per_tool_bytes: Object.fromEntries(tools.map(t => [t.name, B(JSON.stringify(t))]))});
  emitResult({type: 'tools_list', json: JSON.stringify(tl.msg.result ?? null)});
  const schema = Object.fromEntries(tools.map(t => [t.name, t.inputSchema]));
  emit({type: 'schema_check', shell_exec_required: schema.new4_shell_exec?.required, node_status_required: schema.new4_node_status?.required,
    operation_receipt_required: schema.new4_operation_receipt?.required, screen_capture_required: schema.new4_screen_capture?.required,
    android_capture: schema.new4_android_capture ? schema.new4_android_capture.properties?.device : null});
  sampleProcs(c, 'warm');
  if (want('P0')) for (const node of PEERS) if (node !== 'laptop-node' || opt('probe-laptop-node')) await call(c, 'P0', 0, 'new4_node', {node_id: node}, {timeoutMs: 30000});
  for (const w of WORKLOADS) {
    if (!want(w.id)) continue;
    if (w.needsTool && !schema[w.needsTool]) { emit({type: 'na', workload: w.id, desc: w.desc, reason: `${w.needsTool} not in target catalog`}); continue; }
    const t0 = performance.now();
    for (let i = 0; i < w.n; i++) await w.run(c, i);
    emit({type: 'workload_done', workload: w.id, desc: w.desc, n: w.n, total_ms: round(performance.now() - t0)});
  }
  sampleProcs(c, 'end');
  emit({type: 'router_stderr', events: c.stderrEvents.filter(e => e.event !== 'call').map(({_t, ...e}) => e).slice(0, 50),
    call_events: c.stderrEvents.filter(e => e.event === 'call').length, non_json_lines: c.stderrOther, notifications: c.notifications});
  emit({type: 'main_exit', exit: await c.close()});
  if (want('W9')) for (let k = 0; k < COLD; k++) { await sleep(2000); await coldStart(k); }
  if (want('W7c')) await freshProcess('W7c', async c => { for (let i = 0; i < Number(opt('n-w7c', 3)); i++) await call(c, 'W7c', i, 'new4_node_status', {node_id: 'laptop-node'}); });
  if (want('W4Fc')) await freshProcess('W4Fc', async (c, tools) => {
    if (!tools.some(t => t.name === 'new4_fleet')) { emit({type: 'na', workload: 'W4Fc', reason: 'new4_fleet not in target catalog'}); return; }
    for (let i = 0; i < 2; i++) await call(c, 'W4Fc', i, 'new4_fleet', {});
  });
  emit({type: 'done', finished_at: new Date().toISOString()});
  await new Promise(r => out.end(r));
  await new Promise(r => resOut.end(r));
  process.stderr.write('wrote ' + OUT + '\n');
}
main().catch(e => { process.stderr.write('harness failed: ' + (e.stack || e) + '\n'); process.exitCode = 1; out.end(); });
