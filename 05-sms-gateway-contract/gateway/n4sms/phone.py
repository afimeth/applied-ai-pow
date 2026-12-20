"""Client for the phone API (n4.sms on the Android-phone, loopback 127.0.0.1:8091, reached via adb forward).

Error classes matter for the receipt contract:
  PhoneRefused  - the phone answered with a definite "not sent" (4xx/503 with a code)
  PhoneAuth     - 401/403 on auth: definitely not sent
  PhoneUnknown  - timeout / dropped connection / garbage: the send outcome is UNKNOWN
"""
import json
import subprocess
import urllib.error
import urllib.request


class PhoneError(Exception):
    def __init__(self, code, status=None):
        super().__init__(code)
        self.code = code
        self.status = status


class PhoneRefused(PhoneError):
    pass


class PhoneAuth(PhoneError):
    pass


class PhoneUnknown(PhoneError):
    pass


class PhoneClient:
    def __init__(self, base_url, token, send_timeout=15):
        self.base = base_url.rstrip("/")
        self.token = token
        self.send_timeout = send_timeout

    def _req(self, method, path, body=None, timeout=10):
        data = None if body is None else json.dumps(body).encode()
        req = urllib.request.Request(self.base + path, data=data, method=method)
        req.add_header("Authorization", "Bearer " + (self.token or ""))
        if data is not None:
            req.add_header("Content-Type", "application/json")
        try:
            with urllib.request.urlopen(req, timeout=timeout) as r:
                raw = r.read()
                return r.status, json.loads(raw.decode() or "{}")
        except urllib.error.HTTPError as e:
            try:
                payload = json.loads(e.read().decode() or "{}")
            except Exception:
                payload = {}
            if e.code == 401:
                raise PhoneAuth("phone_auth", 401)
            return e.code, payload
        except (OSError, ValueError, urllib.error.URLError) as e:
            # includes timeouts, RST, adb forward with nothing behind it, bad JSON
            raise PhoneUnknown("transport", None) from None

    def health(self, timeout=5):
        return self._ok(*self._req("GET", "/v1/health", timeout=timeout))

    def status(self, timeout=8):
        return self._ok(*self._req("GET", "/v1/status", timeout=timeout))

    def send(self, op_id, intent_id, to, text, timeout=None):
        """The phone refuses (403 not_approved:*) unless the owner approved exactly (intent_id, to, text)."""
        timeout = timeout or self.send_timeout
        st, p = self._req("POST", "/v1/send", {"op_id": op_id, "intent_id": intent_id, "to": to, "text": text,
                                               "delivery_report": True}, timeout=timeout)
        if st in (200, 202):
            return st, p
        if st == 409:
            raise PhoneRefused(p.get("error", "id_conflict"), st)
        if st in (400, 403, 429, 503):
            # phone contract: these codes are returned only BEFORE SmsManager is called
            raise PhoneRefused(p.get("error", "refused"), st)
        raise PhoneUnknown("http_%d" % st, st)

    def op(self, op_id, wait=0, known="", timeout=None):
        """Long-poll: returns as soon as the phone state differs from `known` (or after `wait` s)."""
        st, p = self._req("GET", "/v1/send/%s?wait=%d&known=%s" % (op_id, wait, known),
                          timeout=timeout or wait + 10)
        if st == 404:
            return None
        return self._ok(st, p)

    def inbox(self, after, wait=60, limit=50):
        st, p = self._req("GET", "/v1/inbox?after=%d&wait=%d&limit=%d" % (after, wait, limit),
                          timeout=wait + 15)
        return self._ok(st, p)

    def _owner_call(self, path, body, timeout=20):
        """Owner-PIN calls. 4xx with a code = definite refusal; transport trouble = PhoneUnknown."""
        st, p = self._req("POST", path, body, timeout=timeout)
        if st == 200:
            return p
        if 400 <= st < 500:
            raise PhoneRefused(p.get("error", "refused"), st)
        raise PhoneUnknown("http_%d" % st, st)

    def approve(self, intent_id, to, text_sha256, pin, ttl_s):
        return self._owner_call("/v1/approve", {"intent_id": intent_id, "to": to, "text_sha256": text_sha256,
                                                "pin": pin, "ttl_s": int(ttl_s)})

    def set_pin(self, pin, old_pin=None):
        body = {"pin": pin}
        if old_pin:
            body["old_pin"] = old_pin
        return self._owner_call("/v1/owner/pin", body)

    def kill(self):
        return self._owner_call("/v1/kill", {}, timeout=10)

    def unkill(self, pin):
        return self._owner_call("/v1/unkill", {"pin": pin})

    def body(self, event_id, pin):
        st, p = self._req("POST", "/v1/inbox/%s/body" % event_id, {"pin": pin}, timeout=20)
        if st == 403:
            raise PhoneRefused(p.get("error", "sensitive"), st)
        if st == 404:
            raise PhoneRefused("not_found", st)
        return self._ok(st, p)

    @staticmethod
    def _ok(st, p):
        if st != 200:
            raise PhoneUnknown("http_%d" % st, st)
        return p


class Adb:
    """Thin adb wrapper. Read-only except forward add/remove (which n4.eye already uses)."""

    def __init__(self, serials, local_port=18091, remote_port=8091, adb="adb"):
        self.serials = list(serials)
        self.local_port = local_port
        self.remote_port = remote_port
        self.adb = adb
        self.serial = None

    def _run(self, args, timeout=8):
        try:
            p = subprocess.run([self.adb] + args, capture_output=True, text=True, timeout=timeout)
            return p.returncode, p.stdout.strip()
        except (OSError, subprocess.TimeoutExpired):
            return 255, ""

    def pick(self):
        for s in self.serials:
            rc, out = self._run(["-s", s, "get-state"], timeout=5)
            if rc == 0 and out == "device":
                self.serial = s
                return s
        self.serial = None
        return None

    def ensure_forward(self):
        s = self.pick()
        if not s:
            return False
        rc, _ = self._run(["-s", s, "forward", "tcp:%d" % self.local_port, "tcp:%d" % self.remote_port])
        return rc == 0

    def remove_forward(self):
        if self.serial:
            self._run(["-s", self.serial, "forward", "--remove", "tcp:%d" % self.local_port])

    def app_installed(self, pkg="n4.sms"):
        if not self.serial and not self.pick():
            return None
        rc, out = self._run(["-s", self.serial, "shell", "pm", "path", pkg])
        return rc == 0 and out.startswith("package:")

    def app_enabled(self, pkg="n4.sms"):
        if not self.serial and not self.pick():
            return None
        rc, out = self._run(["-s", self.serial, "shell", "pm", "list", "packages", "-d", pkg])
        return not any(line.strip() == "package:" + pkg for line in out.splitlines())

    def start_service(self, pkg="n4.sms"):
        """Recovery after a force-stop / ColorOS kill: a stopped app gets no SMS_RECEIVED until started.
        Never called when the app is disabled (kill switch level 3)."""
        if not self.serial and not self.pick():
            return False
        if self.app_enabled(pkg) is not True:
            return False
        rc, _ = self._run(["-s", self.serial, "shell", "am", "start-foreground-service", "-n",
                           pkg + "/.SmsService"])
        return rc == 0

    def sentbox_count(self, since_ms, until_ms):
        """Owner reconcile only: count of sent-box rows in a window. Projection _id,date; no body, no address."""
        if not self.serial and not self.pick():
            return None
        rc, out = self._run(["-s", self.serial, "shell", "content", "query", "--uri", "content://sms/sent",
                             "--projection", "_id:date", "--where",
                             "'date>=%d AND date<=%d'" % (since_ms, until_ms)], timeout=10)
        if rc != 0:
            return None
        return sum(1 for line in out.splitlines() if line.startswith("Row:"))
