# new4-sms report (2026-12-01)

## Build report

# new4-sms build report (`new4.sms/1`, 2026-12-01, workstation)

The SMS gateway is built and all 41 mock tests pass, but it can't carry real SMS yet. The Android-phone's SIM is still not registered on the network (voice out of service, emergency only), so `send_ready` and `receive_ready` are both false, with the reason `sim_not_registered`. No SMS was sent and no real inbound SMS arrived.

I couldn't write REPORT.md: the harness blocks subagents from writing report files, so the report is this message. The design docs, test receipt and live probe file are in the project folder.

## 1. Decision (as in DECISION.md)
- **Android-phone side:** a small custom app, `n4.sms`. It sends with Android's `SmsManager` and gets a sent report and a delivery report back for each message. It receives through the standard incoming-SMS broadcast. Its API listens on 127.0.0.1:8091 only.
- **workstation side:** a gateway service, `n4-smsd`, reaches the app through `adb forward tcp:18091 tcp:8091`. It is controlled only through a unix socket (mode 0600, same-user check) and has no TCP listener.
- **Agents** use it by running the `n4-sms` command through `new4_shell_exec` on workstation. No new Fabric tool was added.
- **Rejected:**
  - **httpSMS:** every send goes through Firebase, which needs a new Google account.
  - **SMSGate (kept as plan B):** its send API listens on every network interface, and it hands full message bodies to workstation before any OTP filtering.
  - **Termux:API:** no sent or delivery reports, and no incoming-SMS receiver.
  - **KDE Connect:** no receipts, and it copies whole conversations to every paired desktop.

## 2. Files in `/home/user/Projects/new4-sms`
A git repo is initialised there; nothing is committed.

| Path | What it is |
|---|---|
| `gateway/n4sms/common.py` | Ids, HMAC refs, the recipient/text binding, recipient policy (one Turkish mobile only; no short codes, premium numbers, lists or alphanumeric senders), single-segment check |
| `gateway/n4sms/classify.py` | OTP/sensitive classifier, Python copy of the phone one |
| `gateway/n4sms/store.py` | SQLite plus append-only `receipts.jsonl` / `events.jsonl`, metadata only |
| `gateway/n4sms/phone.py` | Phone client and adb wrapper. Each error is either a definite refusal or `unknown` |
| `gateway/n4sms/gateway.py` | The contract: status, intent, owner approval, submit (receipt written before any network call, one attempt, no retry), watching each send, reconcile, incoming messages with dedup and gap flags, restart recovery, kill switch, rate limits, `sms.json` feed |
| `gateway/n4sms/daemon.py`, `cli.py`, `gateway/bin/n4-smsd`, `gateway/bin/n4-sms` | Unix-socket daemon (request validation, terminal check on the caller) and the CLI |
| `android/` | `n4.sms` 1.0 app: `SmsService`, `Store`, `Receivers`, `Sensitive`, manifest, `build.sh` (same no-gradle toolchain as n4.eye) |
| `android/hosttest/SensitiveTest.java` | Runs the Java classifier against `vectors/classifier.json` on the PC |
| `mock/mock_phone.py` | Fake phone with fault injection; counts every attempt to hand a message to the radio ("radio call" below) |
| `tests/test_sms.py`, `run-tests.sh` | 41 tests plus the Java classifier test; receipt in `tests/RECEIPT-20261201-1128.txt` |
| `schemas/*.schema.json` | Status, outbound receipt, inbound event, `sms.json` feed |
| `systemd/n4-smsd.service` | Hardened user unit. Not enabled and not linked |
| `probes/LIVE-PROBE-20261201-1129.txt` | Capture of the live checks in section 3 |
| `CONTRACT.md` §9 | Where the build differs from the written contract |

Runtime files on workstation:
- `~/.config/new4/sms/` (0700): `token` and `hmac.key`, both 0600, plus `KILL` when the owner creates it. `hmac.key` is also copied to the phone, so outbound recipient refs and inbound sender refs can be matched without phone numbers.
- `~/.local/state/new4/sms/` (0700): `sms.db` (0600), `receipts.jsonl` (0600) and `sms.json` (0644, metadata only).

Where the build differs from CONTRACT.md (§9 lists all of them):
- **Status** has extra fields (`app.enabled`, `receiver_enabled`, `transport`) and extra reason codes (`phone_auth`, `app_disabled`, `receiver_disabled`).
- **Submit** also refuses a second send while one is in flight (`in_flight`), and a new send to a recipient whose earlier send is still unknown and unreconciled (`unreconciled_unknown`).
- **Sensitive inbound messages** are stored on the phone without their body or sender number at all.
- **`sms.json`** uses epoch-seconds numbers, matching the real `mail.json`, instead of ISO strings.
- **The phone service** can only be started by adb shell, so other apps on the phone can't start it.

## 3. Live checks on the real Android-phone (read-only)
| Check | Result |
|---|---|
| Device | PHONE-MODEL, Android 10 (SDK 29) |
| SIM | Present, `READY`, home network 28603 |
| Network | Voice out of service, emergency only, data over Wi-Fi only. **Not registered.** |
| n4.sms permissions | SEND_SMS, RECEIVE_SMS and READ_PHONE_STATE granted. The two SMS permissions are restricted on Android 10 and were allowed through by installing with `adb install -g`. |
| Listener | 127.0.0.1:8091 only |
| No or wrong token | 401 |
| Gateway status | reachable, service running, receiver enabled, battery-whitelisted; `send_ready:false`, `receive_ready:false`, `reasons:["sim_not_registered"]` |
| Waiting for new messages | A 3-second wait returned after 3.07 s; inbox empty |
| Kill switch level 1 (KILL file) | New intents refused with `kill_switch`; receipts log it turning on and off |
| Kill switch level 2 (stop service) | CLI reports `daemon_down`; the port forward is removed |
| Kill switch level 3 (disable app) | Status shows `unreachable` and `app_disabled`; re-enabled afterwards |
| Force-stop | A force-stopped app gets no incoming SMS. Restarting the service through adb brought it back, and the gateway does this on its own when the link drops. |
| Default SMS app | Still `com.android.mms` |
| Existing services | n4.eye's forward (18090) is intact. Termux, Shizuku, KDE Connect and n4.dash were not touched. |

## 4. Test results (mocks only)
`./run-tests.sh` passes 41 of 41 tests (about 46 s), and the Java classifier passes all 15 vectors. The full suite also passed three more times in a row.

| Area | What the tests show |
|---|---|
| Schema | Bad requests are refused. Every output validates against the schemas. Short codes, premium numbers, lists, alphanumeric and foreign numbers are refused, and so are texts that are multipart, empty or contain control characters. |
| Auth | A bad phone token fails the send with 0 radio calls. Approving without a terminal is refused, including over the real socket (the daemon checks the caller's stdin). A wrong last-4 or missing `yes` is refused. |
| Idempotency | The same operation id twice is a replay with 1 radio call. The same id on a different intent is `id_conflict`. A second id for the same intent is `intent_consumed`. The phone enforces the same rules on its own. |
| Binding | Changing the text after display, or the recipient after approval, is refused with 0 radio calls. Intents expire after 15 min, approvals after 10, and the stored text and number are wiped. |
| Unknown sends | A dropped connection after the radio call becomes `unknown`. Resubmitting returns `outcome_unknown`, and new sends to that number are blocked until the owner reconciles. Radio calls stay at 1. A drop before the radio call reconciles to "not sent". A timeout is `unknown`, a refusal is `failed`, and 120 s with no sent report becomes `unknown`. A late sent report is recorded but doesn't overwrite `unknown`. |
| Restart | A gateway crash mid-submit becomes `unknown` and is never resent. A gateway restart picks up the pending send and sees it as sent. A phone app restart marks pending sends `unknown`. State survives restarts. |
| Inbound | The old inbox is not replayed. Duplicate broadcasts are stored once. Missed messages are flagged as gaps. A disconnect mid-wait, then reconnect, delivers the message exactly once. A phone reinstall doesn't replay old messages. The follow stream is metadata only. |
| Privacy | The OTP sample is flagged sensitive: the gateway refuses to read it and the phone returns 403. A grep of every state file for the OTP text, the code, the numbers and the outbound text found nothing. Extra fields like `body` sent by the phone are dropped. |
| Limits and kill | 3 per hour and 10 per day are enforced exactly. 3 per day per recipient, one send at a time. A KILL file created between the receipt and the send fails the send with 0 radio calls. Kill levels 2 and 3 show up in status. |
| Status | The readiness matrix is correct, no phone number appears in status, and the feed holds at most 20 items. |

One bug turned up and is fixed: the database was used from several threads at once, which caused intermittent errors. All database access now runs under one lock.

## 5. Changes made to devices (all reversible)
- **Android-phone:**
  - Installed `n4.sms` 1.0 with the three permissions.
  - Wrote the token and key into its private storage.
  - Added it to the battery whitelist and set its standby bucket to active.
  - Its foreground service is running, with a low-priority "n4.sms" notification.
  - For the probes I disabled and re-enabled it once, and force-stopped and restarted it once.
  - No taps and no reboot.
- **workstation:**
  - Created the secret and state folders above.
  - Started the unit once as a test, then stopped and unlinked it.
  - The 18091 forward is removed.

## 6. Rollback
```
systemctl --user stop n4-smsd 2>/dev/null; rm -f ~/.config/systemd/user/n4-smsd.service; systemctl --user daemon-reload
adb -s SERIAL0001 forward --remove tcp:18091; adb -s 100.64.0.10:5555 forward --remove tcp:18091
adb -s SERIAL0001 shell dumpsys deviceidle whitelist -n4.sms
adb -s SERIAL0001 uninstall n4.sms
rm -rf ~/.local/state/new4/sms ~/.config/new4/sms
```
Partial stops:
- `n4-sms kill`
- stopping the unit
- `adb -s SERIAL0001 shell pm disable-user n4.sms` (undo with `pm enable n4.sms`, then `am start-foreground-service -n n4.sms/.SmsService`)

## 7. Owner-approved tests (not run)
**Prerequisites:**
- The line is active: `adb -s SERIAL0001 shell "dumpsys telephony.registry | grep -m1 -o 'mVoiceRegState=[^,]*'"` shows IN_SERVICE.
- server-node's `android-phone-notif-watch` excludes notifications from `com.android.mms`, `n4.sms` and KDE Connect SMS. Otherwise message bodies and OTP codes get written to `~/n4watch/android-phone-notifs.jsonl`.
- You have decided whether to keep the KDE Connect SMS plugin.

**Start the gateway:**
```
ln -sf ~/Projects/new4-sms/systemd/n4-smsd.service ~/.config/systemd/user/ && systemctl --user daemon-reload && systemctl --user start n4-smsd
alias n4-sms=~/Projects/new4-sms/gateway/bin/n4-sms
n4-sms status
```
Status should show `send_ready:true`, `receive_ready:true` and no reasons.

**Inbound test:**
1. In one terminal, run `n4-sms events --follow`.
2. From your own phone, send a plain text with no codes, e.g. "n4 inbound test 1", to the Android-phone's number.
3. Expect exactly one line: `sender_kind:mobile`, `sensitive:false`, no body.
4. In your own terminal, `n4-sms read <event_id>` shows the text.
5. `grep -r "inbound test" ~/.local/state/new4/sms` should print nothing.

**Outbound test.** One message, to your own number, text you approve; carrier charges may apply.
```
printf '%s' 'n4 outbound test 1' > /tmp/msg.txt
n4-sms intent --to +905XXXXXXXXX --text-file /tmp/msg.txt --reason "owner test"
n4-sms approve <intent_id>    # your terminal: type the last 4 digits, then yes
n4-sms submit <intent_id> --operation-id sms-test-20261201-01
n4-sms receipt sms-test-20261201-01    # accepted -> sent -> delivered (if the carrier sends a report)
```
- **If the receipt says `unknown`:** don't submit again; run `n4-sms reconcile <op_id>` in your terminal.
- **If it stays `accepted` for about 2 minutes:** check the phone screen for a ColorOS "allow this app to send SMS" prompt. The send will become `unknown` and is never retried.

## 8. Unresolved
1. **The SIM is not registered** (network 28603; only Turkcell is visible). This blocks every real test; the owner needs to check the line.
2. **Two existing paths already leak message bodies.** server-node's `android-phone-notif-watch` saves full notification text, and must be fixed before the SIM goes live. KDE Connect copies SMS conversations to four desktops; that's the owner's call.
3. **Approval is a procedural fence, not real separation.** Agents run as the same user as the owner, and could fake a terminal with `script -c`, which the terminal check would accept. Two stronger options for v2:
   - confirm each send on the phone screen, or
   - run the approver as a separate user.
4. **Only a real send can show** whether ColorOS asks for confirmation before a third-party app sends SMS, and whether the carrier sends delivery reports. Without reports, the state stays `sent`.
5. **After a phone reboot, ColorOS may stop the app from starting.** This wasn't tested because the phone must not be rebooted. If it happens, the gateway restarts the app through adb, but only while the gateway is running. Messages that arrive while the app is stopped stay in the normal Messages app and are not replayed.
6. **The tailnet adb fallback** (100.64.0.10:5555) is coded but untested; all probes went over USB.
7. **Status limits from Android's public API:** SMS over Wi-Fi is always reported as false, and emergency-only shows as `out_of_service`.
8. **The N4 Office SMS display** waits for the a separate UI task work; nothing in n4-office was touched.
9. **Fabric:** the `--operation-id` you give to `n4-sms submit` is separate from the Fabric operation_id on the `new4_shell_exec` call, and both must be unique.
10. **The gateway is in Python.** A later Rust version can use the mock phone and these 41 tests as the reference.

## Fix pass after adversarial review

I confirmed all 5 review findings and fixed them. The full suite passes: 47/47 Python tests and 26/26 Java classifier vectors. The reviewer's PoC is now refused and the mock radio records no send. No real SMS was sent and no phone screen was touched. REPORT.md was not written because the harness blocks subagents from writing report files, so the report content is below. CONTRACT.md and DECISION.md are updated.

Two things need the owner before any real send. The owner PIN is not set yet, so nothing can be approved. The SIM is still `out_of_service`.

## Fixes

1. **Blocker: an agent could fake the owner terminal and approve its own intent.**
   - **Verified:** in the old code `daemon.py` `peer_of()` was the only check, and an agent passes it with `pty.openpty()`.
   - **Fix:** the decision now lives on the phone. `approve` needs an owner PIN, checked inside the n4.sms app against a PBKDF2 verifier (stored as a hash only, in the app's private storage). After 5 wrong tries it locks for 15 min, doubling up to 24 h, and every refusal gets a receipt.
   - The TTY check, last-4-digits and "yes" remain, but only to catch mistakes.
   - `read` (message bodies) and `unkill` also need the PIN.
   - The PIN is read with getpass and passed straight through to the phone. It is never stored or logged on workstation.

2. **Blocker: the phone API sent anything for a token holder.**
   - **Verified:** `/v1/send` checked only the bearer token and a generic number pattern.
   - **Fix:** the phone now enforces the whole policy itself, so going around the gateway gains nothing:
     - one single-use approval per message, bound to the intent, the recipient and the exact text, expiring after at most 15 min;
     - Turkish mobile numbers only (`^\+905\d{9}$`);
     - 1 send in flight, 3 per hour, 10 per day, 3 per day to the same recipient;
     - the kill flag.
   - Body reads are now POST with the PIN, and the old GET route is gone.
   - The token alone can still read status and metadata and turn the kill switch on. It cannot send, read a body or turn the kill switch off.

3. **Major: delivery reports were never recorded.**
   - **Verified:** both PendingIntents used `FLAG_IMMUTABLE`, so Android dropped the report data the phone attaches to them.
   - **Fix:** both are now mutable. The delivery intent is no longer one-shot, because a "still trying" report can arrive before the final one. A regression test guards this.

4. **Major: the kill switch wasn't outside the agent.**
   - **Verified:** any process could delete the KILL file, and the phone ignored it.
   - **Fix:** `n4-sms kill` now sets a kill flag on the phone and writes the file.
     - If the phone is offline, the file is pushed to it on the next contact (only ever in the "on" direction).
     - Only `unkill` with the PIN clears the phone flag; deleting the file does nothing.
   - The switch that is really outside every agent is the owner turning off or revoking adb on the phone, or removing the SIM. This is documented as level 4.

5. **Major: letter-and-digit one-time codes were missed.**
   - **Verified:** all 4 of the reviewer's examples were classed non-sensitive.
   - **Fix:** clear auth words (şifre, doğrulama, verification, tek kullanımlık, OTP and similar) now flag a message on their own. Weaker words flag it together with a digit, letter-and-digit or ALL-CAPS code. Non-mobile senders are flagged when the message has a digit or letter-and-digit code.
   - The Python and Java versions match, and the shared test vectors went from 15 to 26.

I also fixed a missed "link up" receipt after reconnect, which was making one test flaky.

## Phone deployment (allowed by the task)
- I updated n4.sms to 2.0 in place with `adb install -r`. It is not debuggable, so `run-as` no longer works. The SMS permissions and the token survived the update, and the app database upgraded in place.
- APK sha256: `f317eba43efb4533b15721bd4ed8992de83d4140f95d08ce54a01f4c72831edf`.
- A new first-time setup route (`/v1/provision`) sets the token only when none exists. It answers `409` now.

## Read-only live probe (`probes/LIVE-PROBE-20261201-1144.txt`)
- **Phone state:** the app listens on `127.0.0.1:8091` only. SIM is READY but `out_of_service`.
- **Status:** `owner.pin_set: false`, `send_ready: false`, `receive_ready: false`, reasons `[sim_not_registered, owner_pin_unset]`.
- **Token-only calls:** a body read without PIN is refused, the old GET body route is gone, and approve returns `403 no_pin`.
- No `/v1/send` call was made to the real phone.

## Test receipt (`tests/RECEIPT-20261201-1143.txt`)
- 47 Python tests OK, including 6 new ones in `TestReview`. 26 Java vectors pass.
- The reviewer PoC now gets `schema: missing field: pin` and `radio_calls: []`.
- An updated version of the PoC is a test. A fake terminal with an empty PIN or 3 guessed PINs gets `owner_auth`, `submit` gets `not_authorized`, and `unkill` gets `owner_auth`.

## Owner steps, in order
1. **Set the PIN now**, from your own terminal: `systemctl --user start n4-smsd`, then `~/Projects/new4-sms/gateway/bin/n4-sms set-pin`.
   - The first set is trust-on-first-use. Until it is done, anyone holding the token could set it first.
   - If it answers `owner_auth`, treat that as tampering: run `adb shell pm clear n4.sms`, provision the token again, and set the PIN again.
2. Get the SIM line registered.
3. Run the real inbound test, then the outbound test with your approved recipient, text and carrier charge. The commands are in CONTRACT.md §8; `approve` now asks for the PIN.

## Rollback
```
systemctl --user disable --now n4-smsd
adb -s SERIAL0001 forward --remove tcp:18091
adb -s SERIAL0001 shell dumpsys deviceidle whitelist -n4.sms
adb -s SERIAL0001 uninstall n4.sms
rm -rf ~/.local/state/new4/sms ~/.config/new4/sms
```
2.0 can't be downgraded in place to the old debuggable 1.0. Rollback means uninstalling.

## Unresolved
- **An agent with raw adb can still reach SMS** whatever we build. It could clear the app's data (wiping the PIN), reinstall a modified APK signed with the debug key on workstation, call `service call isms`, or drive the GUI. n4-sms only makes this visible: PIN set time, last update time, the debuggable flag and `owner_pin_unset`. The only real boundary is adb itself.
- **The PIN has two smaller exposures:**
  - a modified `n4-sms` CLI could capture it;
  - it travels unencrypted over the loopback adb forward.
- **Delivery reports** are fixed in code but not proven on the radio until the approved send.
- **Message bodies already leave the phone through other paths:** KDE Connect SMS sync and server-node `android-phone-notif-watch` still copy bodies off it. This predates n4-sms, and the decision is yours.
- **N4 Office** reads the SMS feed only after the a separate UI task work.

Files are in /home/user/Projects/new4-sms:
- android/src/n4/sms/Owner.java (new)
- android/src/n4/sms/SmsService.java
- android/src/n4/sms/Store.java
- android/src/n4/sms/Sensitive.java
- android/AndroidManifest.xml
- android/n4sms.apk
- gateway/n4sms/gateway.py
- gateway/n4sms/daemon.py
- gateway/n4sms/cli.py
- gateway/n4sms/phone.py
- gateway/n4sms/classify.py
- mock/mock_phone.py
- tests/test_sms.py
- vectors/classifier.json
- schemas/status.schema.json
- schemas/outbound-receipt.schema.json
- CONTRACT.md
- DECISION.md
- tests/RECEIPT-20261201-1143.txt
- probes/LIVE-PROBE-20261201-1144.txt