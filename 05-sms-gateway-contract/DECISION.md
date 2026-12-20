# new4-sms: implementation decision

Status: DECIDED 2026-12-01, BUILT 2026-12-01, REVISED 2026-12-01 after a review that found two blockers. Contract: CONTRACT.md (`new4.sms/1`).
n4.sms **2.0** is installed on the Android-phone (not debuggable; reversible; rollback below). The n4-smsd unit exists but is not enabled.
**The owner PIN is not set yet**, so nothing can be approved until the owner runs `n4-sms set-pin` (see REPORT.md).

## Blocker that comes first

The Android-phone cannot carry SMS today. On PHONE-MODEL (it runs **Android 10 / SDK 29**, not Android 9), the SIM is
`LOADED` (Pttcell 286-03, sub 1, default for SMS), but the phone is **not registered** on the
network: `NOT_REG_SEARCHING` and `availableServices=[EMERGENCY]`. It sees only Turkcell 286-01 on WCDMA.
SMS over Wi-Fi is not available either (`carrier_wfc_ims_available_bool=false`).
So send-ready and receive-ready are both false whatever we build.
The owner needs to check that the line is active. That has to happen before any real transport test.

## Chosen transport: thin custom APK `n4.sms` with a gateway on workstation

- **Android-phone, app `n4.sms`:** about 400 lines of Java, built with the existing n4.eye toolchain
  (`~/new4-eye/build.sh`: javac, d8, aapt2, apksigner; no gradle).
  - It sends with `SmsManager.sendTextMessage` and both a sentIntent and a deliveryIntent.
  - It receives through a manifest receiver for `SMS_RECEIVED`. This broadcast is exempt from the
    implicit-broadcast limits, so the receiver wakes a killed process.
  - It runs a foreground service with an HTTP server bound to **127.0.0.1:8091 only**.
  - It requests only SEND_SMS, RECEIVE_SMS and READ_PHONE_STATE.
  - The OTP/sensitive classifier runs **on the device**. Message bodies stay on the phone unless the owner reads one from an interactive TTY.
- **workstation, service `n4-smsd`** (user unit): reaches the app through `adb forward tcp:18091 tcp:8091`.
  This is the same pattern n4.eye uses with 18090. The forward runs over USB serial SERIAL0001, or over tailnet adb as a fallback.
  - The service holds the intents, the approvals, the idempotency store, the rate limits, the kill switch, the receipts and the office feed.
  - Its control surface is the `n4-sms` CLI on a unix socket. It opens no TCP port.
  - Fabric agents reach it with `new4_shell_exec` on workstation, so v1 gets the fabric's operation_id and receipts without adding a new Fabric tool.
- **mini-node:** not used in v1. The phone is cabled to workstation. A mini-node standby can follow the fabric hub pattern later.

Why this option:
1. **Nothing new on the network.** The API is bound to the loopback address and reached only through adb.
   adb is already open, so the attack surface doesn't grow. There's no LAN listener, no webhook, no FCM and no account.
2. **The receipt contract can be met exactly.** sentIntent and deliveryIntent give `sent`, `failed` and `delivered`.
   The app stores the op_id **before** it calls SmsManager, so a repeated op_id can never send twice.
3. **Privacy is enforced on the device.** OTP and sensitive messages are flagged before anything leaves the phone. workstation only pulls metadata.
4. **There's already a template.** n4.eye is a working precedent for building, signing, forwarding and running under ColorOS.
   That makes it cheaper than taking on a third-party app with a wide feature set.

## Rejected options

| Option | Why rejected |
|---|---|
| **httpSMS** (NdoleStudio, AGPL-3.0) | Every send goes through Firebase Cloud Messaging. Self-hosting needs a Firebase project, SMTP, Cloudflare Turnstile, and docker with an API, web UI, CockroachDB/Postgres and a cache. That means a new cloud account plus a redundant platform. Fails the local-first rule. |
| **SMSGate** (capcom6, SERVER_NODE_KEEP-2.0, v1.79.3), local mode | The closest reuse and the **plan B**. Rejected for v1 because (a) Ktor binds `0.0.0.0:8080`: a send API on the home LAN behind plain-HTTP Basic Auth, with no root on the phone to firewall it; (b) `/inbox` and the webhooks hand full bodies to the host, so OTP redaction would happen after the body has already left the phone; (c) the surface is larger than we need (webhooks with 14 retries, settings, logs, cloud mode, FCM compiled in). If building n4.sms stalls, n4-smsd can switch to an SMSGate adapter. The contract doesn't depend on the transport, and SMSGate's 202, Processed, Sent, Delivered and Failed map onto our states. |
| **Termux:API** (`termux-sms-send/list`) | `sendMultipartTextMessage(..., null, null)` has no sent or delivery intents, so `sent`, `failed` and `unknown` can't be told apart. It has no RECEIVE_SMS, so inbound would mean polling. Recipients are comma-separated, so it can do bulk sends. Its transport also depends on Termux sshd, which ColorOS kills (it was down during Scan A). It is still fine for ad-hoc read-only telephony probes. |
| **KDE Connect sms plugin** (already granted SMS permissions) | It sends without any status receipt. It syncs whole conversations, bodies included, to every paired desktop, which goes against the metadata-only default. There's no op_id or idempotency. Not used as a transport. |
| GUI macro on com.android.mms | Fragile. Needs screen taps. Excluded by the handoff. |

## Risks and mitigations

1. **The SIM isn't registered.** This blocks every real test. The owner needs to check the line.
2. **ColorOS background killing** (athena, oppoguardelf). Mitigations: a foreground service;
   `dumpsys deviceidle whitelist +n4.sms` and `am set-standby-bucket n4.sms active` (both reversible); the
   manifest receiver wakes a dead process for inbound SMS. Not yet confirmed: whether ColorOS "auto-launch" blocks the receiver after a force-stop. Probe this after install.
3. **Android 10 hard-restricted SMS permissions.** `adb install` whitelists restricted permissions by default.
   If it doesn't, use `pm install` without `--restrict-permissions` and then `pm grant`. Verify with `dumpsys package n4.sms`.
4. **Bodies are already leaking through existing paths (pre-existing, fix before the SIM goes live).**
   - server-node `android-phone-notif-watch.service` writes every Android-phone notification title and text to `~/n4watch/android-phone-notifs.jsonl` and passes it to `hooks.d`. It needs an app exclusion for `com.android.mms`, `n4.sms` and `org.kde.kdeconnect_tp` SMS notifications.
   - KDE Connect sms sync sends conversations to workstation, mini-node, server-node and gpu-node. The owner decides whether to turn off the sms plugin.
   - Contacts (phone numbers) are already synced to workstation through kpeoplevcard.
5. **Approval vs agents (fixed in 2.0).** In 1.0 the fence was an interactive-TTY check on workstation. The review broke it with `pty.openpty()`, and also found that the bearer token, which agents can read, could send straight to the phone.
   In 2.0 the authority moved to the phone:
   - an owner PIN verifier, single-use approvals bound to the exact message, the send policy, rate limits and the kill flag all live in the non-debuggable app's private storage;
   - the token alone can no longer send, read bodies or unkill.

   **Residual risk, stated plainly:** an agent with raw adb is root-equivalent for SMS whatever we build. With adb it could:
   - `pm clear n4.sms`, which wipes the PIN, after which the agent could set its own through TOFU;
   - reinstall a modified APK signed with the debug key on workstation;
   - call `service call isms` from the shell;
   - or drive the GUI.

   n4-sms can't fence that. It makes such a move deliberate and visible: `pin_set_at`, `last_update_epoch`, `debuggable`, the `owner_pin_unset` reason, and a set-pin that fails for the owner.
   The only boundary outside every agent is adb itself (CONTRACT §4 level 4).
   Neither does the PIN protect against an agent that replaces the `n4-sms` CLI code to capture it. The owner should run the CLI from a checkout agents don't edit, or check `git status`.
6. **adb on :5555 listens on every interface** (this predates n4-sms). n4-sms doesn't make it worse, but anyone with adb access has full SMS power.
7. **Delivery reports depend on the carrier.** Without one, the state stays `sent`, and that is reported as is.

## Rollback

```
systemctl --user disable --now n4-smsd
adb -s SERIAL0001 forward --remove tcp:18091
adb -s SERIAL0001 shell dumpsys deviceidle whitelist -n4.sms
adb -s SERIAL0001 uninstall n4.sms                      # 2.0 cannot be downgraded in place to 1.0 (debuggable); uninstall + reinstall
rm -rf ~/.local/state/new4/sms ~/.config/new4/sms     # optional: receipts are metadata only
```
Existing phone services (n4.dash, n4.eye with forward 18090, Termux, Shizuku, KDE Connect, com.android.mms as the default SMS app) are not touched. n4.sms never asks for the SMS default-app role.

## Unresolved

- Whether the SIM line is active (owner).
- KDE Connect sms plugin: keep it or turn it off (owner).
- notif-watch exclusion on server-node. This is a small change and should land before the SIM goes live.
- ColorOS auto-launch and force-stop behaviour for the receiver: probe after install.
- The test recipient for the first owner-approved outbound SMS (the owner's own number), and whether he accepts the carrier charge.
- Office consumption of `sms.json`. Deferred until a separate UI task is done.
