// Minimal stdio MCP client for benchmarking. No dependencies.
// Measures client-side wall time per request and captures the server's stderr
// JSON log lines (the fabric router logs {"event":"call",...,"ms":N} per routed call).
import {spawn} from 'node:child_process';
import readline from 'node:readline';

export class McpClient {
  constructor(cmd, args, {env = process.env, cwd} = {}) {
    this.cmd = cmd; this.args = args;
    this.t0 = performance.now();
    this.p = spawn(cmd, args, {env, cwd, stdio: ['pipe', 'pipe', 'pipe']});
    this.pending = new Map();
    this.next = 0;
    this.notifications = [];
    this.stderrEvents = [];      // parsed JSON stderr lines
    this.stderrOther = 0;        // count of non-JSON stderr lines
    this.exited = null;
    this.out = readline.createInterface({input: this.p.stdout});
    this.out.on('line', line => {
      const tRecv = performance.now();
      let m; try { m = JSON.parse(line); } catch { return; }
      if (m && m.id !== undefined && m.id !== null && this.pending.has(m.id)) {
        const k = this.pending.get(m.id); this.pending.delete(m.id); clearTimeout(k.timer);
        k.resolve({msg: m, rawBytes: Buffer.byteLength(line), tRecv});
      } else if (m && m.method) this.notifications.push({at: tRecv - this.t0, method: m.method});
    });
    readline.createInterface({input: this.p.stderr}).on('line', line => {
      try { const e = JSON.parse(line); e._t = performance.now(); this.stderrEvents.push(e); } catch { this.stderrOther++; }
    });
    this.p.on('exit', (code, signal) => {
      this.exited = {code, signal};
      for (const k of this.pending.values()) { clearTimeout(k.timer); k.reject(Object.assign(Error('server_exit'), {cls: 'server_exit'})); }
      this.pending.clear();
    });
    this.p.on('error', e => { this.exited = {error: e.code}; });
  }
  get pid() { return this.p.pid; }

  request(method, params, timeoutMs = 90000) {
    const id = ++this.next;
    const body = JSON.stringify({jsonrpc: '2.0', id, method, ...(params !== undefined ? {params} : {})}) + '\n';
    return new Promise((resolve, reject) => {
      const tSend = performance.now();
      const timer = setTimeout(() => { this.pending.delete(id); reject(Object.assign(Error('client_timeout'), {cls: 'client_timeout', ms: performance.now() - tSend})); }, timeoutMs);
      this.pending.set(id, {resolve: r => resolve({...r, tSend, reqBytes: Buffer.byteLength(body)}), reject, timer});
      this.p.stdin.write(body);
    });
  }
  notify(method, params) {
    this.p.stdin.write(JSON.stringify({jsonrpc: '2.0', method, ...(params !== undefined ? {params} : {})}) + '\n');
  }
  // Wait up to ms for a stderr 'call' event for this tool that arrived after `since`.
  async callEvent(tool, since, ms = 150) {
    const until = performance.now() + ms;
    for (;;) {
      const e = this.stderrEvents.find(x => x.event === 'call' && x.tool === tool && x._t >= since && !x._used);
      if (e) { e._used = true; return e; }
      if (performance.now() > until) return null;
      await new Promise(r => setTimeout(r, 5));
    }
  }
  async close(graceMs = 5000) {
    if (this.exited) return this.exited;
    try { this.p.stdin.end(); } catch {}
    const done = new Promise(r => this.p.once('exit', (code, signal) => r({code, signal})));
    const t = new Promise(r => setTimeout(() => r(null), graceMs));
    let res = await Promise.race([done, t]);
    if (!res) { this.p.kill('SIGTERM'); res = await Promise.race([done, new Promise(r => setTimeout(() => r({killed: true}), 3000))]); }
    return res;
  }
}
