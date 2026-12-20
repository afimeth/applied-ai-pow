"""Sensitive/OTP classifier. Python mirror of android/src/n4/sms/Sensitive.java.

Both implementations are checked against vectors/classifier.json. The phone copy is the one that
counts in production: it runs before an inbound event is stored, so a sensitive body never leaves
the phone. This copy is used by the mock phone and for gateway-side defence in depth.
"""
import re

# STRONG: an auth/one-time-code word on its own marks the message sensitive (codes can be letters only)
STRONG = [
    "şifre", "sifre", "parola", "password", "passcode", "otp", "doğrulama", "dogrulama", "verification",
    "tek kullanımlık", "tek kullanimlik", "tek seferlik", "one-time", "one time", "2fa", "authenticat",
]
# KEYWORDS: weaker words; sensitive together with any code-like token (digits, mixed or all-caps)
KEYWORDS = STRONG + [
    "kod", "code", "verify", "onay", "pin", "güvenlik", "guvenlik", "giriş", "giris", "login", "guard",
    "token", "key",
]
MONEY = ["banka", "bank", "ödeme", "odeme", "payment", "kart", "card", "hesap", "account",
         "giriş", "giris", "login", "iban", "havale", "eft"]
TOKEN = re.compile(r"(?<![0-9])[0-9](?:[ -]?[0-9]){3,7}(?![0-9])")
# mixed letters+digits run, 4..10 chars ("X7K9QF", "5TK9P", "AB12CD"); needs >=1 digit and >=1 letter
ALNUM = re.compile(r"(?<![0-9a-zçğıöşü])(?=[0-9a-zçğıöşü]*[0-9])(?=[0-9a-zçğıöşü]*[a-zçğıöşü])[0-9a-zçğıöşü]{4,10}"
                   r"(?![0-9a-zçğıöşü])")
# all-caps letters-only run in the ORIGINAL body ("QWERTZ"), 4..10 chars
CAPS = re.compile(r"(?<![0-9A-Za-zÇĞİÖŞÜçğıöşü])[A-ZÇĞİÖŞÜ]{4,10}(?![0-9A-Za-zÇĞİÖŞÜçğıöşü])")
URL = re.compile(r"(https?://|www\.|\b[a-z0-9-]+\.(com|net|org|tr|io|me|ly|co)\b)", re.I)

_TR_LOWER = str.maketrans({"I": "ı", "İ": "i"})


def _lower(s):
    return s.translate(_TR_LOWER).lower()


def _has_kw(low, words):
    for w in words:
        # left word boundary only: Turkish suffixes ("kodunuz", "şifreniz") must still match
        if re.search(r"(?<![a-zçğıöşü])" + re.escape(w), low):
            return True
    return False


def sender_kind(addr):
    a = (addr or "").replace(" ", "")
    if re.fullmatch(r"\+?\d{10,15}", a):
        return "mobile"
    if re.fullmatch(r"[1-9]\d{2,7}", a):
        return "shortcode"
    return "alpha"


def is_sensitive(body, addr):
    """Conservative: a false positive only hides a body from workstation (read it on the phone);
    a false negative would let a one-time code be stored and read through the API."""
    body = body or ""
    kind = sender_kind(addr)
    caps = bool(CAPS.search(body))
    # Turkish-aware and plain lowering both: "PIN" -> "pın" (TR) but "pin" (plain)
    for low in (_lower(body), body.lower()):
        if _has_kw(low, STRONG):
            return True
        digits = bool(TOKEN.search(low))
        mixed = bool(ALNUM.search(low))
        if (digits or mixed or caps) and _has_kw(low, KEYWORDS):
            return True
        if (digits or mixed) and kind != "mobile":
            return True
        if URL.search(low) and _has_kw(low, MONEY):
            return True
    return False
