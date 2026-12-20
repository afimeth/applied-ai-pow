"""Rewrite private identifiers to placeholders in a tree, in place.

Usage: python3 sanitize.py MAPPING.json TREE
MAPPING.json (keep it outside the repo):
  {"names": {"real-host": "mini-node", ...},       # whole-word, case-preserving; '_' form inside code
   "literal": {"/home/realuser": "/home/user", ...}} # plain substring replacements
Private tailnet / LAN IPs are mapped to 100.64.0.x / 192.0.2.x automatically.
"""
import json, os, re, sys

IP = re.compile(r"\b(?:100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.\d{1,3}\.\d{1,3}|192\.168\.\d{1,3}\.\d{1,3})\b")
SECRET = re.compile(r"\b(sk-|ghp_|gho_)[A-Za-z0-9]{20,}")


class Sanitizer:
    def __init__(self, mapping):
        self.names = mapping.get("names", {})
        self.literal = mapping.get("literal", {})
        self.ips = {}

    def _ip(self, m):
        ip = m.group(0)
        if ip not in self.ips:
            pre = "100.64.0." if ip.startswith("100.") else "192.0.2."
            self.ips[ip] = pre + str(10 + sum(k[:4] == ip[:4] for k in self.ips))
        return self.ips[ip]

    def fix(self, text, code):
        for old, new in self.literal.items():
            text = text.replace(old, new)
        for old, new in self.names.items():
            pat = re.compile(r"(?<![A-Za-z])" + re.escape(old) + r"(?![A-Za-z])", re.I)

            def rep(m, new=new):
                s, e = m.start(), m.end()
                ident = code or (s and re.match(r"\w", text[s - 1])) or (e < len(text) and re.match(r"\w", text[e]))
                r = new.replace("-", "_") if ident else new
                w = m.group(0)
                return r.upper() if w.isupper() else (r[0].upper() + r[1:] if w[0].isupper() else r)

            text = pat.sub(rep, text)
        text = SECRET.sub(r"\1EXAMPLEFAKE0000000000000000", text)
        return IP.sub(self._ip, text)


def main(mapping_path, root):
    s = Sanitizer(json.load(open(mapping_path, encoding="utf-8")))
    for dp, dn, fn in os.walk(root):
        dn[:] = [d for d in dn if d not in (".git", "target", "node_modules")]
        for f in fn:
            p = os.path.join(dp, f)
            try:
                t = open(p, encoding="utf-8").read()
            except (UnicodeDecodeError, OSError):
                print("skip (binary):", p)
                continue
            n = s.fix(t, p.endswith((".rs", ".toml")))
            if n != t:
                open(p, "w", encoding="utf-8").write(n)


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
