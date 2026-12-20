package n4.sms;

import android.Manifest;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.net.Uri;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.IBinder;
import android.os.PowerManager;
import android.os.SystemClock;
import android.telephony.ServiceState;
import android.telephony.SmsManager;
import android.telephony.SmsMessage;
import android.telephony.SubscriptionManager;
import android.telephony.TelephonyManager;
import java.io.BufferedReader;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.text.SimpleDateFormat;
import java.util.Date;
import java.util.Locale;
import java.util.TimeZone;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.regex.Matcher;
import java.util.regex.Pattern;
import org.json.JSONArray;
import org.json.JSONObject;

/**
 * n4.sms: new4.sms/1 phone transport. HTTP on 127.0.0.1:8091 ONLY (reached from workstation via adb forward).
 * Two credentials with different power:
 *  - bearer token (files/token; workstation keeps a copy that any process of uid dnd can read): status, metadata,
 *    op polling, kill switch ON. It can NOT send, read a body or turn the kill switch off.
 *  - owner PIN (verifier only, here; see Owner): approve one exact (intent_id, recipient, text) binding,
 *    read a non-sensitive body, kill switch OFF.
 * The phone enforces the send policy itself (approval, TR mobile only, 1 in flight, 3/h, 10/day,
 * 3/day per recipient, kill switch), so going around the workstation gateway gains nothing.
 * Send path: validate -> consume approval + persist op (submitting) -> SmsManager.sendTextMessage -> accepted.
 * Never retries. Never resends a known op_id. 4xx/503 answers are only given BEFORE SmsManager is called.
 */
public class SmsService extends Service {
    static final int PORT = 8091;
    static final String VERSION = "2.0";
    static final long ACCEPTED_TIMEOUT_MS = 120_000L;
    static final int HOUR_CAP = 3, DAY_CAP = 10, RCPT_DAY_CAP = 3;
    static final long APPROVAL_MAX_MS = 15 * 60_000L;
    /** Turkish mobile only (+905xxxxxxxxx). Premium/special prefixes (+90 900/444/850/800/822) cannot match. */
    static final Pattern TR_MOBILE = Pattern.compile("^\\+905\\d{9}$");
    static final Pattern HEX64 = Pattern.compile("^[0-9a-f]{64}$");
    static final Pattern IID = Pattern.compile("^[a-z2-7]{26}$");
    static final Pattern OP = Pattern.compile("^[a-zA-Z0-9._-]{8,100}$");

    final ExecutorService pool = Executors.newCachedThreadPool();
    final long startedAt = SystemClock.elapsedRealtime();
    volatile boolean destroyed;
    ServerSocket server;
    HandlerThread ht;
    Handler h;
    Store store;

    @Override public IBinder onBind(Intent i) { return null; }

    @Override public int onStartCommand(Intent intent, int flags, int id) {
        NotificationManager nm = getSystemService(NotificationManager.class);
        nm.createNotificationChannel(new NotificationChannel("sms", "n4.sms", NotificationManager.IMPORTANCE_MIN));
        Notification n = new Notification.Builder(this, "sms").setContentTitle("n4.sms")
                .setContentText("New4 SMS transport (loopback only)")
                .setSmallIcon(android.R.drawable.sym_action_email).build();
        startForeground(2, n);
        if (store == null) {
            store = Store.get(this);
            ht = new HandlerThread("n4sms-timer");
            ht.start();
            h = new Handler(ht.getLooper());
            new Thread(this::serve, "n4sms-accept").start();
        }
        return START_STICKY;
    }

    @Override public void onDestroy() {
        destroyed = true;
        try { if (server != null) server.close(); } catch (IOException ignored) { }
        if (ht != null) ht.quitSafely();
        pool.shutdownNow();
    }

    void serve() {
        try {
            server = new ServerSocket(PORT, 16, InetAddress.getByName("127.0.0.1"));
            while (!destroyed) {
                Socket s = server.accept();
                pool.execute(() -> handle(s));
            }
        } catch (IOException ignored) { }
    }

    // ------------------------------------------------------------------ http plumbing
    static String readLine(InputStream in) throws IOException {
        ByteArrayOutputStream b = new ByteArrayOutputStream();
        int c;
        while ((c = in.read()) != -1 && c != '\n') { if (c != '\r') b.write(c); if (b.size() > 8192) throw new IOException("line"); }
        return c == -1 && b.size() == 0 ? null : b.toString("UTF-8");
    }

    void handle(Socket sock) {
        try (Socket s = sock) {
            s.setSoTimeout(90_000);
            InputStream in = s.getInputStream();
            String line = readLine(in);
            if (line == null) return;
            String[] p = line.split(" ");
            if (p.length < 2) return;
            String method = p[0], path = p[1], auth = null;
            int len = 0;
            String hl;
            while ((hl = readLine(in)) != null && !hl.isEmpty()) {
                int c = hl.indexOf(':');
                if (c < 0) continue;
                String k = hl.substring(0, c).trim().toLowerCase(Locale.ROOT), v = hl.substring(c + 1).trim();
                if (k.equals("content-length")) len = Math.min(Integer.parseInt(v), 16384);
                if (k.equals("authorization")) auth = v;
            }
            byte[] body = new byte[len];
            int off = 0;
            while (off < len) { int r = in.read(body, off, len - off); if (r < 0) break; off += r; }
            Object[] res = route(method, path, auth, new String(body, 0, off, StandardCharsets.UTF_8));
            write(s.getOutputStream(), (Integer) res[0], res[1].toString());
        } catch (Throwable ignored) { }
    }

    static void write(OutputStream o, int code, String json) throws IOException {
        byte[] b = json.getBytes(StandardCharsets.UTF_8);
        String reason = code == 200 ? "OK" : code == 202 ? "Accepted" : "Error";
        o.write(("HTTP/1.1 " + code + " " + reason + "\r\nContent-Type: application/json\r\nContent-Length: "
                + b.length + "\r\nConnection: close\r\n\r\n").getBytes(StandardCharsets.US_ASCII));
        o.write(b);
        o.flush();
    }

    static Object[] r(int code, JSONObject o) { return new Object[]{code, o}; }

    static JSONObject err(String e) {
        try { return new JSONObject().put("error", e); } catch (Exception x) { return new JSONObject(); }
    }

    static String q(String path, String key, String def) {
        int i = path.indexOf('?');
        if (i < 0) return def;
        for (String kv : path.substring(i + 1).split("&")) {
            int e = kv.indexOf('=');
            if (e > 0 && kv.substring(0, e).equals(key)) return Uri.decode(kv.substring(e + 1));
        }
        return def;
    }

    static int qi(String path, String key, int def, int max) {
        try { return Math.max(0, Math.min(Integer.parseInt(q(path, key, "" + def)), max)); } catch (Exception e) { return def; }
    }

    boolean authed(String auth) {
        String tok = store.fileSecret("token");
        if (tok == null || auth == null || !auth.startsWith("Bearer ")) return false;
        return MessageDigest.isEqual(tok.getBytes(StandardCharsets.UTF_8),
                auth.substring(7).trim().getBytes(StandardCharsets.UTF_8));
    }

    // ------------------------------------------------------------------ routes
    Object[] route(String method, String path, String auth, String body) throws Exception {
        String p = path.contains("?") ? path.substring(0, path.indexOf('?')) : path;
        if (method.equals("POST") && p.equals("/v1/provision")) return provision(new JSONObject(body));
        if (!authed(auth)) return r(401, err("auth"));
        if (method.equals("GET") && p.equals("/v1/health")) {
            return r(200, new JSONObject().put("version", VERSION).put("service_running", true)
                    .put("store_id", store.meta("store_id")).put("inbox_seq", store.headSeq())
                    .put("uptime_s", (SystemClock.elapsedRealtime() - startedAt) / 1000));
        }
        if (method.equals("GET") && p.equals("/v1/status")) return r(200, status());
        if (method.equals("POST") && p.equals("/v1/send")) return send(new JSONObject(body));
        if (method.equals("POST") && p.equals("/v1/approve")) return approve(new JSONObject(body));
        if (method.equals("POST") && p.equals("/v1/owner/pin")) {
            JSONObject b = new JSONObject(body);
            String res = Owner.set(store, b.optString("pin", null), b.optString("old_pin", null));
            return "ok".equals(res) ? r(200, new JSONObject().put("pin_set", true)) : r(403, err(res));
        }
        if (method.equals("POST") && p.equals("/v1/kill")) {   // token is enough to STOP sending
            store.metaSet("killed", "1");
            store.metaSet("killed_ms", Long.toString(System.currentTimeMillis()));
            return r(200, new JSONObject().put("kill_switch", true));
        }
        if (method.equals("POST") && p.equals("/v1/unkill")) { // only the owner PIN turns it back on
            String v = Owner.verify(store, new JSONObject(body).optString("pin", null));
            if (!"ok".equals(v)) return r(403, err(v));
            store.metaSet("killed", null);
            return r(200, new JSONObject().put("kill_switch", false));
        }
        Matcher m = Pattern.compile("^/v1/send/([A-Za-z0-9._-]{8,100})$").matcher(p);
        if (method.equals("GET") && m.matches()) return opPoll(m.group(1), qi(path, "wait", 0, 60), q(path, "known", ""));
        if (method.equals("GET") && p.equals("/v1/inbox"))
            return inbox(Long.parseLong(q(path, "after", "0")), qi(path, "wait", 0, 60), qi(path, "limit", 50, 50));
        m = Pattern.compile("^/v1/inbox/([0-9a-f]{32})/body$").matcher(p);
        if (method.equals("POST") && m.matches()) {   // owner PIN required: the token alone reads no body
            String[] b = store.body(m.group(1));
            if (b == null) return r(404, err("not_found"));
            if ("1".equals(b[0])) return r(403, err("sensitive"));
            String v = Owner.verify(store, new JSONObject(body).optString("pin", null));
            if (!"ok".equals(v)) return r(403, err(v));
            return r(200, new JSONObject().put("body", b[1]).put("from", b[2]));
        }
        return r(404, err("no_route"));
    }

    boolean granted(String perm) { return checkSelfPermission(perm) == PackageManager.PERMISSION_GRANTED; }

    String registration() {
        try {
            TelephonyManager tm = getSystemService(TelephonyManager.class);
            ServiceState ss = tm.getServiceState();
            if (ss == null) return null;
            switch (ss.getState()) {
                case ServiceState.STATE_IN_SERVICE: return "in_service";
                case ServiceState.STATE_EMERGENCY_ONLY: return "emergency_only";
                case ServiceState.STATE_POWER_OFF: return "power_off";
                default: return "out_of_service";
            }
        } catch (SecurityException e) { return null; }
    }

    JSONObject status() throws Exception {
        TelephonyManager tm = getSystemService(TelephonyManager.class);
        int simState = tm.getSimState();
        String[] names = {"UNKNOWN", "ABSENT", "PIN_REQUIRED", "PUK_REQUIRED", "NETWORK_LOCKED", "READY",
                "NOT_READY", "PERM_DISABLED", "CARD_IO_ERROR", "CARD_RESTRICTED", "LOADED", "PRESENT"};
        JSONObject sim = new JSONObject()
                .put("present", simState != TelephonyManager.SIM_STATE_ABSENT && simState != TelephonyManager.SIM_STATE_UNKNOWN)
                .put("state", simState < names.length ? names[simState] : "" + simState)
                .put("home_mccmnc", tm.getSimOperator())
                .put("registration", registration() == null ? JSONObject.NULL : registration())
                .put("sms_over_ims", false);
        JSONObject perms = new JSONObject().put("send_sms", granted(Manifest.permission.SEND_SMS))
                .put("receive_sms", granted(Manifest.permission.RECEIVE_SMS))
                .put("read_phone_state", granted(Manifest.permission.READ_PHONE_STATE));
        int en = getPackageManager().getComponentEnabledSetting(new ComponentName(this, Receivers.Inbound.class));
        PowerManager pm = getSystemService(PowerManager.class);
        JSONObject owner = new JSONObject().put("pin_set", Owner.isSet(store))
                .put("pin_set_at_epoch", store.metaLong("pin_set_ms", 0) / 1000.0)
                .put("failures", store.metaLong("pin_fail", 0))
                .put("locked_until_epoch", Owner.lockedUntil(store) / 1000.0);
        long upd = 0;
        try { upd = getPackageManager().getPackageInfo(getPackageName(), 0).lastUpdateTime; } catch (Exception ignored) { }
        boolean dbg = (getApplicationInfo().flags & android.content.pm.ApplicationInfo.FLAG_DEBUGGABLE) != 0;
        return new JSONObject().put("sim", sim).put("permissions", perms)
                .put("owner", owner).put("kill_switch", "1".equals(store.meta("killed")))
                .put("debuggable", dbg).put("last_update_epoch", upd / 1000.0)
                .put("receiver_enabled", en != PackageManager.COMPONENT_ENABLED_STATE_DISABLED
                        && en != PackageManager.COMPONENT_ENABLED_STATE_DISABLED_USER)
                .put("idle_whitelisted", pm.isIgnoringBatteryOptimizations(getPackageName()))
                .put("sub_id", SubscriptionManager.getDefaultSmsSubscriptionId())
                .put("token_present", store.fileSecret("token") != null)
                .put("refkey_present", store.fileSecret("refkey") != null);
    }

    static String sha(String s) throws Exception {
        return Store.hex(MessageDigest.getInstance("SHA-256").digest(s.getBytes(StandardCharsets.UTF_8)));
    }

    JSONObject pub(JSONObject op) throws Exception {
        JSONObject o = new JSONObject(op.toString());
        o.remove("_fp");
        return o;
    }

    Object[] provision(JSONObject req) throws Exception {
        String tok = req.optString("token"), rk = req.optString("refkey");
        if (!HEX64.matcher(tok).matches() || !HEX64.matcher(rk).matches()) return r(400, err("schema"));
        if (store.fileSecret("token") != null) return r(409, err("already_provisioned"));
        boolean a = store.provisionSecret("token", tok), b = store.provisionSecret("refkey", rk);
        return a ? r(200, new JSONObject().put("provisioned", true).put("refkey", b)) : r(409, err("already_provisioned"));
    }

    static String akey(String intentId, String to, String textSha) throws Exception {
        return sha(intentId + "\0" + to + "\0" + textSha);
    }

    /** Owner approval of ONE exact message. Needs the owner PIN; the bearer token alone is not enough. */
    Object[] approve(JSONObject req) throws Exception {
        String iid = req.optString("intent_id"), to = req.optString("to"), tsha = req.optString("text_sha256");
        long ttl = Math.max(1, Math.min(req.optLong("ttl_s", 600), APPROVAL_MAX_MS / 1000));
        if (!IID.matcher(iid).matches() || !HEX64.matcher(tsha).matches()) return r(400, err("schema"));
        if (!TR_MOBILE.matcher(to).matches()) return r(400, err("refused"));
        String v = Owner.verify(store, req.optString("pin", null));
        if (!"ok".equals(v)) return r(403, err(v));
        long exp = System.currentTimeMillis() + ttl * 1000L;
        store.insertApproval(akey(iid, to, tsha), iid, exp);
        return r(200, new JSONObject().put("approved", true).put("expires_at_epoch", exp / 1000.0));
    }

    Object[] send(JSONObject req) throws Exception {
        String opId = req.optString("op_id"), iid = req.optString("intent_id"), to = req.optString("to"),
                text = req.optString("text");
        if (!OP.matcher(opId).matches() || !IID.matcher(iid).matches()) return r(400, err("schema"));
        String fp = sha(iid + "\0" + to + "\0" + text);
        String rcpt = Store.hmac(Store.unhex(store.meta("device_key")), to);
        synchronized (Store.LOCK) {
            JSONObject old = store.op(opId);
            if (old != null) {
                if (!fp.equals(old.optString("_fp"))) return r(409, err("id_conflict"));
                return r(200, pub(old).put("replayed", true));
            }
            if ("1".equals(store.meta("killed"))) return r(403, err("kill_switch"));
            if (!TR_MOBILE.matcher(to).matches() || text.isEmpty()) return r(400, err("refused"));
            int[] len = SmsMessage.calculateLength(text, false);
            if (len[0] != 1) return r(400, err("multipart_not_allowed"));
            if (!granted(Manifest.permission.SEND_SMS)) return r(403, err("perm_send_sms"));
            if (!"in_service".equals(registration())) return r(503, err("no_service"));
            if (store.countInFlight() > 0) return r(429, err("in_flight"));
            long now = System.currentTimeMillis();
            if (store.countOpsSince(now - 3600_000L) >= HOUR_CAP || store.countOpsSince(now - 86400_000L) >= DAY_CAP
                    || store.countOpsToSince(rcpt, now - 86400_000L) >= RCPT_DAY_CAP) return r(429, err("rate_limited"));
            String a = store.takeApproval(akey(iid, to, sha(text)), opId);  // single use, bound to intent+to+text
            if (!"ok".equals(a)) return r(403, err("not_approved:" + a));
            int sub = SubscriptionManager.getDefaultSmsSubscriptionId();
            store.insertOp(opId, fp, sub, rcpt);  // persist BEFORE the radio call: a repeat can never send twice
        }
        Context c = getApplicationContext();
        Uri data = Uri.parse("n4sms://op/" + opId);
        // Both PendingIntents MUST be mutable: the telephony stack delivers the status report ("pdu",
        // "format") and "errorCode" as fill-in extras, which Android drops on FLAG_IMMUTABLE intents.
        // targetSdk 29: no flag = mutable (FLAG_MUTABLE only exists/required from API 31).
        // DELIVERED is not ONE_SHOT: a 3GPP "still trying" report (0x20..0x3f) can precede the final one.
        PendingIntent sent = PendingIntent.getBroadcast(c, 0,
                new Intent("n4.sms.SENT", data, c, Receivers.Result.class), PendingIntent.FLAG_ONE_SHOT);
        PendingIntent dlv = req.optBoolean("delivery_report", true) ? PendingIntent.getBroadcast(c, 0,
                new Intent("n4.sms.DELIVERED", data, c, Receivers.Result.class), 0) : null;
        try {
            SmsManager sm = SmsManager.getSmsManagerForSubscriptionId(SubscriptionManager.getDefaultSmsSubscriptionId());
            sm.sendTextMessage(to, null, text, sent, dlv);
        } catch (Throwable t) {
            store.transition(opId, "failed", "exception:" + t.getClass().getSimpleName());
            return r(200, pub(store.op(opId)));
        }
        store.transition(opId, "accepted", null);
        final String id = opId;
        h.postDelayed(() -> {
            JSONObject o = store.op(id);
            if (o != null && "accepted".equals(o.optString("state"))) store.transition(id, "unknown", "no_sent_intent");
        }, ACCEPTED_TIMEOUT_MS);
        return r(202, pub(store.op(opId)));
    }

    Object[] opPoll(String opId, int waitS, String known) throws Exception {
        long end = SystemClock.elapsedRealtime() + waitS * 1000L;
        synchronized (Store.LOCK) {
            JSONObject o = store.op(opId);
            while (o != null && o.optString("state").equals(known) && SystemClock.elapsedRealtime() < end) {
                Store.LOCK.wait(Math.max(1, end - SystemClock.elapsedRealtime()));
                o = store.op(opId);
            }
            if (o == null) return r(404, err("not_found"));
            return r(200, pub(o));
        }
    }

    static String iso(long ms) {
        SimpleDateFormat f = new SimpleDateFormat("yyyy-MM-dd'T'HH:mm:ss.SSS'Z'", Locale.ROOT);
        f.setTimeZone(TimeZone.getTimeZone("UTC"));
        return f.format(new Date(ms));
    }

    Object[] inbox(long after, int waitS, int limit) throws Exception {
        long end = SystemClock.elapsedRealtime() + waitS * 1000L;
        synchronized (Store.LOCK) {
            while (store.headSeq() <= after && SystemClock.elapsedRealtime() < end) {
                Store.LOCK.wait(Math.max(1, end - SystemClock.elapsedRealtime()));
            }
        }
        JSONArray evs = new JSONArray();
        try (Cursor c = store.eventsAfter(after, limit)) {
            while (c.moveToNext()) {
                evs.put(new JSONObject().put("seq", c.getLong(0)).put("event_id", c.getString(1))
                        .put("received_at", iso(c.getLong(2))).put("smsc_at", c.isNull(3) ? JSONObject.NULL : iso(c.getLong(3)))
                        .put("sender_ref", c.getString(4)).put("sender_kind", c.getString(5)).put("segments", c.getInt(6))
                        .put("sensitive", c.getInt(7) == 1).put("sub_id", c.getInt(8)));
            }
        }
        return r(200, new JSONObject().put("events", evs).put("head_seq", store.headSeq())
                .put("oldest_seq", store.oldestSeq()).put("app", "n4.sms " + VERSION));
    }
}
