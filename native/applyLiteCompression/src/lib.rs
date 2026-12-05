//! Rust port of open-sse/services/compression/lite.ts `applyLiteCompression`.

use napi::bindgen_prelude::*;
use napi_derive::napi;
use regex::Regex;
use serde_json::{Map, Value};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

const DEFAULT_MAX_TOOL_LENGTH: i64 = 2000;
const MIN_MAX_TOOL_LENGTH: i64 = 256;
const MAX_MAX_TOOL_LENGTH: i64 = 1_000_000;
const TRUNCATION_MARKER: &str = "\n...[truncated]";
const ELISION_RESERVE: usize = 32;
const TAIL_SHARE: f64 = 0.3;
const MIN_LINES_FOR_TAIL: usize = 10;
const TOOL_TRUNCATION_LOOKBACK: usize = 80;
const TECH_WHITESPACE: &str = "whitespace";
const TECH_SYSTEM_DEDUP: &str = "system-dedup";
const TECH_TOOL_COMPRESS: &str = "tool-compress";
const TECH_REDUNDANT_REMOVE: &str = "redundant-remove";
const TECH_IMAGE_PLACEHOLDER: &str = "image-placeholder";

// ---------------------------------------------------------------- utf16 helpers

fn to_u16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// JS `String.prototype.slice(start, end)` with negative-index clamping.
fn js_slice(units: &[u16], start: i64, end: i64) -> String {
    let len = units.len() as i64;
    let resolve = |mut i: i64| -> usize {
        if i < 0 {
            i += len;
            if i < 0 {
                i = 0;
            }
        }
        if i > len {
            i = len;
        }
        i as usize
    };
    let s = resolve(start);
    let e = resolve(end);
    if s >= e {
        return String::new();
    }
    String::from_utf16_lossy(&units[s..e])
}

/// JS `String.prototype.slice(start)` to end.
fn js_slice_end(units: &[u16], start: i64) -> String {
    let len = units.len() as i64;
    let s = if start < 0 {
        let i = start + len;
        if i < 0 {
            0
        } else {
            i
        }
    } else if start > len {
        len
    } else {
        start
    };
    String::from_utf16_lossy(&units[s as usize..])
}

/// JS `String.prototype.indexOf(needle, from)` over UTF-16 code units.
fn index_of_u16(units: &[u16], needle: &str, from: usize) -> i64 {
    let pat = to_u16(needle);
    if pat.is_empty() {
        return from.min(units.len()) as i64;
    }
    if units.len() < pat.len() || from >= units.len() {
        return -1;
    }
    let mut i = from;
    while i + pat.len() <= units.len() {
        if &units[i..i + pat.len()] == pat.as_slice() {
            return i as i64;
        }
        i += 1;
    }
    -1
}

fn utf16_len(s: &str) -> usize {
    s.chars().map(|c| if (c as u32) > 0xFFFF { 2 } else { 1 }).sum()
}

// ---------------------------------------------------------------- regexes

fn re_base64() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"data:image/[a-z0-9.+-]+;base64,[A-Za-z0-9+/=]+").unwrap())
}

fn re_trailing_ws() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)[ \t]+$").unwrap())
}

fn re_newlines() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\n{3,}").unwrap())
}

fn re_mimo_pro1() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?:^|/)mimo-v2\.5-pro(?:$|[:/])").unwrap())
}

fn re_mimo_pro2() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?:^|/)mimo-v2-pro(?:$|[:/])").unwrap())
}

const VISION_MODEL_ID_FRAGMENTS: &[&str] = &[
    "pixtral",
    "llava",
    "bakllava",
    "qwen-vl",
    "qwen2-vl",
    "qwen2.5-vl",
    "qwen3-vl",
    "qvq",
    "internvl",
    "minicpm-v",
    "moondream",
    "mimo-vl",
    "mimo-v2.5",
    "mimo-v2.6-pro",
    "mimo-v2.6-flash",
    "step-3.7-flash",
    "kimi-vl",
    "glm-4v",
    "glm-4.5v",
    "glm-4.6v",
    "glm-5.3-flash",
    "gpt-4o",
    "gpt-4.1",
    "gpt-4-turbo",
    "gpt-4-vision",
    "gpt-5",
    "gemini-1.5",
    "gemini-2",
    "gemini-3",
    "gemini-4",
    "gemini-exp",
    "claude-3",
    "claude-fable",
    "claude-opus-4",
    "claude-sonnet-4",
    "claude-haiku-4",
    "mistral-medium-3",
    "minimax-m3",
    "kimi-k2.",
    "hcx-005",
    "-vision",
    "multimodal",
];

fn is_vision_model_id(model_id: &str) -> bool {
    if model_id.is_empty() {
        return false;
    }
    let provider = model_id.trim().to_lowercase();
    let provider = provider.split('/').next().unwrap_or("");
    if provider == "cloudflare-playground" || provider == "cfp" {
        return false;
    }
    let normalized = model_id.to_lowercase();
    if re_mimo_pro1().is_match(&normalized) || re_mimo_pro2().is_match(&normalized) {
        return false;
    }
    VISION_MODEL_ID_FRAGMENTS.iter().any(|f| normalized.contains(f))
}

// ---------------------------------------------------------------- options

#[derive(Default)]
struct Options {
    preserve_system_prompt: bool,
    preserve_tool_whitespace: bool,
    compress_tool_results_disabled: bool,
    supports_vision_present: bool,
    supports_vision_false: bool,
    max_tool_length: Option<i64>,
    model: Option<String>,
}

fn parse_options(options: &Value) -> Options {
    let mut o = Options::default();
    let obj = match options.as_object() {
        Some(m) => m,
        None => return o,
    };
    if obj.get("preserveSystemPrompt").and_then(|v| v.as_bool()) == Some(true) {
        o.preserve_system_prompt = true;
    }
    if obj.get("preserveToolWhitespace").and_then(|v| v.as_bool()) == Some(true) {
        o.preserve_tool_whitespace = true;
    }
    if obj.get("compressToolResults").and_then(|v| v.as_bool()) == Some(false) {
        o.compress_tool_results_disabled = true;
    }
    if let Some(v) = obj.get("supportsVision") {
        if let Some(b) = v.as_bool() {
            o.supports_vision_present = true;
            if !b {
                o.supports_vision_false = true;
            }
        }
    }
    if let Some(v) = obj.get("maxToolLength") {
        if let Some(n) = v.as_f64() {
            if n.is_finite() {
                o.max_tool_length = Some(n as i64);
            }
        }
    }
    if let Some(s) = obj.get("model").and_then(|v| v.as_str()) {
        o.model = Some(s.to_string());
    }
    o
}

fn env_int(name: &str, fallback: i64) -> i64 {
    let raw = match std::env::var(name) {
        Ok(v) => v,
        Err(_) => return fallback,
    };
    if raw.is_empty() {
        return fallback;
    }
    let parsed: f64 = match raw.trim().parse() {
        Ok(n) => n,
        Err(_) => return fallback,
    };
    if !parsed.is_finite() {
        return fallback;
    }
    let n = parsed.floor() as i64;
    if n < MIN_MAX_TOOL_LENGTH || n > MAX_MAX_TOOL_LENGTH {
        return fallback;
    }
    n
}

fn resolve_lite_max_tool_length(max_tool_length: Option<i64>) -> i64 {
    if let Some(n) = max_tool_length {
        if n >= MIN_MAX_TOOL_LENGTH && n <= MAX_MAX_TOOL_LENGTH {
            return n;
        }
    }
    env_int("OMNIROUTE_LITE_MAX_TOOL_LENGTH", DEFAULT_MAX_TOOL_LENGTH)
}

// ---------------------------------------------------------------- body helpers

fn role_of(msg: &Value) -> &str {
    msg.get("role").and_then(|r| r.as_str()).unwrap_or("")
}

/// JS object spread `{...obj, key: value}` — preserves key order, replacing in
/// place when the key exists, appending otherwise.
fn set_key(obj: &Map<String, Value>, key: &str, value: Value) -> Map<String, Value> {
    let mut out = obj.clone();
    match out.get_mut(key) {
        Some(slot) => *slot = value,
        None => {
            out.insert(key.to_string(), value);
        }
    }
    out
}

fn body_with_messages(body: &Value, messages: Vec<Value>) -> Value {
    let map = body.as_object().cloned().unwrap_or_default();
    Value::Object(set_key(&map, "messages", Value::Array(messages)))
}

fn messages_of(body: &Value) -> Option<&Vec<Value>> {
    body.get("messages").and_then(|m| m.as_array())
}

// ---------------------------------------------------------------- token estimate

fn encoded_string_length(s: &str, strip_base64: bool) -> usize {
    let target: std::borrow::Cow<str> = if strip_base64 {
        re_base64().replace_all(s, "")
    } else {
        std::borrow::Cow::Borrowed(s)
    };
    let mut len: usize = 2;
    let units: Vec<u16> = target.encode_utf16().collect();
    let n = units.len();
    let mut i = 0;
    while i < n {
        let code = units[i];
        match code {
            0x22 | 0x5c => len += 2,
            0x08 | 0x09 | 0x0a | 0x0c | 0x0d => len += 2,
            c if c < 0x20 => len += 6,
            c if (0xd800..=0xdfff).contains(&c) => {
                let is_high = c <= 0xdbff;
                let next = if is_high && i + 1 < n { units[i + 1] } else { 0 };
                let paired = is_high && (0xdc00..=0xdfff).contains(&next);
                if paired {
                    len += 2;
                    i += 1;
                } else {
                    len += 6;
                }
            }
            _ => len += 1,
        }
        i += 1;
    }
    len
}

fn js_number_string(v: f64) -> String {
    if v == 0.0 {
        return "0".to_string();
    }
    if v.fract() == 0.0 && v.abs() < 1e21 {
        return format!("{}", v as i64);
    }
    format!("{:?}", v)
}

fn length_of(value: &Value, strip: bool) -> usize {
    match value {
        Value::Null => 4,
        Value::Bool(b) => {
            if *b {
                4
            } else {
                5
            }
        }
        Value::Number(n) => match n.as_f64() {
            Some(f) if f.is_finite() => js_number_string(f).len(),
            Some(_) => 4,
            None => n.to_string().len(),
        },
        Value::String(s) => encoded_string_length(s, strip),
        Value::Array(items) => {
            let mut len = 2;
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    len += 1;
                }
                len += length_of(item, strip);
            }
            len
        }
        Value::Object(map) => {
            let mut len = 2;
            let mut first = true;
            for (k, v) in map.iter() {
                if !first {
                    len += 1;
                }
                first = false;
                len += encoded_string_length(k, false) + 1 + length_of(v, strip);
            }
            len
        }
    }
}

fn estimate_compression_tokens(value: &Value) -> i64 {
    // On these bodies (no image blocks, length far above MAX_EXACT_TOKEN_COUNT_CHARS)
    // estimateCompressionTokens resolves to the char heuristic: ceil(jsonLen/4).
    let len = length_of(value, true) as f64;
    (len / 4.0).ceil() as i64
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------- truncate

fn is_word_char(units: &[u16], i: usize) -> bool {
    if i >= units.len() {
        return false;
    }
    let c = units[i];
    // JS /\S/ — not Unicode whitespace.
    !matches!(c,
        0x09 | 0x0a | 0x0b | 0x0c | 0x0d | 0x20 | 0x85 | 0xa0 | 0x1680
        | 0x2000..=0x200a | 0x2028 | 0x2029 | 0x202f | 0x205f | 0x3000 | 0xfeff)
}

fn find_whitespace_backward(units: &[u16], cut_index: usize) -> i64 {
    let window_start = cut_index.saturating_sub(TOOL_TRUNCATION_LOOKBACK);
    let mut i = cut_index as i64;
    while i > window_start as i64 {
        if !is_word_char(units, (i - 1) as usize) {
            return i - 1;
        }
        i -= 1;
    }
    -1
}

fn find_whitespace_forward(units: &[u16], cut_index: usize) -> i64 {
    let window_end = units.len().min(cut_index + TOOL_TRUNCATION_LOOKBACK);
    let mut i = cut_index;
    while i < window_end {
        if !is_word_char(units, i) {
            return i as i64;
        }
        i += 1;
    }
    -1
}

fn back_off_to_word_boundary(units: &[u16], cut_index: usize) -> usize {
    let cut = cut_index.min(units.len());
    let prev_non_word = cut == 0 || !is_word_char(units, cut - 1);
    let at_non_word = !is_word_char(units, cut);
    if prev_non_word || at_non_word {
        return cut;
    }
    let backward = find_whitespace_backward(units, cut);
    if backward != -1 {
        return backward as usize;
    }
    let forward = find_whitespace_forward(units, cut);
    if forward != -1 {
        return forward as usize;
    }
    cut
}

fn has_more_lines_than(units: &[u16], line_count: usize) -> bool {
    let mut index: i64 = -1;
    for _ in 0..line_count {
        index = index_of_u16(units, "\n", (index + 1) as usize);
        if index == -1 {
            return false;
        }
    }
    true
}

fn find_tail_start(units: &[u16], tail_budget: usize) -> i64 {
    let len = units.len();
    let search_from = len.saturating_sub(tail_budget);
    let newline = index_of_u16(units, "\n", search_from);
    if newline == -1 || (newline as usize) + 1 >= len {
        return -1;
    }
    newline + 1
}

fn truncate_tool_text(text: &str, max_length: i64) -> String {
    let units = to_u16(text);
    let marker_len = utf16_len(TRUNCATION_MARKER);
    let budget_length = max_length as usize - marker_len - ELISION_RESERVE;
    if budget_length > 0 && has_more_lines_than(&units, MIN_LINES_FOR_TAIL) {
        let head_cut_raw = (budget_length as f64 * (1.0 - TAIL_SHARE)).ceil() as usize;
        let head_cut = back_off_to_word_boundary(&units, head_cut_raw);
        let tail_start = find_tail_start(&units, budget_length - head_cut);
        if tail_start > head_cut as i64 {
            // JS: text.slice(headCut, tailStart).split("\n").length
            let elided_units = &units[head_cut..tail_start as usize];
            let mut elided = 1usize;
            let mut pos = 0usize;
            loop {
                let f = index_of_u16(elided_units, "\n", pos);
                if f == -1 {
                    break;
                }
                elided += 1;
                pos = (f as usize) + 1;
            }
            let tail = js_slice_end(&units, tail_start);
            let head = js_slice(&units, 0, head_cut as i64);
            return format!(
                "{}\n... [{} lines elided] ...\n{}{}",
                head, elided, tail, TRUNCATION_MARKER
            );
        }
    }
    let cut_index = back_off_to_word_boundary(&units, max_length as usize);
    let head = js_slice(&units, 0, cut_index as i64);
    format!("{}{}", head, TRUNCATION_MARKER)
}

// ---------------------------------------------------------------- passes

fn collapse_whitespace(body: &Value, o: &Options) -> (Value, bool) {
    let messages = match messages_of(body) {
        Some(m) => m,
        None => return (body.clone(), false),
    };
    let mut changed = false;
    let mut out: Vec<Value> = Vec::with_capacity(messages.len());
    for msg in messages.iter() {
        let role = role_of(msg);
        if o.preserve_system_prompt && role == "system" {
            out.push(msg.clone());
            continue;
        }
        if o.preserve_tool_whitespace && role == "tool" {
            out.push(msg.clone());
            continue;
        }
        let content = match msg.get("content").and_then(|c| c.as_str()) {
            Some(s) => s,
            None => {
                out.push(msg.clone());
                continue;
            }
        };
        let step1 = re_trailing_ws().replace_all(content, "");
        let normalized = re_newlines().replace_all(&step1, "\n\n");
        if normalized != content {
            changed = true;
            out.push(Value::Object(set_key(
                msg.as_object().unwrap_or(&Map::new()),
                "content",
                Value::String(normalized.into_owned()),
            )));
        } else {
            out.push(msg.clone());
        }
    }
    if !changed {
        return (body.clone(), false);
    }
    (body_with_messages(body, out), true)
}

fn dedup_system_prompt(body: &Value, o: &Options) -> (Value, bool) {
    let messages = match messages_of(body) {
        Some(m) => m,
        None => return (body.clone(), false),
    };
    if o.preserve_system_prompt {
        return (body.clone(), false);
    }
    let mut seen: std::collections::HashSet<Vec<u16>> = std::collections::HashSet::new();
    let mut applied = false;
    let mut out: Vec<Value> = Vec::with_capacity(messages.len());
    for msg in messages.iter() {
        if role_of(msg) != "system" {
            out.push(msg.clone());
            continue;
        }
        let content = match msg.get("content").and_then(|c| c.as_str()) {
            Some(s) => s,
            None => {
                out.push(msg.clone());
                continue;
            }
        };
        // JS: content.trim().slice(0, 200) — UTF-16 code units.
        let trimmed = content.trim();
        let units = to_u16(trimmed);
        let key = js_slice(&units, 0, 200);
        if !seen.insert(to_u16(&key)) {
            applied = true;
            continue;
        }
        out.push(msg.clone());
    }
    if !applied {
        return (body.clone(), false);
    }
    (body_with_messages(body, out), true)
}

fn truncate_text_part(part: &Value, max_length: i64) -> Option<Value> {
    let obj = part.as_object()?;
    if obj.get("type").and_then(|t| t.as_str()) != Some("text") {
        return None;
    }
    let text = obj.get("text")?.as_str()?;
    if utf16_len(text) <= max_length as usize {
        return None;
    }
    Some(Value::Object(set_key(
        obj,
        "text",
        Value::String(truncate_tool_text(text, max_length)),
    )))
}

fn truncate_tool_result_block(block: &Value, max_length: i64) -> Option<Value> {
    let obj = block.as_object()?;
    if obj.get("type").and_then(|t| t.as_str()) != Some("tool_result") {
        return None;
    }
    let inner = obj.get("content")?;
    if let Some(s) = inner.as_str() {
        if utf16_len(s) <= max_length as usize {
            return None;
        }
        return Some(Value::Object(set_key(
            obj,
            "content",
            Value::String(truncate_tool_text(s, max_length)),
        )));
    }
    let inner_arr = inner.as_array()?;
    let mut inner_applied = false;
    let mut new_inner: Vec<Value> = Vec::with_capacity(inner_arr.len());
    for part in inner_arr.iter() {
        match truncate_text_part(part, max_length) {
            Some(new_part) => {
                inner_applied = true;
                new_inner.push(new_part);
            }
            None => new_inner.push(part.clone()),
        }
    }
    if !inner_applied {
        return None;
    }
    Some(Value::Object(set_key(
        obj,
        "content",
        Value::Array(new_inner),
    )))
}

fn is_responses_tool_output_message(msg: &Value) -> bool {
    let obj = match msg.as_object() {
        Some(o) => o,
        None => return false,
    };
    obj.get("role").and_then(|r| r.as_str()) == Some("tool")
        && obj.contains_key("codexResponseItemMeta")
}

fn compress_tool_results(body: &Value, o: &Options) -> (Value, bool) {
    let messages = match messages_of(body) {
        Some(m) => m,
        None => return (body.clone(), false),
    };
    let max_tool_length = resolve_lite_max_tool_length(o.max_tool_length);

    let last_assistant = messages.iter().rposition(|m| role_of(m) == "assistant");
    let mut trailing_tool_start = messages.len();
    while trailing_tool_start > 0
        && is_responses_tool_output_message(&messages[trailing_tool_start - 1])
    {
        trailing_tool_start -= 1;
    }
    let current_turn_start = match last_assistant {
        Some(i) => (i + 1).min(trailing_tool_start),
        None => trailing_tool_start,
    };

    let mut applied = false;
    let mut out: Vec<Value> = Vec::with_capacity(messages.len());
    for (index, msg) in messages.iter().enumerate() {
        if index >= current_turn_start {
            out.push(msg.clone());
            continue;
        }
        if role_of(msg) == "tool" {
            if let Some(s) = msg.get("content").and_then(|c| c.as_str()) {
                if utf16_len(s) <= max_tool_length as usize {
                    out.push(msg.clone());
                } else {
                    applied = true;
                    out.push(Value::Object(set_key(
                        msg.as_object().unwrap_or(&Map::new()),
                        "content",
                        Value::String(truncate_tool_text(s, max_tool_length)),
                    )));
                }
                continue;
            }
        }
        if role_of(msg) == "user" {
            if let Some(content) = msg.get("content").and_then(|c| c.as_array()) {
                let mut changed = false;
                let mut new_content: Vec<Value> = Vec::with_capacity(content.len());
                for block in content.iter() {
                    match truncate_tool_result_block(block, max_tool_length) {
                        Some(nb) => {
                            changed = true;
                            new_content.push(nb);
                        }
                        None => new_content.push(block.clone()),
                    }
                }
                if changed {
                    applied = true;
                    out.push(Value::Object(set_key(
                        msg.as_object().unwrap_or(&Map::new()),
                        "content",
                        Value::Array(new_content),
                    )));
                    continue;
                }
            }
        }
        out.push(msg.clone());
    }
    if !applied {
        return (body.clone(), false);
    }
    (body_with_messages(body, out), true)
}

fn remove_redundant_content(body: &Value, o: &Options) -> (Value, bool) {
    let messages = match messages_of(body) {
        Some(m) => m,
        None => return (body.clone(), false),
    };
    let mut applied = false;
    let mut out: Vec<Value> = Vec::with_capacity(messages.len());
    for (i, msg) in messages.iter().enumerate() {
        let role = role_of(msg);
        if o.preserve_system_prompt && role == "system" {
            out.push(msg.clone());
            continue;
        }
        // contentStr = string content, or JSON.stringify of non-string content.
        let content_str: Option<String> = match msg.get("content") {
            Some(c) if c.is_string() => c.as_str().map(|s| s.to_string()),
            Some(c) => Some(c.to_string()),
            None => None,
        };
        // TS compares against body.messages[i - 1] — the previous *input* message.
        let drop = if i == 0 {
            false
        } else {
            let prev = &messages[i - 1];
            role != "tool"
                && role_of(prev) == role
                && prev.get("content").and_then(|c| c.as_str()).is_some()
                && prev.get("content").and_then(|c| c.as_str()) == content_str.as_deref()
        };
        if drop {
            applied = true;
            continue;
        }
        out.push(msg.clone());
    }
    if !applied {
        return (body.clone(), false);
    }
    (body_with_messages(body, out), true)
}

fn replace_image_urls(body: &Value, o: &Options) -> (Value, bool) {
    let messages = match messages_of(body) {
        Some(m) => m,
        None => return (body.clone(), false),
    };
    let strip_images = if o.supports_vision_present {
        o.supports_vision_false
    } else if let Some(model) = &o.model {
        !is_vision_model_id(model)
    } else {
        false
    };
    if !strip_images {
        return (body.clone(), false);
    }
    let mut applied = false;
    let mut out: Vec<Value> = Vec::with_capacity(messages.len());
    for msg in messages.iter() {
        let content = match msg.get("content").and_then(|c| c.as_array()) {
            Some(c) => c,
            None => {
                out.push(msg.clone());
                continue;
            }
        };
        let mut changed = false;
        let mut new_content: Vec<Value> = Vec::with_capacity(content.len());
        for part in content.iter() {
            let replaced = (|| -> Option<Value> {
                let obj = part.as_object()?;
                if obj.get("type").and_then(|t| t.as_str()) != Some("image_url") {
                    return None;
                }
                let image_url = obj.get("image_url")?.as_object()?;
                let url_val = image_url.get("url")?;
                if url_val.is_null() {
                    return None;
                }
                let url_str = if let Some(s) = url_val.as_str() {
                    s.to_string()
                } else if let Some(n) = url_val.as_f64() {
                    js_number_string(n)
                } else if let Some(b) = url_val.as_bool() {
                    b.to_string()
                } else {
                    return None;
                };
                if !url_str.starts_with("data:image/") {
                    return None;
                }
                applied = true;
                let units = to_u16(&url_str);
                let slash = index_of_u16(&units, "/", 0);
                let semi = index_of_u16(&units, ";", 0);
                let format = js_slice(&units, slash + 1, semi);
                let format = if format.is_empty() { "unknown" } else { &format };
                let mut new_part = obj.clone();
                new_part.insert("type".to_string(), Value::String("text".to_string()));
                new_part.insert(
                    "text".to_string(),
                    Value::String(format!("[image: {}]", format)),
                );
                Some(Value::Object(new_part))
            })();
            match replaced {
                Some(np) => {
                    changed = true;
                    new_content.push(np);
                }
                None => new_content.push(part.clone()),
            }
        }
        if changed {
            out.push(Value::Object(set_key(
                msg.as_object().unwrap_or(&Map::new()),
                "content",
                Value::Array(new_content),
            )));
        } else {
            out.push(msg.clone());
        }
    }
    if !applied {
        return (body.clone(), false);
    }
    (body_with_messages(body, out), true)
}

// ---------------------------------------------------------------- entry

#[napi(js_name = "applyLiteCompression", catch_unwind)]
pub fn apply_lite_compression(
    body: serde_json::Value,
    options: Option<serde_json::Value>,
) -> Result<serde_json::Value> {
    let opts_val = options.unwrap_or(Value::Null);
    let o = parse_options(&opts_val);

    let mut techniques: Vec<Value> = Vec::with_capacity(5);

    let (mut current, applied) = collapse_whitespace(&body, &o);
    if applied {
        techniques.push(Value::String(TECH_WHITESPACE.into()));
    }

    let (next, applied) = dedup_system_prompt(&current, &o);
    current = next;
    if applied {
        techniques.push(Value::String(TECH_SYSTEM_DEDUP.into()));
    }

    if !o.compress_tool_results_disabled {
        let (next, applied) = compress_tool_results(&current, &o);
        current = next;
        if applied {
            techniques.push(Value::String(TECH_TOOL_COMPRESS.into()));
        }
    }

    let (next, applied) = remove_redundant_content(&current, &o);
    current = next;
    if applied {
        techniques.push(Value::String(TECH_REDUNDANT_REMOVE.into()));
    }

    let (next, applied) = replace_image_urls(&current, &o);
    current = next;
    if applied {
        techniques.push(Value::String(TECH_IMAGE_PLACEHOLDER.into()));
    }

    let compressed = !techniques.is_empty();

    let mut out = Map::new();
    out.insert("body".to_string(), current.clone());
    out.insert("compressed".to_string(), Value::Bool(compressed));
    if compressed {
        let original_tokens = estimate_compression_tokens(&body);
        let compressed_tokens = estimate_compression_tokens(&current);
        let savings_percent = if original_tokens > 0 {
            let raw = ((original_tokens - compressed_tokens) as f64
                / original_tokens as f64)
                * 10000.0;
            (raw + 0.5).floor() / 100.0
        } else {
            0.0
        };
        let mut stats = Map::new();
        stats.insert(
            "originalTokens".to_string(),
            Value::Number(serde_json::Number::from(original_tokens)),
        );
        stats.insert(
            "compressedTokens".to_string(),
            Value::Number(serde_json::Number::from(compressed_tokens)),
        );
        stats.insert(
            "savingsPercent".to_string(),
            Value::Number(serde_json::Number::from_f64(savings_percent).unwrap()),
        );
        stats.insert("techniquesUsed".to_string(), Value::Array(techniques));
        stats.insert("mode".to_string(), Value::String("lite".into()));
        stats.insert(
            "timestamp".to_string(),
            Value::Number(serde_json::Number::from(now_ms())),
        );
        out.insert("stats".to_string(), Value::Object(stats));
    } else {
        out.insert("stats".to_string(), Value::Null);
    }
    Ok(Value::Object(out))
}
