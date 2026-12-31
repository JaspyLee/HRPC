//! Isolated Public Network Data Transfer Portal (`HRPC-Drop v1`) HTTP handlers.
//!
//! Serves `/drop` and `/api/drop/*` (and optional dedicated listener binding with ZERO private
//! HRPC routes mounted). Compiles cleanly with or without `feature = "library"` / `feature = "web"`.

use crate::DaemonState;
#[cfg(feature = "library")]
use axum::body::Body;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
#[cfg(feature = "web")]
use axum::response::Html;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

#[cfg(feature = "library")]
use tokio::io::{AsyncReadExt, AsyncSeekExt};

const SESSION_COOKIE: &str = "hrpc_drop_session";

pub(crate) struct MaybeRemoteIp(pub(crate) Option<IpAddr>);

impl<S: Send + Sync> axum::extract::FromRequestParts<S> for MaybeRemoteIp {
    type Rejection = std::convert::Infallible;
    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        let ip = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ci| ci.0.ip());
        Ok(Self(ip))
    }
}

#[allow(dead_code)]
fn check_lan_only(
    st: &DaemonState,
    headers: &HeaderMap,
    remote_ip: Option<IpAddr>,
) -> Result<(), Response> {
    #[cfg(feature = "library")]
    {
        if !st.library_mod.portal_is_lan_only() {
            return Ok(());
        }
        // Check explicit X-Forwarded-For first (so reverse proxies / spoofed internet tests fail closed).
        if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok())
            && let Some(first) = xff.split(',').next().map(str::trim)
            && let Ok(ip) = first.parse::<IpAddr>()
        {
            if !hrpc_mod_library::portal::is_lan_or_tailscale_ip(ip) {
                return Err(err_resp(
                    StatusCode::FORBIDDEN,
                    "LAN-only Game Drop rejected non-local client address",
                ));
            }
            return Ok(());
        }
        if let Some(ip) = remote_ip
            && !hrpc_mod_library::portal::is_lan_or_tailscale_ip(ip)
        {
            return Err(err_resp(
                StatusCode::FORBIDDEN,
                "LAN-only Game Drop rejected non-local client address",
            ));
        }
    }
    let _ = (st, headers, remote_ip);
    Ok(())
}

#[derive(Deserialize, Default)]
#[allow(dead_code)]
struct TokenQuery {
    #[serde(default)]
    token: Option<String>,
}

#[allow(dead_code)]
fn extract_token(headers: &HeaderMap, query_token: Option<&str>) -> String {
    if let Some(auth) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok())
        && let Some(tok) = auth.strip_prefix("Bearer ").or_else(|| auth.strip_prefix("bearer "))
    {
        let trimmed = tok.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Some(tok) = headers
        .get("x-hrpc-drop-token")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return tok.to_string();
    }
    if let Some(cookie_hdr) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) {
        for part in cookie_hdr.split(';') {
            let trimmed = part.trim();
            if let Some(val) = trimmed.strip_prefix(&format!("{SESSION_COOKIE}=")) {
                let v = val.trim();
                if !v.is_empty() {
                    return v.to_string();
                }
            }
        }
    }
    if let Some(tok) = query_token.map(str::trim).filter(|s| !s.is_empty()) {
        return tok.to_string();
    }
    String::new()
}

#[allow(dead_code)]
fn infer_base_url(headers: &HeaderMap) -> String {
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("http");
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("127.0.0.1:7472");
    format!("{proto}://{host}")
}

#[allow(dead_code)]
fn err_resp(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "ok": false, "error": msg.into() }))).into_response()
}

async fn serve_drop_html(
    State(st): State<Arc<DaemonState>>,
    headers: HeaderMap,
    MaybeRemoteIp(remote_ip): MaybeRemoteIp,
) -> Response {
    if let Err(resp) = check_lan_only(&st, &headers, remote_ip) {
        return resp;
    }
    #[cfg(feature = "web")]
    {
        return Html(hrpc_web::DROP_PORTAL_HTML).into_response();
    }
    #[cfg(not(feature = "web"))]
    {
        err_resp(StatusCode::NOT_FOUND, "web UI not compiled in this build")
    }
}

async fn get_info(
    State(st): State<Arc<DaemonState>>,
    headers: HeaderMap,
    MaybeRemoteIp(remote_ip): MaybeRemoteIp,
) -> Response {
    if let Err(resp) = check_lan_only(&st, &headers, remote_ip) {
        return resp;
    }
    #[cfg(feature = "library")]
    {
        return Json(st.library_mod.portal_public_info()).into_response();
    }
    #[cfg(not(feature = "library"))]
    {
        let _ = st;
        Json(json!({ "ok": true, "enabled": false, "lan_only": true, "portal_name": "HRPC Game Drop" })).into_response()
    }
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct LoginReq {
    username: String,
    passcode: String,
}

async fn post_login(
    State(st): State<Arc<DaemonState>>,
    headers: HeaderMap,
    MaybeRemoteIp(remote_ip): MaybeRemoteIp,
    Json(req): Json<LoginReq>,
) -> Response {
    if let Err(resp) = check_lan_only(&st, &headers, remote_ip) {
        return resp;
    }
    #[cfg(feature = "library")]
    {
        let res = st.library_mod.portal_login(&req.username, &req.passcode);
        return match res {
            Ok((token, payload)) => {
                let mut resp = Json(payload).into_response();
                let cookie_val = format!(
                    "{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age=259200"
                );
                if let Ok(hv) = HeaderValue::from_str(&cookie_val) {
                    resp.headers_mut().append(header::SET_COOKIE, hv);
                }
                resp
            }
            Err(e) => {
                let code = if e.contains("disabled") {
                    StatusCode::FORBIDDEN
                } else {
                    StatusCode::UNAUTHORIZED
                };
                err_resp(code, e)
            }
        };
    }
    #[cfg(not(feature = "library"))]
    {
        let _ = (st, req);
        err_resp(StatusCode::NOT_FOUND, "library portal not compiled on this node")
    }
}

async fn post_logout(
    State(st): State<Arc<DaemonState>>,
    headers: HeaderMap,
    MaybeRemoteIp(remote_ip): MaybeRemoteIp,
    Query(tq): Query<TokenQuery>,
) -> Response {
    if let Err(resp) = check_lan_only(&st, &headers, remote_ip) {
        return resp;
    }
    #[cfg(feature = "library")]
    {
        let tok = extract_token(&headers, tq.token.as_deref());
        if !tok.is_empty() {
            st.library_mod.portal_logout(&tok);
        }
    }
    let _ = (st, headers, tq);
    let mut resp = Json(json!({ "ok": true })).into_response();
    if let Ok(hv) = HeaderValue::from_str(&format!(
        "{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0"
    )) {
        resp.headers_mut().append(header::SET_COOKIE, hv);
    }
    resp
}

async fn get_me(
    State(st): State<Arc<DaemonState>>,
    headers: HeaderMap,
    MaybeRemoteIp(remote_ip): MaybeRemoteIp,
    Query(tq): Query<TokenQuery>,
) -> Response {
    if let Err(resp) = check_lan_only(&st, &headers, remote_ip) {
        return resp;
    }
    #[cfg(feature = "library")]
    {
        let tok = extract_token(&headers, tq.token.as_deref());
        return match st.library_mod.portal_me(&tok) {
            Ok(v) => Json(v).into_response(),
            Err(e) => err_resp(StatusCode::UNAUTHORIZED, e),
        };
    }
    #[cfg(not(feature = "library"))]
    {
        let _ = (st, headers, tq);
        err_resp(StatusCode::NOT_FOUND, "library portal not compiled on this node")
    }
}

async fn get_games(
    State(st): State<Arc<DaemonState>>,
    headers: HeaderMap,
    MaybeRemoteIp(remote_ip): MaybeRemoteIp,
    Query(tq): Query<TokenQuery>,
) -> Response {
    if let Err(resp) = check_lan_only(&st, &headers, remote_ip) {
        return resp;
    }
    #[cfg(feature = "library")]
    {
        let tok = extract_token(&headers, tq.token.as_deref());
        return match st.library_mod.portal_list_games(&tok) {
            Ok(v) => Json(v).into_response(),
            Err(e) => err_resp(StatusCode::UNAUTHORIZED, e),
        };
    }
    #[cfg(not(feature = "library"))]
    {
        let _ = (st, headers, tq);
        err_resp(StatusCode::NOT_FOUND, "library portal not compiled on this node")
    }
}

async fn get_lobby(
    State(st): State<Arc<DaemonState>>,
    headers: HeaderMap,
    MaybeRemoteIp(remote_ip): MaybeRemoteIp,
    Query(tq): Query<TokenQuery>,
) -> Response {
    if let Err(resp) = check_lan_only(&st, &headers, remote_ip) {
        return resp;
    }
    #[cfg(feature = "library")]
    {
        let tok = extract_token(&headers, tq.token.as_deref());
        return match st.library_mod.portal_lobby_status(&tok) {
            Ok(v) => Json(v).into_response(),
            Err(e) => err_resp(StatusCode::UNAUTHORIZED, e),
        };
    }
    #[cfg(not(feature = "library"))]
    {
        let _ = (st, headers, tq);
        err_resp(StatusCode::NOT_FOUND, "library portal not compiled on this node")
    }
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct LobbyReadyReq {
    #[serde(default = "default_true_req")]
    ready: bool,
    #[serde(default)]
    parity_code: Option<String>,
    #[serde(default)]
    machine: Option<String>,
}

#[allow(dead_code)]
fn default_true_req() -> bool {
    true
}

async fn post_lobby_ready(
    State(st): State<Arc<DaemonState>>,
    headers: HeaderMap,
    MaybeRemoteIp(remote_ip): MaybeRemoteIp,
    Query(tq): Query<TokenQuery>,
    Json(req): Json<LobbyReadyReq>,
) -> Response {
    if let Err(resp) = check_lan_only(&st, &headers, remote_ip) {
        return resp;
    }
    #[cfg(feature = "library")]
    {
        let tok = extract_token(&headers, tq.token.as_deref());
        return match st.library_mod.portal_lobby_report_ready(
            &tok,
            req.ready,
            req.parity_code.as_deref(),
            req.machine.as_deref(),
        ) {
            Ok(v) => Json(v).into_response(),
            Err(e) => {
                let code = if e.contains("no active LAN") {
                    StatusCode::NOT_FOUND
                } else {
                    StatusCode::UNAUTHORIZED
                };
                err_resp(code, e)
            }
        };
    }
    #[cfg(not(feature = "library"))]
    {
        let _ = (st, headers, tq, req);
        err_resp(StatusCode::NOT_FOUND, "library portal not compiled on this node")
    }
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct ArtQuery {
    game_id: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    token: Option<String>,
}

async fn get_artwork(
    State(st): State<Arc<DaemonState>>,
    headers: HeaderMap,
    MaybeRemoteIp(remote_ip): MaybeRemoteIp,
    Query(q): Query<ArtQuery>,
) -> Response {
    if let Err(resp) = check_lan_only(&st, &headers, remote_ip) {
        return resp;
    }
    #[cfg(feature = "library")]
    {
        let tok = extract_token(&headers, q.token.as_deref());
        let kind = q.kind.unwrap_or_else(|| "cover".into());
        let Ok(file_path) = st.library_mod.portal_resolve_artwork(&tok, &q.game_id, &kind) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let Ok(bytes) = tokio::fs::read(&file_path).await else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let ext = file_path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        let mime = match ext.as_str() {
            "webp" => "image/webp",
            "png" => "image/png",
            _ => "image/jpeg",
        };
        (
            [
                (header::CONTENT_TYPE, mime),
                (header::CACHE_CONTROL, "private, max-age=300"),
            ],
            bytes,
        )
            .into_response()
    }
    #[cfg(not(feature = "library"))]
    {
        let _ = (st, headers, q);
        StatusCode::NOT_FOUND.into_response()
    }
}

async fn get_game_files(
    State(st): State<Arc<DaemonState>>,
    headers: HeaderMap,
    MaybeRemoteIp(remote_ip): MaybeRemoteIp,
    AxumPath(game_id): AxumPath<String>,
    Query(tq): Query<TokenQuery>,
) -> Response {
    if let Err(resp) = check_lan_only(&st, &headers, remote_ip) {
        return resp;
    }
    #[cfg(feature = "library")]
    {
        let tok = extract_token(&headers, tq.token.as_deref());
        let lib = Arc::clone(&st.library_mod);
        let res = tokio::task::spawn_blocking(move || lib.portal_game_files(&tok, &game_id))
            .await
            .unwrap_or_else(|e| Err(format!("worker error: {e}")));
        return match res {
            Ok(v) => Json(v).into_response(),
            Err(e) => err_resp(StatusCode::FORBIDDEN, e),
        };
    }
    #[cfg(not(feature = "library"))]
    {
        let _ = (st, headers, game_id, tq);
        err_resp(StatusCode::NOT_FOUND, "library portal not compiled on this node")
    }
}

async fn get_game_manifest(
    State(st): State<Arc<DaemonState>>,
    headers: HeaderMap,
    MaybeRemoteIp(remote_ip): MaybeRemoteIp,
    AxumPath(game_id): AxumPath<String>,
    Query(tq): Query<TokenQuery>,
) -> Response {
    if let Err(resp) = check_lan_only(&st, &headers, remote_ip) {
        return resp;
    }
    #[cfg(feature = "library")]
    {
        let tok = extract_token(&headers, tq.token.as_deref());
        let lib = Arc::clone(&st.library_mod);
        let res = tokio::task::spawn_blocking(move || lib.portal_game_manifest(&tok, &game_id))
            .await
            .unwrap_or_else(|e| Err(format!("worker error: {e}")));
        return match res {
            Ok(v) => Json(v).into_response(),
            Err(e) => err_resp(StatusCode::FORBIDDEN, e),
        };
    }
    #[cfg(not(feature = "library"))]
    {
        let _ = (st, headers, game_id, tq);
        err_resp(StatusCode::NOT_FOUND, "library portal not compiled on this node")
    }
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct FileQuery {
    path: String,
    #[serde(default)]
    token: Option<String>,
}

#[cfg(feature = "library")]
fn parse_range_header(hdr: &str, total: u64) -> Option<(u64, u64)> {
    let raw = hdr.trim().strip_prefix("bytes=")?;
    let (s_part, e_part) = raw.split_once('-')?;
    if total == 0 {
        return None;
    }
    let start: u64 = s_part.trim().parse().ok()?;
    if start >= total {
        return None;
    }
    let end: u64 = if e_part.trim().is_empty() {
        total - 1
    } else {
        e_part.trim().parse::<u64>().ok()?.min(total - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

#[cfg(feature = "library")]
async fn stream_file_response(
    file_path: std::path::PathBuf,
    download_name: &str,
    range_hdr: Option<&str>,
) -> Response {
    let Ok(mut file) = tokio::fs::File::open(&file_path).await else {
        return err_resp(StatusCode::NOT_FOUND, "file missing");
    };
    let Ok(meta) = file.metadata().await else {
        return err_resp(StatusCode::INTERNAL_SERVER_ERROR, "stat failed");
    };
    let total = meta.len();
    let (status, start, len) = if let Some(rh) = range_hdr {
        if let Some((s, e)) = parse_range_header(rh, total) {
            (StatusCode::PARTIAL_CONTENT, s, e - s + 1)
        } else {
            return (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{total}"))],
            )
                .into_response();
        }
    } else {
        (StatusCode::OK, 0, total)
    };

    if start > 0 && file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
        return err_resp(StatusCode::INTERNAL_SERVER_ERROR, "seek failed");
    }

    let stream = futures_util::stream::try_unfold((file, len), |(mut f, rem)| async move {
        if rem == 0 {
            return Ok::<Option<(Bytes, (tokio::fs::File, u64))>, std::io::Error>(None);
        }
        let want = (rem as usize).min(64 * 1024);
        let mut buf = vec![0u8; want];
        let n = f.read(&mut buf).await?;
        if n == 0 {
            return Ok(None);
        }
        buf.truncate(n);
        Ok(Some((Bytes::from(buf), (f, rem - n as u64))))
    });

    let safe_name = download_name.replace('"', "_");
    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, len.to_string())
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{safe_name}\""),
        );
    if status == StatusCode::PARTIAL_CONTENT {
        builder = builder.header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{}/{total}", start + len - 1),
        );
    }
    builder
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn get_game_file(
    State(st): State<Arc<DaemonState>>,
    headers: HeaderMap,
    MaybeRemoteIp(remote_ip): MaybeRemoteIp,
    AxumPath(game_id): AxumPath<String>,
    Query(q): Query<FileQuery>,
) -> Response {
    if let Err(resp) = check_lan_only(&st, &headers, remote_ip) {
        return resp;
    }
    #[cfg(feature = "library")]
    {
        let tok = extract_token(&headers, q.token.as_deref());
        let Ok((file_path, clean_rel)) =
            st.library_mod.portal_resolve_file(&tok, &game_id, &q.path)
        else {
            return err_resp(StatusCode::FORBIDDEN, "access denied or file not found");
        };
        let fname = clean_rel.rsplit('/').next().unwrap_or("file.bin");
        let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
        return stream_file_response(file_path, fname, range).await;
    }
    #[cfg(not(feature = "library"))]
    {
        let _ = (st, headers, game_id, q);
        err_resp(StatusCode::NOT_FOUND, "library portal not compiled on this node")
    }
}

async fn get_friend_save(
    State(st): State<Arc<DaemonState>>,
    headers: HeaderMap,
    MaybeRemoteIp(remote_ip): MaybeRemoteIp,
    AxumPath(game_id): AxumPath<String>,
    Query(tq): Query<TokenQuery>,
) -> Response {
    if let Err(resp) = check_lan_only(&st, &headers, remote_ip) {
        return resp;
    }
    #[cfg(feature = "library")]
    {
        let tok = extract_token(&headers, tq.token.as_deref());
        let Ok((bkp_path, fname)) = st.library_mod.portal_get_friend_save(&tok, &game_id) else {
            return err_resp(StatusCode::NOT_FOUND, "no friend save bundle available");
        };
        let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
        return stream_file_response(bkp_path, &fname, range).await;
    }
    #[cfg(not(feature = "library"))]
    {
        let _ = (st, headers, game_id, tq);
        err_resp(StatusCode::NOT_FOUND, "library portal not compiled on this node")
    }
}

async fn post_friend_save(
    State(st): State<Arc<DaemonState>>,
    headers: HeaderMap,
    MaybeRemoteIp(remote_ip): MaybeRemoteIp,
    AxumPath(game_id): AxumPath<String>,
    Query(tq): Query<TokenQuery>,
    body: Bytes,
) -> Response {
    if let Err(resp) = check_lan_only(&st, &headers, remote_ip) {
        return resp;
    }
    #[cfg(feature = "library")]
    {
        let tok = extract_token(&headers, tq.token.as_deref());
        return match st.library_mod.portal_put_friend_save(&tok, &game_id, &body) {
            Ok(v) => Json(v).into_response(),
            Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
        };
    }
    #[cfg(not(feature = "library"))]
    {
        let _ = (st, headers, game_id, tq, body);
        err_resp(StatusCode::NOT_FOUND, "library portal not compiled on this node")
    }
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct AppletQuery {
    #[serde(default)]
    os: Option<String>,
    #[serde(default)]
    game_id: Option<String>,
    #[serde(default)]
    token: Option<String>,
}

async fn get_applet(
    State(st): State<Arc<DaemonState>>,
    headers: HeaderMap,
    MaybeRemoteIp(remote_ip): MaybeRemoteIp,
    Query(q): Query<AppletQuery>,
) -> Response {
    if let Err(resp) = check_lan_only(&st, &headers, remote_ip) {
        return resp;
    }
    #[cfg(feature = "library")]
    {
        let tok = extract_token(&headers, q.token.as_deref());
        let os = q.os.unwrap_or_else(|| "windows".into());
        let base = infer_base_url(&headers);
        return match st
            .library_mod
            .portal_render_applet(&tok, &os, &base, q.game_id.as_deref())
        {
            Ok((filename, content)) => Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
                .header(
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{filename}\""),
                )
                .body(Body::from(content))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
            Err(e) => err_resp(StatusCode::UNAUTHORIZED, e),
        };
    }
    #[cfg(not(feature = "library"))]
    {
        let _ = (st, headers, q);
        err_resp(StatusCode::NOT_FOUND, "library portal not compiled on this node")
    }
}

async fn get_profile_backup(
    State(st): State<Arc<DaemonState>>,
    headers: HeaderMap,
    MaybeRemoteIp(remote_ip): MaybeRemoteIp,
    Query(tq): Query<TokenQuery>,
) -> Response {
    if let Err(resp) = check_lan_only(&st, &headers, remote_ip) {
        return resp;
    }
    #[cfg(feature = "library")]
    {
        let tok = extract_token(&headers, tq.token.as_deref());
        let lib = Arc::clone(&st.library_mod);
        let res = tokio::task::spawn_blocking(move || lib.portal_export_friend_profile_container(&tok))
            .await
            .unwrap_or_else(|e| Err(format!("worker error: {e}")));
        return match res {
            Ok((filename, bytes)) => Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/zip")
                .header(header::CONTENT_LENGTH, bytes.len().to_string())
                .header(
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{filename}\""),
                )
                .body(Body::from(bytes))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
            Err(e) => err_resp(StatusCode::UNAUTHORIZED, e),
        };
    }
    #[cfg(not(feature = "library"))]
    {
        let _ = (st, headers, tq);
        err_resp(StatusCode::NOT_FOUND, "library portal not compiled on this node")
    }
}

pub fn attach_drop_routes(router: Router<Arc<DaemonState>>) -> Router<Arc<DaemonState>> {
    router
        .route("/drop", get(serve_drop_html))
        .route("/api/drop/info", get(get_info))
        .route("/api/drop/login", post(post_login))
        .route("/api/drop/logout", post(post_logout))
        .route("/api/drop/me", get(get_me))
        .route("/api/drop/games", get(get_games))
        .route("/api/drop/lobby", get(get_lobby))
        .route("/api/drop/lobby/ready", post(post_lobby_ready))
        .route("/api/drop/profile/backup", get(get_profile_backup))
        .route("/api/drop/artwork", get(get_artwork))
        .route("/api/drop/games/{game_id}/files", get(get_game_files))
        .route("/api/drop/games/{game_id}/manifest", get(get_game_manifest))
        .route("/api/drop/games/{game_id}/file", get(get_game_file))
        .route("/api/drop/games/{game_id}/save", get(get_friend_save))
        .route("/api/drop/games/{game_id}/save", post(post_friend_save))
        .route("/api/drop/applet", get(get_applet))
}

/// Strictly isolated public router mounting ONLY `/`, `/drop`, and `/api/drop/*`.
/// Zero private HRPC routes (`/hrpc/v1/*`, `/setup`, `/models`, `/mesh`, `/proxy/*`) exist here.
#[allow(dead_code)]
pub fn dedicated_public_router(state: Arc<DaemonState>) -> Router {
    attach_drop_routes(Router::new().route("/", get(serve_drop_html))).with_state(state)
}
