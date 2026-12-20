package n4.sms;

import java.security.MessageDigest;
import java.security.SecureRandom;
import javax.crypto.SecretKeyFactory;
import javax.crypto.spec.PBEKeySpec;

/**
 * Owner secret (PIN / passphrase) held ONLY on the phone, as a PBKDF2 verifier in app-private SQLite.
 * Every outbound approval, every body read and turning the kill switch OFF need it. The bearer token
 * (which agents on workstation can read) is not enough for any of those.
 * Lockout: 5 wrong tries -> locked 15 min, doubling per further failure (max 24 h). Persisted.
 */
final class Owner {
    static final int ITER = 120_000;
    static final int MIN_LEN = 6;
    static final int FREE_TRIES = 5;
    private Owner() {}

    static byte[] derive(String pin, byte[] salt, int iter) throws Exception {
        PBEKeySpec spec = new PBEKeySpec(pin.toCharArray(), salt, iter, 256);
        return SecretKeyFactory.getInstance("PBKDF2WithHmacSHA256").generateSecret(spec).getEncoded();
    }

    static boolean isSet(Store s) { return s.meta("pin_hash") != null; }

    static long lockedUntil(Store s) { return s.metaLong("pin_locked_until", 0); }

    /** "ok" | "no_pin" | "owner_locked" | "owner_auth" */
    static String verify(Store s, String pin) throws Exception {
        synchronized (Store.LOCK) {
            if (!isSet(s)) return "no_pin";
            long now = System.currentTimeMillis();
            if (lockedUntil(s) > now) return "owner_locked";
            boolean ok = pin != null && !pin.isEmpty() && MessageDigest.isEqual(
                    derive(pin, Store.unhex(s.meta("pin_salt")), (int) s.metaLong("pin_iter", ITER)),
                    Store.unhex(s.meta("pin_hash")));
            if (ok) {
                s.metaSet("pin_fail", "0");
                return "ok";
            }
            long f = s.metaLong("pin_fail", 0) + 1;
            s.metaSet("pin_fail", Long.toString(f));
            if (f >= FREE_TRIES) {
                long mins = Math.min(15L << Math.min(f - FREE_TRIES, 7), 24 * 60);
                s.metaSet("pin_locked_until", Long.toString(now + mins * 60_000L));
            }
            return "owner_auth";
        }
    }

    /** First set is trust-on-first-use; any later change needs the old PIN. */
    static String set(Store s, String pin, String oldPin) throws Exception {
        synchronized (Store.LOCK) {
            if (pin == null || pin.length() < MIN_LEN || pin.length() > 128) return "pin_too_short";
            if (isSet(s)) {
                String v = verify(s, oldPin);
                if (!"ok".equals(v)) return v;
            }
            byte[] salt = new byte[16];
            new SecureRandom().nextBytes(salt);
            s.metaSet("pin_salt", Store.hex(salt));
            s.metaSet("pin_iter", Integer.toString(ITER));
            s.metaSet("pin_hash", Store.hex(derive(pin, salt, ITER)));
            s.metaSet("pin_set_ms", Long.toString(System.currentTimeMillis()));
            s.metaSet("pin_fail", "0");
            s.metaSet("pin_locked_until", "0");
            return "ok";
        }
    }
}
