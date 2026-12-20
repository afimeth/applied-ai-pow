package n4.sms;

import java.util.Locale;
import java.util.regex.Pattern;

/** OTP / sensitive classifier. Pure Java (host-testable). Mirror: gateway/n4sms/classify.py. */
public final class Sensitive {
    /** An auth / one-time-code word on its own marks the message sensitive (codes can be letters only). */
    static final String[] STRONG = {
        "şifre", "sifre", "parola", "password", "passcode", "otp", "doğrulama", "dogrulama", "verification",
        "tek kullanımlık", "tek kullanimlik", "tek seferlik", "one-time", "one time", "2fa", "authenticat"};
    /** Weaker words: sensitive together with any code-like token (digits, mixed letters+digits, all caps). */
    static final String[] WEAK = {"kod", "code", "verify", "onay", "pin", "güvenlik", "guvenlik", "giriş", "giris",
        "login", "guard", "token", "key"};
    static final String[] MONEY = {"banka", "bank", "ödeme", "odeme", "payment", "kart", "card", "hesap",
        "account", "giriş", "giris", "login", "iban", "havale", "eft"};
    static final Pattern TOKEN = Pattern.compile("(?<![0-9])[0-9](?:[ -]?[0-9]){3,7}(?![0-9])");
    static final String L = "0-9a-zçğıöşü";
    static final Pattern ALNUM = Pattern.compile("(?<![" + L + "])(?=[" + L + "]*[0-9])(?=[" + L + "]*[a-zçğıöşü])["
        + L + "]{4,10}(?![" + L + "])");
    static final Pattern CAPS = Pattern.compile(
        "(?<![0-9A-Za-zÇĞİÖŞÜçğıöşü])[A-ZÇĞİÖŞÜ]{4,10}(?![0-9A-Za-zÇĞİÖŞÜçğıöşü])");
    static final Pattern URL = Pattern.compile(
        "(https?://|www\\.|\\b[a-z0-9-]+\\.(com|net|org|tr|io|me|ly|co)\\b)", Pattern.CASE_INSENSITIVE);
    static final Pattern MOBILE = Pattern.compile("\\+?\\d{10,15}");
    static final Pattern SHORT = Pattern.compile("[1-9]\\d{2,7}");
    static final Locale TR = new Locale("tr", "TR");

    private Sensitive() {}

    static boolean hasKw(String low, String[] words) {
        for (String w : words) {
            if (Pattern.compile("(?<![a-zçğıöşü])" + Pattern.quote(w)).matcher(low).find()) return true;
        }
        return false;
    }

    public static String senderKind(String addr) {
        String a = addr == null ? "" : addr.replace(" ", "");
        if (MOBILE.matcher(a).matches()) return "mobile";
        if (SHORT.matcher(a).matches()) return "shortcode";
        return "alpha";
    }

    /** Conservative: a false positive only keeps a body on the phone; a false negative would store a code. */
    public static boolean isSensitive(String body, String addr) {
        if (body == null) body = "";
        String kind = senderKind(addr);
        boolean caps = CAPS.matcher(body).find();
        for (String low : new String[]{body.toLowerCase(TR), body.toLowerCase(Locale.ROOT)}) {
            if (hasKw(low, STRONG)) return true;
            boolean digits = TOKEN.matcher(low).find(), mixed = ALNUM.matcher(low).find();
            if ((digits || mixed || caps) && (hasKw(low, STRONG) || hasKw(low, WEAK))) return true;
            if ((digits || mixed) && !"mobile".equals(kind)) return true;
            if (URL.matcher(low).find() && hasKw(low, MONEY)) return true;
        }
        return false;
    }
}
