use serde_json::{json, Map, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetailMode {
    Compact,
    Full,
}

pub struct ShapeOpts<'a> {
    pub mode: DetailMode,
    pub max_bytes: usize,
    pub tool: &'a str,
    pub node: &'a str,
    pub operation_id: Option<&'a str>,
}

/// Compact a gateway tools/call result, map receipt_missing, or pass through.
pub fn shape_result(res: &Value, opts: &ShapeOpts<'_>) -> Value {
    let content = match res.get("content").and_then(|c| c.as_array()) {
        Some(c) => c,
        None => return res.clone(),
    };

    // Known-absent receipt is mapped in both modes; successful receipts pass through.
    if opts.tool == "new4_operation_receipt" {
        for block in content {
            if block.get("type").and_then(|t| t.as_str()) == Some("text") {
                if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                    if let Ok(parsed) = serde_json::from_str::<Value>(text) {
                        if parsed
                            .get("error")
                            .and_then(|e| e.as_str())
                            .map(|e| e == "receipt_missing")
                            .unwrap_or(false)
                        {
                            let mapped = json!({
                                "found": false,
                                "operation_id": opts.operation_id,
                                "node": opts.node
                            });
                            // One carrier in compact mode (text only); detail:full
                            // also carries structuredContent.
                            let mut out = Map::new();
                            out.insert(
                                "content".into(),
                                json!([{"type": "text", "text": mapped.to_string()}]),
                            );
                            if opts.mode == DetailMode::Full {
                                out.insert("structuredContent".into(), mapped);
                            }
                            out.insert("isError".into(), Value::Bool(false));
                            return Value::Object(out);
                        }
                    }
                }
            }
        }
        return res.clone();
    }

    if opts.mode == DetailMode::Full {
        return res.clone();
    }

    // Compact mode carries ONE copy: the compact JSON as text content.
    // structuredContent is never emitted here (detail:full passes gateway bytes).
    let mut out_blocks: Vec<Value> = Vec::with_capacity(content.len());
    let mut saw_text = false;
    let mut ware_error = false;
    for block in content {
        if block.get("type").and_then(|t| t.as_str()) != Some("text") {
            // Image and other native content blocks pass through untouched.
            out_blocks.push(block.clone());
            continue;
        }
        saw_text = true;
        let text = match block.get("text").and_then(|t| t.as_str()) {
            Some(t) => t,
            None => return res.clone(),
        };
        let parsed: Value = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(_) => return res.clone(),
        };
        let obj = match parsed.as_object() {
            Some(o) if o.contains_key("ok") => o,
            _ => return res.clone(),
        };
        // Gateway tool errors ({ok:false,error,message}) keep their evidence verbatim.
        if obj.get("ok") == Some(&Value::Bool(false))
            && !obj.contains_key("receipt")
            && !obj.contains_key("data")
        {
            return res.clone();
        }
        let mut compact = compact_envelope(obj, opts);
        if opts.tool == "new4_ware_call" {
            if let Some(m) = compact.as_object_mut() {
                ware_error |= crate::services::ware::compact_ware(m);
            }
        }
        let mut new_block = block.clone();
        if let Some(bm) = new_block.as_object_mut() {
            bm.insert("text".into(), Value::String(compact.to_string()));
        }
        out_blocks.push(new_block);
    }
    if !saw_text {
        return res.clone();
    }
    let is_error = res
        .get("isError")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
        || ware_error;
    let mut out = Map::new();
    out.insert("content".into(), Value::Array(out_blocks));
    out.insert("isError".into(), Value::Bool(is_error));
    Value::Object(out)
}

fn compact_envelope(obj: &Map<String, Value>, opts: &ShapeOpts<'_>) -> Value {
    let mut map = obj.clone();
    let receipt = map.remove("receipt");
    map.remove("route_receipt");
    // The gateway stores a result file (readable via new4_operation_receipt)
    // only for write operations, whose receipt carries an operation_id. Read-only
    // results (e.g. new4_process_list) are not stored anywhere.
    let stored_op: Option<String> = receipt
        .as_ref()
        .and_then(|r| r.get("operation_id"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    if let Some(r) = receipt {
        let receipt_ref = make_receipt_ref(&r, opts);
        map.insert("receipt_ref".into(), receipt_ref);
    }
    if let Some(Value::Object(data)) = map.get_mut("data") {
        // One budget shared by stdout and stderr (markers excluded): the smaller
        // stream keeps up to half, the other gets the rest.
        let len_of = |d: &Map<String, Value>, f: &str| d.get(f).and_then(|v| v.as_str()).map(|s| s.len());
        let out_len = len_of(data, "stdout").unwrap_or(0);
        let err_len = len_of(data, "stderr").unwrap_or(0);
        let mut truncated = Map::new();
        if out_len + err_len > opts.max_bytes {
            let half = opts.max_bytes / 2;
            let (out_budget, err_budget) = if out_len <= err_len {
                let o = out_len.min(half);
                (o, opts.max_bytes - o)
            } else {
                let e = err_len.min(half);
                (opts.max_bytes - e, e)
            };
            for (field, budget) in [("stdout", out_budget), ("stderr", err_budget)] {
                let (new_val, total, kept) = {
                    let current = match data.get(field).and_then(|v| v.as_str()) {
                        Some(s) => s,
                        None => continue,
                    };
                    if current.len() <= budget {
                        continue;
                    }
                    let (s, k) = truncate_head_tail(current, budget, stored_op.as_deref());
                    (s, current.len(), k)
                };
                data.insert(field.into(), Value::String(new_val));
                truncated.insert(field.into(), json!({"total": total, "kept": kept}));
            }
        }
        if !truncated.is_empty() {
            data.insert("truncated".into(), Value::Object(truncated));
        }
    }
    Value::Object(map)
}

fn make_receipt_ref(r: &Value, opts: &ShapeOpts<'_>) -> Value {
    let mut out = Map::new();
    let node = r
        .get("node_id")
        .and_then(|v| v.as_str())
        .unwrap_or(opts.node);
    out.insert("node".into(), Value::String(node.to_string()));
    if let Some(seq) = r.get("seq") {
        out.insert("seq".into(), seq.clone());
    }
    if let Some(op) = r.get("operation_id").and_then(|v| v.as_str()) {
        if !op.is_empty() {
            out.insert("op".into(), Value::String(op.to_string()));
        }
    }
    if let Some(hash) = r.get("hash").and_then(|v| v.as_str()) {
        let h: String = hash.chars().take(12).collect();
        out.insert("h".into(), Value::String(h));
    }
    Value::Object(out)
}

/// `stored_op`: operation_id of a stored write result (from the receipt), or
/// None when the gateway kept no copy of the output.
pub fn truncate_head_tail(s: &str, max_bytes: usize, stored_op: Option<&str>) -> (String, usize) {
    let len = s.len();
    let head_budget = max_bytes / 2;
    let mut head_end = 0usize;
    for (idx, ch) in s.char_indices() {
        let next = idx + ch.len_utf8();
        if next > head_budget {
            break;
        }
        head_end = next;
    }
    let head = &s[..head_end];
    let tail_budget = max_bytes.saturating_sub(head.len());
    let target_tail_start = len.saturating_sub(tail_budget);
    let mut tail_start = len;
    for (idx, _) in s.char_indices() {
        if idx >= target_tail_start {
            tail_start = idx;
            break;
        }
    }
    if tail_start < head_end {
        tail_start = len;
    }
    let tail = &s[tail_start..];
    let kept = head.len() + tail.len();
    let where_full = match stored_op {
        Some(op) => format!(
            "full output stays on the node; read it via new4_operation_receipt (operation_id: {})",
            op
        ),
        None => "output not stored on the node; re-run with detail:\"full\" or a larger max_bytes".to_string(),
    };
    let marker = format!(
        "\n...[truncated: kept {} of {} bytes (head+tail); {}]...\n",
        kept, len, where_full
    );
    (format!("{}{}{}", head, marker, tail), kept)
}

/// The JSON payload of a tool result: structuredContent when present (full
/// mode), else the first text block parsed as JSON (compact mode).
pub fn result_payload(res: &Value) -> Option<Value> {
    if let Some(sc) = res.get("structuredContent") {
        return Some(sc.clone());
    }
    let blocks = res.get("content")?.as_array()?;
    for b in blocks {
        if b.get("type").and_then(|t| t.as_str()) == Some("text") {
            let text = b.get("text")?.as_str()?;
            return serde_json::from_str::<Value>(text).ok();
        }
    }
    None
}

/// True when a new4_operation_receipt result is the mapped known-absent form.
pub fn is_mapped_missing(res: &Value) -> bool {
    res.get("isError").and_then(|v| v.as_bool()) == Some(false)
        && result_payload(res)
            .and_then(|p| p.get("found").and_then(|f| f.as_bool()))
            == Some(false)
}
