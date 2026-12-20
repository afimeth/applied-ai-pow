// Fake fabric-router for delegate tests. argv: <config path>.
// tools/call returns the config path and content it was started with;
// new4_android_input exits mid-call (request delivered, then peer lost).
import fs from 'node:fs';
import readline from 'node:readline';
const cfgPath = process.argv[2];
const rl = readline.createInterface({input: process.stdin});
const out = o => process.stdout.write(JSON.stringify(o) + '\n');
rl.on('line', line => {
  let q; try { q = JSON.parse(line); } catch { return; }
  if (q.method === 'initialize') return out({jsonrpc: '2.0', id: q.id, result: {protocolVersion: '2025-11-25', capabilities: {}}});
  if (q.method === 'tools/call') {
    if (q.params?.name === 'new4_android_input') process.exit(9);
    const text = JSON.stringify({config_path: cfgPath, config: fs.readFileSync(cfgPath, 'utf8')});
    return out({jsonrpc: '2.0', id: q.id, result: {content: [{type: 'text', text}], isError: false}});
  }
});
