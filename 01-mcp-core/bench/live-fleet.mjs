#!/usr/bin/env node
// Live read-only check of n4-mcp-core 0.2: fresh process, then new4_fleet
// checks:["status","inference"] twice (cold + warm), and new4_fabric_status.
// Prints sizes/latency and the compact board; no mutating tool is called.
import path from 'node:path';
import os from 'node:os';
import {McpClient} from './mcp-client.mjs';
const BIN = path.resolve(path.dirname(new URL(import.meta.url).pathname), '..', 'core', 'target', 'release', 'n4-mcp-core');
const CFG = path.join(os.homedir(), '.local/share/new4/fabric/config/router.json');
const extra = process.argv.slice(2);
const c = new McpClient(BIN, ['--config', CFG, ...extra]);
const t = () => performance.now();
let t0 = t();
await c.request('initialize', {protocolVersion: '2025-11-25', capabilities: {}, clientInfo: {name: 'bench-eff-live', version: '0'}});
c.notify('notifications/initialized', {});
const init_ms = t() - t0;
const out = {init_ms: Math.round(init_ms * 10) / 10, calls: []};
for (const [tool, args] of [['new4_fleet', {checks: ['status', 'inference']}], ['new4_fleet', {checks: ['status', 'inference']}], ['new4_fabric_status', {}]]) {
  t0 = t();
  const r = await c.request('tools/call', {name: tool, arguments: args});
  const ms = t() - t0;
  const res = r.msg.result ?? r.msg.error;
  const text = res?.content?.[0]?.text ?? '';
  out.calls.push({tool, ms: Math.round(ms * 10) / 10, result_bytes: r.rawBytes, has_structured: !!res?.structuredContent, payload: JSON.parse(text || 'null')});
}
await c.close();
console.log(JSON.stringify(out, null, 1));
