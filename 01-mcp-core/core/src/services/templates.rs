//! Fixed command templates for gateway-backed service reads and the gated
//! `new4_act` / model-compute writes.
//!
//! Every command the service tools can send to a gateway's `new4_shell_exec`
//! is one variant here. Arguments are validated by the caller (enum, integer
//! range or anchored pattern) and are still inserted single-quoted by
//! `sh_quote`, so no argument text reaches bash unquoted. Templates are bash
//! (the gateway runs `/bin/bash -c` with the captured login env).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    User,
    System,
}

impl Scope {
    fn flag(self) -> &'static str {
        match self {
            Scope::User => " --user",
            Scope::System => "",
        }
    }
}

/// What the netconsole template does with `[UFW BLOCK]` lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ufw {
    /// One buffer: the last `keep` lines of any kind (detail:full).
    All = 0,
    /// Drop and count them (`#ufw_hidden=N`); last `keep` other lines.
    Hide = 1,
    /// Two buffers, the last `keep` UFW and the last `keep` other lines,
    /// merged in log order: a caller grep (run in core) sees both kinds
    /// without the UFW flood pushing kernel lines out of the window.
    Split = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Topic {
    Alerts,
    Sentinel,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tpl {
    /// All n4*/new4* units, then `--- restarts`: Id/NRestarts/state-change
    /// time (unix seconds) of the failed/activating/auto-restart services and
    /// the node's `now` (crash-loop and stuck-start evidence). Wall clock on
    /// both sides: /proc/uptime counts suspended time and systemd's
    /// *Monotonic stamps do not, so their difference grew by every suspend.
    UnitList { scope: Scope },
    UnitShow { scope: Scope, unit: String },
    Journal { scope: Scope, unit: String, lines: u32 },
    MediaState,
    Smart_tv,
    Hib,
    Routes { task: Option<String> },
    AgentInv,
    PoolStatus,
    Syscheck,
    Telemetry,
    Bootcheck { lines: u32 },
    Netconsole { scan: u32, keep: u32, ufw: Ufw },
    Membus,
    Xindex,
    IosPool,
    Ntfy { topic: Topic, minutes: u32 },
    SentinelState { lines: u32 },
    StoreStatus,
    StoreLs { path: String },
    StoreWhere { path: String },
    ColdLs { path: Option<String> },
    Frozen { lines: u32 },
    DigestList { n: u32 },
    DigestRead { id: String, max_chars: u32 },
    FetchedList { n: u32 },
    FetchedRead { id: String, max_chars: u32 },
    // ---- precondition reads (auto ro- operation_id)
    /// now / last `wake=` line of runs.log / engine (`timeout`) children in the unit cgroup.
    SentinelIdle,
    /// modeld `/v1/models` on loopback (inference fallback when the node's modeld is not reachable directly).
    ModeldModels { port: u16 },
    // ---- writes (caller's operation_id passed through)
    /// Restart one user unit, only if systemd has it loaded on that node.
    UnitRestart { unit: String },
    /// ntfy publish to a fixed topic; body base64 (never on the command line as text).
    NtfyPublish { topic: PubTopic, title: String, priority: u8, body_b64: String },
    SilenceCreate { body_b64: String },
    SilenceExpire { id: String },
    ModeldUnload { port: u16, body_b64: String },
    /// modeld OpenAI-compatible POST on loopback (path is a fixed enum).
    ModeldPost { port: u16, path: InferPath, body_b64: String, max_s: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PubTopic {
    Alerts,
    SentinelIn,
}

impl PubTopic {
    pub fn name(self) -> &'static str {
        match self {
            PubTopic::Alerts => "n4-alerts",
            PubTopic::SentinelIn => "n4-sentinel-in",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InferPath {
    Chat,
    Embed,
    Rerank,
}

impl InferPath {
    pub fn path(self) -> &'static str {
        match self {
            InferPath::Chat => "/v1/chat/completions",
            InferPath::Embed => "/v1/embeddings",
            InferPath::Rerank => "/v1/rerank",
        }
    }
}

/// Standard base64 (RFC 4648, padded). Its alphabet has no shell metacharacters.
pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let b = [c[0], *c.get(1).unwrap_or(&0), *c.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

fn b64_pipe(b64: &str) -> String {
    format!("printf %s {} | base64 -d | ", sh_quote(b64))
}

/// Dependency gate for `systemctl --user restart "$u"` (after the LoadState
/// check). Forward deps that a restart STARTS (Requires, Requisite, BindsTo,
/// Upholds) must be n4*/new4* units or targets/sockets/slices/mounts, and never
/// a shutdown/exit unit or a denied unit; units that a restart also restarts
/// or stops (ConsistsOf = reverse PartOf, BoundBy = reverse BindsTo) must be
/// n4*/new4* and not denied. Exit 4 `unsafe_dependency:<unit>` otherwise.
pub const UNIT_DEP_GATE: &str = "set -f; for d in $(LC_ALL=C systemctl --user show -p Requires,Requisite,BindsTo,Upholds --value \"$u\"); do case \"$d\" in exit.target|poweroff.target|reboot.target|halt.target|kexec.target|shutdown.target|systemd-exit.service|systemd-poweroff.service|systemd-reboot.service|systemd-halt.service|systemd-kexec.service) echo \"unsafe_dependency:$d\"; exit 4;; new4-realmdoor*|*tunnel*|*cloudflared*|*watchdog*|n4-glide*|n4ware*|n4-membus*|n4-power*|n4-netconsole*) echo \"unsafe_dependency:$d\"; exit 4;; n4*|new4*|*.target|*.socket|*.slice|*.mount) ;; *) echo \"unsafe_dependency:$d\"; exit 4;; esac; done; for d in $(LC_ALL=C systemctl --user show -p ConsistsOf,BoundBy --value \"$u\"); do case \"$d\" in new4-realmdoor*|*tunnel*|*cloudflared*|*watchdog*|n4-glide*|n4ware*|n4-membus*|n4-power*|n4-netconsole*) echo \"unsafe_dependency:$d\"; exit 4;; n4*|new4*) ;; *) echo \"unsafe_dependency:$d\"; exit 4;; esac; done; set +f; ";

/// Fleet-wide 1/min gate for an ntfy topic, run on the publishing node
/// (server_node for every core on every host): flock-serialized, last send in
/// `~/.local/state/new4/act-rate-<topic>`. Exit 75 `rate_limited:<s>` when the
/// topic was used less than 60 s ago (nothing published). Opens a `{` group
/// that the template closes with `; } 9>>"$d/act-rate.lock"`.
pub fn rate_gate(topic: &str) -> String {
    format!(
        "d=\"$HOME/.local/state/new4\"; mkdir -p \"$d\" || exit 75; {{ flock -w 5 9 || {{ echo rate_lock_busy; exit 75; }}; f=\"$d/act-rate-{t}\"; n=$(date +%s); l=$(cat \"$f\" 2>/dev/null); case \"$l\" in ''|*[!0-9]*) l=0;; esac; [ $((n - l)) -ge 60 ] || {{ echo \"rate_limited:$((l + 60 - n))\"; exit 75; }}; echo \"$n\" > \"$f\"; ",
        t = topic
    )
}

const JSON_POST: &str = "-H 'content-type: application/json' --data-binary @-";

/// POSIX single quoting: 'it'\''s'.
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

const UNIT_PROPS: &str =
    "LoadState,ActiveState,SubState,UnitFileState,ActiveEnterTimestamp,NRestarts,MainPID,MemoryCurrent,Result,ExecMainStatus";

impl Tpl {
    pub fn render(&self) -> String {
        match self {
            Tpl::UnitList { scope } => format!(
                "export LC_ALL=C; systemctl{s} list-units --all --no-legend --plain --no-pager --type=service,timer,socket 'n4*' 'new4*' || exit $?; echo '--- restarts'; systemctl{s} list-units --all --no-legend --plain --no-pager --type=service 'n4*' 'new4*' --state=failed,activating,deactivating,reloading,auto-restart | awk '{{print $1}}' | xargs -r systemctl{s} show -p Id,NRestarts,StateChangeTimestamp --timestamp=unix --no-pager; echo \"now=$(date +%s)\"; true",
                s = scope.flag()
            ),
            Tpl::UnitShow { scope, unit } => format!(
                "LC_ALL=C systemctl{} show {} --no-pager -p {}",
                scope.flag(),
                sh_quote(unit),
                UNIT_PROPS
            ),
            Tpl::Journal { scope, unit, lines } => format!(
                "LC_ALL=C journalctl{} -u {} -n {} --no-pager -o short-iso",
                scope.flag(),
                sh_quote(unit),
                lines
            ),
            Tpl::MediaState => "curl -fsS -m3 http://127.0.0.1:18746/state".into(),
            Tpl::Smart_tv => "LC_ALL=C timeout 8 n4tv status".into(),
            Tpl::Hib => "LC_ALL=C timeout 20 n4-hib status".into(),
            Tpl::Routes { task } => match task {
                Some(t) => format!("LC_ALL=C timeout 10 rustctl routes {}", sh_quote(t)),
                None => "LC_ALL=C timeout 10 rustctl routes".into(),
            },
            Tpl::AgentInv => "LC_ALL=C timeout 20 n4agent inv".into(),
            Tpl::PoolStatus => "LC_ALL=C timeout 40 n4-pool status".into(),
            Tpl::Syscheck => "LC_ALL=C timeout 40 n4-syscheck check --json --once --mute".into(),
            Tpl::Telemetry => "LC_ALL=C timeout 40 n4-syscheck telemetry --json".into(),
            Tpl::Bootcheck { lines } => format!("tail -n {} ~/.local/state/n4-bootcheck/last.txt", lines),
            // UFW BLOCK lines are handled per `ufw` on the node (no caller text
            // involved): dropped and counted, kept in their own buffer, or
            // mixed in. Prints the kept lines in log order, then
            // `#ufw_hidden=N` and `#scanned=<lines read>`. A caller grep is
            // applied in core on redacted text.
            Tpl::Netconsole { scan, keep, ufw } => format!(
                "tail -n {} ~/.local/state/new4/netconsole/gpu_node.log | awk -v k={} -v h={} 'h == 1 && /\\[UFW BLOCK\\]/ {{u++; next}} h == 2 && /\\[UFW BLOCK\\]/ {{un[d % k] = NR; ub[d++ % k] = $0; next}} {{n[c % k] = NR; b[c++ % k] = $0}} END {{i = c > k ? c - k : 0; j = d > k ? d - k : 0; while (i < c || j < d) {{if (j >= d || (i < c && n[i % k] < un[j % k])) print b[i++ % k]; else print ub[j++ % k]}} print \"#ufw_hidden=\" u+0; print \"#scanned=\" NR}}'",
                scan,
                keep,
                *ufw as u8
            ),
            Tpl::Membus => "cat /proc/swaps; echo '---'; grep -v '^#' /etc/n4-membus/sources 2>/dev/null".into(),
            Tpl::Xindex => "LC_ALL=C timeout 10 n4-xindex status".into(),
            Tpl::IosPool => "curl -fsS -m3 -H 'x-n4-pool: 1' http://127.0.0.1:8921/state".into(),
            Tpl::Ntfy { topic, minutes } => format!(
                "curl -fsS -m5 {}",
                sh_quote(&format!(
                    "http://127.0.0.1:2586/{}/json?poll=1&since={}m",
                    match topic {
                        Topic::Alerts => "n4-alerts",
                        Topic::Sentinel => "n4-sentinel",
                    },
                    minutes
                ))
            ),
            Tpl::SentinelState { lines } => format!(
                "cd ~/n4-sentinel && head -c 6000 state.md; echo; echo '--- journal'; tail -n {} journal.md; echo '--- runs'; tail -n 5 runs.log",
                lines
            ),
            Tpl::StoreStatus => "timeout 20 n4store status".into(),
            Tpl::StoreLs { path } => format!("timeout 15 n4store ls {}", sh_quote(path)),
            Tpl::StoreWhere { path } => format!("timeout 15 n4store where {}", sh_quote(path)),
            // n4cold's own ssh has no ConnectTimeout: probe the ps4cold hop
            // first so a dead path answers in ~6 s with exit 69 (unreachable)
            // instead of n4cold's 20 s timeout.
            Tpl::ColdLs { path } => format!(
                "timeout 7 ssh -o ConnectTimeout=5 -o BatchMode=yes ps4cold true >/dev/null 2>&1 || {{ echo 'ps4cold: ssh connect/banner failed within 7 s'; exit 69; }}; timeout 20 n4cold ls{}",
                path.as_ref().map(|p| format!(" {}", sh_quote(p))).unwrap_or_default()
            ),
            Tpl::Frozen { lines } => format!("tail -n {} ~/.local/state/n4-freeze.log", lines),
            // `cd &&` so a missing directory fails the command (a pipeline's
            // status is head's, which would turn it into an empty list).
            Tpl::DigestList { n } => format!("cd ~/.local/share/n4-xindex/digests && ls -1t | head -n {}", n),
            // Exit 44 = no such id (core maps it to not_found without a path).
            Tpl::DigestRead { id, max_chars } => format!(
                "cd ~/.local/share/n4-xindex/digests && {{ [ -f {q} ] || exit 44; }} && head -c {} {q}",
                max_chars,
                q = sh_quote(id)
            ),
            Tpl::FetchedList { n } => format!("cd ~/n4fetch && ls -1t | head -n {}", n),
            Tpl::FetchedRead { id, max_chars } => format!(
                "cd ~/n4fetch && {{ [ -f {q}/result.md ] || exit 44; }} && head -c {} {q}/result.md",
                max_chars,
                q = sh_quote(id)
            ),
            Tpl::SentinelIdle => concat!(
                "cd ~/n4-sentinel && echo \"now=$(date +%s)\"; ",
                "l=$(grep -P '\\twake=' runs.log 2>/dev/null | tail -n 1 | cut -f1); ",
                "echo \"last_wake=$([ -n \"$l\" ] && date -d \"$l\" +%s)\"; ",
                "cg=$(systemctl --user show -p ControlGroup --value n4-sentinel.service); ",
                "echo \"engines=$(cat \"/sys/fs/cgroup$cg/cgroup.procs\" 2>/dev/null | xargs -r ps -o comm= -p 2>/dev/null | grep -cx timeout)\""
            )
            .into(),
            Tpl::ModeldModels { port } => format!("curl -fsS -m5 http://127.0.0.1:{}/v1/models", port),
            Tpl::UnitRestart { unit } => format!(
                "u={}; s=$(LC_ALL=C systemctl --user show -p LoadState --value \"$u\"); [ \"$s\" = loaded ] || {{ echo \"unit_not_loaded:$s\"; exit 3; }}; {}systemctl --user restart \"$u\" || exit $?; sleep 1; LC_ALL=C systemctl --user show \"$u\" --no-pager -p ActiveState,SubState,NRestarts,ActiveEnterTimestamp",
                sh_quote(unit),
                UNIT_DEP_GATE
            ),
            Tpl::NtfyPublish { topic, title, priority, body_b64 } => format!(
                "{}{}curl -fsS -m5 -H {} -H 'Tags: robot' -H 'Priority: {}' --data-binary @- http://127.0.0.1:2586/{}; }} 9>>\"$d/act-rate.lock\"",
                rate_gate(topic.name()),
                b64_pipe(body_b64),
                sh_quote(&format!("Title: {}", title)),
                priority,
                topic.name()
            ),
            Tpl::SilenceCreate { body_b64 } => format!(
                "{}curl -fsS -m5 {} http://127.0.0.1:9093/api/v2/silences",
                b64_pipe(body_b64),
                JSON_POST
            ),
            Tpl::SilenceExpire { id } => format!("curl -fsS -m5 -X DELETE {}", sh_quote(&format!("http://127.0.0.1:9093/api/v2/silence/{}", id))),
            Tpl::ModeldUnload { port, body_b64 } => format!(
                "{}curl -fsS -m15 {} http://127.0.0.1:{}/unload",
                b64_pipe(body_b64),
                JSON_POST,
                port
            ),
            Tpl::ModeldPost { port, path, body_b64, max_s } => format!(
                "{}curl -fsS -m{} {} http://127.0.0.1:{}{}",
                b64_pipe(body_b64),
                max_s,
                JSON_POST,
                port,
                path.path()
            ),
        }
    }

    /// Seconds of the command's own `timeout N` (the one that fires first
    /// when the command hangs), if it has one. Exit 124 with no gateway
    /// timeout means this inner limit fired, not the gateway budget.
    pub fn inner_timeout_s(&self) -> Option<u32> {
        let r = self.render();
        let i = r.rfind("timeout ")?;
        r[i + 8..].split(' ').next()?.parse().ok()
    }

    /// Success cache (ms) for slow, slow-changing reads; 0 = never cached.
    /// The result carries `cache:{age_ms,ttl_ms}` when it was served from it.
    pub fn cache_ttl_ms(&self) -> u64 {
        match self {
            Tpl::AgentInv => 600_000,
            Tpl::StoreStatus => 120_000,
            Tpl::Routes { .. } => 60_000,
            Tpl::Syscheck => 20_000,
            Tpl::Telemetry | Tpl::PoolStatus => 15_000,
            _ => 0,
        }
    }

    /// Failure cache (ms) for reads whose failure is slow (a hang that ends
    /// in an inner timeout, or an unreachable hop): a repeat answers at once
    /// with `from_cache:true` instead of paying the wait again.
    pub fn fail_ttl_ms(&self) -> u64 {
        match self {
            Tpl::Smart_tv | Tpl::ColdLs { .. } => 60_000,
            _ => 0,
        }
    }

    /// Gateway timeout (ms); the gateway caps new4_shell_exec at 60000.
    pub fn timeout_ms(&self) -> u64 {
        match self {
            Tpl::PoolStatus | Tpl::Syscheck | Tpl::Telemetry => 45_000,
            Tpl::StoreStatus | Tpl::AgentInv | Tpl::Hib => 25_000,
            Tpl::ColdLs { .. } => 32_000,
            Tpl::StoreLs { .. } | Tpl::StoreWhere { .. } | Tpl::Routes { .. } | Tpl::Smart_tv | Tpl::Xindex | Tpl::ModeldUnload { .. } => 20_000,
            Tpl::UnitRestart { .. } => 45_000,
            Tpl::ModeldPost { max_s, .. } => (*max_s as u64 * 1000 + 3_000).min(60_000),
            _ => 10_000,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_hostile_inputs() {
        assert_eq!(sh_quote("a'b"), "'a'\\''b'");
        assert_eq!(sh_quote("$(id);`x`\n"), "'$(id);`x`\n'");
        assert_eq!(sh_quote(""), "''");
    }

    #[test]
    fn golden_templates() {
        let u = |s: &str| s.to_string();
        let cases: Vec<(Tpl, &str)> = vec![
            (Tpl::UnitList { scope: Scope::User },
             "export LC_ALL=C; systemctl --user list-units --all --no-legend --plain --no-pager --type=service,timer,socket 'n4*' 'new4*' || exit $?; echo '--- restarts'; systemctl --user list-units --all --no-legend --plain --no-pager --type=service 'n4*' 'new4*' --state=failed,activating,deactivating,reloading,auto-restart | awk '{print $1}' | xargs -r systemctl --user show -p Id,NRestarts,StateChangeTimestamp --timestamp=unix --no-pager; echo \"now=$(date +%s)\"; true"),
            (Tpl::UnitList { scope: Scope::System },
             "export LC_ALL=C; systemctl list-units --all --no-legend --plain --no-pager --type=service,timer,socket 'n4*' 'new4*' || exit $?; echo '--- restarts'; systemctl list-units --all --no-legend --plain --no-pager --type=service 'n4*' 'new4*' --state=failed,activating,deactivating,reloading,auto-restart | awk '{print $1}' | xargs -r systemctl show -p Id,NRestarts,StateChangeTimestamp --timestamp=unix --no-pager; echo \"now=$(date +%s)\"; true"),
            (Tpl::UnitShow { scope: Scope::User, unit: u("n4-modeld") },
             "LC_ALL=C systemctl --user show 'n4-modeld' --no-pager -p LoadState,ActiveState,SubState,UnitFileState,ActiveEnterTimestamp,NRestarts,MainPID,MemoryCurrent,Result,ExecMainStatus"),
            (Tpl::Journal { scope: Scope::System, unit: u("n4-power@workstation.service"), lines: 200 },
             "LC_ALL=C journalctl -u 'n4-power@workstation.service' -n 200 --no-pager -o short-iso"),
            (Tpl::Routes { task: Some(u("ocr")) }, "LC_ALL=C timeout 10 rustctl routes 'ocr'"),
            (Tpl::Routes { task: None }, "LC_ALL=C timeout 10 rustctl routes"),
            (Tpl::Ntfy { topic: Topic::Sentinel, minutes: 240 },
             "curl -fsS -m5 'http://127.0.0.1:2586/n4-sentinel/json?poll=1&since=240m'"),
            (Tpl::ColdLs { path: Some(u("models/x.gguf")) }, "timeout 7 ssh -o ConnectTimeout=5 -o BatchMode=yes ps4cold true >/dev/null 2>&1 || { echo 'ps4cold: ssh connect/banner failed within 7 s'; exit 69; }; timeout 20 n4cold ls 'models/x.gguf'"),
            (Tpl::ColdLs { path: None }, "timeout 7 ssh -o ConnectTimeout=5 -o BatchMode=yes ps4cold true >/dev/null 2>&1 || { echo 'ps4cold: ssh connect/banner failed within 7 s'; exit 69; }; timeout 20 n4cold ls"),
            (Tpl::StoreLs { path: u("a b/c") }, "timeout 15 n4store ls 'a b/c'"),
            (Tpl::DigestRead { id: u("20261218-14.md"), max_chars: 4000 },
             "cd ~/.local/share/n4-xindex/digests && { [ -f '20261218-14.md' ] || exit 44; } && head -c 4000 '20261218-14.md'"),
            (Tpl::FetchedRead { id: u("20261202-071900-x"), max_chars: 100 },
             "cd ~/n4fetch && { [ -f '20261202-071900-x'/result.md ] || exit 44; } && head -c 100 '20261202-071900-x'/result.md"),
            (Tpl::Syscheck, "LC_ALL=C timeout 40 n4-syscheck check --json --once --mute"),
            (Tpl::Netconsole { scan: 20000, keep: 40, ufw: Ufw::Hide },
             "tail -n 20000 ~/.local/state/new4/netconsole/gpu_node.log | awk -v k=40 -v h=1 'h == 1 && /\\[UFW BLOCK\\]/ {u++; next} h == 2 && /\\[UFW BLOCK\\]/ {un[d % k] = NR; ub[d++ % k] = $0; next} {n[c % k] = NR; b[c++ % k] = $0} END {i = c > k ? c - k : 0; j = d > k ? d - k : 0; while (i < c || j < d) {if (j >= d || (i < c && n[i % k] < un[j % k])) print b[i++ % k]; else print ub[j++ % k]} print \"#ufw_hidden=\" u+0; print \"#scanned=\" NR}'"),
            (Tpl::IosPool, "curl -fsS -m3 -H 'x-n4-pool: 1' http://127.0.0.1:8921/state"),
            (Tpl::StoreStatus, "timeout 20 n4store status"),
            (Tpl::StoreWhere { path: u("hot/models/x.gguf") }, "timeout 15 n4store where 'hot/models/x.gguf'"),
            (Tpl::SentinelState { lines: 30 },
             "cd ~/n4-sentinel && head -c 6000 state.md; echo; echo '--- journal'; tail -n 30 journal.md; echo '--- runs'; tail -n 5 runs.log"),
            (Tpl::Membus, "cat /proc/swaps; echo '---'; grep -v '^#' /etc/n4-membus/sources 2>/dev/null"),
            (Tpl::Telemetry, "LC_ALL=C timeout 40 n4-syscheck telemetry --json"),
            (Tpl::AgentInv, "LC_ALL=C timeout 20 n4agent inv"),
            (Tpl::PoolStatus, "LC_ALL=C timeout 40 n4-pool status"),
            (Tpl::Smart_tv, "LC_ALL=C timeout 8 n4tv status"),
            (Tpl::MediaState, "curl -fsS -m3 http://127.0.0.1:18746/state"),
            (Tpl::Xindex, "LC_ALL=C timeout 10 n4-xindex status"),
            (Tpl::Bootcheck { lines: 60 }, "tail -n 60 ~/.local/state/n4-bootcheck/last.txt"),
            (Tpl::Frozen { lines: 30 }, "tail -n 30 ~/.local/state/n4-freeze.log"),
            (Tpl::DigestList { n: 10 }, "cd ~/.local/share/n4-xindex/digests && ls -1t | head -n 10"),
            (Tpl::FetchedList { n: 5 }, "cd ~/n4fetch && ls -1t | head -n 5"),
            (Tpl::Hib, "LC_ALL=C timeout 20 n4-hib status"),
            (Tpl::Ntfy { topic: Topic::Alerts, minutes: 60 },
             "curl -fsS -m5 'http://127.0.0.1:2586/n4-alerts/json?poll=1&since=60m'"),
        ];
        for (t, want) in cases {
            assert_eq!(t.render(), want);
            assert!(t.timeout_ms() <= 60_000);
        }
    }

    #[test]
    fn base64_matches_rfc4648() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64("'$(id)\n".as_bytes()), "JyQoaWQpCg==");
    }

    #[test]
    fn golden_write_templates() {
        let unit_golden = format!("u='n4-worker'; s=$(LC_ALL=C systemctl --user show -p LoadState --value \"$u\"); [ \"$s\" = loaded ] || {{ echo \"unit_not_loaded:$s\"; exit 3; }}; {}systemctl --user restart \"$u\" || exit $?; sleep 1; LC_ALL=C systemctl --user show \"$u\" --no-pager -p ActiveState,SubState,NRestarts,ActiveEnterTimestamp", UNIT_DEP_GATE);
        let alerts_golden = format!("{}printf %s 'aGk=' | base64 -d | curl -fsS -m5 -H 'Title: agent:x@workstation' -H 'Tags: robot' -H 'Priority: 3' --data-binary @- http://127.0.0.1:2586/n4-alerts; }} 9>>\"$d/act-rate.lock\"", rate_gate("n4-alerts"));
        let sentinel_golden = format!("{}printf %s 'aGk=' | base64 -d | curl -fsS -m5 -H 'Title: it'\\''s' -H 'Tags: robot' -H 'Priority: 2' --data-binary @- http://127.0.0.1:2586/n4-sentinel-in; }} 9>>\"$d/act-rate.lock\"", rate_gate("n4-sentinel-in"));
        let cases: Vec<(Tpl, &str)> = vec![
            (Tpl::UnitRestart { unit: "n4-worker".into() },
             &unit_golden),
            (Tpl::NtfyPublish { topic: PubTopic::Alerts, title: "agent:x@workstation".into(), priority: 3, body_b64: "aGk=".into() },
             &alerts_golden),
            (Tpl::NtfyPublish { topic: PubTopic::SentinelIn, title: "it's".into(), priority: 2, body_b64: "aGk=".into() },
             &sentinel_golden),
            (Tpl::SilenceCreate { body_b64: "e30=".into() },
             "printf %s 'e30=' | base64 -d | curl -fsS -m5 -H 'content-type: application/json' --data-binary @- http://127.0.0.1:9093/api/v2/silences"),
            (Tpl::SilenceExpire { id: "0b1c2d3e-0000-4000-8000-0123456789ab".into() },
             "curl -fsS -m5 -X DELETE 'http://127.0.0.1:9093/api/v2/silence/0b1c2d3e-0000-4000-8000-0123456789ab'"),
            (Tpl::ModeldUnload { port: 8795, body_b64: "e30=".into() },
             "printf %s 'e30=' | base64 -d | curl -fsS -m15 -H 'content-type: application/json' --data-binary @- http://127.0.0.1:8795/unload"),
            (Tpl::ModeldPost { port: 8795, path: InferPath::Chat, body_b64: "e30=".into(), max_s: 55 },
             "printf %s 'e30=' | base64 -d | curl -fsS -m55 -H 'content-type: application/json' --data-binary @- http://127.0.0.1:8795/v1/chat/completions"),
            (Tpl::ModeldModels { port: 8795 }, "curl -fsS -m5 http://127.0.0.1:8795/v1/models"),
        ];
        for (t, want) in cases {
            assert_eq!(t.render(), want);
            assert!(t.timeout_ms() <= 60_000);
        }
        let idle = Tpl::SentinelIdle.render();
        assert!(idle.starts_with("cd ~/n4-sentinel && ") && idle.contains("grep -P '\\twake=' runs.log") && idle.contains("grep -cx timeout"), "{}", idle);
    }

    #[test]
    fn hostile_arg_stays_inside_quotes() {
        // Even if validation were bypassed, the argument is one quoted word.
        let t = Tpl::StoreWhere { path: "x'; rm -rf ~; echo '".into() };
        assert_eq!(t.render(), "timeout 15 n4store where 'x'\\''; rm -rf ~; echo '\\'''");
    }
}
