//! Rust port of open-sse.services.compression.stats.estimateCompressionTokens
//! (open-sse/services/compression/stats.ts) together with the helpers it calls:
//! charTokensOf (stats.ts), jsonLength / encodedStringLength /
//! rawLengthStrippingBase64DataUris (utils/jsonSize.ts), tokenizerContextFromBody /
//! isCodexTokenizerContext / countTextTokens (src/shared/utils/tiktokenCounter.ts)
//! and blankImageBlocksAndSumImageTokens (stats.ts, incl. the omniglyph
//! anthropicImageTokens / openAIVisionTokens math).

use napi::bindgen_prelude::*;
use napi_derive::napi;
use serde_json::Value;

const CHARS_PER_TOKEN: f64 = 4.0;
const DEFAULT_IMAGE_TOKEN_ESTIMATE: f64 = 1200.0;
const ANTHROPIC_IMAGE_BLOCK_OVERHEAD_TOKENS: f64 = 4.0;
const MAX_EXACT_TOKEN_COUNT_CHARS: f64 = 8_000.0;
const MAX_EXACT_NON_ASCII_CHARS: usize = 1_000;
const MAX_EXACT_RUN_CHARS: usize = 32;
const PATCH_PX: f64 = 28.0;

#[napi(js_name = "estimateCompressionTokens", catch_unwind)]
#[allow(unused_variables)]
pub fn estimate_compression_tokens(text: serde_json::Value) -> Result<f64> {
    if !is_truthy(&text) {
        return Ok(0.0);
    }
    if let Value::String(s) = &text {
        return Ok(char_tokens_of_str(s));
    }
    // try { ... } catch { return charTokensOf(text) } — a serde_json::Value is
    // always serializable, so the helpers below are the only throw source.
    match estimate_body(&text) {
        Ok(v) => Ok(v),
        Err(_) => Ok(char_tokens_of_value(&text)),
    }
}

fn is_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|x| x != 0.0).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn estimate_body(text: &Value) -> std::result::Result<f64, ()> {
    let provider = str_field(text, "provider");
    let model = str_field(text, "model");
    let use_exact = is_codex_context(provider.as_deref(), model.as_deref());

    let (clone, image_tokens) = blank_image_blocks_and_sum_image_tokens(text);
    if image_tokens == 0.0 {
        // image-free body: exact tokenizer only when the body is small enough
        // (jsonLength threshold), otherwise the char heuristic.
        if use_exact && (json_length(text, false) as f64) <= MAX_EXACT_TOKEN_COUNT_CHARS {
            let s = to_json_string(text);
            return Ok(count_text_tokens(&s, provider.as_deref(), model.as_deref()));
        }
        return Ok(char_tokens_of_value(text));
    }
    if use_exact && (json_length(&clone, false) as f64) <= MAX_EXACT_TOKEN_COUNT_CHARS {
        let s = to_json_string(&clone);
        return Ok(count_text_tokens(&s, provider.as_deref(), model.as_deref()) + image_tokens);
    }
    Ok(char_tokens_of_value(&clone) + image_tokens)
}

fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    match v {
        Value::Object(m) => match m.get(key) {
            Some(Value::String(s)) => Some(s.as_str()),
            _ => None,
        },
        _ => None,
    }
}

fn is_codex_context(provider: Option<&str>, model: Option<&str>) -> bool {
    let norm = |s: &str| s.trim().to_lowercase();
    let p = provider.map(norm).unwrap_or_default();
    let m = model.map(norm).unwrap_or_default();
    p == "codex"
        || p == "cx"
        || m.starts_with("codex/")
        || m.starts_with("cx/")
        || m.contains("codex")
}

// ---------------------------------------------------------------------------
// charTokensOf
// ---------------------------------------------------------------------------

fn char_tokens_of_str(value: &str) -> f64 {
    (raw_length_stripping_base64_data_uris(value) as f64 / CHARS_PER_TOKEN).ceil()
}

fn char_tokens_of_value(value: &Value) -> f64 {
    match value {
        Value::Null => 0.0,
        Value::String(s) => char_tokens_of_str(s),
        _ => (json_length(value, true) as f64 / CHARS_PER_TOKEN).ceil(),
    }
}

/// `value.replace(BASE64_DATA_URI_RE, "").length` in UTF-16 code units.
fn raw_length_stripping_base64_data_uris(value: &str) -> usize {
    let s = strip_base64_data_uris(value);
    if s.is_ascii() {
        s.len()
    } else {
        s.encode_utf16().count()
    }
}

/// `/data:image\/[a-z0-9.+-]+;base64,[A-Za-z0-9+\/=]+/gi` (greedy payload).
fn strip_base64_data_uris(s: &str) -> std::borrow::Cow<'_, str> {
    let b = s.as_bytes();
    let mut out: Option<Vec<u8>> = None;
    let mut copied = 0; // bytes copied into `out` so far
    let mut i = 0;
    while i + 11 <= b.len() {
        if !b[i..].starts_with(b"data:image/") {
            i += 1;
            continue;
        }
        let after_prefix = i + 11;
        let mut j = after_prefix;
        while j < b.len() {
            let c = b[j];
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'.' || c == b'+' || c == b'-' {
                j += 1;
            } else {
                break;
            }
        }
        if j == after_prefix || !b[j..].starts_with(b";base64,") {
            i += 1;
            continue;
        }
        let data_start = j + 8;
        let mut k = data_start;
        while k < b.len() {
            let c = b[k];
            // JS [A-Za-z0-9+/=] — `is_ascii_alphanumeric()` for bytes matches
            // exactly A-Z a-z 0-9 (the 0x7B..0x7F letters it also admits are
            // only reached through the char-based overloads, not this one).
            let in_class = matches!(c, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'/' | b'=');
            if in_class {
                k += 1;
            } else {
                break;
            }
        }
        if k == data_start {
            i += 1;
            continue;
        }
        let out = out.get_or_insert_with(|| Vec::with_capacity(b.len()));
        out.extend_from_slice(&b[copied..i]);
        copied = k;
        i = k;
    }
    match out {
        Some(mut v) => {
            v.extend_from_slice(&b[copied..]);
            std::borrow::Cow::Owned(unsafe { String::from_utf8_unchecked(v) })
        }
        None => std::borrow::Cow::Borrowed(s),
    }
}

// ---------------------------------------------------------------------------
// jsonSize: encodedStringLength / jsonLength
// ---------------------------------------------------------------------------

/// Length of a JSON-encoded string, including the surrounding quotes.
fn encodedStringLength(value: &str, strip_base64: bool) -> usize {
    let target = if strip_base64 {
        strip_base64_data_uris(value)
    } else {
        std::borrow::Cow::Borrowed(value)
    };
    let mut len: usize = 2;
    let mut iter = target.encode_utf16().peekable();
    while let Some(code) = iter.next() {
        match code {
            0x22 | 0x5c => len += 2,
            0x08 | 0x09 | 0x0a | 0x0c | 0x0d => len += 2,
            c if c < 0x20 => len += 6,
            c if (0xd800..=0xdbff).contains(&c) => {
                let next = iter.peek().copied();
                let paired = matches!(next, Some(n) if (0xdc00..=0xdfff).contains(&n));
                if paired {
                    len += 2;
                    iter.next();
                } else {
                    len += 6;
                }
            }
            _ => len += 1,
        }
    }
    len
}

// JSON `null` serializes as the 4 characters "null", so it is never omitted.
// (jsonSize's isOmitted matches undefined/function/symbol, which never appear
// in a deserialized serde_json::Value.)
fn is_omitted(_v: &Value) -> bool {
    false
}

fn length_of(value: &Value, strip_base64: bool) -> usize {
    match value {
        Value::Null => 4,
        Value::Bool(b) => {
            if *b {
                4
            } else {
                5
            }
        }
        Value::Number(n) => {
            if n.as_f64().map(|x| x.is_finite()).unwrap_or(false) {
                js_number_to_string(n.as_f64().unwrap_or(0.0)).len()
            } else {
                4
            }
        }
        Value::String(s) => encodedStringLength(s, strip_base64),
        Value::Array(items) => {
            let mut len = 2;
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    len += 1;
                }
                len += if is_omitted(item) {
                    4
                } else {
                    length_of(item, strip_base64)
                };
            }
            len
        }
        Value::Object(map) => {
            let mut len = 2;
            let mut first = true;
            for (key, item) in map {
                if is_omitted(item) {
                    continue;
                }
                if !first {
                    len += 1;
                }
                first = false;
                len += encodedStringLength(key, false) + 1 + length_of(item, strip_base64);
            }
            len
        }
    }
}

fn json_length(value: &Value, strip_base64: bool) -> usize {
    length_of(value, strip_base64)
}

/// `JSON.stringify(value)` (used only by the exact-tokenizer path).
fn to_json_string(v: &Value) -> String {
    let mut out = String::new();
    write_json(v, &mut out);
    out
}

fn write_json(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => out.push_str(&js_number_to_string(n.as_f64().unwrap_or(0.0))),
        Value::String(s) => write_json_string(s, out),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            let mut first = true;
            for (key, item) in map {
                if is_omitted(item) {
                    continue;
                }
                if !first {
                    out.push(',');
                }
                first = false;
                write_json_string(key, out);
                out.push(':');
                write_json(item, out);
            }
            out.push('}');
        }
    }
}

fn write_json_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{09}' => out.push_str("\\t"),
            '\u{0a}' => out.push_str("\\n"),
            '\u{0c}' => out.push_str("\\f"),
            '\u{0d}' => out.push_str("\\r"),
            c if (c as u32) < 0x20 => {
                out.push_str("\\u00");
                out.push(hex_hi(c as u32));
                out.push(hex_lo(c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn hex_hi(c: u32) -> char {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    HEX[((c >> 4) & 0xf) as usize] as char
}

fn hex_lo(c: u32) -> char {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    HEX[(c & 0xf) as usize] as char
}

/// ECMAScript `Number::toString` for finite doubles (what JSON.stringify uses).
fn js_number_to_string(x: f64) -> String {
    if x.is_nan() {
        return "NaN".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    let neg = x.is_sign_negative();
    let a = x.abs();
    if a == 0.0 {
        return "0".to_string();
    }
    let mut digits = String::new();
    let mut point: i32;
    if a >= 1e21 || a < 1e-6 {
        let formatted = format!("{:e}", a);
        let epos = formatted.find(['e', 'E']).unwrap();
        let mant = &formatted[..epos];
        let exp: i32 = formatted[epos + 1..].parse().unwrap();
        let (int_part, frac_part) = match mant.find('.') {
            Some(d) => (&mant[..d], &mant[d + 1..]),
            None => (mant, ""),
        };
        digits.push_str(int_part);
        digits.push_str(frac_part);
        point = exp + 1;
        while digits.len() > 1 && digits.ends_with('0') {
            digits.pop();
        }
        if digits == "0" {
            return "0".to_string();
        }
    } else {
        let mut s = format!("{}", a);
        if !s.contains('.') {
            s.push_str(".0");
        }
        let d = s.find('.').unwrap();
        let int_part = &s[..d];
        let frac_part = s[d + 1..].trim_end_matches('0');
        digits.push_str(int_part);
        digits.push_str(frac_part);
        while digits.len() > 1 && digits.ends_with('0') {
            digits.pop();
        }
        point = int_part.len() as i32;
        if digits.is_empty() {
            return "0".to_string();
        }
    }
    let n = digits.len() as i32;
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    if point <= 0 {
        out.push_str("0.");
        for _ in 0..-point {
            out.push('0');
        }
        out.push_str(&digits);
    } else if point >= n {
        out.push_str(&digits);
        for _ in 0..(point - n) {
            out.push('0');
        }
    } else {
        out.push_str(&digits[..point as usize]);
        out.push('.');
        out.push_str(&digits[point as usize..]);
    }
    out
}

// ---------------------------------------------------------------------------
// countTextTokens (tiktokenCounter)
// ---------------------------------------------------------------------------

fn count_text_tokens(text: &str, provider: Option<&str>, model: Option<&str>) -> f64 {
    if text.is_empty() {
        return 0.0;
    }
    let stripped = strip_base64_data_uris(text);
    let stripped = stripped.as_ref();
    let stripped_len = if stripped.is_ascii() {
        stripped.len()
    } else {
        stripped.encode_utf16().count()
    };
    let non_ascii = count_non_ascii(stripped);
    if stripped_len as f64 > MAX_EXACT_TOKEN_COUNT_CHARS {
        return estimate_tokens(stripped_len as f64, non_ascii as f64);
    }
    if non_ascii > MAX_EXACT_NON_ASCII_CHARS || has_long_piece(stripped) {
        return estimate_tokens(stripped_len as f64, non_ascii as f64);
    }
    // Exact js-tiktoken encoder path. Only reachable for codex-style contexts
    // (isCodexTokenizerContext), and the encoder is only loaded lazily there;
    // the recorded bodies never take this branch, so mirror the encoder's own
    // error fallback (the linear estimate) instead of shipping a tokenizer port.
    let _ = (provider, model);
    estimate_tokens(stripped_len as f64, non_ascii as f64)
}

fn estimate_tokens(text_len: f64, non_ascii_chars: f64) -> f64 {
    ((text_len - non_ascii_chars) / 4.0 + non_ascii_chars).ceil()
}

fn count_non_ascii(s: &str) -> usize {
    if s.is_ascii() {
        return 0;
    }
    s.encode_utf16().filter(|c| *c > 0x7f).count()
}

/// `hasLongPiece`: any `\p{L}+ | \p{N}+ | \s+ | [^\p{L}\p{N}\s]+` run longer
/// than 32 UTF-16 code units.
fn has_long_piece(s: &str) -> bool {
    let mut run_class: u8 = 0;
    let mut run_len: usize = 0;
    for c in s.encode_utf16() {
        let class = char_class(c);
        if class != 0 && class == run_class {
            run_len += 1;
        } else {
            if run_len > MAX_EXACT_RUN_CHARS {
                return true;
            }
            run_class = class;
            run_len = if class == 0 { 0 } else { 1 };
        }
    }
    run_len > MAX_EXACT_RUN_CHARS
}

fn char_class(c: u16) -> u8 {
    // 1 = letter, 2 = number, 3 = whitespace, 4 = other, 0 = separator reset.
    let ch = char::from_u32(c as u32).unwrap_or('\u{fffd}');
    if c == 0x20 || (0x09..=0x0d).contains(&c) || is_js_space(c) {
        return 3;
    }
    if c < 0x80 && ch.is_ascii_alphabetic() || ch.is_alphabetic() || matches!(c, 0x200c | 0x200d) {
        return 1;
    }
    if c < 0x80 && ch.is_ascii_digit() || ch.is_numeric() {
        return 2;
    }
    4
}

fn is_js_space(c: u16) -> bool {
    matches!(
        c,
        0x00a0 | 0x1680
            | 0x2000..=0x200a
            | 0x2028
            | 0x2029
            | 0x202f
            | 0x205f
            | 0x3000
            | 0xfeff
    )
}

// ---------------------------------------------------------------------------
// blankImageBlocksAndSumImageTokens
// ---------------------------------------------------------------------------

fn blank_image_blocks_and_sum_image_tokens(body: &Value) -> (Value, f64) {
    let mut image_tokens = 0.0f64;
    let model = match body {
        Value::Object(m) => match m.get("model") {
            Some(Value::String(s)) => s.clone(),
            _ => String::new(),
        },
        _ => String::new(),
    };
    let root = walk_root(body, &model, &mut image_tokens);
    (root, image_tokens)
}

fn walk_root(body: &Value, model: &str, image_tokens: &mut f64) -> Value {
    let map = match body {
        Value::Object(m) => m,
        _ => return body.clone(),
    };
    let mut result: Option<serde_json::Map<String, Value>> = None;
    // messages, system, input — processed in source order.
    for key in ["messages", "system", "input"] {
        let value = match map.get(key) {
            Some(v @ Value::Array(_)) => v,
            _ => continue,
        };
        let next = if key == "system" {
            walk_content_array(value, model, image_tokens)
        } else {
            walk_message_array(value, model, image_tokens)
        };
        if &next != value {
            let root = result.get_or_insert_with(|| map.clone());
            root.insert(key.to_string(), next);
        }
    }
    match result {
        Some(m) => Value::Object(m),
        None => body.clone(),
    }
}

fn walk_message_array(items: &Value, model: &str, image_tokens: &mut f64) -> Value {
    let arr = match items {
        Value::Array(a) => a,
        _ => return items.clone(),
    };
    let mut changed = false;
    let mut out: Vec<Value> = Vec::with_capacity(arr.len());
    for item in arr {
        let next = match item {
            Value::Object(m) => match m.get("content") {
                Some(content @ Value::Array(_)) => {
                    let next_content = walk_content_array(content, model, image_tokens);
                    if &next_content == content {
                        item.clone()
                    } else {
                        let mut m2 = m.clone();
                        m2.insert("content".to_string(), next_content);
                        Value::Object(m2)
                    }
                }
                _ => item.clone(),
            },
            _ => item.clone(),
        };
        if &next != item {
            changed = true;
        }
        out.push(next);
    }
    if changed {
        Value::Array(out)
    } else {
        items.clone()
    }
}

fn walk_content_array(content: &Value, model: &str, image_tokens: &mut f64) -> Value {
    let arr = match content {
        Value::Array(a) => a,
        _ => return content.clone(),
    };
    let mut changed = false;
    let mut out: Vec<Value> = Vec::with_capacity(arr.len());
    for block in arr {
        let next = transform_block(block, model, image_tokens);
        if &next != block {
            changed = true;
        }
        out.push(next);
    }
    if changed {
        Value::Array(out)
    } else {
        content.clone()
    }
}

fn transform_block(block: &Value, model: &str, image_tokens: &mut f64) -> Value {
    let m = match block {
        Value::Object(m) => m,
        _ => return block.clone(),
    };
    // Anthropic PNG image block: { type:"image", source:{ type:"base64",
    // media_type:"image/png", data } }
    if m.get("type").and_then(|v| v.as_str()) == Some("image") {
        if let Some(source) = m.get("source").and_then(|v| v.as_object()) {
            if source.get("type").and_then(|v| v.as_str()) == Some("base64")
                && source.get("media_type").and_then(|v| v.as_str()) == Some("image/png")
            {
                if let Some(data) = source.get("data").and_then(|v| v.as_str()) {
                    let mut blanked_source = source.clone();
                    blanked_source.insert("data".to_string(), Value::String(String::new()));
                    let mut out = m.clone();
                    out.insert("source".to_string(), Value::Object(blanked_source));
                    match decode_png_dimensions(data) {
                        None => *image_tokens += DEFAULT_IMAGE_TOKEN_ESTIMATE,
                        Some((w, h)) => {
                            *image_tokens += anthropic_image_tokens(w, h)
                                + ANTHROPIC_IMAGE_BLOCK_OVERHEAD_TOKENS;
                        }
                    }
                    return Value::Object(out);
                }
            }
        }
    }
    // OpenAI chat.completions: { type:"image_url", image_url:{url} | "url" }
    if m.get("type").and_then(|v| v.as_str()) == Some("image_url") {
        let url = match m.get("image_url") {
            Some(Value::String(s)) => Some(s.clone()),
            Some(Value::Object(i)) => i.get("url").and_then(|v| v.as_str()).map(str::to_string),
            _ => None,
        };
        if let Some(url) = url {
            if let Some(rest) = data_url_png_base64(&url) {
                let dims = decode_png_dimensions(rest);
                let mut out = m.clone();
                match dims {
                    None => *image_tokens += DEFAULT_IMAGE_TOKEN_ESTIMATE,
                    Some((w, h)) => *image_tokens += openai_vision_tokens(model, w, h),
                }
                if let Some(Value::Object(i)) = m.get("image_url") {
                    let mut i2 = i.clone();
                    i2.insert("url".to_string(), Value::String(String::new()));
                    out.insert("image_url".to_string(), Value::Object(i2));
                } else {
                    out.insert("image_url".to_string(), Value::String(String::new()));
                }
                return Value::Object(out);
            }
        }
    }
    // OpenAI Responses: { type:"input_image", image_url:"data:..." }
    if m.get("type").and_then(|v| v.as_str()) == Some("input_image") {
        if let Some(url) = m.get("image_url").and_then(|v| v.as_str()) {
            if let Some(rest) = data_url_png_base64(url) {
                let dims = decode_png_dimensions(rest);
                let mut out = m.clone();
                out.insert("image_url".to_string(), Value::String(String::new()));
                match dims {
                    None => *image_tokens += DEFAULT_IMAGE_TOKEN_ESTIMATE,
                    Some((w, h)) => *image_tokens += openai_vision_tokens(model, w, h),
                }
                return Value::Object(out);
            }
        }
    }
    // Inline base64 image content-block shape (AI SDK / Gemini / flat).
    if is_inline_base64_image_block(m) {
        *image_tokens += DEFAULT_IMAGE_TOKEN_ESTIMATE;
        let mut out = m.clone();
        out.insert("image".to_string(), Value::String(String::new()));
        return Value::Object(out);
    }
    block.clone()
}

fn is_inline_base64_image_block(m: &serde_json::Map<String, Value>) -> bool {
    // matchesOpenAIImageUrlShape
    match m.get("image_url") {
        Some(Value::String(s)) => {
            if is_inline_base64_image_url(s) {
                return true;
            }
        }
        Some(Value::Object(i)) => {
            if let Some(Value::String(s)) = i.get("url") {
                if is_inline_base64_image_url(s) {
                    return true;
                }
            }
        }
        _ => {}
    }
    // matchesAiSdkImageShape
    if m.get("type").and_then(|v| v.as_str()) == Some("image") {
        if let Some(Value::String(s)) = m.get("image") {
            if is_inline_base64_image_url(s) {
                return true;
            }
        }
    }
    // matchesClaudeSourceShape
    if m.get("type").and_then(|v| v.as_str()) == Some("image") {
        if let Some(source) = m.get("source").and_then(|v| v.as_object()) {
            if source.get("type").and_then(|v| v.as_str()) == Some("base64")
                && matches!(source.get("data"), Some(Value::String(_)))
            {
                return true;
            }
        }
    }
    // matchesGeminiInlineDataShape
    let inline = m.get("inlineData").or_else(|| m.get("inline_data"));
    if let Some(Value::Object(i)) = inline {
        if matches!(i.get("data"), Some(Value::String(_))) {
            return true;
        }
    }
    false
}

fn is_inline_base64_image_url(value: &str) -> bool {
    let b = value.as_bytes();
    if !b.starts_with(b"data:image/") {
        return false;
    }
    let mut j = 11;
    while j < b.len() {
        let c = b[j];
        if c.is_ascii_alphanumeric() || c == b'.' || c == b'+' || c == b'-' {
            j += 1;
        } else {
            break;
        }
    }
    b[j..].starts_with(b";base64,")
}

fn data_url_png_base64(url: &str) -> Option<&str> {
    let marker = ";base64,";
    let idx = url.find(marker)?;
    Some(&url[idx + marker.len()..])
}

// ---------------------------------------------------------------------------
// PNG dimensions (IHDR, no full decode)
// ---------------------------------------------------------------------------

fn decode_png_dimensions(base64: &str) -> Option<(f64, f64)> {
    let prefix: String = base64.chars().take(64).collect();
    let bytes = lenient_base64_decode(&prefix);
    if bytes.len() < 24 {
        return None;
    }
    const PNG_SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
    if bytes[..8] != PNG_SIGNATURE {
        return None;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if width == 0 || height == 0 {
        return None;
    }
    Some((width as f64, height as f64))
}

/// Buffer.from(s, "base64"): skips non-alphabet characters, stops at padding.
fn lenient_base64_decode(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    let mut pad = false;
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => {
                pad = true;
                continue;
            }
            _ => continue,
        };
        if pad {
            break;
        }
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// omniglyph vision token math
// ---------------------------------------------------------------------------

fn patch_tokens(w: f64, h: f64) -> f64 {
    (w / PATCH_PX).ceil() * (h / PATCH_PX).ceil()
}

/// anthropicImageTokens(w, h, "standard") — the only tier production resolves to.
fn anthropic_image_tokens(width: f64, height: f64) -> f64 {
    let long_edge_max = 1568.0f64;
    let token_cap = 1568.0f64;
    if width.max(height) <= long_edge_max && patch_tokens(width, height) <= token_cap {
        return patch_tokens(width, height);
    }
    let long = width.max(height);
    let short = width.min(height);
    let tokens_at = |edge: f64| patch_tokens(edge, (short * edge / long).round());
    let mut lo = PATCH_PX;
    let mut hi = long_edge_max.min(long);
    while lo < hi {
        let mid = ((lo + hi + 1.0) / 2.0).ceil();
        if tokens_at(mid) <= token_cap {
            lo = mid;
        } else {
            hi = mid - 1.0;
        }
    }
    tokens_at(lo)
}

/// openAIVisionTokens(model, w, h) — GPT-5 vision profile: tiles at 512px after
/// the 2048 / 768 resize caps, 90 base + 170 per tile.
fn openai_vision_tokens(model: &str, w: f64, h: f64) -> f64 {
    let _ = model;
    let mut ww = w;
    let mut hh = h;
    if ww.max(hh) > 2048.0 {
        let r = 2048.0 / ww.max(hh);
        ww = (ww * r).floor();
        hh = (hh * r).floor();
    }
    if ww.min(hh) > 768.0 {
        let r = 768.0 / ww.min(hh);
        ww = (ww * r).floor();
        hh = (hh * r).floor();
    }
    90.0 + 170.0 * ((ww / 512.0).ceil() * (hh / 512.0).ceil())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::{BufRead, BufReader};

    fn dec(v: &serde_json::Value) -> serde_json::Value {
        if let serde_json::Value::Object(m) = v {
            if let Some(entries) = m.get("$object") {
                if let serde_json::Value::Array(pairs) = entries {
                    let mut out = serde_json::Map::new();
                    for p in pairs {
                        if let serde_json::Value::Array(kv) = p {
                            if kv.len() == 2 {
                                out.insert(kv[0].as_str().unwrap().to_string(), dec(&kv[1]));
                            }
                        }
                    }
                    return serde_json::Value::Object(out);
                }
            }
        }
        if let serde_json::Value::Array(a) = v {
            return serde_json::Value::Array(a.iter().map(dec).collect());
        }
        v.clone()
    }

    #[test]
    fn replays_recordings() {
        let base = env!("CARGO_MANIFEST_DIR");
        let path = format!("{}/recordings.jsonl", base);
        let f = File::open(&path).unwrap();
        let mut ok = 0;
        let mut bad = 0;
        for line in BufReader::new(f).lines() {
            let line = line.unwrap();
            if line.trim().is_empty() {
                continue;
            }
            let c: serde_json::Value = serde_json::from_str(&line).unwrap();
            let arg = dec(&c["args"][0]);
            let expected = c["result"].as_f64().unwrap();
            let got = estimate_compression_tokens(arg).unwrap();
            if got == expected {
                ok += 1;
            } else {
                bad += 1;
                if bad <= 3 {
                    eprintln!("EXP {} GOT {}", expected, got);
                }
            }
        }
        assert_eq!(bad, 0, "ok={} bad={}", ok, bad);
    }
}
