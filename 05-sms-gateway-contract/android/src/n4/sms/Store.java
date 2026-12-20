package n4.sms;

import android.content.ContentValues;
import android.content.Context;
import android.database.Cursor;
import android.database.sqlite.SQLiteDatabase;
import android.database.sqlite.SQLiteOpenHelper;
import java.io.File;
import java.io.FileInputStream;
import java.nio.charset.StandardCharsets;
import java.security.SecureRandom;
import javax.crypto.Mac;
import javax.crypto.spec.SecretKeySpec;
import org.json.JSONObject;

/**
 * App-private SQLite: ops (persist-before-send), approvals (owner-PIN approvals, single use), events (ring
 * buffer, 500 / 7 days), meta (owner PIN verifier, kill switch). The app is NOT debuggable and has
 * allowBackup=false, so none of this is readable with `adb shell run-as` or `adb backup`.
 * Every state change does LOCK.notifyAll() so HTTP long-polls wake immediately.
 */
final class Store extends SQLiteOpenHelper {
    static final Object LOCK = new Object();
    static final int MAX_EVENTS = 500;
    static final long MAX_AGE_MS = 7L * 86400_000L;
    private static Store inst;
    private static boolean recovered;
    final Context ctx;

    static synchronized Store get(Context c) {
        if (inst == null) inst = new Store(c.getApplicationContext());
        if (!recovered) { recovered = true; inst.recoverAfterProcessStart(); }
        return inst;
    }

    private Store(Context c) { super(c, "n4sms.db", null, 2); ctx = c; }

    @Override public void onConfigure(SQLiteDatabase db) {
        // PRAGMA returns a row, so it must go through rawQuery (execSQL throws)
        try (Cursor c = db.rawQuery("PRAGMA secure_delete=ON", null)) { c.moveToFirst(); }
    }

    @Override public void onCreate(SQLiteDatabase db) {
        db.execSQL("CREATE TABLE meta(k TEXT PRIMARY KEY, v TEXT)");
        db.execSQL("CREATE TABLE ops(op_id TEXT PRIMARY KEY, fp TEXT NOT NULL, state TEXT NOT NULL, error TEXT,"
                + " late_state TEXT, created_ms INTEGER NOT NULL, accepted_ms INTEGER, sent_ms INTEGER,"
                + " delivered_ms INTEGER, sub_id INTEGER, rcpt TEXT)");
        createApprovals(db);
        db.execSQL("CREATE TABLE events(seq INTEGER PRIMARY KEY AUTOINCREMENT, event_id TEXT NOT NULL UNIQUE,"
                + " received_ms INTEGER NOT NULL, smsc_ms INTEGER, sender_ref TEXT, sender_kind TEXT,"
                + " segments INTEGER, sensitive INTEGER NOT NULL, sub_id INTEGER, body TEXT, addr TEXT)");
        SecureRandom r = new SecureRandom();
        byte[] sid = new byte[8], dk = new byte[32];
        r.nextBytes(sid); r.nextBytes(dk);
        db.execSQL("INSERT INTO meta VALUES('store_id', ?)", new Object[]{hex(sid)});
        db.execSQL("INSERT INTO meta VALUES('device_key', ?)", new Object[]{hex(dk)});
    }

    static void createApprovals(SQLiteDatabase db) {
        db.execSQL("CREATE TABLE IF NOT EXISTS approvals(akey TEXT PRIMARY KEY, intent_id TEXT NOT NULL,"
                + " created_ms INTEGER NOT NULL, expires_ms INTEGER NOT NULL, used_by TEXT)");
    }

    @Override public void onUpgrade(SQLiteDatabase db, int a, int b) {
        if (a < 2) {  // 1.0 -> 2.0: per-recipient limit column + owner approvals
            db.execSQL("ALTER TABLE ops ADD COLUMN rcpt TEXT");
            createApprovals(db);
        }
    }

    // ---------------------------------------------------------------- meta / secrets
    String meta(String k) {
        try (Cursor c = getReadableDatabase().rawQuery("SELECT v FROM meta WHERE k=?", new String[]{k})) {
            return c.moveToFirst() ? c.getString(0) : null;
        }
    }

    void metaSet(String k, String v) {
        synchronized (LOCK) {
            if (v == null) getWritableDatabase().execSQL("DELETE FROM meta WHERE k=?", new Object[]{k});
            else getWritableDatabase().execSQL("INSERT OR REPLACE INTO meta VALUES(?,?)", new Object[]{k, v});
        }
    }

    long metaLong(String k, long def) {
        try { String v = meta(k); return v == null ? def : Long.parseLong(v); } catch (Exception e) { return def; }
    }

    /** Trust-on-first-use provisioning (POST /v1/provision): only when the file does not exist yet. */
    boolean provisionSecret(String name, String value) {
        synchronized (LOCK) {
            File f = new File(ctx.getFilesDir(), name);
            if (f.exists()) return false;
            try (java.io.FileOutputStream o = ctx.openFileOutput(name, Context.MODE_PRIVATE)) {
                o.write(value.getBytes(StandardCharsets.UTF_8));
                return true;
            } catch (Exception e) { return false; }
        }
    }

    /** files/token and files/refkey: provisioned once from workstation via POST /v1/provision (TOFU). */
    String fileSecret(String name) {
        File f = new File(ctx.getFilesDir(), name);
        if (!f.isFile()) return null;
        try (FileInputStream in = new FileInputStream(f)) {
            byte[] b = new byte[(int) Math.min(f.length(), 4096)];
            int n = in.read(b);
            String s = new String(b, 0, Math.max(n, 0), StandardCharsets.UTF_8).trim();
            return s.isEmpty() ? null : s;
        } catch (Exception e) { return null; }
    }

    static String hex(byte[] b) {
        StringBuilder sb = new StringBuilder();
        for (byte x : b) sb.append(String.format("%02x", x));
        return sb.toString();
    }

    static byte[] unhex(String s) {
        byte[] b = new byte[s.length() / 2];
        for (int i = 0; i < b.length; i++) b[i] = (byte) Integer.parseInt(s.substring(2 * i, 2 * i + 2), 16);
        return b;
    }

    static String hmac(byte[] key, String v) {
        try {
            Mac m = Mac.getInstance("HmacSHA256");
            m.init(new SecretKeySpec(key, "HmacSHA256"));
            return hex(m.doFinal(v.getBytes(StandardCharsets.UTF_8))).substring(0, 32);
        } catch (Exception e) { throw new RuntimeException(e); }
    }

    // ---------------------------------------------------------------- ops
    void recoverAfterProcessStart() {
        synchronized (LOCK) {
            ContentValues cv = new ContentValues();
            cv.put("state", "unknown");
            cv.put("error", "app_restarted");
            getWritableDatabase().update("ops", cv, "state IN ('submitting','accepted')", null);
            LOCK.notifyAll();
        }
    }

    JSONObject op(String opId) {
        try (Cursor c = getReadableDatabase().rawQuery("SELECT * FROM ops WHERE op_id=?", new String[]{opId})) {
            if (!c.moveToFirst()) return null;
            JSONObject o = new JSONObject();
            o.put("op_id", opId);
            o.put("state", c.getString(c.getColumnIndex("state")));
            o.put("error", c.isNull(c.getColumnIndex("error")) ? JSONObject.NULL : c.getString(c.getColumnIndex("error")));
            o.put("late_state", c.isNull(c.getColumnIndex("late_state")) ? JSONObject.NULL : c.getString(c.getColumnIndex("late_state")));
            for (String k : new String[]{"accepted_ms", "sent_ms", "delivered_ms"}) {
                int i = c.getColumnIndex(k);
                if (!c.isNull(i)) o.put(k.replace("_ms", "_at_epoch"), c.getLong(i) / 1000.0);
            }
            o.put("_fp", c.getString(c.getColumnIndex("fp")));
            return o;
        } catch (org.json.JSONException e) { throw new RuntimeException(e); }
    }

    void insertOp(String opId, String fp, int subId, String rcpt) {
        ContentValues cv = new ContentValues();
        cv.put("op_id", opId); cv.put("fp", fp); cv.put("state", "submitting");
        cv.put("created_ms", System.currentTimeMillis()); cv.put("sub_id", subId); cv.put("rcpt", rcpt);
        getWritableDatabase().insertOrThrow("ops", null, cv);
    }

    /** Monotonic transition. Ops already `unknown` keep that state; the late evidence goes to late_state. */
    void transition(String opId, String to, String error) {
        synchronized (LOCK) {
            JSONObject cur = op(opId);
            if (cur == null) return;
            String st = cur.optString("state");
            ContentValues cv = new ContentValues();
            long now = System.currentTimeMillis();
            if ("unknown".equals(st)) {
                cv.put("late_state", to);
            } else if (allowed(st, to)) {
                cv.put("state", to);
                if (error != null) cv.put("error", error);
                if ("accepted".equals(to)) cv.put("accepted_ms", now);
                if ("sent".equals(to)) cv.put("sent_ms", now);
                if ("delivered".equals(to) || "delivery_failed".equals(to)) cv.put("delivered_ms", now);
            } else {
                return;
            }
            getWritableDatabase().update("ops", cv, "op_id=?", new String[]{opId});
            LOCK.notifyAll();
        }
    }

    static boolean allowed(String from, String to) {
        switch (from) {
            case "submitting": return true;
            case "accepted": return !"submitting".equals(to) && !"accepted".equals(to);
            case "sent": return "delivered".equals(to) || "delivery_failed".equals(to);
            default: return false;
        }
    }

    int countOpsSince(long ms) {
        try (Cursor c = getReadableDatabase().rawQuery("SELECT COUNT(*) FROM ops WHERE created_ms>?",
                new String[]{Long.toString(ms)})) { c.moveToFirst(); return c.getInt(0); }
    }

    int countOpsToSince(String rcpt, long ms) {
        try (Cursor c = getReadableDatabase().rawQuery("SELECT COUNT(*) FROM ops WHERE rcpt=? AND created_ms>?",
                new String[]{rcpt, Long.toString(ms)})) { c.moveToFirst(); return c.getInt(0); }
    }

    // ---------------------------------------------------------------- approvals (owner PIN, single use)
    void insertApproval(String akey, String intentId, long expiresMs) {
        synchronized (LOCK) {
            SQLiteDatabase db = getWritableDatabase();
            db.execSQL("DELETE FROM approvals WHERE expires_ms<? AND used_by IS NULL", new Object[]{System.currentTimeMillis()});
            ContentValues cv = new ContentValues();
            cv.put("akey", akey); cv.put("intent_id", intentId); cv.put("created_ms", System.currentTimeMillis());
            cv.put("expires_ms", expiresMs);
            db.insertWithOnConflict("approvals", null, cv, SQLiteDatabase.CONFLICT_IGNORE);
        }
    }

    /** "ok" (now consumed by opId), "missing", "expired" or "used". Caller holds LOCK. */
    String takeApproval(String akey, String opId) {
        try (Cursor c = getReadableDatabase().rawQuery("SELECT expires_ms, used_by FROM approvals WHERE akey=?",
                new String[]{akey})) {
            if (!c.moveToFirst()) return "missing";
            if (!c.isNull(1)) return "used";
            if (c.getLong(0) < System.currentTimeMillis()) return "expired";
        }
        getWritableDatabase().execSQL("UPDATE approvals SET used_by=? WHERE akey=?", new Object[]{opId, akey});
        return "ok";
    }

    int countInFlight() {
        try (Cursor c = getReadableDatabase().rawQuery(
                "SELECT COUNT(*) FROM ops WHERE state IN ('submitting','accepted')", null)) { c.moveToFirst(); return c.getInt(0); }
    }

    // ---------------------------------------------------------------- events
    /** Returns true if inserted (false = duplicate broadcast). Sensitive bodies are NOT stored at all. */
    boolean insertEvent(String eventId, long smscMs, String senderRef, String kind, int segs, boolean sensitive,
                        int subId, String body, String addr) {
        synchronized (LOCK) {
            ContentValues cv = new ContentValues();
            long now = System.currentTimeMillis();
            cv.put("event_id", eventId); cv.put("received_ms", now); cv.put("smsc_ms", smscMs);
            cv.put("sender_ref", senderRef); cv.put("sender_kind", kind); cv.put("segments", segs);
            cv.put("sensitive", sensitive ? 1 : 0); cv.put("sub_id", subId);
            if (!sensitive) { cv.put("body", body); cv.put("addr", addr); }
            long row = getWritableDatabase().insertWithOnConflict("events", null, cv, SQLiteDatabase.CONFLICT_IGNORE);
            SQLiteDatabase db = getWritableDatabase();
            db.execSQL("DELETE FROM events WHERE received_ms<?", new Object[]{now - MAX_AGE_MS});
            db.execSQL("DELETE FROM events WHERE seq NOT IN (SELECT seq FROM events ORDER BY seq DESC LIMIT " + MAX_EVENTS + ")");
            LOCK.notifyAll();
            return row != -1;
        }
    }

    long headSeq() {
        try (Cursor c = getReadableDatabase().rawQuery("SELECT seq FROM sqlite_sequence WHERE name='events'", null)) {
            return c.moveToFirst() ? c.getLong(0) : 0;
        }
    }

    long oldestSeq() {
        try (Cursor c = getReadableDatabase().rawQuery("SELECT MIN(seq) FROM events", null)) {
            return c.moveToFirst() && !c.isNull(0) ? c.getLong(0) : headSeq() + 1;
        }
    }

    Cursor eventsAfter(long after, int limit) {
        return getReadableDatabase().rawQuery("SELECT seq,event_id,received_ms,smsc_ms,sender_ref,sender_kind,"
                + "segments,sensitive,sub_id FROM events WHERE seq>? ORDER BY seq LIMIT " + limit,
                new String[]{Long.toString(after)});
    }

    String[] body(String eventId) {
        try (Cursor c = getReadableDatabase().rawQuery("SELECT sensitive,body,addr FROM events WHERE event_id=?",
                new String[]{eventId})) {
            if (!c.moveToFirst()) return null;
            return new String[]{c.getInt(0) == 1 ? "1" : "0", c.getString(1), c.getString(2)};
        }
    }
}
