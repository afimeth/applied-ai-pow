#!/usr/bin/env node
// Summarize a harness JSONL into markdown.
//   node bench/summarize.mjs results/baseline-raw.jsonl [--notes notes.md] > results/baseline.md
import fs from 'node:fs';
import path from 'node:path';
import {execFileSync} from 'node:child_process';

// o200k counts from the harness sidecar (<label>-results.jsonl) via bench/tok.py in the project venv.
export const TOK_LABEL = 'o200k (OpenAI tokenizer) — Anthropic count not measured';
export function loadTokens(rawFile) {
  const side = rawFile.replace(/(-raw)?\.jsonl$/, '') + '-results.jsonl';
  if (!fs.existsSync(side)) return {tokenizer: 'no sidecar', counts: {}};
  const here = path.dirname(new URL(import.meta.url).pathname);
  const venvPy = path.join(here, '..', '.venv', 'bin', 'python');
  const py = fs.existsSync(venvPy) ? venvPy : 'python3';
  try { return JSON.parse(execFileSync(py, [path.join(here, 'tok.py'), side], {encoding: 'utf8', maxBuffer: 64 << 20})); }
  catch (e) { return {tokenizer: 'tok.py failed: ' + e.message.slice(0, 80), counts: {}}; }
}
if (process.argv[1] && path.resolve(process.argv[1]) === path.resolve(new URL(import.meta.url).pathname)) main();
function main() {

const argv = process.argv.slice(2);
const file = argv[0];
const notesIdx = argv.indexOf('--notes');
const rows = fs.readFileSync(file, 'utf8').trim().split('\n').map(l => JSON.parse(l));
const by = t => rows.filter(r => r.type === t);
const one = t => rows.find(r => r.type === t);
const pct = (xs, p) => { if (!xs.length) return null; const s = [...xs].sort((a, b) => a - b); return s[Math.max(0, Math.ceil(p / 100 * s.length) - 1)]; };
const f = x => x == null ? '–' : typeof x === 'number' ? (Math.abs(x) >= 100 ? Math.round(x).toString() : (Math.round(x * 10) / 10).toString()) : String(x);
const mean = xs => xs.length ? xs.reduce((a, b) => a + b, 0) / xs.length : null;
const L = [];
const meta = one('meta'), init = one('init'), tl = one('tools_list');
const TOK = loadTokens(file);
const tokOf = (r, k = 'result') => TOK.counts[`${r.label}:result:${r.seq}`]?.[k] ?? null;
const catTok = TOK.counts[`${meta.label}:tools_list:0`]?.result ?? null;

L.push(`# n4-mcp-eff ${meta.label} — New4 fabric router baseline`, '');
L.push(`- Run id: \`${meta.run_id}\`; started ${meta.started_at}; finished ${one('done')?.finished_at ?? '(incomplete)'}`);
L.push(`- Host: ${meta.host}; harness node ${meta.node_version}; target: \`${meta.target.join(' ')}\``);
L.push(`- Server: ${init?.server_info?.name} ${init?.server_info?.version} (protocol ${init?.protocol}); warm-up wait ${meta.warmup_ms} ms after initialize`);
L.push(`- Peers in router.json: ${meta.peers.join(', ')}`);
L.push(`- Execution: strictly sequential, one request in flight. p95/p99 are nearest-rank; with N≤10 they equal the max (or 2nd max) and are indicative only.`);
L.push(`- Token figures: "≈tok (EST)" = bytes/4 estimate; "o200k" = ${TOK_LABEL}; tokenizer: ${TOK.tokenizer}. o200k counts blank image base64 (images are billed as image tokens, not text).`, '');

L.push('## Versions', '');
const v = meta.versions || {};
if (v.git_new4) L.push(`- ~/.local/share/new4 git HEAD \`${v.git_new4.sha}\`, working tree DIRTY in: ${v.git_new4.dirty_files.length ? v.git_new4.dirty_files.map(x => '`' + x + '`').join(', ') : '(clean)'}`);
L.push('', '| file | sha256 |', '|---|---|');
for (const [k, h] of Object.entries(v.files || {})) L.push(`| ${k} | \`${h}\` |`);
const p0 = by('call').filter(r => r.workload === 'P0');
if (p0.length) {
  L.push('', 'Gateway versions per node (new4_node probe):', '', '| node | gateway version | via | wall ms | error |', '|---|---|---|---|---|');
  for (const r of p0) L.push(`| ${JSON.parse(r.args_summary).node_id} | ${r.snippet?.version ?? '–'} | ${r.snippet?.via ?? 'direct'} | ${f(r.wall_ms)} | ${r.error_class ?? ''} |`);
}
L.push('');

L.push('## Node states (first W1 new4_fabric_status)', '');
const w1 = by('call').find(r => r.workload === 'W1' && r.snippet?.nodes);
if (w1) {
  L.push('| node | reachable | rtt ms | error | transport | process_starts |', '|---|---|---|---|---|---|');
  for (const n of w1.snippet.nodes) L.push(`| ${n.node} | ${n.reachable} | ${f(n.rtt_ms)} | ${n.error ?? ''} | ${n.transport} | ${n.process_starts} |`);
  L.push('', `Catalog: ${JSON.stringify(w1.snippet.catalog)}`);
}
L.push('');

L.push('## tools/list', '');
if (tl) {
  L.push(`- ${tl.count} tools, ${tl.bytes} bytes serialized (≈${tl.tok_est} tokens ESTIMATE; o200k ${catTok ?? '–'}), ${f(tl.ms)} ms warm`);
  const top = Object.entries(tl.per_tool_bytes).sort((a, b) => b[1] - a[1]).slice(0, 8);
  L.push(`- Largest definitions: ${top.map(([k, b]) => `${k} ${b} B`).join(', ')}`);
}
L.push('');

L.push('## Per-workload latency and payload', '');
L.push('| workload | description | n | ok | wall p50 | p95 | p99 | min | max | router p50 | result B (mean) | text B | structured B | text dup struct | image b64 B | receipt B in text | ≈tok/call (EST) | o200k result/call | o200k text/call | errors |');
L.push('|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|');
const done = Object.fromEntries(by('workload_done').map(d => [d.workload, d]));
const wls = [...new Set(by('call').map(r => r.workload))].filter(w => w !== 'P0');
for (const na of by('na')) L.push(`| ${na.workload} | ${na.desc ?? ''} | N/A: ${na.reason} |||||||||||||||||| |`);
for (const w of wls) {
  const cs = by('call').filter(r => r.workload === w);
  const wall = cs.map(r => r.wall_ms).filter(x => x != null);
  const rt = cs.map(r => r.router_ms).filter(x => x != null);
  const ok = cs.filter(r => !r.error_class).length;
  const errs = {}; for (const r of cs) if (r.error_class) errs[r.error_class] = (errs[r.error_class] || 0) + 1;
  const dup = cs.filter(r => r.text_dup_structured === true).length, dupN = cs.filter(r => r.text_dup_structured !== null && r.text_dup_structured !== undefined).length;
  const rb = cs.map(r => (r.envelope?.receipt_bytes || 0) + (r.envelope?.route_receipt_bytes || 0));
  L.push(`| ${w} | ${done[w]?.desc ?? cs[0].tool} | ${cs.length} | ${ok} | ${f(pct(wall, 50))} | ${f(pct(wall, 95))} | ${f(pct(wall, 99))} | ${f(Math.min(...wall))} | ${f(Math.max(...wall))} | ${f(pct(rt, 50))} | ${f(mean(cs.map(r => r.result_bytes || 0)))} | ${f(mean(cs.map(r => r.text_bytes || 0)))} | ${f(mean(cs.map(r => r.structured_bytes || 0)))} | ${dupN ? dup + '/' + dupN : 'n/a'} | ${f(mean(cs.map(r => r.image_b64_bytes || 0)))} | ${f(mean(rb))} | ${f(mean(cs.map(r => r.tok_est_result)))} | ${f(mean(cs.map(r => tokOf(r)).filter(x => x != null)))} | ${f(mean(cs.map(r => tokOf(r, 'text')).filter(x => x != null)))} | ${Object.entries(errs).map(([k, n]) => `${k}×${n}`).join('; ')} |`);
}
L.push('', 'All latencies in ms. "router p50" = ms from the router\'s own stderr `call` event (only logged for routed tools/call; not for new4_fabric_status or new4_android_*).', '');

const batches = by('batch');
if (batches.length) {
  L.push('## W4 all-device health batch', '');
  const w = batches.map(b => b.wall_ms);
  L.push(`- ${batches.length} batches × ${batches[0].calls} sequential tool calls (= ${batches[0].calls} LLM tool calls per fleet health check)`);
  L.push(`- Batch wall p50 ${f(pct(w, 50))} ms, max ${f(Math.max(...w))} ms; mean ${f(mean(batches.map(b => b.result_bytes)))} result bytes per batch (≈${f(mean(batches.map(b => b.result_bytes)) / 4)} tokens EST)`);
  const per = {};
  for (const r of by('call').filter(r => r.workload === 'W4')) { const n = JSON.parse(r.args_summary).node_id; (per[n] ??= []).push(r); }
  L.push('', '| node | p50 ms | max ms | result B | outcome |', '|---|---|---|---|---|');
  for (const [n, cs] of Object.entries(per)) {
    const ws = cs.map(r => r.wall_ms).filter(x => x != null);
    const outc = [...new Set(cs.map(r => r.error_class ? r.error_class + (r.snippet?.message ? ': ' + r.snippet.message.slice(0, 90) : '') : 'connected=' + r.snippet?.connected))].join(' / ');
    L.push(`| ${n} | ${f(pct(ws, 50))} | ${f(Math.max(...ws))} | ${f(mean(cs.map(r => r.result_bytes || 0)))} | ${outc.replace(/\|/g, '/').replace(/\n/g, ' ')} |`);
  }
  L.push('');
}

const w7 = by('call').filter(r => r.workload === 'W7');
if (w7.length) {
  L.push('## W7 offline node (laptop-node)', '');
  for (const r of w7) L.push(`- #${r.iter}: ${f(r.wall_ms)} ms, class \`${r.error_class ?? 'none'}\`, isError=${r.is_error}, rpc_error=${r.jsonrpc_error ? JSON.stringify(r.jsonrpc_error) : 'no'}${r.snippet?.message ? ', message: ' + JSON.stringify(r.snippet.message.slice(0, 200)) : ''}`);
  L.push('');
}
const w8 = by('call').filter(r => r.workload === 'W8');
if (w8.length) {
  L.push('## W8 unknown operation receipt', '');
  const r = w8[0];
  L.push(`- Shape: isError=${r.is_error}, text keys ${JSON.stringify(r.envelope?.keys)}, class \`${r.error_class}\`, ${r.result_bytes} B; message ${JSON.stringify(r.snippet?.message ?? '')}`);
  L.push('');
}

const cold = by('cold');
if (cold.length) {
  L.push('## W9 cold start (fresh router process each)', '');
  L.push('| # | initialize ms | tools/list ms (from spawn) | tools | tools/list B | first remote call done ms (from spawn) | that call alone ms | error | exit |', '|---|---|---|---|---|---|---|---|---|');
  for (const c of cold) L.push(`| ${c.iter} | ${f(c.initialize_ms)} | ${f(c.tools_list_ms)} | ${c.tools_count} | ${c.tools_list_bytes} | ${f(c.first_remote_ms)} | ${f(c.first_remote_call_ms)} | ${c.first_remote_error ?? c.error_class ?? ''} | ${JSON.stringify(c.exit)} |`);
  L.push('', `First remote call = new4_node_status node_id=${cold[0].first_remote_node ?? 'gpu-node'}, sent immediately after tools/list.`, '');
}

L.push('## Processes (router tree + workstation gateway service)', '');
for (const p of by('proc')) {
  L.push(`**${p.when}**: router tree total RSS ${f(p.router_tree_total.rss_kb / 1024)} MiB, ${p.router_tree_total.threads} threads`, '');
  L.push('| pid | comm | RSS MiB | threads | cmd |', '|---|---|---|---|---|');
  for (const x of [p.router, ...p.children].filter(Boolean)) L.push(`| ${x.pid} | ${x.comm} | ${f(x.rss_kb / 1024)} | ${x.threads} | \`${x.cmd}\` |`);
  if (p.gateway_service) L.push(`| ${p.gateway_service.pid} | ${p.gateway_service.comm} (unit ${p.gateway_service.unit}) | ${f(p.gateway_service.rss_kb / 1024)} | ${p.gateway_service.threads} | \`${p.gateway_service.cmd}\` |`);
  L.push('');
}
const se = one('router_stderr');
if (se) L.push('## Router stderr', '', `- ${se.call_events} call events; non-call events: ${se.events.map(e => e.event + (e.node ? '(' + e.node + (e.code !== undefined ? ':' + e.code : '') + ')' : '')).join(', ') || 'none'}; notifications received: ${se.notifications.map(n => n.method).join(', ') || 'none'}`, '');

if (notesIdx >= 0) L.push(fs.readFileSync(argv[notesIdx + 1], 'utf8'));
process.stdout.write(L.join('\n') + '\n');
}
