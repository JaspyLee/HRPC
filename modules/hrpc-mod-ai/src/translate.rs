//! Chunked 3-tier prompt & CivitAI description translator with in-memory caching.

use parking_lot::Mutex;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

static CACHE: OnceLock<Mutex<HashMap<String, (String, String)>>> = OnceLock::new();

fn cache() -> &'static Mutex<HashMap<String, (String, String)>> {
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn split_translate_chunks(text: &str, max_chars: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    for line in text.split('\n') {
        if current.chars().count() + line.chars().count() + 1 > max_chars && !current.is_empty() {
            chunks.push(current);
            current = String::new();
        }
        if !current.is_empty() {
            current.push('\n');
        }
        if line.chars().count() > max_chars {
            let mut buf = String::new();
            for ch in line.chars() {
                buf.push(ch);
                if buf.chars().count() >= max_chars {
                    chunks.push(buf);
                    buf = String::new();
                }
            }
            if !buf.is_empty() {
                current.push_str(&buf);
            }
        } else {
            current.push_str(line);
        }
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

fn hint_source_lang(text: &str) -> &'static str {
    let has_kana = text.chars().any(|c| ('\u{3040}'..='\u{30FF}').contains(&c));
    if has_kana {
        return "ja";
    }
    let has_hangul = text.chars().any(|c| ('\u{AC00}'..='\u{D7AF}').contains(&c));
    if has_hangul {
        return "ko";
    }
    let has_cjk = text.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c));
    if has_cjk {
        return "zh-CN";
    }
    "auto"
}

fn form_body_q(chunk: &str) -> String {
    format!("q={}", utf8_percent_encode(chunk, NON_ALPHANUMERIC))
}

pub fn translate_text(text: &str, target_lang: &str) -> Result<(String, String), String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok((String::new(), "en".to_string()));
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

    const CHROME_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(12))
        .user_agent(CHROME_UA)
        .build()
        .map_err(|e| format!("http client: {e}"))?;

    let src_hint = hint_source_lang(trimmed);
    let sl_param = if src_hint == "zh-CN" { "auto" } else { src_hint };
    let chunks = split_translate_chunks(trimmed, 1000);
    let mut out_parts = Vec::with_capacity(chunks.len());
    let mut detected_lang = src_hint.to_string();
    let mut last_err = String::new();

    for chunk in chunks {
        let mut translated_chunk: Option<String> = None;
        let encoded_tl = utf8_percent_encode(tl, NON_ALPHANUMERIC).to_string();

        // Tier 1: Google clients5 POST form
        let url1 = format!(
            "https://clients5.google.com/translate_a/t?client=dict-chrome-ex&sl={sl_param}&tl={encoded_tl}"
        );
        match client
            .post(&url1)
            .header(reqwest::header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(form_body_q(&chunk))
            .send()
        {
            Ok(resp) if resp.status().is_success() => match resp.json::<Value>() {
                Ok(val) => {
                    if let Some(arr) = val.as_array() {
                        let mut parts = Vec::new();
                        for elem in arr {
                            if let Some(pair) = elem.as_array() {
                                if let Some(t) = pair.first().and_then(|v| v.as_str()) {
                                    parts.push(t.to_string());
                                }
                                if let Some(lang) = pair.get(1).and_then(|v| v.as_str()) {
                                    detected_lang = lang.to_string();
                                }
                            } else if let Some(t) = elem.as_str() {
                                parts.push(t.to_string());
                            }
                        }
                        if !parts.is_empty() {
                            translated_chunk = Some(parts.join("\n"));
                        }
                    } else if let Some(sents) = val.get("sentences").and_then(|v| v.as_array()) {
                        let joined: String = sents
                            .iter()
                            .filter_map(|s| s.get("trans").and_then(|t| t.as_str()))
                            .collect();
                        if !joined.is_empty() {
                            translated_chunk = Some(joined);
                        }
                        if let Some(src) = val.get("src").and_then(|v| v.as_str()) {
                            detected_lang = src.to_string();
                        }
                    }
                }
                Err(e) => last_err = format!("clients5 JSON error: {e}"),
            },
            Ok(resp) => last_err = format!("clients5 HTTP {}", resp.status().as_u16()),
            Err(e) => last_err = format!("clients5 request error: {e}"),
        }

        // Tier 2: Google translate_a/single POST form
        if translated_chunk.is_none() {
            let url2 = format!(
                "https://translate.googleapis.com/translate_a/single?client=gtx&sl={sl_param}&tl={encoded_tl}&dt=t"
            );
            match client
                .post(&url2)
                .header(reqwest::header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(form_body_q(&chunk))
                .send()
            {
                Ok(resp) if resp.status().is_success() => match resp.json::<Value>() {
                    Ok(val) => {
                        if let Some(arr) = val.as_array() {
                            if let Some(segs) = arr.first().and_then(|v| v.as_array()) {
                                let joined: String = segs
                                    .iter()
                                    .filter_map(|s| s.as_array()?.first()?.as_str())
                                    .collect();
                                if !joined.is_empty() {
                                    translated_chunk = Some(joined);
                                }
                            }
                            if let Some(src) = arr.get(2).and_then(|v| v.as_str()) {
                                detected_lang = src.to_string();
                            }
                        }
                    }
                    Err(e) => last_err = format!("gtx JSON error: {e}"),
                },
                Ok(resp) => last_err = format!("gtx HTTP {}", resp.status().as_u16()),
                Err(e) => last_err = format!("gtx request error: {e}"),
            }
        }

        // Tier 3: MyMemory (<= 450-char sub-chunks)
        if translated_chunk.is_none() {
            let mm_src = match src_hint {
                "ja" => "ja",
                "ko" => "ko",
                _ => "zh-CN",
            };
            let pair = utf8_percent_encode(&format!("{mm_src}|{tl}"), NON_ALPHANUMERIC).to_string();
            let sub_chunks = split_translate_chunks(&chunk, 450);
            let mut mm_parts = Vec::with_capacity(sub_chunks.len());
            let mut mm_ok = true;
            for sub in sub_chunks {
                let encoded_q = utf8_percent_encode(&sub, NON_ALPHANUMERIC).to_string();
                let url3 = format!(
                    "https://api.mymemory.translated.net/get?q={encoded_q}&langpair={pair}"
                );
                match client.get(&url3).send() {
                    Ok(resp) if resp.status().is_success() => match resp.json::<Value>() {
                        Ok(val) => {
                            let status_ok = val
                                .get("responseStatus")
                                .map(|v| v.as_u64() == Some(200) || v.as_str() == Some("200"))
                                .unwrap_or(false);
                            if status_ok
                                && let Some(t) = val
                                    .get("responseData")
                                    .and_then(|r| r.get("translatedText"))
                                    .and_then(|v| v.as_str())
                            {
                                mm_parts.push(t.to_string());
                                continue;
                            }
                            last_err = format!(
                                "mymemory status={}",
                                val.get("responseStatus").unwrap_or(&Value::Null)
                            );
                            mm_ok = false;
                            break;
                        }
                        Err(e) => {
                            last_err = format!("mymemory JSON error: {e}");
                            mm_ok = false;
                            break;
                        }
                    },
                    Ok(resp) => {
                        last_err = format!("mymemory HTTP {}", resp.status().as_u16());
                        mm_ok = false;
                        break;
                    }
                    Err(e) => {
                        last_err = format!("mymemory request error: {e}");
                        mm_ok = false;
                        break;
                    }
                }
            }
            if mm_ok && !mm_parts.is_empty() {
                translated_chunk = Some(mm_parts.join("\n"));
                detected_lang = mm_src.to_string();
            }
        }

        let final_chunk = translated_chunk.ok_or_else(|| {
            if last_err.is_empty() {
                "Translation service unavailable".to_string()
            } else {
                format!("Translation service unavailable ({last_err})")
            }
        })?;
        out_parts.push(final_chunk);
    }

    let result = (out_parts.join("\n"), detected_lang);
    let mut guard = cache().lock();
    if guard.len() > 256 {
        guard.clear();
    }
    guard.insert(key, result.clone());
    Ok(result)
}

pub fn translate_batch(texts: &[String], target_lang: &str) -> Vec<Value> {
    texts
        .iter()
        .take(24)
        .map(|t| match translate_text(t, target_lang) {
            Ok((tr, lang)) => json!({ "source": t, "translated": tr, "detected_lang": lang, "ok": true }),
            Err(e) => json!({ "source": t, "translated": t, "ok": false, "error": e }),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_translate_chunks_preserves_lines_and_bounds_length() {
        let short = "line 1\nline 2\nline 3";
        assert_eq!(split_translate_chunks(short, 100), vec![short.to_string()]);

        let long_line = "あ".repeat(1200);
        let text = format!("intro\n{long_line}\noutro");
        let chunks = split_translate_chunks(&text, 450);
        assert!(chunks.len() >= 4);
        assert!(chunks.iter().all(|c| c.chars().count() <= 450));
        assert!(chunks.first().unwrap().contains("intro"));
        assert!(chunks.last().unwrap().contains("outro"));

        assert_eq!(hint_source_lang("これはテストです"), "ja");
        assert_eq!(hint_source_lang("안녕하세요 테스트"), "ko");
        assert_eq!(hint_source_lang("这是中文测试"), "zh-CN");
        assert_eq!(hint_source_lang("Hello world"), "auto");
    }
}
