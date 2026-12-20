"""new4.sms/1 shared helpers: ids, HMAC refs, recipient + text policy, segment math.

Nothing in this module logs. Callers must never put a full number or a body in a log line.
"""
import base64
import datetime as _dt
import hashlib
import hmac
import json
import os
import re
import secrets
import tempfile

V = "new4.sms/1"
OP_ID_RE = re.compile(r"^[a-zA-Z0-9._-]{8,100}$")
INTENT_ID_RE = re.compile(r"^[a-z2-7]{26}$")


class SmsError(Exception):
    """Error with a fixed machine code. `message` must never contain a number or a body."""

    def __init__(self, code, message=""):
        super().__init__(f"{code}: {message}" if message else code)
        self.code = code
        self.message = message


def now_iso(t=None):
    t = _dt.datetime.now(_dt.timezone.utc) if t is None else _dt.datetime.fromtimestamp(t, _dt.timezone.utc)
    return t.isoformat(timespec="milliseconds").replace("+00:00", "Z")


def new_intent_id():
    # 128-bit random, base32 lowercase without padding -> 26 chars
    return base64.b32encode(secrets.token_bytes(16)).decode().rstrip("=").lower()


def sha256_hex(data):
    if isinstance(data, str):
        data = data.encode()
    return hashlib.sha256(data).hexdigest()


def canonical(obj):
    return json.dumps(obj, sort_keys=True, separators=(",", ":"), ensure_ascii=False)


def fingerprint(obj):
    return "sha256:" + sha256_hex(canonical(obj))


def binding(intent_id, recipient, text):
    # length-prefixed so (a, bc) != (ab, c)
    parts = [intent_id, recipient, text]
    blob = b"".join(len(p.encode()).to_bytes(4, "big") + p.encode() for p in parts)
    return "sha256:" + sha256_hex(blob)


def hmac_ref(key, value):
    return "hmac:" + hmac.new(key, value.encode(), hashlib.sha256).hexdigest()[:32]


def recipient_hint(e164):
    return e164[:3] + "•" * max(0, len(e164) - 5) + e164[-2:]


def atomic_write(path, data, mode=0o600):
    d = os.path.dirname(path) or "."
    os.makedirs(d, exist_ok=True)
    fd, tmp = tempfile.mkstemp(dir=d, prefix=".tmp-")
    try:
        with os.fdopen(fd, "w") as f:
            f.write(data)
            f.flush()
            os.fsync(f.fileno())
        os.chmod(tmp, mode)
        os.replace(tmp, path)
    except BaseException:
        try:
            os.unlink(tmp)
        except FileNotFoundError:
            pass
        raise


def load_or_create_secret(path, nbytes=32):
    """Read a 0600 secret file, creating it if missing. Returns raw bytes (hex-decoded)."""
    try:
        with open(path) as f:
            return bytes.fromhex(f.read().strip())
    except FileNotFoundError:
        os.makedirs(os.path.dirname(path), mode=0o700, exist_ok=True)
        val = secrets.token_bytes(nbytes)
        atomic_write(path, val.hex() + "\n", mode=0o600)
        return val


# ---------------------------------------------------------------- recipient policy
TR_MOBILE = re.compile(r"^\+905\d{9}$")
TR_REFUSED_PREFIXES = ("+90900", "+90444", "+90850", "+90800", "+90822")
GENERIC_E164 = re.compile(r"^\+[1-9]\d{10,14}$")


def check_recipient(raw, allowed_cc=("90",)):
    """Return normalized E.164 or raise SmsError('refused', reason). Exactly one mobile recipient."""
    if not isinstance(raw, str):
        raise SmsError("schema", "recipient must be a string")
    s = raw.strip()
    if any(c in s for c in ",;|\n\t") or s.count("+") > 1:
        raise SmsError("refused", "list_not_allowed")
    s = re.sub(r"[ ()-]", "", s)
    if not s.startswith("+"):
        if re.fullmatch(r"[1-9]\d{2,7}", s):
            raise SmsError("refused", "short_code")
        if re.search(r"[A-Za-z]", s):
            raise SmsError("refused", "alphanumeric")
        raise SmsError("refused", "not_e164")
    if not re.fullmatch(r"\+\d+", s):
        raise SmsError("refused", "not_e164")
    if s.startswith("+90"):
        if s.startswith(TR_REFUSED_PREFIXES):
            raise SmsError("refused", "premium_or_special_rate")
        if "90" not in allowed_cc:
            raise SmsError("refused", "country_not_allowed")
        if not TR_MOBILE.match(s):
            raise SmsError("refused", "not_mobile")
        return s
    if not GENERIC_E164.match(s):
        raise SmsError("refused", "not_e164")
    if not any(s[1:].startswith(cc) for cc in allowed_cc):
        raise SmsError("refused", "country_not_allowed")
    return s


# ---------------------------------------------------------------- text / segments
_GSM7_BASIC = (
    "@£$¥èéùìòÇ\nØø\rÅå"
    "Δ_ΦΓΛΩΠΨΣΘΞÆæßÉ"
    " !\"#¤%&'()*+,-./0123456789:;<=>?"
    "¡ABCDEFGHIJKLMNOPQRSTUVWXYZÄÖÑÜ§"
    "¿abcdefghijklmnopqrstuvwxyzäöñüà"
)
_GSM7_EXT = "^{}\\[~]|€\f"
GSM7_BASIC = set(_GSM7_BASIC)
GSM7_EXT = set(_GSM7_EXT)


def segment_info(text):
    """Return (segments, encoding, units). Single segment = 160 septets GSM-7 or 70 UTF-16 units."""
    if all(c in GSM7_BASIC or c in GSM7_EXT for c in text):
        units = sum(2 if c in GSM7_EXT else 1 for c in text)
        segs = 1 if units <= 160 else -(-units // 153)
        return segs, "gsm7", units
    units = len(text.encode("utf-16-le")) // 2
    segs = 1 if units <= 70 else -(-units // 67)
    return segs, "ucs2", units


def check_text(text):
    if not isinstance(text, str):
        raise SmsError("schema", "text must be a string")
    if not text.strip():
        raise SmsError("refused", "empty_text")
    if any((ord(c) < 32 and c not in "\n") or ord(c) == 127 for c in text):
        raise SmsError("refused", "control_chars")
    segs, enc, units = segment_info(text)
    if segs != 1:
        raise SmsError("refused", "multipart_not_allowed")
    return segs, enc
