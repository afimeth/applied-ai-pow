#!/usr/bin/env node
// Live read-only smoke for n4-mcp-core over stdio (reuses bench/mcp-client.mjs).
// Calls: initialize, tools/list (compact + full), new4_fleet x2, new4_fabric_status x2,
// new4_shell_exec uptime (workstation, gpu-node; compact + detail:full), new4_file_metadata (workstation),
// one new4_operation_receipt with a random bench-eff- id, one delegated new4_rag_search.
// Never prints tokens: only sizes, states and short excerpts of results are reported.
// usage: node bench/smoke.mjs [--bin core/target/release/n4-mcp-core] [--out results/smoke-core.json] [--no-receipt]
import fs from 'node:fs';
import path from 'node:path';
import {fileURLToPath} from 'node:url';
import {McpClient} from './mcp-client.mjs';

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, '..');
const argv = process.argv.slice(2);
const opt = (k, d) => { const i = argv.indexOf(k); return i >= 0 ? argv[i + 1] : d; };
const BIN = path.resolve(opt('--bin', path.join(root, 'core/target/release/n4-mcp-core')));
const OUT = path.resolve(opt('--out', path.join(root, 'results/smoke-core.json')));
const BASELINE = path.join(root, 'results/baseline-tools-list.json');
const stamp = new Date().toISOString().replace(/[-:]/g, '').replace(/\..*/, '');
let seq = 0;
const opId = tag => `bench-eff-smoke-${stamp}-${tag}-${++seq}`;

const checks = [];
const check = (name, ok, info = {}) => { checks.push({name, ok: !!ok, ...info}); console.log(`${ok ? 'PASS' : 'FAIL'} ${name}${Object.keys(info).length ? ' ' + JSON.stringify(info) : ''}`); };
const ms = (a, b) => Math.round((b - a) * 10) / 10;

function descendants(pid) {
  // All live descendant processes of pid with their argv[0..] (argv of ssh/node carries no secrets).
  const kids = new Map();
  for (const d of fs.readdirSync('/proc')) {
    if (!/^\d+$/.test(d)) continue;
    try {
      const st = fs.readFileSync(`/proc/${d}/stat`, 'utf8');
      const ppid = Number(st.slice(st.lastIndexOf(')') + 2).split(' ')[1]);
      kids.set(Number(d), ppid);
    } catch {}
  }
  const out = [];
  const walk = p => { for (const [c, pp] of kids) if (pp === p) { let cmd = ''; try { cmd = fs.readFileSync(`/proc/${c}/cmdline`, 'utf8').split('\0').filter(Boolean).slice(0, 6).join(' '); } catch {} out.push({pid: c, cmd}); walk(c); } };
  walk(pid);
  return out;
}

async function call(c, name, args, timeoutMs = 90000) {
  const t = performance.now();
  const r = await c.request('tools/call', {name, arguments: args}, timeoutMs);
  return {ms: ms(r.tSend, r.tRecv), bytes: r.rawBytes, msg: r.msg, wall: ms(t, performance.now())};
}
const resultOf = r => r.msg.result;
const sc = r => r.msg.result?.structuredContent;
const text0 = r => r.msg.result?.content?.[0]?.text ?? '';

const stable = v => Array.isArray(v) ? v.map(stable)
  : v && typeof v === 'object' ? Object.fromEntries(Object.keys(v).sort().map(k => [k, stable(v[k])])) : v;

async function main() {
  const report = {bin: BIN, at: new Date().toISOString(), steps: {}};
  const c = new McpClient(BIN, []);
  try {
    // 1. initialize: instructions present, no peer fan-out.
    const init = await c.request('initialize', {protocolVersion: '2025-11-25', capabilities: {}, clientInfo: {name: 'n4-smoke', version: '0'}});
    c.notify('notifications/initialized');
    await new Promise(r => setTimeout(r, 800));
    const kidsAfterInit = descendants(c.pid);
    const peerEvents = c.stderrEvents.filter(e => /peer|warm/.test(e.event));
    const instr = init.msg.result?.instructions || '';
    check('initialize: instructions present', instr.length > 100 && instr.includes('new4://owner/'), {instructions_bytes: Buffer.byteLength(instr), protocol: init.msg.result?.protocolVersion, ms: ms(init.tSend, init.tRecv)});
    check('initialize: no peer fan-out', kidsAfterInit.length === 0 && peerEvents.length === 0, {children: kidsAfterInit.map(k => k.cmd), peer_events: peerEvents.length});
    report.steps.initialize = {ms: ms(init.tSend, init.tRecv), instructions_bytes: Buffer.byteLength(instr), children: kidsAfterInit.length};

    // 2. tools/list compact.
    const tl = await c.request('tools/list', {});
    const tools = tl.msg.result?.tools || [];
    const names = tools.map(t => t.name);
    check('tools/list compact', tools.length > 30 && names.includes('new4_fleet') && !names.includes('new4_xdotool'), {tools: tools.length, bytes: tl.rawBytes, ms: ms(tl.tSend, tl.tRecv)});
    report.steps.tools_list_compact = {tools: tools.length, bytes: tl.rawBytes};

    // 3. new4_fleet twice (all nodes); laptop-node should be fast-unreachable the second time.
    const f1 = await call(c, 'new4_fleet', {});
    const f2 = await call(c, 'new4_fleet', {});
    const summ = r => (sc(r)?.nodes || []).map(n => ({node: n.node, state: n.state, ms: n.ms, err: n.error?.class || n.error?.message || null}));
    const d1 = (sc(f1)?.nodes || []).find(n => n.node === 'laptop-node');
    const d2 = (sc(f2)?.nodes || []).find(n => n.node === 'laptop-node');
    check('new4_fleet #1 one call covers all nodes', (sc(f1)?.nodes || []).length === 6 && resultOf(f1).isError === false, {ms: f1.ms, bytes: f1.bytes, summary: sc(f1)?.summary, nodes: summ(f1)});
    check('new4_fleet #2 laptop-node fast unreachable', d2 && d2.state === 'down' && d2.error?.class === 'unreachable' && d2.ms < 50, {ms: f2.ms, bytes: f2.bytes, laptop_node_first: d1 && {state: d1.state, ms: d1.ms}, laptop_node_second: d2 && {state: d2.state, ms: d2.ms, err: d2.error?.class}, nodes: summ(f2)});
    report.steps.fleet = [{ms: f1.ms, bytes: f1.bytes, summary: sc(f1)?.summary, nodes: summ(f1)}, {ms: f2.ms, bytes: f2.bytes, summary: sc(f2)?.summary, nodes: summ(f2)}];

    // 4. new4_fabric_status twice; second must not spawn ssh to laptop-node.
    const s1 = await call(c, 'new4_fabric_status', {});
    const s2 = await call(c, 'new4_fabric_status', {});
    const st = r => (sc(r)?.nodes || []).map(n => ({node: n.node, state: n.state, rtt_ms: n.rtt_ms, starts: n.process_starts, age_ms: n.age_ms, observed: !!n.observed_at}));
    const dn = r => (sc(r)?.nodes || []).find(n => n.node === 'laptop-node');
    const fresh = r => (sc(r)?.nodes || []).every(n => n.observed_at || typeof n.age_ms === 'number');
    check('new4_fabric_status #1', resultOf(s1).isError === false && fresh(s1) && s1.ms < 2500, {ms: s1.ms, bytes: s1.bytes, nodes: st(s1)});
    check('new4_fabric_status #2 no laptop-node respawn', dn(s2)?.state === 'down' && dn(s2)?.process_starts === dn(s1)?.process_starts && s2.ms < 2500, {ms: s2.ms, bytes: s2.bytes, laptop-node: [dn(s1), dn(s2)].map(n => n && {state: n.state, starts: n.process_starts, age_ms: n.age_ms})});
    check('new4_fabric_status: text != structured dup', text0(s1).length < JSON.stringify(sc(s1)).length / 2, {text_bytes: Buffer.byteLength(text0(s1)), structured_bytes: Buffer.byteLength(JSON.stringify(sc(s1)))});
    report.steps.fabric_status = [{ms: s1.ms, bytes: s1.bytes, nodes: st(s1)}, {ms: s2.ms, bytes: s2.bytes, nodes: st(s2)}];

    // 5. shell_exec uptime on workstation and gpu-node, compact and full.
    report.steps.shell_exec = [];
    for (const node of ['workstation', 'gpu-node']) {
      for (const detail of ['compact', 'full']) {
        const args = {node_id: node, command: 'uptime', operation_id: opId(`${node}-${detail}`)};
        if (detail === 'full') args.detail = 'full';
        const r = await call(c, 'new4_shell_exec', args);
        const res = resultOf(r) || {};
        let parsed = null; try { parsed = JSON.parse(text0(r)); } catch {}
        const info = {ms: r.ms, bytes: r.bytes, isError: res.isError, stdout: String(parsed?.data?.stdout ?? '').trim().slice(0, 80)};
        if (detail === 'compact') {
          const ok = res.isError === false && sc(r)?.receipt_ref?.seq !== undefined && !('receipt' in (sc(r) || {})) && text0(r) === JSON.stringify(sc(r));
          check(`shell_exec ${node} compact`, ok, {...info, receipt_ref: sc(r)?.receipt_ref});
        } else {
          check(`shell_exec ${node} detail:full`, res.isError === false && parsed?.receipt && parsed.receipt.hash, info);
        }
        report.steps.shell_exec.push({node, detail, ...info});
      }
    }

    // 6. file_metadata on workstation.
    const fm = await call(c, 'new4_file_metadata', {uri: 'new4://owner/workstation/file/work/e2e-20261110T212618-2cdb.txt'});
    check('file_metadata workstation compact', resultOf(fm).isError === false && sc(fm)?.ok === true && sc(fm)?.receipt_ref, {ms: fm.ms, bytes: fm.bytes, data_keys: Object.keys(sc(fm)?.data || {})});
    report.steps.file_metadata = {ms: fm.ms, bytes: fm.bytes};

    // 7. one receipt with a random unknown bench-eff- id -> found:false (single call; shows on office sign).
    if (argv.includes('--no-receipt')) console.log('SKIP operation_receipt (--no-receipt)');
    else {
    const rid = `bench-eff-smoke-${stamp}-missing-${Math.random().toString(36).slice(2, 10)}`;
    const rc = await call(c, 'new4_operation_receipt', {node_id: 'workstation', operation_id: rid});
    check('operation_receipt unknown -> found:false', resultOf(rc).isError === false && sc(rc)?.found === false && sc(rc)?.operation_id === rid, {ms: rc.ms, bytes: rc.bytes, structured: sc(rc)});
    report.steps.receipt_missing = {ms: rc.ms, bytes: rc.bytes, structured: sc(rc)};
    }

    // 8. delegated read-only call (router child, lazy).
    const kidsBefore = descendants(c.pid).filter(k => k.cmd.includes('fabric-router.mjs')).length;
    const rg = await call(c, 'new4_rag_search', {q: 'n4-mcp-core PoC spec', k: 2}, 120000);
    const kidsAfter = descendants(c.pid).filter(k => k.cmd.includes('fabric-router.mjs')).length;
    let rgParsed = null; try { rgParsed = JSON.parse(text0(rg)); } catch {}
    check('delegated new4_rag_search', !rg.msg.error && rg.msg.result && kidsBefore === 0 && kidsAfter === 1, {ms: rg.ms, bytes: rg.bytes, isError: rg.msg.result?.isError, status: rgParsed?.status, hits: rgParsed?.hits?.length, error: rg.msg.error, router_children: [kidsBefore, kidsAfter]});
    report.steps.rag_search = {ms: rg.ms, bytes: rg.bytes, isError: rg.msg.result?.isError, status: rgParsed?.status};

    // stderr hygiene: JSON lines only, no secret-looking material.
    const errText = JSON.stringify(c.stderrEvents);
    check('stderr: json lines, no token material', c.stderrOther === 0 && !/token|bearer|authorization/i.test(errText), {events: c.stderrEvents.length, non_json: c.stderrOther});
  } finally {
    report.close = await c.close();
  }

  // 9. --catalog full vs router baseline (minus core-only new4_fleet).
  const cf = new McpClient(BIN, ['--catalog', 'full']);
  try {
    await cf.request('initialize', {protocolVersion: '2025-11-25', capabilities: {}, clientInfo: {name: 'n4-smoke', version: '0'}});
    const tl = await cf.request('tools/list', {});
    const full = (tl.msg.result?.tools || []).filter(t => t.name !== 'new4_fleet');
    const base = JSON.parse(fs.readFileSync(BASELINE, 'utf8')).result.tools;
    const bm = new Map(base.map(t => [t.name, JSON.stringify(stable(t))]));
    const diff = full.filter(t => bm.get(t.name) !== JSON.stringify(stable(t))).map(t => t.name);
    const missing = base.filter(t => !full.some(f => f.name === t.name)).map(t => t.name);
    check('tools/list --catalog full == router baseline (+new4_fleet)', diff.length === 0 && missing.length === 0, {tools: tl.msg.result?.tools?.length, bytes: tl.rawBytes, differing: diff, missing});
    report.steps.tools_list_full = {tools: tl.msg.result?.tools?.length, bytes: tl.rawBytes, differing: diff, missing};
  } finally { await cf.close(); }

  report.checks = checks;
  report.pass = checks.every(x => x.ok);
  fs.writeFileSync(OUT, JSON.stringify(report, null, 1) + '\n');
  console.log(`${report.pass ? 'ALL PASS' : 'SOME FAILED'} (${checks.filter(x => x.ok).length}/${checks.length}) -> ${path.relative(root, OUT)}`);
  process.exitCode = report.pass ? 0 : 1;
}
main().catch(e => { console.error('smoke_failed', e.message); process.exitCode = 2; });
