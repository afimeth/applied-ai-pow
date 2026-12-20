# REMEDIATION_LOG — 2026-12-19 (owner approval "apply changes fix those issues full permission", received mid-session)

One change at a time; every change had a backup, a check afterwards and a receipt in `receipts/`. Nothing was committed to git.

| # | When (UTC) | Node | Change | Verified result | Rollback |
|---|---|---|---|---|---|
| R1 | 21:16 | workstation, mini-node | `chmod 600` on tunnel-client.yaml + .bak-20261218-core (they hold the tunnel API key inline; were 0644) | sha256 unchanged; tunnel active; health 200 | `chmod 644` |
| R2 | 21:27 | gpu-node | n4-power-android-phone: drop-in `10-present.conf` (empties ExecStartPre; `ExecCondition=timeout 30 adb -s SERIAL0001 wait-for-usb-device`; TimeoutStartSec=90). `~/.local/bin/n4-android-phone-plug` line 9 starts the unit after the plug hook's `tcpip`+`sleep 4` (bak .bak-20261219) | was activating/start-pre 6h31m → now `inactive`, Result=exec-condition, NRestarts=0 after 65 s; no stray adb | `rm -r ~/.config/systemd/user/n4-power-android-phone.service.d`, restore plug .bak, daemon-reload, restart |
| R3 | 21:29 | workstation | n4-syscheck `REMOTE_TELEM_CMD`: `df -k /data` when `/data/app` exists, else `/` (n4_syscheck.rs:178; rebuilt with `rustc --edition 2021 -O`, same size) | telemetry --json: tv-box 100→53, android-phone 59, tabs 54; Linux unchanged; `check` 13/13 | restore `n4_syscheck.rs.bak-20261219` + `~/.local/bin/n4-syscheck.bak-20261219` |
| R4 | 21:30 | workstation | n4-modeld `n4-brain-warm.conf` → `.off-20261219` (contradicted owner's 12-17 ttl 900; ~7.5 GB VRAM warm load on every start) | daemon-reload; drop-in gone from DropInPaths; modeld still active; no restart | `mv` back + daemon-reload |
| R5 | 21:32 | workstation, mini-node, gpu-node, server-node | n4store `cmd_watch` hysteresis: a membership that drops a node must be seen on 2 consecutive runs; joins apply at once; A→B→A blips clear pending. workstation working copy keeps the owner's uncommitted diff; remote copies (a third variant) got only the anchored patch; `deploy.sh` NOT run | sandbox: drop-once no remount, drop-twice remount, blip none, join remount; live watch run Result=success on all 4, `~/n4` mounted on all 4 | `cp -p n4store.bak-20261219 n4store` on each node |
| R6 | 21:33 | mini-node | tunnel-client.yaml `mcp.stdio_send_initialized_notification: true`, restart new4-fabric-tunnel (idle 40 min before) | active, readyz 200, no WARN, 1 core child. Harness: YAML key on 0/60 rejected vs control without key 11/60; env form 0/160 vs 19/160 | restore `tunnel-client.yaml.bak-20261219-preshim` + restart |

## Reviewed, deliberately NOT changed
- workstation-SD-08 (standby tunnel unit "API key on cmdline"): refuted on recheck. The value is a `file:` reference.
- workstation-SD-03 (old workstation podman Prometheus/Grafana): `~/.local/bin/n4-eye` still reads `127.0.0.1:9090`. Retire it only after n4-eye points at server-node.
- workstation-SD-01 (n4-xindex BiDi down): the missing `--remote-debugging-port` was your 12-12 anti-Cloudflare decision. Option: make n4-xindex OCR-only.
- D1 server-node SSD 92 °C peak: physical airflow. Optional DiskWarm>60 °C rule (one Prometheus reload, server-node freeze rule).
- B3 adb server inside the unit's cgroup: optional `adb-server.service` (localhost `adb nodaemon server`; never `-a`).
- workstation-SD-04 heretic route to a deleted GGUF, workstation-SD-06 modeld relay hardcoded to mini-node's DHCP IP, workstation-SD-07 Remote Mouse on 0.0.0.0, D7 nvidia-cdi-refresh degraded state on server-node, G2 server-node journal flooded by an nvidia_rs "bringup note" printk (~1/s, 2.8-day retention), G4 obsolete Corpus prototype DBs: owner decisions; see AUDIT_BASELINE matrix.
- AE-2/G1: the new a new laptop (`mac-node`) has exec on workstation via n4ware seeds. Owner confirmed 2026-12-19: his own new machine, so this is expected. Fabric/monitoring wiring not decided.
