//! `new4_model` chat / embed / rerank (owner decision 2026-12-18: every live
//! model of every node is open; workstation brain eviction accepted).
//!
//! Bounded: max_tokens 1..2048 (default 512), per-node deadline (console_node
//! longer), text size caps. The model id must be in that node's live
//! `/v1/models` list (n4-modeld silently falls back to its default model for an
//! unknown id). Requires an operation_id. Direct HTTP to the node's modeld;
//! only when that request provably never left (connect failure) it goes once
//! through the node's gateway (`new4_shell_exec`, fixed template, body base64,
//! caller's operation_id, ≤ 55 s). Every result carries a provenance line.
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::act::{claim_op, mark_op_used, not_sent, require_op, run_write, valid_model_id};
use super::config::HttpEndpoint;
use super::http::{err, fetch_json, fetch_max};
use super::reduce as r;
use super::templates::{base64, InferPath, Tpl};
use super::{bad, norm_gw_err, ro_operation_id, Args, Ctx, Out};

pub const MAX_TOKENS: u32 = 2048;
pub const DEFAULT_MAX_TOKENS: u32 = 512;
/// Total text characters per request (messages / inputs / documents + query).
pub const MAX_TEXT: usize = 24_000;
pub const MAX_MESSAGES: usize = 32;
pub const MAX_ITEMS: usize = 64;
/// Gateway fallback: one curl, capped below the gateway's 60 s.
pub const GW_MAX_S: u32 = 55;
const EMBED_MAX_BODY: usize = 8 * 1024 * 1024;
const MODELS_TTL: Duration = Duration::from_secs(60);

type ModelsCache = HashMap<String, (Instant, Vec<(String, String)>)>;
static MODELS: Mutex<Option<ModelsCache>> = Mutex::new(None);

/// Every /v1/models entry as (id, kind). Live n4-modeld always sends `kind`.
fn entries_of(v: &Value) -> Vec<(String, String)> {
    v.get("data")
        .and_then(|d| d.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|m| {
                    let id = m.get("id").and_then(|i| i.as_str())?;
                    Some((id.to_string(), m.get("kind").and_then(|k| k.as_str()).unwrap_or("").to_string()))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Ids that n4-modeld really serves on `path`. Its do_POST replaces any id
/// whose kind is not llama|remote (whisper, an unknown or missing kind) with
/// default_llm, and only routes `auto` (kind route) on /v1/chat/completions;
/// on embed/rerank `auto` also falls back to default_llm. Those ids are left
/// out so the unknown_model check refuses them instead of a silent fallback.
fn usable_ids(entries: &[(String, String)], path: InferPath) -> Vec<String> {
    entries
        .iter()
        .filter(|(id, kind)| matches!(kind.as_str(), "llama" | "remote") || (path == InferPath::Chat && id == "auto" && kind == "route"))
        .map(|(id, _)| id.clone())
        .collect()
}

/// Live model ids, direct (cached 60 s per host:port), or None when the node's
/// modeld is not reachable directly (caller then uses the gateway).
fn live_ids(e: &HttpEndpoint, down_cache_ms: u64) -> Result<Option<Vec<(String, String)>>, Value> {
    let key = e.key();
    if let Some((at, ids)) = MODELS.lock().unwrap().as_ref().and_then(|m| m.get(&key)) {
        if at.elapsed() < MODELS_TTL {
            return Ok(Some(ids.clone()));
        }
    }
    match fetch_json(e, "/v1/models", None, down_cache_ms) {
        Ok(v) => {
            let ids = entries_of(&v);
            MODELS.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, (Instant::now(), ids.clone()));
            Ok(Some(ids))
        }
        Err(e) if not_sent(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

fn text_len(v: &Value) -> usize {
    match v {
        Value::String(s) => s.chars().count(),
        Value::Array(a) => a.iter().map(text_len).sum(),
        _ => 0,
    }
}

fn str_list(a: &Args, k: &str) -> Result<Vec<String>, Value> {
    let arr = a.m.get(k).and_then(|v| v.as_array()).ok_or_else(|| bad(format!("{} must be an array of strings", k)))?;
    if arr.is_empty() || arr.len() > MAX_ITEMS {
        return Err(bad(format!("{} must have 1..{} items", k, MAX_ITEMS)));
    }
    arr.iter().map(|x| x.as_str().map(|s| s.to_string()).ok_or_else(|| bad(format!("{} items must be strings", k)))).collect()
}

/// Build the request body for one compute action (validated).
pub(super) fn build_body(act: &str, a: &Args, model: &str) -> Result<(InferPath, Value), Value> {
    match act {
        "chat" => {
            let max_tokens = a.int("max_tokens", 1, MAX_TOKENS, DEFAULT_MAX_TOKENS)?;
            let mut messages: Vec<Value> = Vec::new();
            if let Some(m) = a.m.get("messages").filter(|v| !v.is_null()) {
                let arr = m.as_array().ok_or_else(|| bad("messages must be an array of {role,content}"))?;
                if arr.len() > MAX_MESSAGES {
                    return Err(bad(format!("messages: at most {}", MAX_MESSAGES)));
                }
                for x in arr {
                    let o = x.as_object().ok_or_else(|| bad("each message must be {role,content}"))?;
                    if o.keys().any(|k| k != "role" && k != "content") {
                        return Err(bad("message keys: role, content"));
                    }
                    let role = o.get("role").and_then(|v| v.as_str()).unwrap_or("");
                    if !matches!(role, "system" | "user" | "assistant") {
                        return Err(bad("message role must be system|user|assistant"));
                    }
                    let content = o.get("content").and_then(|v| v.as_str()).ok_or_else(|| bad("message content must be a string"))?;
                    messages.push(json!({"role": role, "content": content}));
                }
            }
            if let Some(p) = a.str("prompt")? {
                messages.push(json!({"role": "user", "content": p}));
            }
            if messages.is_empty() {
                return Err(bad("chat needs messages or prompt"));
            }
            let n: usize = messages.iter().map(|m| text_len(&m["content"])).sum();
            if n > MAX_TEXT {
                return Err(bad(format!("chat text is {} chars; cap {}", n, MAX_TEXT)));
            }
            Ok((InferPath::Chat, json!({"model": model, "messages": messages, "max_tokens": max_tokens, "stream": false})))
        }
        "embed" => {
            let input = str_list(a, "input")?;
            let n: usize = input.iter().map(|s| s.chars().count()).sum();
            if n > MAX_TEXT {
                return Err(bad(format!("input is {} chars; cap {}", n, MAX_TEXT)));
            }
            Ok((InferPath::Embed, json!({"model": model, "input": input})))
        }
        _ => {
            let query = a.req("query")?;
            let docs = str_list(a, "input")?;
            let n: usize = docs.iter().map(|s| s.chars().count()).sum::<usize>() + query.chars().count();
            if query.is_empty() || n > MAX_TEXT {
                return Err(bad(format!("rerank needs a query; query + documents cap {} chars", MAX_TEXT)));
            }
            Ok((InferPath::Rerank, json!({"model": model, "query": query, "documents": docs})))
        }
    }
}

fn round4(x: f64) -> f64 {
    (x * 10_000.0).round() / 10_000.0
}

/// Compact result per action (full = raw body, envelope-capped).
pub fn reduce(path: InferPath, v: &Value, full: bool) -> (Value, Value) {
    let usage = json!({"prompt": v["usage"]["prompt_tokens"], "completion": v["usage"]["completion_tokens"]});
    if full {
        return (v.clone(), usage);
    }
    let data = match path {
        InferPath::Chat => {
            let msg = &v["choices"][0]["message"];
            let text = msg["content"].as_str().unwrap_or("");
            let mut d = json!({"model": v["model"], "text": r::cap_str(text, 12_000), "finish": v["choices"][0]["finish_reason"], "usage": usage});
            if let Some(rc) = msg.get("reasoning_content").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                d["reasoning_chars"] = json!(rc.chars().count());
            }
            d
        }
        InferPath::Embed => {
            let rows = v["data"].as_array().cloned().unwrap_or_default();
            let mut dims = 0usize;
            let norms: Vec<f64> = rows
                .iter()
                .map(|row| {
                    let e = row["embedding"].as_array().cloned().unwrap_or_default();
                    dims = dims.max(e.len());
                    round4(e.iter().filter_map(|x| x.as_f64()).map(|x| x * x).sum::<f64>().sqrt())
                })
                .collect();
            json!({"model": v["model"], "n": rows.len(), "dims": dims, "norms": norms, "usage": usage, "vectors": "detail:\"full\""})
        }
        InferPath::Rerank => {
            let mut rows: Vec<(u64, f64)> = v["results"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|x| (x["index"].as_u64().unwrap_or(0), x.get("relevance_score").or_else(|| x.get("score")).and_then(|s| s.as_f64()).unwrap_or(0.0)))
                .collect();
            rows.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            json!({"model": v["model"], "results": rows.iter().map(|(i, s)| json!({"index": i, "score": round4(*s)})).collect::<Vec<_>>(), "usage": usage})
        }
    };
    (data, usage)
}

/// Was the model loaded before this call? One fast /status read; None when it
/// cannot be told. A cold model means the time includes a load. The probe
/// never touches the down-cache (down_cache_ms 0): its short timeout is not
/// the endpoint's, and a slow connect here must not mark modeld down for the
/// real call, `live_ids` and `new4_model list`.
pub(super) fn cold_state(e: &HttpEndpoint, model: &str) -> Option<bool> {
    fetch_json(&HttpEndpoint { timeout_ms: e.timeout_ms.min(COLD_PROBE_MS), ..e.clone() }, "/status", None, 0)
        .ok()
        .and_then(|st| st.pointer(&format!("/models/{}/state", model.replace('~', "~0").replace('/', "~1"))).and_then(|x| x.as_str()).map(|x| matches!(x, "cached" | "cold")))
}

const COLD_PROBE_MS: u64 = 1500;

pub(super) fn compute(ctx: &Ctx, act: &str, a: &Args) -> Result<Out, Value> {
    let full = a.full()?;
    let nodes: Vec<&str> = ctx.cfg.modeld_nodes.iter().map(|s| s.as_str()).collect();
    let node = a.node(&nodes, None)?;
    let model = a.req("model")?.to_string();
    if !valid_model_id(&model) {
        return Err(bad("model must be a live id from new4_model list (^[A-Za-z0-9._:/-]{1,64}$)"));
    }
    let (path, body) = build_body(act, a, &model)?;
    let op = require_op(a.str("operation_id")?)?;
    let e = ctx.cfg.modeld(&node).ok_or_else(|| err("not_configured", "no modeld on node"))?;
    let live = live_ids(&e, ctx.cfg.down_cache_ms)?;
    // Only probe a modeld that is reachable directly: a down one would just
    // add the probe's timeout before the gateway path.
    let cold = if live.is_some() { cold_state(&e, &model) } else { None };
    let started = Instant::now();
    let (v, via, rr) = match live {
        Some(entries) => {
            let ids = usable_ids(&entries, path);
            if !ids.contains(&model) {
                return Err(json!({"class": "unknown_model", "detail": format!("{} is not a live model on {}", model, node), "models": ids.iter().take(40).collect::<Vec<_>>(), "sent": false}));
            }
            let deadline = HttpEndpoint { timeout_ms: ctx.cfg.infer_timeout(&node), ..e.clone() };
            let max = if path == InferPath::Embed { EMBED_MAX_BODY } else { super::http::MAX_BODY };
            claim_op(ctx.state_dir.as_deref(), &op)?;
            mark_op_used(&op);
            match fetch_max(&deadline, path.path(), Some(&body), 0, max) {
                Ok(b) => (serde_json::from_slice::<Value>(&b).map_err(|e| err("bad_response", format!("invalid json: {}", e)))?, "http", None),
                // Refused between /v1/models and the POST: provably not run, try the gateway once.
                Err(x) if not_sent(&x) => via_gateway(ctx, &node, &model, path, &body, &op)?,
                Err(mut x) => {
                    if x["class"] == json!("timeout") {
                        x["outcome"] = json!("unknown");
                        x["detail"] = json!(format!("no answer within {} ms; the model may still be generating", deadline.timeout_ms));
                    }
                    x["node"] = json!(node);
                    x["operation_id"] = json!(op);
                    return Err(x);
                }
            }
        }
        None => via_gateway(ctx, &node, &model, path, &body, &op)?,
    };
    let ms = started.elapsed().as_millis() as u64;
    let (mut data, usage) = reduce(path, &v, full);
    if !full {
        // modeld reports the gguf path (with the node's home/user) for chat:
        // answer with the id the caller asked for.
        if let Some(m) = data.as_object_mut() {
            m.insert("model".into(), json!(model));
            if cold == Some(true) {
                m.insert("cold_start".into(), json!(true));
            }
        }
    }
    if full {
        check_full_fits(path, &v, &node, &op)?;
    }
    let tokens = format!("{}+{}", usage["prompt"].as_u64().map(|n| n.to_string()).unwrap_or("?".into()), usage["completion"].as_u64().map(|n| n.to_string()).unwrap_or("-".into()));
    let prov = format!("node={} model={} action={} via={} ms={} tokens={} op={}", node, model, act, via, ms, tokens, op);
    crate::util::log("infer", json!({"node": node, "model": model, "action": act, "via": via, "ms": ms, "tokens": tokens, "op": op}));
    if let Some(m) = data.as_object_mut() {
        m.insert("provenance".into(), json!(prov));
    } else {
        data = json!({"result": data, "provenance": prov});
    }
    Ok(Out::new(data, format!("{}:{}", if via == "http" { "http" } else { "gateway" }, if via == "http" { "modeld".to_string() } else { node.clone() }), rr))
}

/// Room left for the raw body inside the CAP_FULL envelope (src, ms,
/// receipt_ref, provenance).
const FULL_BUDGET: usize = super::CAP_FULL - 1024;

/// detail:"full" promises the raw body. The envelope would shrink an
/// over-cap body (every embedding cut to its first N dims) with only a
/// top-level `truncated`, so refuse instead and say how many inputs fit.
pub fn check_full_fits(path: InferPath, v: &Value, node: &str, op: &str) -> Result<(), Value> {
    let bytes = v.to_string().len();
    if bytes <= FULL_BUDGET {
        return Ok(());
    }
    let mut e = json!({"class": "too_large", "detail": format!("detail:\"full\" body is {} bytes; the cap is {} (vectors are never returned truncated)", bytes, FULL_BUDGET),
        "outcome": "done", "node": node, "operation_id": op});
    if path == InferPath::Embed {
        let rows = v["data"].as_array().map(|a| a.len()).unwrap_or(0).max(1);
        let per = bytes / rows + 1;
        e["n"] = json!(rows);
        e["dims"] = json!(v["data"][0]["embedding"].as_array().map(|a| a.len()).unwrap_or(0));
        e["max_inputs"] = json!(FULL_BUDGET / per);
        e["hint"] = json!("send at most max_inputs inputs per call with detail:\"full\", or use the compact result");
    }
    Err(e)
}

/// Gateway path: validate the id against the node-local /v1/models (ro- read),
/// then one POST with the caller's operation_id.
fn via_gateway(ctx: &Ctx, node: &str, model: &str, path: InferPath, body: &Value, op: &str) -> Result<(Value, &'static str, Option<Value>), Value> {
    let port = ctx.cfg.modeld_port;
    let ro = ro_operation_id("new4_model", "models");
    let list = Tpl::ModeldModels { port };
    let out = ctx.gw.shell(node, &list.render(), &ro, list.timeout_ms()).map_err(|e| norm_gw_err(e, node, &ro))?;
    if out.exit_code != 0 || out.timed_out {
        return Err(json!({"class": "unreachable", "detail": format!("n4-modeld on {} answers neither directly nor on the node (exit {})", node, out.exit_code), "node": node, "sent": false}));
    }
    let ids = serde_json::from_str::<Value>(out.stdout.trim()).map(|v| usable_ids(&entries_of(&v), path)).unwrap_or_default();
    if !ids.iter().any(|i| i == model) {
        return Err(json!({"class": "unknown_model", "detail": format!("{} is not a live model on {}", model, node), "models": ids.iter().take(40).collect::<Vec<_>>(), "sent": false}));
    }
    let max_s = ((ctx.cfg.infer_timeout(node) / 1000) as u32).clamp(5, GW_MAX_S);
    let tpl = Tpl::ModeldPost { port, path, body_b64: base64(body.to_string().as_bytes()), max_s };
    let (stdout, rr) = run_write(ctx, node, &tpl, op)?;
    let v = serde_json::from_str::<Value>(stdout.trim()).map_err(|e| err("bad_response", format!("invalid json from modeld: {}", e)))?;
    Ok((v, "gateway", rr))
}
