//! Lightweight prompt & CivitAI description translator with in-memory caching.

use parking_lot::Mutex;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

static CACHE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();

fn cache() -> &'static Mutex<HashMap<String, String>> {
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn translate_text(text: &str, target_lang: &str) -> Result<String, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let tl = if target_lang.trim().is_empty() {
        "en"
    } else {
        target_lang.trim()
    };
    let key = format!("{tl}::{trimmed}");
    if let Some(hit) = cache().lock().get(&key) {
        return Ok(hit.clone());
    }

    let encoded = utf8_percent_encode(trimmed, NON_ALPHANUMERIC).to_string();
    let url = format!(
        "https://translate.googleapis.com/translate_a/single?client=gtx&sl=auto&tl={tl}&dt=t&q={encoded}"
    );
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let resp = client
        .get(&url)
        .header("User-Agent", "hrpc-mod-ai/0.1")
        .send()
        .map_err(|e| format!("translate request failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("translate HTTP {}", resp.status().as_u16()));
    }
    let val: Value = resp.json().map_err(|e| format!("translate parse: {e}"))?;
    let mut out = String::new();
    if let Some(segs) = val.get(0).and_then(|v| v.as_array()) {
        for seg in segs {
            if let Some(part) = seg.get(0).and_then(|v| v.as_str()) {
                out.push_str(part);
            }
        }
    }
    if out.is_empty() {
        out = trimmed.to_string();
    }
    let mut guard = cache().lock();
    if guard.len() > 256 {
        guard.clear();
    }
    guard.insert(key, out.clone());
    Ok(out)
}

pub fn translate_batch(texts: &[String], target_lang: &str) -> Vec<Value> {
    texts
        .iter()
        .take(24)
        .map(|t| match translate_text(t, target_lang) {
            Ok(tr) => json!({ "source": t, "translated": tr, "ok": true }),
            Err(e) => json!({ "source": t, "translated": t, "ok": false, "error": e }),
        })
        .collect()
}
