//! Rust port of open-sse.utils.jsonSize.encodedStringLength (open-sse/utils/jsonSize.ts:24).

use napi::bindgen_prelude::*;
use napi_derive::napi;

#[inline]
fn is_mime_char(c: u16) -> bool {
    // JS /i flag: [a-z0-9.+-] case-insensitively.
    (c >= 0x61 && c <= 0x7a)
        || (c >= 0x41 && c <= 0x5a)
        || (c >= 0x30 && c <= 0x39)
        || c == 0x2e
        || c == 0x2b
        || c == 0x2d
}

fn is_b64_payload_char(c: u16) -> bool {
    (c >= 0x41 && c <= 0x5a)
        || (c >= 0x61 && c <= 0x7a)
        || (c >= 0x30 && c <= 0x39)
        || c == 0x2b
        || c == 0x2f
        || c == 0x3d
}

#[inline]
fn eq_ci(c: u16, expected_lower: u16) -> bool {
    c == expected_lower || (c >= 0x41 && c <= 0x5a && c + 32 == expected_lower)
}

/// Matches `data:image/` case-insensitively at `s[i..]`.
fn match_data_image_prefix(s: &[u16], i: usize) -> bool {
    const P: [u16; 11] = [
        b'd' as u16,
        b'a' as u16,
        b't' as u16,
        b'a' as u16,
        b':' as u16,
        b'i' as u16,
        b'm' as u16,
        b'a' as u16,
        b'g' as u16,
        b'e' as u16,
        b'/' as u16,
    ];
    i + P.len() <= s.len() && (0..P.len()).all(|k| eq_ci(s[i + k], P[k]))
}

/// Matches `;base64,` case-insensitively at `s[i..]`.
fn match_base64_sep(s: &[u16], i: usize) -> bool {
    const P: [u16; 8] = [
        b';' as u16,
        b'b' as u16,
        b'a' as u16,
        b's' as u16,
        b'e' as u16,
        b'6' as u16,
        b'4' as u16,
        b',' as u16,
    ];
    i + P.len() <= s.len() && (0..P.len()).all(|k| eq_ci(s[i + k], P[k]))
}

/// Matches the JS regex `data:image\/[a-z0-9.+-]+;base64,[A-Za-z0-9+/=]+` (case-insensitive,
/// left-to-right, non-overlapping like `String.replace` with /g) at `s[i..]`,
/// returning the end index of the match.
fn match_data_uri_at(s: &[u16], i: usize) -> Option<usize> {
    if !match_data_image_prefix(s, i) {
        return None;
    }
    let mut j = i + 11;
    let mime_start = j;
    while j < s.len() && is_mime_char(s[j]) {
        j += 1;
    }
    if j == mime_start {
        return None;
    }
    if !match_base64_sep(s, j) {
        return None;
    }
    j += 8;
    let payload_start = j;
    while j < s.len() && is_b64_payload_char(s[j]) {
        j += 1;
    }
    if j == payload_start {
        return None;
    }
    Some(j)
}

fn strip_base64_uris(s: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        match match_data_uri_at(s, i) {
            Some(end) => i = end,
            None => {
                out.push(s[i]);
                i += 1;
            }
        }
    }
    out
}

fn encoded_len_units(target: &[u16]) -> u64 {
    let mut len: u64 = 2; // the quotes
    let mut i = 0;
    while i < target.len() {
        let code = target[i];
        if code == 0x22 || code == 0x5c {
            len += 2; // \" and \\
        } else if code == 0x08 || code == 0x09 || code == 0x0a || code == 0x0c || code == 0x0d {
            len += 2; // \b \t \n \f \r
        } else if code < 0x20 {
            len += 6; // \u00XX
        } else if (0xd800..=0xdfff).contains(&code) {
            let is_high = code <= 0xdbff;
            let paired = is_high
                && i + 1 < target.len()
                && (0xdc00..=0xdfff).contains(&target[i + 1]);
            if paired {
                len += 2;
                i += 1; // consume the low surrogate
            } else {
                len += 6;
            }
        } else {
            len += 1;
        }
        i += 1;
    }
    len
}

#[napi(js_name = "encodedStringLength", catch_unwind)]
#[allow(unused_variables)]
pub fn encoded_string_length(value: String, strip_base64: bool) -> Result<f64> {
    // Fast path: pure-ASCII input with no stripping -> charCodeAt == byte value and
    // there are no surrogates, so we can walk the bytes with no allocation.
    if !strip_base64 && value.is_ascii() {
        let mut len: u64 = 2;
        for &b in value.as_bytes() {
            len += match b {
                0x22 | 0x5c => 2,
                0x08 | 0x09 | 0x0a | 0x0c | 0x0d => 2,
                c if c < 0x20 => 6,
                _ => 1,
            };
        }
        return Ok(len as f64);
    }

    let units: Vec<u16> = value.encode_utf16().collect();
    let len = if strip_base64 {
        let stripped = strip_base64_uris(&units);
        encoded_len_units(&stripped)
    } else {
        encoded_len_units(&units)
    };
    Ok(len as f64)
}
