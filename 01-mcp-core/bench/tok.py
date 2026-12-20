"""o200k_base token counts for harness sidecar files.

Usage: python tok.py <label>-results.jsonl [more.jsonl ...]
Prints one JSON object: {"tokenizer": ..., "counts": {"<label>:<type>:<seq>": {"result": n, "text": n}}}
where result = the whole JSON-RPC result object as serialized on the wire (image data blanked)
and text = the concatenated text content items only (what a host that ignores structuredContent
shows the model).
Under rustpython (no tiktoken native extension) counts are null and tokenizer
says unavailable; summarize.mjs then shows only bytes/4 estimates.
"""
import json
import sys

try:
    import tiktoken
    ENC = tiktoken.get_encoding("o200k_base")
    TOKENIZER = "o200k_base (tiktoken " + getattr(tiktoken, "__version__", "?") + ")"
except Exception as exc:  # rustpython or missing venv
    ENC = None
    TOKENIZER = "unavailable: " + type(exc).__name__


def count(text):
    if ENC is None:
        return None
    return len(ENC.encode(text, disallowed_special=()))


def main():
    counts = {}
    for path in sys.argv[1:]:
        with open(path, encoding="utf-8") as fh:
            for line in fh:
                line = line.strip()
                if not line:
                    continue
                rec = json.loads(line)
                key = "%s:%s:%s" % (rec.get("label"), rec.get("type"), rec.get("seq", 0))
                body = json.loads(rec["json"])
                text = ""
                if isinstance(body, dict) and isinstance(body.get("content"), list):
                    text = "".join(c.get("text", "") for c in body["content"] if c.get("type") == "text")
                counts[key] = {"result": count(rec["json"]), "text": count(text)}
    sys.stdout.write(json.dumps({"tokenizer": TOKENIZER, "counts": counts}) + "\n")


if __name__ == "__main__":
    main()
