#!/usr/bin/env node
// stdio-tee: transparent wrapper that records every newline-delimited frame
// between an MCP host (stdin/stdout) and the wrapped stdio server.
// usage: stdio-tee.mjs <logfile.jsonl> <cmd> [args...]
// Log rows: {t_ms, dir:"in"|"out"|"err"|"meta", line}. Arguments of tools/call
// are kept as-is: only use it with test traffic (never with secrets).
import {spawn} from 'node:child_process';
import fs from 'node:fs';
import readline from 'node:readline';
const [logFile, cmd, ...args] = process.argv.slice(2);
if (!logFile || !cmd) { process.stderr.write('usage: stdio-tee.mjs <log.jsonl> <cmd> [args...]\n'); process.exit(2); }
const log = fs.createWriteStream(logFile, {flags: 'a'});
const t0 = performance.now();
const rec = (dir, line) => log.write(JSON.stringify({t_ms: +(performance.now() - t0).toFixed(3), dir, line}) + '\n');
rec('meta', JSON.stringify({event: 'tee_start', pid: process.pid, cmd, args, at: new Date().toISOString()}));
const child = spawn(cmd, args, {stdio: ['pipe', 'pipe', 'pipe']});
readline.createInterface({input: process.stdin, crlfDelay: Infinity}).on('line', l => { rec('in', l); child.stdin.write(l + '\n'); });
process.stdin.on('end', () => { rec('meta', JSON.stringify({event: 'stdin_eof'})); child.stdin.end(); });
readline.createInterface({input: child.stdout, crlfDelay: Infinity}).on('line', l => { rec('out', l); process.stdout.write(l + '\n'); });
readline.createInterface({input: child.stderr, crlfDelay: Infinity}).on('line', l => { rec('err', l.slice(0, 400)); process.stderr.write(l + '\n'); });
child.on('exit', (code, signal) => { rec('meta', JSON.stringify({event: 'child_exit', code, signal})); log.end(() => process.exit(code ?? 1)); });
for (const s of ['SIGTERM', 'SIGINT', 'SIGHUP']) process.on(s, () => { rec('meta', JSON.stringify({event: 'signal', s})); child.kill(s); });
