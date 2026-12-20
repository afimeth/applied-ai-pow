# new4.sms/1: SMS capability contract

Version `new4.sms/1`, 2026-12-01. Transport: the Android-phone app `n4.sms`. Control plane: `n4-smsd` on workstation (see DECISION.md).
This contract follows the New4 gateway conventions as they are actually implemented in
`~/.local/share/new4/gateway/src/native-commander.mjs`:
- operation_id matches `^[a-zA-Z0-9._-]{8,100}$`.
- The fingerprint is a sha256 of the arguments.
- An intent receipt is written first, then a result receipt.
- Reusing an id with different arguments returns `id_conflict`.
- An intent with no result returns `outcome_unknown`, which means inspect it, never retry.
- A replay is flagged `replayed:true`.

**Trust boundary (2.0, after the 2026-12-01 review).** Everything on workstation runs as uid `dnd`, which is also the uid every agent uses
(`new4_shell_exec`, Claude Code Bash). Nothing on workstation can be an authority: a TTY check can be faked with a pty, and any file
there can be read or deleted. The authority therefore lives **on the phone**, inside the non-debuggable app `n4.sms`
(app-private storage, `allowBackup=false`, so `run-as` and `adb backup` can't read it):
- the **owner PIN** (stored only as a PBKDF2-SHA256 verifier, 120k iterations, with a lockout);
- **single-use approvals**, each bound to exactly (intent_id, recipient, sha256(text));
- the **send policy**: TR mobile only, 1 in flight, 3/h, 10/day, 3/day per recipient;
- the **kill flag**.

The bearer token, which workstation keeps in a file that agents can read, buys only status, metadata, op polling and kill-ON.
It can't send, read a body or turn the kill switch off.

**AUTHORIZED != VERIFIED.** Authorization is the owner's consent to one exact message.
Verification is evidence from the phone (sentIntent or deliveryIntent). The two are kept in separate fields and are never merged.

## 1. Status: `n4-sms status --json`

```json
{
  "v": "new4.sms/1", "generated_at": "ISO-8601",
  "reachable": true,
  "app": {"installed": true, "version": "1.0", "service_running": true, "idle_whitelisted": true},
  "sim": {"present": true, "state": "LOADED", "home_mccmnc": "28603",
          "registration": "in_service|out_of_service|emergency_only|searching",
          "sms_over_ims": false},
  "permissions": {"send_sms": true, "receive_sms": true, "read_phone_state": true},
  "kill_switch": false,
  "rate_budget": {"hour_left": 3, "day_left": 10},
  "send_ready": false,
  "receive_ready": false,
  "reasons": ["sim_not_registered"]
}
```
- `send_ready` requires all of: reachable, app service running, sim present, registration `in_service` (or `sms_over_ims`), send_sms granted, no kill switch, and rate budget left.
- `receive_ready` requires all of: reachable, the receiver enabled, receive_sms granted, and registration `in_service` (or IMS).
- `reasons` is a list of fixed codes: `unreachable`, `app_missing`, `service_down`, `no_sim`, `sim_not_registered`, `perm_send_sms`, `perm_receive_sms`, `kill_switch`, `rate_limited`, `owner_pin_unset`, `owner_locked`, `app_debuggable` (tamper hint).
- `owner: {pin_set, locked_until_epoch, failures}` comes from the phone. `send_ready` also requires `pin_set: true`.
- Status is read-only. Phone numbers never appear in it.

## 2. Outbound lifecycle

The flow is intent, then owner authorization, then submit, then receipt. Each step is a separate call.

### 2.1 Intent: `n4-sms intent --to <E.164> --text-file <path> --reason <text>`
- Exactly **one** recipient. It must be a full E.164 mobile number with at least 10 national digits; Turkish mobiles are `+905xxxxxxxxx`.
- Refused: short codes, alphanumeric senders, numbers with premium or special-rate prefixes (TR `+90 900`, `+90 444`, `+90 850`), and lists.
- The text must fit in **one segment**: 160 GSM-7 characters or 70 UCS-2 characters. Multipart is refused in v1.
- The service returns `intent_id`, which is a 128-bit random value encoded in base32.
- It binds `binding = sha256(intent_id ‖ recipient ‖ text)`.
- Intent states: `drafted`, then one of `authorized`, `expired` (no approval within 15 min) or `cancelled`.

### 2.2 Owner authorization: `n4-sms approve <intent_id>`
- The CLI shows the recipient, the full text and the segment count. The owner types the **last 4 digits of the recipient**, `yes`, and then the **owner PIN** (read with getpass, never echoed, never stored or logged on workstation).
- The TTY check, last4 and `yes` are **UX guards only**: they stop mistakes, not an agent.
- **The security check is the PIN, and it is verified on the phone.** The gateway sends `POST /v1/approve {intent_id, to, text_sha256, pin, ttl_s}`. The phone checks the PIN against its verifier and stores a **single-use approval** keyed by `sha256(intent_id ‖ to ‖ text_sha256)`, which expires after 10 min (15 min at most).
- `/v1/send` refuses with 403 `not_approved:missing|used|expired` unless exactly that approval exists and is unused. Changing the recipient or a single character of the text gives a different key.
- A wrong PIN returns `owner_auth`. After 5 wrong PINs the PIN is locked (`owner_locked`) for 15 min, and the lock doubles with each further failure up to 24 h. Every refusal writes an `owner_auth` receipt with no PIN in it.
- On success the gateway records `authorized_by:"owner-pin"` (checked by the phone), plus `at` and `binding`.
- Setting the PIN: `n4-sms set-pin`. The first set is trust-on-first-use. After that, a change needs the old PIN. The minimum length is 6, and a passphrase is better.

### 2.3 Submit: `n4-sms submit <intent_id> --operation-id <op_id>`
- `fingerprint = sha256({intent_id, binding})`.
- Rules for the same `op_id`:
  - Same fingerprint with a result: return that result with `replayed:true`.
  - Different fingerprint: `id_conflict`.
  - An intent receipt with no result: `outcome_unknown`. **No resend.**
- An intent can be submitted at most once. A second `op_id` for the same intent is refused with `intent_consumed`.
- The gateway writes its intent receipt, then calls `POST /v1/send {op_id, intent_id, to, text, delivery_report:true}` on the phone. The phone consumes the matching approval and persists the op in one locked step.
- The phone app stores `op_id` in its own SQLite **before** it calls `SmsManager`. A duplicate `op_id` on the phone returns the stored state and never sends again. Idempotency is therefore enforced in two layers.

### 2.4 Receipt states: `n4-sms receipt <op_id>`

| state | meaning | evidence |
|---|---|---|
| `accepted` | The phone took the op and `sendTextMessage` returned without throwing | phone ack |
| `sent` | sentIntent `RESULT_OK` | phone, **VERIFIED: sent** |
| `failed` | sentIntent error, or a refusal before sending. `error` is one of `generic_failure`, `no_service`, `radio_off`, `null_pdu`, `limit_exceeded`, `kill_switch`, `refused` | phone or gateway |
| `delivered` | deliveryIntent status complete | carrier report, **VERIFIED: delivered** |
| `delivery_failed` | deliveryIntent reports a permanent failure | carrier report |
| `unknown` | Submit timed out or the transport dropped before the phone acked, or the state stayed `accepted` with no sentIntent for 120 s, or the app restarted mid-send | none |

- `sent`, `failed`, `delivery_failed` and `unknown` are terminal for automation. `sent` can still move to `delivered`.
- **Never retry `unknown`.** Only the owner may run `n4-sms reconcile <op_id>`. It reads the phone's own op table and, if needed, the sent box metadata (`content://sms` with `type=2` and `date` in the window, `_id` and `date` only, no body). It then records `reconciled_to` while keeping the original `unknown` row. Sending again needs a **new intent and a new approval**.

Receipt row, appended to `~/.local/state/new4/sms/receipts.jsonl`, metadata only:
```json
{"v":"new4.sms/1","kind":"outbound","operation_id":"…","intent_id":"…","state":"sent",
 "at":"ISO","recipient_ref":"hmac:3f9a1c…","recipient_hint":"+90•••••••12",
 "text_ref":"hmac:…","segments":1,"encoding":"gsm7",
 "authorized":{"by":"owner-tty","at":"ISO","binding":"sha256:…"},
 "verified":{"sent_at":"ISO","delivered_at":null,"source":"android-phone/n4.sms sentIntent"},
 "error":null,"transport":{"device":"PHONE-MODEL","serial":"SERIAL0001","sub_id":1}}
```
`*_ref` values are HMAC-SHA256 under a local key (`~/.config/new4/sms/hmac.key`, mode 0600). A plain hash is not used, because a short message is guessable from its hash. No body and no full number appear anywhere in the logs.

## 3. Inbound events

- On the phone, a manifest receiver handles `android.provider.Telephony.SMS_RECEIVED`. It assembles the PDUs, classifies the message (§5), and appends to a ring buffer: at most 500 events or 7 days, in the app's private storage.
- `event_id = hmac(device_key, sub_id ‖ originating_address ‖ smsc_timestamp ‖ body)`. A duplicate broadcast produces the same event_id and is dropped on the phone. The gateway applies `UNIQUE(event_id)` as a second check.
- Transport: the gateway long-polls `GET /v1/inbox?after=<seq>&wait=60`. The call is event-driven, not an interval loop. `seq` is monotonic on the phone. After a disconnect or a gateway restart, the gateway resumes from the last stored `seq`. Gaps are reported as `gap:true`.
- Event shape, kept in gateway SQLite and in `events.jsonl`:
```json
{"v":"new4.sms/1","kind":"inbound","event_id":"…","seq":42,
 "received_at":"ISO (device clock)","smsc_at":"ISO","seen_at":"ISO (gateway)",
 "sender_ref":"hmac:…","sender_kind":"mobile|alpha|shortcode",
 "segments":1,"sensitive":true,"body_on_device":true,
 "provenance":{"device":"PHONE-MODEL","serial":"SERIAL0001","sub_id":1,"app":"n4.sms 1.0"}}
```
- Subscription: `n4-sms events --follow --json` prints metadata only, as JSONL. Agents may consume it.
- Reading a body: `n4-sms read <event_id>` asks for the owner PIN. It fetches `POST /v1/inbox/<event_id>/body {pin}` and prints to the terminal. The token alone reads no body. The body is **never persisted** on workstation. The command is **refused when `sensitive:true`**; the owner reads those on the phone.
- On first start, the gateway sets its cursor to the current `seq`, so the old inbox is **not replayed**.
- Inbound never triggers outbound. There is no auto-reply code path.

## 4. Limits and the kill switch

- Rate limits are enforced at the gateway **and, independently, on the phone**, with the same numbers. Going around the gateway gains nothing:
  - at most 1 outbound send in flight;
  - **3 per hour, 10 per day**;
  - at most 3 sends per day to the same recipient.
- The phone also enforces the recipient rule itself: `^\+905\d{9}$` only. That excludes foreign numbers, premium and special-rate numbers, and short codes.
- No bulk sends, no premium numbers or short codes, no unsolicited sends. Every send needs an owner-approved intent.
- **Kill switch.** Anyone may turn it ON. Only the owner PIN turns it OFF.
  - Level 1, the phone flag (authoritative): `n4-sms kill` writes `~/.config/new4/sms/KILL` **and** sets the flag on the phone (`POST /v1/kill`, token only).
    - If the phone is unreachable, the file is pushed to the phone on the next contact. The push only ever turns the flag on.
    - While the flag is on, the phone refuses every `/v1/send` with 403 `kill_switch`, whoever calls it.
    - `n4-sms unkill` needs the owner PIN (`POST /v1/unkill {pin}`). Deleting the KILL file does **not** resume sending.
    - Inbound metadata keeps flowing while killed.
  - Level 2: `systemctl --user stop n4-smsd`, plus `adb forward --remove tcp:18091`.
  - Level 3, on the phone: `adb shell pm disable-user n4.sms` (undo with `pm enable n4.sms`).
  - Level 4, really outside every agent: the owner, on the phone itself, turns off USB/wireless debugging or revokes the adb authorizations, or removes the SIM. Agents reach the phone only through adb. With adb gone, nothing an agent does can reach SMS.
- Every kill-state change is logged.

## 5. Privacy and OTP rules

- The default is metadata only. Canonical logs, agent feeds, the office feed and Fabric receipts contain no body, no full number and no contact name.
- The sensitive classifier runs **on the phone**, before the event is stored. It is conservative on purpose: a false positive only keeps a body on the phone. An event is `sensitive:true` if any of these hold:
  - it contains a **strong** word on its own (TR and EN): `şifre`, `parola`, `password`, `passcode`, `OTP`, `doğrulama`, `verification`, `tek kullanımlık`, `tek seferlik`, `one-time`, `2FA`, `authenticat…`;
  - it contains a **weak** word (`kod`, `code`, `verify`, `onay`, `PIN`, `güvenlik`, `giriş`, `login`, `guard`, `token`, `key`) together with a code-like token. A code-like token is one of: a 4 to 8 digit run; a 4 to 10 character run that mixes letters and digits (`X7K9QF`, `5TK9P`); or a 4 to 10 letter ALL-CAPS run;
  - the sender kind is alphanumeric or a short code and the message has a digit token or a mixed letter-and-digit token;
  - it contains a URL together with a bank, payment or "login/giriş" keyword.
- Sensitive bodies are never sent off the phone, not even to the owner's `read` command.
- Agents and LLMs get only event metadata: never bodies, never `read` output.
- n4-sms registers no webhooks and no cloud forwarding.
- Retention: on the phone, 500 events or 7 days. On workstation, 90 days of metadata, after which it is pruned. The HMAC key never leaves workstation or the phone.
- Permissions are least-privilege: SEND_SMS, RECEIVE_SMS and READ_PHONE_STATE only. Not requested: READ_SMS (except for owner-run reconcile, which goes through the adb shell provider), READ_CONTACTS, MMS and WAP push, and the default SMS app role.
- Network: the app listens on 127.0.0.1 only and the gateway on a unix socket only. Neither ADB nor the SMS API is ever published or tunnelled.

## 6. Phone API (internal, loopback only, `Authorization: Bearer <token>`)

| method | path | notes |
|---|---|---|
| GET | `/v1/health` | version, uptime, service state |
| GET | `/v1/status` | the SIM, registration and permission fields of §1 |
| POST | `/v1/send` | `{op_id,to,text,delivery_report}`. Returns 202 `accepted`, 200 with the stored state for a repeated op with the same fingerprint, or 409 `id_conflict` |
| GET | `/v1/send/{op_id}` | state, error, timestamps |
| GET | `/v1/inbox?after&wait&limit≤50` | metadata events |
| POST | `/v1/inbox/{event_id}/body` | `{pin}`: **owner PIN**. 403 `sensitive`, `owner_auth`, `owner_locked` or `no_pin` |
| POST | `/v1/approve` | `{intent_id,to,text_sha256,pin,ttl_s≤900}`: **owner PIN**. Creates one single-use approval |
| POST | `/v1/owner/pin` | `{pin, old_pin?}`. The first set is TOFU; after that `old_pin` is required |
| POST | `/v1/kill` | token only. Sets the phone kill flag |
| POST | `/v1/unkill` | `{pin}`: **owner PIN** |
| POST | `/v1/provision` | **no auth**, `{token, refkey}` as 64-hex each. Accepted only while no token exists (fresh install or `pm clear`); otherwise 409 |

`/v1/send` returns 403 `not_approved:*` or `kill_switch`, 400 `refused` for anything that is not `+905xxxxxxxxx`, and 429 `rate_limited` or `in_flight`.

The app is **not debuggable** (2.0). The token is provisioned once through `/v1/provision` over the adb forward, and workstation keeps its copy in `~/.config/new4/sms/token`.

## 7. Office feed: `~/.local/state/new4/sms/sms.json` (not consumed yet)

This is the same envelope as `mail.json`, with metadata only and no from, snippet or subject:
```json
{"v":1,"source":"android-phone-sms","generated_at":"ISO","reachable":true,"receive_ready":false,
 "items":[{"id":"<event_id[:16]>","seen_at":"ISO","when":"ISO","kind":"sms",
           "sender_kind":"mobile","sensitive":false}]}
```
- At most 20 items, newest first. Only events seen after the gateway's first start, so there's no inbox replay.
- The file is written atomically.
- The office (a distinct SMS telegram, separate from mail) wires it up later. That waits until a separate UI task is done.

## 8. Required tests (mocks, before any real SMS)

These run against a mock phone server that implements §6 with fault injection:
- schema validation;
- bad or missing token;
- id_conflict, replay, and outcome_unknown on an intent without a result;
- a second submit of a consumed intent;
- approve without a TTY, which must be refused;
- an expired intent;
- refusals for short codes, premium numbers, lists and multipart text;
- duplicate inbound broadcasts, giving one event;
- a `seq` gap;
- disconnect and reconnect mid-long-poll;
- a gateway restart with an in-flight op, which must become `unknown` with no resend;
- a phone restart with the op in `accepted`, which must become `unknown`;
- the kill switch at each level;
- the rate-limit boundaries;
- an OTP sample marked sensitive, whose body is refused and absent from every log (grep the logs for the body and the full number to prove it).

Real tests only after the SIM registers. The real outbound test runs only with the owner's approval of the exact recipient and text, and of the possible carrier charge:
```
n4-sms status --json                         # send_ready must be true
n4-sms intent --to +90XXXXXXXXXX --text-file msg.txt --reason "owner test"
n4-sms approve <intent_id>                   # owner, on a TTY
n4-sms submit <intent_id> --operation-id sms-test-20261201-01
n4-sms receipt sms-test-20261201-01
```
The real inbound test is a message the owner sends from his own number. Then `n4-sms events --follow --json` should show exactly one event with no body.

## 9. v1 implementation notes (2026-12-01, as built)

These are the places where the build refines or deviates from §1 to §8. Code wins where the two differ.
- **Status** adds `app.enabled`, `receiver_enabled` and `transport`. Extra reason codes: `phone_auth` (token rejected), `app_disabled` (kill switch level 3), `receiver_disabled`. `sim.state` is the public `TelephonyManager` name (`READY`), not the RIL name `LOADED`. `registration` comes from the public `ServiceState`, so emergency-only shows as `out_of_service`. `sms_over_ims` is always `false`: there is no public API for it, and the carrier config has WFC off.
- **Recipients:** only `+905xxxxxxxxx` is accepted by default (`allowed_cc=["90"]` in `~/.config/new4/sms/config.json`). Also refused: `+90 800` and `+90 822`; short codes are 3 to 8 digits.
- **Submit** also refuses `in_flight` (one send at a time) and `unreconciled_unknown` (an earlier `unknown` to the same recipient_ref that the owner hasn't reconciled yet).
- **Phone op long-poll** is `GET /v1/send/{op_id}?wait=N&known=<state>`. It returns as soon as the phone state differs from `known`.
- **Phone DB:** sensitive inbound events are stored **without** body or address, so they can't be read even through the phone API. Non-sensitive bodies stay in app-private storage for at most 7 days or 500 events.
- **Phone service** is exported only to holders of `android.permission.DUMP` (adb shell). That lets `am start-foreground-service` restart it, and other apps can't start it.
- **Office feed** `sms.json` uses the real `mail.json` types: `generated_at`, `when` and `seen_at` are epoch seconds (float), not ISO.
- **Approval (2.0):** the daemon still reads the peer pid with SO_PEERCRED and requires `/proc/<pid>/fd/0` to be a tty. The review showed that an agent passes this with `pty.openpty()`, so it is only a UX guard now. The owner PIN, checked on the phone, is the real gate (§2.2). The CLI sends the binding it displayed, and the daemon refuses if the binding has changed.
- **Delivery reports (2.0 fix):** the sent and delivery PendingIntents are **mutable**. targetSdk is 29, so no flag means mutable. The telephony stack delivers `pdu`/`format` (the status report) and `errorCode` as fill-in extras, and Android drops those on `FLAG_IMMUTABLE` intents. In 1.0 every delivery report was silently lost. DELIVERED is no longer `FLAG_ONE_SHOT`, because a 3GPP "still trying" report can come before the final one.
- **Gateway SQLite** runs with `journal_mode=DELETE` and `secure_delete=ON`, so wiped recipients and texts are zeroed on disk. The privacy tests grep every state file for them.
