#!/usr/bin/env node
// fake-mcp: minimal stdio MCP server for tunnel/replay tests. No network, no peers.
// tools: echo {text}, sleep {ms} (to force overlap). server/discover -> -32601 like the router.
import readline from 'node:readline';
const w = o => process.stdout.write(JSON.stringify(o) + '\n');
const tools = [
  {name: 'echo', description: 'echo text', inputSchema: {type: 'object', properties: {text: {type: 'string'}}}},
  {name: 'sleep', description: 'sleep ms then answer', inputSchema: {type: 'object', properties: {ms: {type: 'number'}}}},
];
readline.createInterface({input: process.stdin, crlfDelay: Infinity}).on('line', line => {
  let q; try { q = JSON.parse(line); } catch { return w({jsonrpc: '2.0', id: null, error: {code: -32700, message: 'invalid_json'}}); }
  const id = q.id ?? null, ok = result => w({jsonrpc: '2.0', id, result});
  if (q.method === 'initialize') return ok({protocolVersion: q.params?.protocolVersion || '2025-11-25', capabilities: {tools: {listChanged: true}}, serverInfo: {name: 'fake-mcp', version: '0.1'}});
  if (q.method?.startsWith('notifications/')) return;
  if (q.method === 'ping') return ok({});
  if (q.method === 'tools/list') return ok({tools});
  if (q.method !== 'tools/call') return w({jsonrpc: '2.0', id, error: {code: -32601, message: 'method_not_found'}});
  const a = q.params?.arguments || {};
  const res = text => ok({content: [{type: 'text', text}], isError: false});
  if (q.params?.name === 'sleep') return setTimeout(() => res(`slept ${a.ms}`), Math.min(+a.ms || 0, 30000));
  return res(String(a.text ?? ''));
});
