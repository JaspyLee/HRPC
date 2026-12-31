//! Minimal conditional-cached HTTPS fetcher with strict timeout and body size cap.
//!
//! Clients are constructed lazily per check cycle and dropped immediately afterward
//! so idle memory usage stays zero.

use crate::types::HttpCacheMeta;
use reqwest::blocking::Client;
use reqwest::header::{ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED, USER_AGENT};
use reqwest::StatusCode;
use std::io::Read;
use std::time::Duration;

pub const HTTP_TIMEOUT_SECS: u64 = 10;
pub const MAX_RESPONSE_BYTES: u64 = 512 * 1024;
pub const HRPC_USER_AGENT: &str = "HRPC-OEM-Advisor/0.1 (+https://github.com/JaspyLee/HRPC)";

pub enum FetchOutcome {
    NotModified,
    Body(String, HttpCacheMeta),
}

pub fn build_http_client() -> Result<Client, String> {
    Client::builder()
        .timeout(Duration::from_secs(HTTP_TIMEOUT_SECS))
        .connect_timeout(Duration::from_secs(6))
        .build()
        .map_err(|e| format!("http client init: {e}"))
}

pub fn fetch_text_cached(
    client: &Client,
    url: &str,
    prev: Option<&HttpCacheMeta>,
) -> Result<FetchOutcome, String> {
    let mut req = client.get(url).header(USER_AGENT, HRPC_USER_AGENT);
    if let Some(meta) = prev {
        if let Some(ref etag) = meta.etag
            && !etag.trim().is_empty()
        {
            req = req.header(IF_NONE_MATCH, etag.as_str());
        }
        if let Some(ref lm) = meta.last_modified
            && !lm.trim().is_empty()
        {
            req = req.header(IF_MODIFIED_SINCE, lm.as_str());
        }
    }

    let resp = req.send().map_err(|e| format!("request failed: {e}"))?;
    let status = resp.status();
    if status == StatusCode::NOT_MODIFIED {
        return Ok(FetchOutcome::NotModified);
    }
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }

    let next_meta = HttpCacheMeta {
        etag: resp
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string()),
        last_modified: resp
            .headers()
            .get(LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string()),
    };

    let mut buf = Vec::new();
    resp.take(MAX_RESPONSE_BYTES)
        .read_to_end(&mut buf)
        .map_err(|e| format!("read body: {e}"))?;
    let body = String::from_utf8_lossy(&buf).into_owned();
    Ok(FetchOutcome::Body(body, next_meta))
}
