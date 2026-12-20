#!/usr/bin/env node
// Per-workload token/latency table for N harness runs (e.g. router, core 0.1.2, core 0.2.0).
//   node bench/ab02.mjs W2,W4F,W5c results/ab02-router-raw.jsonl results/ab-core-raw.jsonl results/ab02-core-raw.jsonl
import fs from 'node:fs';
import {loadTokens} from './summarize.mjs';
const [wl, ...files] = process.argv.slice(2);
const W = wl.split(',');
const pct = (xs, p) => { if (!xs.length) return null; const s = [...xs].sort((a, b) => a - b); return s[Math.max(0, Math.ceil(p / 100 * s.length) - 1)]; };
const mean = xs => xs.length ? xs.reduce((a, b) => a + b, 0) / xs.length : null;
const f = x => x == null || Number.isNaN(x) ? '–' : Math.abs(x) >= 100 ? Math.round(x).toString() : (Math.round(x * 10) / 10).toString();
const runs = files.map(file => {
  const rows = fs.readFileSync(file, 'utf8').trim().split('\n').map(l => JSON.parse(l));
  const tok = loadTokens(file);
  const meta = rows.find(r => r.type === 'meta');
  const init = rows.find(r => r.type === 'init');
  const calls = rows.filter(r => r.type === 'call').map(r => ({...r,
    o200k: tok.counts[`${r.label}:result:${r.seq}`]?.result ?? null,
    o200k_text: tok.counts[`${r.label}:result:${r.seq}`]?.text ?? null}));
  return {file, label: meta.label, server: `${init?.server_info?.name ?? '?'} ${init?.server_info?.version ?? ''}`.trim(), run: meta.run_id, at: meta.started_at, calls, tokenizer: tok.tokenizer};
});
const L = ['| workload | run | server | n | p50 ms | p95 ms | result B | text B | structured B | o200k result | o200k text |', '|---|---|---|---|---|---|---|---|---|---|---|'];
for (const w of W) for (const r of runs) {
  const cs = r.calls.filter(c => c.workload === w && !c.jsonrpc_error);
  if (!cs.length) { L.push(`| ${w} | ${r.label} | ${r.server} | 0 | N/A | | | | | | |`); continue; }
  const m = k => mean(cs.map(c => c[k]).filter(x => x != null));
  L.push(`| ${w} | ${r.label} | ${r.server} | ${cs.length} | ${f(pct(cs.map(c => c.wall_ms), 50))} | ${f(pct(cs.map(c => c.wall_ms), 95))} | ${f(m('result_bytes'))} | ${f(m('text_bytes'))} | ${f(m('structured_bytes'))} | ${f(m('o200k'))} | ${f(m('o200k_text'))} |`);
}
console.log(runs.map(r => `- ${r.label}: ${r.server}, run ${r.run} started ${r.at} (${r.file.replace(/.*results\//, 'results/')}); tokenizer ${typeof r.tokenizer === 'string' ? r.tokenizer : JSON.stringify(r.tokenizer)}`).join('\n'));
console.log('');
console.log(L.join('\n'));
