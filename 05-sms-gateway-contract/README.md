# 05 · SMS gateway (contract first)

A way for an agent to send and read SMS through an Android phone without getting broad device access.

- **Phone:** a minimal app (`android/`) using `SmsManager`, with sent and delivery reports. Its API listens on `127.0.0.1` only.
- **Host:** a daemon (`gateway/`) reached over `adb forward`. It is controlled only through a 0600 unix socket and has no TCP listener.
- **Contract:** `CONTRACT.md` plus JSON schemas. Every message gets an id, a state machine and provenance.
- **Privacy:** a classifier (`Sensitive.java`) masks OTPs and similar content before an agent sees it. Test vectors are in `vectors/`.

**Status.** It is built and tested against a mock phone. It has **never carried a real SMS**: the test phone's SIM was not registered on the network, so the gateway reports `send_ready=false, reason=sim_not_registered`. Details are in [BUILD_REPORT.md](BUILD_REPORT.md). Design choices are in [DECISION.md](DECISION.md).

```sh
sh run-tests.sh     # 47 mock tests + 26 Java classifier vectors; needs python3, jsonschema, JDK
```
