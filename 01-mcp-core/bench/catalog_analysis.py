"""Per-tool context cost of a tools/list result. Usage: python catalog_analysis.py tools-list.json [out.json]"""
import collections
import json
import re
import sys

try:
    import tiktoken
    ENC = tiktoken.get_encoding("o200k_base")
except Exception:
    ENC = None


def compact(v):
    return json.dumps(v, separators=(",", ":"), ensure_ascii=False)


def b(s):
    return len(s.encode("utf-8"))


def tok(s):
    return len(ENC.encode(s)) if ENC else None


def main():
    src = sys.argv[1]
    raw = json.load(open(src))
    tools = raw["result"]["tools"] if "result" in raw else raw["tools"]
    rows = []
    for t in tools:
        desc = t.get("description", "")
        schema = compact(t.get("inputSchema", {}))
        ann = compact(t["annotations"]) if "annotations" in t else ""
        whole = compact(t)
        rows.append({
            "name": t["name"], "desc_chars": len(desc), "schema_bytes": b(schema), "ann_bytes": b(ann),
            "total_bytes": b(whole), "est_tok_chars4": round(len(whole) / 4),
            "o200k_tok": tok(whole), "o200k_desc": tok(desc), "o200k_schema": tok(schema),
        })
    rows.sort(key=lambda r: -r["total_bytes"])
    tot = {k: (sum(r[k] for r in rows) if rows[0][k] is not None else None) for k in ("desc_chars", "schema_bytes", "ann_bytes", "total_bytes", "est_tok_chars4", "o200k_tok")}
    full = compact({"tools": tools})

    # duplication
    dup = {}
    # 1. annotations objects
    ann_c = collections.Counter(compact(t["annotations"]) for t in tools if "annotations" in t)
    dup["annotations"] = [{"value": k, "count": c, "bytes_each": b(k), "dup_bytes": b(k) * (c - 1)} for k, c in ann_c.most_common()]
    # 2. enum arrays
    enums = collections.Counter()
    props = collections.Counter()
    pdesc = collections.Counter()
    for t in tools:
        for name, p in (t.get("inputSchema", {}).get("properties") or {}).items():
            props[name + "=" + compact(p)] += 1
            if "enum" in p and len(p["enum"]) > 2:
                enums[compact(p["enum"])] += 1
            if "description" in p:
                pdesc[p["description"]] += 1
    dup["enums"] = [{"value": k, "count": c, "bytes_each": b(k), "dup_bytes": b(k) * (c - 1)} for k, c in enums.most_common() if c > 1]
    dup["identical_property_defs"] = [{"value": k, "count": c, "bytes_each": b(k), "dup_bytes": b(k) * (c - 1)} for k, c in props.most_common() if c > 1]
    dup["property_descriptions"] = [{"value": k, "count": c, "bytes_each": b(k), "dup_bytes": b(k) * (c - 1)} for k, c in pdesc.most_common() if c > 1]
    # 3. boilerplate envelope per tool
    env_c = collections.Counter()
    for t in tools:
        s = t.get("inputSchema", {})
        env_c['"type":"object"'] += s.get("type") == "object"
        env_c['"additionalProperties":false'] += s.get("additionalProperties") is False
    dup["schema_envelope"] = [{"value": k, "count": c, "bytes_each": b(k), "dup_bytes": b(k) * (c - 1)} for k, c in env_c.items()]
    # 4. repeated sentences across tool descriptions
    sent = collections.Counter()
    for t in tools:
        for s in set(x.strip() for x in re.split(r"(?<=[.;])\s+", t.get("description", "")) if len(x.strip()) >= 20):
            sent[s] += 1
    dup["description_sentences"] = [{"value": k, "count": c, "bytes_each": b(k), "dup_bytes": b(k) * (c - 1)} for k, c in sent.most_common() if c > 1]
    # 5. URI_HINT occurrences anywhere
    hint = "new4://owner/<node_id>/file/<root>/<path>"
    dup["uri_hint_occurrences"] = full.count(hint)
    dup["node_name_mentions"] = {n: full.count('"' + n + '"') for n in ["workstation", "console-node", "mini-node", "server-node", "gpu-node", "laptop-node"]}
    summary = {
        "source": src, "tools": len(tools), "totals": tot,
        "tools_list_compact_bytes": b(full), "tools_list_o200k": tok(full), "tools_list_chars4": round(len(full) / 4),
        "dup_bytes": {k: sum(x["dup_bytes"] for x in v) for k, v in dup.items() if isinstance(v, list)},
    }
    res = {"summary": summary, "rows": rows, "dup": dup}
    out = sys.argv[2] if len(sys.argv) > 2 else None
    if out:
        json.dump(res, open(out, "w"), indent=1, ensure_ascii=False)
    print(json.dumps(summary, indent=1))


if __name__ == "__main__":
    main()
