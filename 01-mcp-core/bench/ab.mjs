#!/usr/bin/env node
// A/B report from three harness runs (router, core compact, core full).
//   node bench/ab.mjs results/ab-router-raw.jsonl results/ab-core-raw.jsonl results/ab-core-full-raw.jsonl > results/ab-tables.md
// Prints the measured tables only; interpretation is written by hand in results/ab.md.
import fs from 'node:fs';
import {loadTokens, TOK_LABEL} from './summarize.mjs';

const [fr, fc, ff] = process.argv.slice(2);
const HANDSHAKE_MS = 1700; // measured ChatGPT control-plane handshake per tool call (baseline-notes)
const ROUTINE = ['W1', 'W2', 'W3m', 'W3b', 'W5a', 'W5b', 'W5c'];

function load(file) {
  const rows = fs.readFileSync(file, 'utf8').trim().split('\n').map(l => JSON.parse(l));
  const tok = loadTokens(file);
  const meta = rows.find(r => r.type === 'meta');
  // Runs before the harness fix logged object-shaped errors as 'tool:[object Object]'; take the class from the snippet.
  for (const r of rows) if (r.error_class === 'tool:[object Object]') r.error_class = 'tool:' + (r.snippet?.error ?? 'error');
  const calls = rows.filter(r => r.type === 'call').map(r => ({...r,
    o200k: tok.counts[`${r.label}:result:${r.seq}`]?.result ?? null,
    o200k_text: tok.counts[`${r.label}:result:${r.seq}`]?.text ?? null}));
  return {rows, meta, calls, tok, catTok: tok.counts[`${meta.label}:tools_list:0`]?.result ?? null,
    by: t => rows.filter(r => r.type === t), one: t => rows.find(r => r.type === t)};
}
const R = load(fr), C = load(fc), F = ff ? load(ff) : null;
const pct = (xs, p) => { if (!xs.length) return null; const s = [...xs].sort((a, b) => a - b); return s[Math.max(0, Math.ceil(p / 100 * s.length) - 1)]; };
const mean = xs => xs.length ? xs.reduce((a, b) => a + b, 0) / xs.length : null;
const f = x => x == null || Number.isNaN(x) ? '–' : typeof x === 'number' ? (Math.abs(x) >= 100 ? Math.round(x).toString() : (Math.round(x * 10) / 10).toString()) : String(x);
const rel = (a, b) => a == null || b == null || b === 0 ? '–' : ((a - b) / b * 100 >= 0 ? '+' : '') + Math.round((a - b) / b * 100) + ' %';
const L = [];

function stats(run, wl) {
  if (!run) return null;
  const cs = run.calls.filter(r => r.workload === wl);
  if (!cs.length) return null;
  const wall = cs.map(r => r.wall_ms).filter(x => x != null);
  const errs = {}; for (const r of cs) if (r.error_class) errs[r.error_class] = (errs[r.error_class] || 0) + 1;
  return {n: cs.length, p50: pct(wall, 50), p95: pct(wall, 95), p99: pct(wall, 99), max: Math.max(...wall),
    bytes: mean(cs.map(r => r.result_bytes || 0)), est: mean(cs.map(r => r.tok_est_result || 0)),
    o200k: mean(cs.map(r => r.o200k).filter(x => x != null)), o200k_text: mean(cs.map(r => r.o200k_text).filter(x => x != null)),
    img: mean(cs.map(r => r.image_b64_bytes || 0)), errs, first: cs[0].wall_ms, rest_p50: pct(wall.slice(1), 50), cs};
}
// Health batch as one task: router/core W4 = 6 calls per batch, core W4F = 1 call.
function batch(run, wl) {
  if (!run) return null;
  if (wl === 'W4') {
    const bs = run.by('batch').filter(b => b.workload === 'W4');
    if (!bs.length) return null;
    const cs = run.calls.filter(r => r.workload === 'W4');
    const per = it => cs.filter(r => r.iter === it);
    const sum = (it, k) => per(it).reduce((s, r) => s + (r[k] || 0), 0);
    const its = bs.map(b => b.iter);
    const w = bs.map(b => b.wall_ms);
    return {calls: bs[0].calls, n: bs.length, p50: pct(w, 50), p95: pct(w, 95), p99: pct(w, 99), first: w[0], rest_p50: pct(w.slice(1), 50),
      bytes: mean(its.map(i => sum(i, 'result_bytes'))), est: mean(its.map(i => sum(i, 'tok_est_result'))),
      o200k: mean(its.map(i => sum(i, 'o200k'))), o200k_text: mean(its.map(i => sum(i, 'o200k_text')))};
  }
  const s = stats(run, wl);
  return s && {calls: 1, n: s.n, p50: s.p50, p95: s.p95, p99: s.p99, first: s.first, rest_p50: s.rest_p50, bytes: s.bytes, est: s.est, o200k: s.o200k, o200k_text: s.o200k_text};
}

const runs = [['router', R], ['core', C], ...(F ? [['core-full', F]] : [])];
L.push('## Runs', '');
for (const [k, r] of runs) {
  const init = r.one('init'), tl = r.one('tools_list');
  L.push(`- **${k}** \`${r.meta.label}\` run \`${r.meta.run_id}\` ${r.meta.started_at} → ${r.one('done')?.finished_at ?? '(incomplete)'}; server ${init?.server_info?.name} ${init?.server_info?.version}; target \`${r.meta.target.join(' ').replace(/\/home\/[^/]+/g, '~')}\`; catalog ${r.meta.catalog ?? '–'}, detail ${r.meta.detail ?? 'default'}; tools ${tl?.count}`);
}
L.push(`- Tokens: "o200k" = ${TOK_LABEL} (${R.tok.tokenizer}), counted over the serialized JSON-RPC result object with image base64 blanked; "o200k text" = only the text content items; "est" = result bytes/4.`, '');

L.push('## Node states at start of each run (first W1 / P0)', '');
for (const [k, r] of runs) {
  const w1 = r.calls.find(c => c.workload === 'W1' && c.snippet?.nodes);
  if (w1) L.push(`- ${k}: ${w1.snippet.nodes.map(n => `${n.node}=${n.state ?? (n.reachable ? 'up' : 'down:' + (n.error ?? ''))}`).join(', ')}`);
}
L.push('');

L.push('## Per-workload (warm, one long-lived server process)', '');
L.push('| workload | target | n | p50 ms | p95 | p99 | first call ms | calls/task | result B | o200k result | o200k text | est (B/4) | Δ result B | Δ o200k result | Δ o200k text | Δ p50 | errors |');
L.push('|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|');
const wls = ['W1', 'W2', 'W3m', 'W3b', 'W5a', 'W5b', 'W5c', 'W6a', 'W6b', 'W7', 'W8'];
for (const w of wls) {
  const base = stats(R, w);
  for (const [k, r] of runs) {
    const s = stats(r, w);
    if (!s) { L.push(`| ${w} | ${k} | – | not run |||||||||||||| |`); continue; }
    const d = k === 'router' ? ['', '', '', ''] : [rel(s.bytes, base?.bytes), rel(s.o200k, base?.o200k), rel(s.o200k_text, base?.o200k_text), rel(s.p50, base?.p50)];
    L.push(`| ${w} | ${k} | ${s.n} | ${f(s.p50)} | ${f(s.p95)} | ${f(s.p99)} | ${f(s.first)} | 1 | ${f(s.bytes)}${s.img ? ` (+${f(s.img)} img b64)` : ''} | ${f(s.o200k)} | ${f(s.o200k_text)} | ${f(s.est)} | ${d.join(' | ')} | ${Object.entries(s.errs).map(([e, n]) => `${e}×${n}`).join('; ')} |`);
  }
}
L.push('', 'Δ = relative to router on the same workload. W6 image bytes are excluded from o200k (image tokens are billed separately; both targets pass images through untouched).', '');

L.push('## Health batch (all 6 nodes incl. offline laptop-node)', '');
L.push('| task | target | batches | calls/task | p50 ms | p95 | p99 | first batch ms | result B | o200k result | o200k text | est (B/4) | Δ calls | Δ o200k result | Δ o200k text | Δ p50 |');
L.push('|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|');
const hb = batch(R, 'W4');
for (const [k, r, wl] of [['router', R, 'W4'], ['core', C, 'W4'], ['core', C, 'W4F'], ...(F ? [['core-full', F, 'W4'], ['core-full', F, 'W4F']] : [])]) {
  const b = batch(r, wl);
  const na = r.by('na').find(n => n.workload === wl);
  if (!b) { L.push(`| ${wl} | ${k} | ${na ? 'N/A: ' + na.reason : 'not run'} ||||||||||||||`); continue; }
  const d = k === 'router' && wl === 'W4' ? ['', '', '', ''] : [rel(b.calls, hb?.calls), rel(b.o200k, hb?.o200k), rel(b.o200k_text, hb?.o200k_text), rel(b.p50, hb?.p50)];
  L.push(`| ${wl === 'W4' ? 'W4 (6× node_status)' : 'W4F (1× new4_fleet)'} | ${k} | ${b.n} | ${b.calls} | ${f(b.p50)} | ${f(b.p95)} | ${f(b.p99)} | ${f(b.first)} | ${f(b.bytes)} | ${f(b.o200k)} | ${f(b.o200k_text)} | ${f(b.est)} | ${d.join(' | ')} |`);
}
for (const na of R.by('na')) L.push('', `Router: ${na.workload} N/A (${na.reason}).`);
L.push('');

L.push('## Routine workflow aggregate (one call each of ' + ROUTINE.join(', ') + ' + the health batch)', '');
function agg(run, health) {
  let o = 0, t = 0, b = 0, e = 0, calls = 0;
  for (const w of ROUTINE) { const s = stats(run, w); if (!s) return null; o += s.o200k; t += s.o200k_text; b += s.bytes; e += s.est; calls++; }
  const h = batch(run, health); if (!h) return null;
  return {o200k: o + h.o200k, o200k_text: t + h.o200k_text, bytes: b + h.bytes, est: e + h.est, calls: calls + h.calls};
}
const aR = agg(R, 'W4'), aC = agg(C, 'W4F'), aC6 = agg(C, 'W4'), aF = F && agg(F, 'W4F');
L.push('| set | calls | result B | o200k result | o200k text | est (B/4) | Δ o200k result | Δ o200k text | Δ est |', '|---|---|---|---|---|---|---|---|---|');
for (const [k, a] of [['router (W4)', aR], ['core compact (W4F)', aC], ['core compact (W4, no fleet)', aC6], ['core full (W4F)', aF]]) if (a)
  L.push(`| ${k} | ${a.calls} | ${f(a.bytes)} | ${f(a.o200k)} | ${f(a.o200k_text)} | ${f(a.est)} | ${a === aR ? '' : rel(a.o200k, aR?.o200k)} | ${a === aR ? '' : rel(a.o200k_text, aR?.o200k_text)} | ${a === aR ? '' : rel(a.est, aR?.est)} |`);
L.push('');

L.push('## Catalog (tools/list)', '');
L.push('| target | tools | bytes | est (B/4) | o200k | Δ o200k vs router |', '|---|---|---|---|---|---|');
for (const [k, r] of runs) { const tl = r.one('tools_list'); L.push(`| ${k} (${r.meta.catalog ?? 'n/a'}) | ${tl.count} | ${tl.bytes} | ${tl.tok_est} | ${r.catTok ?? '–'} | ${k === 'router' ? '' : rel(r.catTok, R.catTok)} |`); }
L.push('');

L.push('## Cold start (W9, fresh process each; first remote = new4_node_status gpu-node)', '');
L.push('| target | # | initialize ms | tools/list ms (from spawn) | tools/list B | first remote done ms (from spawn) | that call ms | error |', '|---|---|---|---|---|---|---|---|');
for (const [k, r] of runs) for (const c of r.by('cold')) L.push(`| ${k} | ${c.iter} | ${f(c.initialize_ms)} | ${f(c.tools_list_ms)} | ${c.tools_list_bytes} | ${f(c.first_remote_ms)} | ${f(c.first_remote_call_ms)} | ${c.first_remote_error ?? c.error_class ?? ''} |`);
L.push('');

L.push('## Fault cases', '');
L.push('| case | target | call # | wall ms | outcome | result B | o200k |', '|---|---|---|---|---|---|---|');
const outcome = c => c.jsonrpc_error ? `JSON-RPC error ${c.jsonrpc_error.code} ${c.jsonrpc_error.message}` : c.is_error ? `isError ${c.error_class ?? ''} ${c.snippet?.message ? '(' + c.snippet.message.slice(0, 60) + ')' : ''}` : c.snippet?.found === false ? 'isError:false found:false' : c.snippet?.summary ? 'summary ' + JSON.stringify(c.snippet.summary) : 'ok';
for (const [k, r] of runs) {
  for (const [wl, lab] of [['W7', 'laptop-node offline, warm process (W1 already touched laptop-node)'], ['W7c', 'laptop-node offline, fresh process: first + repeated'], ['W8', 'unknown receipt'], ['W4Fc', 'fleet, fresh process (first probe of laptop-node)'], ['W4F', 'fleet partial batch, warm (laptop-node down)']]) {
    const cs = r.calls.filter(c => c.workload === wl);
    const na = r.by('na').find(n => n.workload === wl);
    if (na) { L.push(`| ${lab} | ${k} | – | – | N/A: ${na.reason} | – | – |`); continue; }
    for (const c of cs.slice(0, wl === 'W4F' ? 2 : 5)) L.push(`| ${lab} | ${k} | ${c.iter} | ${f(c.wall_ms)} | ${outcome(c).replace(/\|/g, '/')} | ${f(c.result_bytes)} | ${f(c.o200k)} |`);
  }
}
L.push('');

L.push('## Process trees (RSS / threads)', '');
L.push('| target | when | tree RSS MiB | tree threads | server RSS MiB | server threads | children (comm×n) | workstation gateway RSS MiB |', '|---|---|---|---|---|---|---|---|');
for (const [k, r] of runs) for (const p of r.by('proc')) {
  const kids = {}; for (const c of p.children) kids[c.comm] = (kids[c.comm] || 0) + 1;
  L.push(`| ${k} | ${p.when} | ${f(p.router_tree_total.rss_kb / 1024)} | ${p.router_tree_total.threads} | ${f((p.router?.rss_kb ?? 0) / 1024)} | ${p.router?.threads ?? '–'} | ${Object.entries(kids).map(([c, n]) => c + '×' + n).join(', ')} | ${p.gateway_service ? f(p.gateway_service.rss_kb / 1024) : '–'} |`);
}
L.push('');

// Machine-readable key numbers for the hand-written summary.
const key = {
  routine: {router: aR, core: aC, core_w4: aC6, core_full: aF},
  health: {router: hb, core_w4: batch(C, 'W4'), core_fleet: batch(C, 'W4F'), core_full_fleet: F && batch(F, 'W4F')},
  catalog: Object.fromEntries(runs.map(([k, r]) => [k, {bytes: r.one('tools_list').bytes, o200k: r.catTok, tools: r.one('tools_list').count}])),
  p50: Object.fromEntries(wls.map(w => [w, Object.fromEntries(runs.map(([k, r]) => [k, stats(r, w)?.p50 ?? null]))])),
  chatgpt_estimate_ms_saved_per_health_check: hb && batch(C, 'W4F') ? (hb.calls - 1) * HANDSHAKE_MS : null,
};
const strip = o => JSON.parse(JSON.stringify(o, (k, v) => k === 'cs' ? undefined : v));
L.push('<!-- key-numbers', JSON.stringify(strip(key)), '-->');
process.stdout.write(L.join('\n') + '\n');
