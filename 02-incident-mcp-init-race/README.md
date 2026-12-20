# 02 · Incident: MCP `-32002` init race

**Symptom.** In a batch of 5 parallel tool calls from a hosted chat connector, 2 failed with `409 / -32002 "MCP server is not initialized"`. Running them one at a time worked.

**Cause.** The third-party tunnel client holds *one* MCP lifecycle state per shared stdio child, not one per session. The connector runs `initialize → initialized → call` for every call. With 2 or more calls in flight, one session's call can land in another session's init gap, and the tunnel rejects it locally. The call never reached my server or any device, so retrying is safe.

**How I showed it.** See [INCIDENT_MCP.md](INCIDENT_MCP.md), rows E1–E10:
- the error string is present in the client binary and absent from my code;
- journal forensics over 427 handshakes: both failed sessions completed their handshake but no call was forwarded;
- a local harness with a stub child reproduced the byte-identical error;
- randomized timing: 0/20, 4/40, 15/100 rejected at concurrency 1/2/5.

**Fix.** A tunnel option makes the tunnel send `initialized` itself. Result: 0/20, 0/40, 0/100. The stub saw exactly 160 / 160 / 160 messages, so no duplicate execution, and latency was unchanged. It was applied with a backup and a one-line rollback ([REMEDIATION_LOG.md](REMEDIATION_LOG.md)). Before/after checks are in [REGRESSION_REPORT.md](REGRESSION_REPORT.md).

**Side finding.** The tunnel config files held an API key at mode 0644. They are now 0600.

**Not done.** A production re-run of the original 5-call batch. I could not drive that connector myself, so the fix is proven in the harness and has not been re-observed in production yet.

`harness/` is the repro (Python, standard library).
