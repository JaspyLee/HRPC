#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Ultra-light immutable HRPC edge router & dual-slot (A/B) parallel hot-swap supervisor.

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use hrpc_core::HrpcConfig;
use hrpc_proto::{
    DeployRequest, DeployResponse, EdgeStatus, SlotId, SlotRole, SlotRuntimeInfo, PROTOCOL_VERSION,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedSlotState {
    active_slot: SlotId,
    #[serde(default)]
    last_deploy: Option<String>,
}

struct ManagedSlot {
    slot: SlotId,
    port: u16,
    binary_path: PathBuf,
    child: Option<Child>,
    last_rss: u64,
    last_healthy: bool,
    last_version: Option<String>,
}

impl ManagedSlot {
    fn pid(&mut self) -> Option<u32> {
        if let Some(ref mut ch) = self.child {
            match ch.try_wait() {
                Ok(None) => Some(ch.id()),
                _ => {
                    self.child = None;
                    None
                }
            }
        } else {
            None
        }
    }

    fn is_running(&mut self) -> bool {
        self.pid().is_some()
    }
}

struct EdgeState {
    cfg: HrpcConfig,
    active_slot: Mutex<SlotId>,
    last_deploy: Mutex<Option<String>>,
    slot_a: Mutex<ManagedSlot>,
    slot_b: Mutex<ManagedSlot>,
    client: reqwest::Client,
    stream_client: reqwest::Client,
    started_at: Instant,
    op_lock: tokio::sync::Mutex<()>,
}

fn bin_filename() -> &'static str {
    if cfg!(target_os = "windows") {
        "hrpcd.exe"
    } else {
        "hrpcd"
    }
}

fn state_file_path() -> PathBuf {
    hrpc_hal::slots_dir().join("state.json")
}

fn slot_binary_path(slot: SlotId) -> PathBuf {
    hrpc_hal::slots_dir().join(slot.as_str()).join(bin_filename())
}

fn hash_file_short(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut file = fs::File::open(path).ok()?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let h = hasher.finalize().to_hex();
    Some(h[..12].to_string())
}

fn install_slot_binary(src: &Path, dest: &Path) -> std::io::Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = dest.with_extension("new");
    fs::copy(src, &tmp)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(&tmp) {
            let mut perm = meta.permissions();
            perm.set_mode(0o755);
            let _ = fs::set_permissions(&tmp, perm);
        }
    }
    fs::rename(&tmp, dest)
}

fn seed_slots_from_sibling() {
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(bin_filename())));

    for slot in [SlotId::A, SlotId::B] {
        let dest = slot_binary_path(slot);
        if !dest.exists()
            && let Some(ref src) = sibling
            && src.exists()
        {
            let _ = install_slot_binary(src, &dest);
        }
    }
}

fn load_persisted_state() -> PersistedSlotState {
    fs::read_to_string(state_file_path())
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or(PersistedSlotState {
            active_slot: SlotId::A,
            last_deploy: None,
        })
}

fn save_persisted_state(active_slot: SlotId, last_deploy: Option<String>) {
    let p = state_file_path();
    if let Some(parent) = p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let st = PersistedSlotState {
        active_slot,
        last_deploy,
    };
    if let Ok(json) = serde_json::to_string_pretty(&st) {
        let _ = fs::write(p, json);
    }
}

fn spawn_slot_process(slot: &mut ManagedSlot, role: SlotRole) -> Result<(), String> {
    if !slot.binary_path.exists() {
        return Err(format!("slot binary missing: {}", slot.binary_path.display()));
    }
    let mut cmd = Command::new(&slot.binary_path);
    cmd.args([
        "--slot",
        slot.slot.as_str(),
        "--role",
        role.as_str(),
        "--port",
        &slot.port.to_string(),
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    hrpc_hal::hide_console_command(&mut cmd);
    let child = cmd
        .spawn()
        .map_err(|e| format!("spawn slot {} failed: {e}", slot.slot.as_str()))?;
    slot.child = Some(child);
    Ok(())
}

impl EdgeState {
    fn slot_mutex(&self, id: SlotId) -> &Mutex<ManagedSlot> {
        match id {
            SlotId::A => &self.slot_a,
            SlotId::B => &self.slot_b,
        }
    }

    fn slot_port(&self, id: SlotId) -> u16 {
        match id {
            SlotId::A => self.cfg.slot_a_port,
            SlotId::B => self.cfg.slot_b_port,
        }
    }

    async fn probe_slot(&self, id: SlotId) -> (bool, u64, Option<String>) {
        let url = format!("http://127.0.0.1:{}/internal/health", self.slot_port(id));
        match self.client.get(&url).timeout(Duration::from_millis(800)).send().await {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(v) = resp.json::<Value>().await {
                    let rss = v.get("rss_bytes").and_then(|x| x.as_u64()).unwrap_or(0);
                    let ver = v.get("version").and_then(|x| x.as_str()).map(|s| s.to_string());
                    let mut m = self.slot_mutex(id).lock();
                    m.last_healthy = true;
                    m.last_rss = rss;
                    m.last_version = ver.clone();
                    return (true, rss, ver);
                }
                (true, 0, None)
            }
            _ => {
                self.slot_mutex(id).lock().last_healthy = false;
                (false, 0, None)
            }
        }
    }

    async fn wait_healthy(&self, id: SlotId, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.probe_slot(id).await.0 {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        false
    }

    /// Probes the promoted slot repeatedly across the stabilization window to catch early crashes.
    async fn verify_sustained_health(&self, id: SlotId, window: Duration) -> bool {
        let clamped = window.clamp(Duration::from_secs(3), Duration::from_secs(10));
        let deadline = Instant::now() + clamped;
        loop {
            if !self.probe_slot(id).await.0 {
                return false;
            }
            let now = Instant::now();
            if now >= deadline {
                return true;
            }
            tokio::time::sleep((deadline - now).min(Duration::from_secs(1))).await;
        }
    }

    async fn stop_slot(&self, id: SlotId) {
        let url = format!("http://127.0.0.1:{}/internal/shutdown", self.slot_port(id));
        let _ = self.client.post(&url).timeout(Duration::from_millis(600)).send().await;
        tokio::time::sleep(Duration::from_millis(300)).await;

        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let still_running = {
                let mut s = self.slot_mutex(id).lock();
                if s.is_running() {
                    if Instant::now() >= deadline {
                        if let Some(mut ch) = s.child.take() {
                            let _ = ch.kill();
                            let _ = ch.wait();
                        }
                        false
                    } else {
                        true
                    }
                } else {
                    false
                }
            };
            if !still_running {
                break;
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
        let mut s = self.slot_mutex(id).lock();
        s.last_healthy = false;
        s.last_rss = 0;
    }

    async fn call_internal(&self, id: SlotId, op: &str) -> Result<Value, String> {
        let url = format!("http://127.0.0.1:{}/internal/{op}", self.slot_port(id));
        let resp = self
            .client
            .post(&url)
            .timeout(Duration::from_secs(8))
            .send()
            .await
            .map_err(|e| format!("slot {} {op}: {e}", id.as_str()))?;
        let status = resp.status();
        let body = resp.json::<Value>().await.unwrap_or(Value::Null);
        if status.is_success() {
            Ok(body)
        } else {
            Err(format!("slot {} {op} HTTP {}: {body}", id.as_str(), status.as_u16()))
        }
    }

    async fn swap_slots(&self) -> Result<(SlotId, SlotId), String> {
        let old = *self.active_slot.lock();
        let next = old.other();

        // Ensure standby is up and healthy first.
        let needs_start = !self.slot_mutex(next).lock().is_running();
        if needs_start {
            let mut s = self.slot_mutex(next).lock();
            spawn_slot_process(&mut s, SlotRole::Standby)?;
        }
        if !self.wait_healthy(next, Duration::from_secs(12)).await {
            return Err(format!("standby slot {} failed health probe", next.as_str()));
        }

        // Cooperative exclusive lease handoff.
        let _ = self.call_internal(old, "yield_exclusive").await;
        if let Err(e) = self.call_internal(next, "assume_active").await {
            // Automatic rollback!
            let _ = self.call_internal(old, "assume_active").await;
            return Err(format!("assume_active failed on {}: {e} (rolled back)", next.as_str()));
        }

        *self.active_slot.lock() = next;
        save_persisted_state(next, self.last_deploy.lock().clone());

        if !self
            .verify_sustained_health(next, Duration::from_secs(self.cfg.rollback_window_secs.max(3)))
            .await
        {
            // Automatic rollback watchdog!
            let _ = self.call_internal(next, "yield_exclusive").await;
            let _ = self.call_internal(old, "assume_active").await;
            *self.active_slot.lock() = old;
            save_persisted_state(old, self.last_deploy.lock().clone());
            return Err(format!("promoted slot {} failed stabilization; rolled back to {}", next.as_str(), old.as_str()));
        }

        Ok((old, next))
    }

    async fn build_status(&self) -> EdgeStatus {
        let active = *self.active_slot.lock();
        let _ = self.probe_slot(SlotId::A).await;
        let _ = self.probe_slot(SlotId::B).await;
        let edge_rss = hrpc_hal::process_rss_bytes();
        let mut slots = Vec::new();
        let mut total_rss = edge_rss;

        for id in [SlotId::A, SlotId::B] {
            let mut s = self.slot_mutex(id).lock();
            let pid = s.pid();
            let running = pid.is_some();
            let rss = if running { s.last_rss } else { 0 };
            total_rss += rss;
            slots.push(SlotRuntimeInfo {
                slot: id,
                role: if id == active {
                    SlotRole::Active
                } else {
                    SlotRole::Standby
                },
                port: s.port,
                pid,
                running,
                healthy: running && s.last_healthy,
                rss_bytes: rss,
                binary_path: s.binary_path.to_string_lossy().to_string(),
                binary_hash: hash_file_short(&s.binary_path),
                version: s.last_version.clone(),
            });
        }

        EdgeStatus {
            protocol_version: PROTOCOL_VERSION,
            edge_version: env!("CARGO_PKG_VERSION").to_string(),
            edge_pid: std::process::id(),
            edge_rss_bytes: edge_rss,
            total_rss_bytes: total_rss,
            listen_addr: self.cfg.listen.clone(),
            active_slot: active,
            standby_mode: self.cfg.standby_mode.clone(),
            uptime_secs: self.started_at.elapsed().as_secs(),
            slots,
            last_deploy: self.last_deploy.lock().clone(),
        }
    }
}

async fn edge_status(State(state): State<Arc<EdgeState>>) -> Json<EdgeStatus> {
    Json(state.build_status().await)
}

async fn edge_swap(State(state): State<Arc<EdgeState>>) -> Json<DeployResponse> {
    let _guard = state.op_lock.lock().await;
    match state.swap_slots().await {
        Ok((old, next)) => Json(DeployResponse {
            ok: true,
            active_slot: next,
            synced_both: false,
            deployed_hash: hash_file_short(&slot_binary_path(next)),
            message: format!("Swapped active slot {} -> {}", old.as_str(), next.as_str()),
        }),
        Err(e) => Json(DeployResponse {
            ok: false,
            active_slot: *state.active_slot.lock(),
            synced_both: false,
            deployed_hash: None,
            message: e,
        }),
    }
}

async fn edge_rollback(State(state): State<Arc<EdgeState>>) -> Json<DeployResponse> {
    edge_swap(State(state)).await
}

async fn edge_deploy(
    State(state): State<Arc<EdgeState>>,
    Json(req): Json<DeployRequest>,
) -> Json<DeployResponse> {
    let _guard = state.op_lock.lock().await;
    let src = PathBuf::from(&req.binary_path);
    if !src.exists() {
        return Json(DeployResponse {
            ok: false,
            active_slot: *state.active_slot.lock(),
            synced_both: false,
            deployed_hash: None,
            message: format!("binary not found: {}", src.display()),
        });
    }
    let deployed_hash = hash_file_short(&src);
    let old = *state.active_slot.lock();
    let target = old.other();

    // 1. Stop inactive slot and copy new binary (zero file-lock collision with active slot!).
    state.stop_slot(target).await;
    let target_bin = slot_binary_path(target);
    if let Err(e) = install_slot_binary(&src, &target_bin) {
        return Json(DeployResponse {
            ok: false,
            active_slot: old,
            synced_both: false,
            deployed_hash,
            message: format!("copy into slot {} failed: {e}", target.as_str()),
        });
    }

    // 2. Launch standby slot and wait for health check.
    {
        let mut s = state.slot_mutex(target).lock();
        if let Err(e) = spawn_slot_process(&mut s, SlotRole::Standby) {
            return Json(DeployResponse {
                ok: false,
                active_slot: old,
                synced_both: false,
                deployed_hash,
                message: e,
            });
        }
    }
    if !state.wait_healthy(target, Duration::from_secs(15)).await {
        state.stop_slot(target).await;
        return Json(DeployResponse {
            ok: false,
            active_slot: old,
            synced_both: false,
            deployed_hash,
            message: format!("new binary in slot {} failed health check (active slot untouched)", target.as_str()),
        });
    }

    // 3. Atomic cooperative cutover old -> target (with automatic rollback on failure).
    if let Err(e) = state.swap_slots().await {
        return Json(DeployResponse {
            ok: false,
            active_slot: *state.active_slot.lock(),
            synced_both: false,
            deployed_hash,
            message: e,
        });
    }

    // 4. Optional dual-slot convergence: mirror verified binary into old slot.
    let mut synced_both = false;
    if req.sync_both {
        state.stop_slot(old).await;
        let old_bin = slot_binary_path(old);
        if install_slot_binary(&src, &old_bin).is_ok() {
            if state.cfg.standby_mode.eq_ignore_ascii_case("warm") {
                let spawned = {
                    let mut s = state.slot_mutex(old).lock();
                    spawn_slot_process(&mut s, SlotRole::Standby).is_ok()
                };
                if spawned {
                    synced_both = state.wait_healthy(old, Duration::from_secs(12)).await;
                }
            } else {
                synced_both = true;
            }
        }
    }

    let sha_tag = req
        .deploy_sha
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| format!(" sha={s}"))
        .unwrap_or_default();
    let summary = format!(
        "Deployed {}{} to slot {} (active); synced_both={synced_both}",
        deployed_hash.as_deref().unwrap_or("unknown"),
        sha_tag,
        target.as_str()
    );
    *state.last_deploy.lock() = Some(summary.clone());
    save_persisted_state(target, Some(summary.clone()));

    Json(DeployResponse {
        ok: true,
        active_slot: target,
        synced_both,
        deployed_hash,
        message: summary,
    })
}

async fn edge_shutdown(State(state): State<Arc<EdgeState>>) -> Json<Value> {
    let st = Arc::clone(&state);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        st.stop_slot(SlotId::A).await;
        st.stop_slot(SlotId::B).await;
        std::process::exit(0);
    });
    Json(json!({ "ok": true, "message": "HRPC edge shutting down" }))
}

async fn proxy_to_active(State(state): State<Arc<EdgeState>>, req: Request) -> Response {
    let active = *state.active_slot.lock();
    let port = state.slot_port(active);
    let path_and_query = req
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/");
    let target_url = format!("http://127.0.0.1:{port}{path_and_query}");
    let is_proxy = path_and_query.starts_with("/proxy/") || path_and_query.starts_with("/api/drop/");
    let method = req.method().clone();
    let content_type = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let accept = req
        .headers()
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let authorization = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let setup_token = req
        .headers()
        .get("x-hrpc-setup-token")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let drop_token = req
        .headers()
        .get("x-hrpc-drop-token")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let range_hdr = req
        .headers()
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let cookie = req
        .headers()
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let body_bytes = match axum::body::to_bytes(req.into_body(), 16 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => {
            return (StatusCode::BAD_REQUEST, format!("body read error: {e}")).into_response();
        }
    };

    let http_client = if is_proxy { &state.stream_client } else { &state.client };
    let mut out_req = http_client.request(method, &target_url);
    if let Some(ct) = content_type {
        out_req = out_req.header(reqwest::header::CONTENT_TYPE, ct);
    }
    if let Some(acc) = accept {
        out_req = out_req.header(reqwest::header::ACCEPT, acc);
    }
    if let Some(auth) = authorization {
        out_req = out_req.header(reqwest::header::AUTHORIZATION, auth);
    }
    if let Some(tok) = setup_token {
        out_req = out_req.header("x-hrpc-setup-token", tok);
    }
    if let Some(dtok) = drop_token {
        out_req = out_req.header("x-hrpc-drop-token", dtok);
    }
    if let Some(rng) = range_hdr {
        out_req = out_req.header(reqwest::header::RANGE, rng);
    }
    if let Some(ck) = cookie {
        out_req = out_req.header(reqwest::header::COOKIE, ck);
    }
    if !body_bytes.is_empty() {
        out_req = out_req.body(body_bytes);
    }

    match out_req.send().await {
        Ok(resp) => {
            let status = StatusCode::from_u16(resp.status().as_u16())
                .unwrap_or(StatusCode::BAD_GATEWAY);
            let ct = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string());
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string());
            let accept_ranges = resp
                .headers()
                .get(reqwest::header::ACCEPT_RANGES)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string());
            let content_range = resp
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string());
            let content_disp = resp
                .headers()
                .get(reqwest::header::CONTENT_DISPOSITION)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string());
            let content_len = resp
                .headers()
                .get(reqwest::header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string());
            let set_cookies: Vec<String> = resp
                .headers()
                .get_all(reqwest::header::SET_COOKIE)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .map(|s| s.to_string())
                .collect();
            let mut builder = Response::builder().status(status);
            if let Some(ct) = ct {
                builder = builder.header(header::CONTENT_TYPE, ct);
            }
            if let Some(loc) = loc {
                builder = builder.header(header::LOCATION, loc);
            }
            if let Some(ar) = accept_ranges {
                builder = builder.header(header::ACCEPT_RANGES, ar);
            }
            if let Some(cr) = content_range {
                builder = builder.header(header::CONTENT_RANGE, cr);
            }
            if let Some(cd) = content_disp {
                builder = builder.header(header::CONTENT_DISPOSITION, cd);
            }
            if let Some(cl) = content_len {
                builder = builder.header(header::CONTENT_LENGTH, cl);
            }
            for sc in set_cookies {
                builder = builder.header(header::SET_COOKIE, sc);
            }
            builder.body(Body::from_stream(resp.bytes_stream())).unwrap_or_else(|_| {
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            })
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "error": format!("active slot {} unreachable: {e}", active.as_str()) })),
        )
            .into_response(),
    }
}

#[cfg(target_os = "windows")]
fn acquire_single_instance() -> bool {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;
    let name: Vec<u16> = "Local\\HRPC_EDGE_MUTEX\0".encode_utf16().collect();
    unsafe {
        let h = CreateMutexW(None, false, PCWSTR(name.as_ptr()));
        if h.is_err() || GetLastError() == ERROR_ALREADY_EXISTS {
            return false;
        }
    }
    true
}

#[cfg(unix)]
fn acquire_single_instance() -> bool {
    use std::os::unix::io::AsRawFd;
    use std::sync::OnceLock;
    static EDGE_LOCK: OnceLock<fs::File> = OnceLock::new();
    unsafe extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    const LOCK_EX: i32 = 2;
    const LOCK_NB: i32 = 4;

    let lock_path = hrpc_hal::runtime_dir().join("hrpc-edge.lock");
    if let Some(parent) = lock_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let Ok(file) = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
    else {
        return true;
    };
    if unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) } != 0 {
        return false;
    }
    let _ = EDGE_LOCK.set(file);
    true
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    #[cfg(any(target_os = "windows", unix))]
    if !acquire_single_instance() {
        return;
    }

    seed_slots_from_sibling();
    let cfg = HrpcConfig::load();
    let persisted = load_persisted_state();
    let active_slot = persisted.active_slot;
    let standby_slot = active_slot.other();

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .expect("build edge reqwest client");
    let stream_client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .build()
        .expect("build edge streaming client");

    let state = Arc::new(EdgeState {
        cfg: cfg.clone(),
        active_slot: Mutex::new(active_slot),
        last_deploy: Mutex::new(persisted.last_deploy),
        slot_a: Mutex::new(ManagedSlot {
            slot: SlotId::A,
            port: cfg.slot_a_port,
            binary_path: slot_binary_path(SlotId::A),
            child: None,
            last_rss: 0,
            last_healthy: false,
            last_version: None,
        }),
        slot_b: Mutex::new(ManagedSlot {
            slot: SlotId::B,
            port: cfg.slot_b_port,
            binary_path: slot_binary_path(SlotId::B),
            child: None,
            last_rss: 0,
            last_healthy: false,
            last_version: None,
        }),
        client,
        stream_client,
        started_at: Instant::now(),
        op_lock: tokio::sync::Mutex::new(()),
    });

    // Boot active slot first, then optional warm standby slot.
    {
        let mut s = state.slot_mutex(active_slot).lock();
        let _ = spawn_slot_process(&mut s, SlotRole::Active);
    }
    if cfg.standby_mode.eq_ignore_ascii_case("warm") {
        let mut s = state.slot_mutex(standby_slot).lock();
        let _ = spawn_slot_process(&mut s, SlotRole::Standby);
    }

    // Background crash-recovery watchdog: auto-fails over to standby (or restarts active)
    // if the active slot dies unexpectedly outside an explicit deploy/swap.
    {
        let wd = Arc::clone(&state);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(8)).await;
            loop {
                tokio::time::sleep(Duration::from_secs(5)).await;
                let Ok(_guard) = wd.op_lock.try_lock() else {
                    continue;
                };
                let active = *wd.active_slot.lock();
                let active_alive = wd.slot_mutex(active).lock().is_running();
                if active_alive {
                    continue;
                }
                let standby = active.other();
                let standby_alive = wd.slot_mutex(standby).lock().is_running();
                if standby_alive && wd.probe_slot(standby).await.0 {
                    if wd.call_internal(standby, "assume_active").await.is_ok() {
                        *wd.active_slot.lock() = standby;
                        let msg = format!(
                            "Watchdog failover {} -> {} (previous active exited)",
                            active.as_str(),
                            standby.as_str()
                        );
                        *wd.last_deploy.lock() = Some(msg.clone());
                        save_persisted_state(standby, Some(msg));
                        continue;
                    }
                }
                let mut s = wd.slot_mutex(active).lock();
                let _ = spawn_slot_process(&mut s, SlotRole::Active);
            }
        });
    }

    let app = Router::new()
        .route("/edge/v1/status", get(edge_status))
        .route("/edge/v1/deploy", post(edge_deploy))
        .route("/edge/v1/swap", post(edge_swap))
        .route("/edge/v1/rollback", post(edge_rollback))
        .route("/edge/v1/shutdown", post(edge_shutdown))
        .fallback(any(proxy_to_active))
        .with_state(Arc::clone(&state));

    let listener = tokio::net::TcpListener::bind(&cfg.listen)
        .await
        .expect("bind hrpc-edge listen addr");

    #[cfg(unix)]
    let unix_sock_path = {
        use std::os::unix::fs::PermissionsExt;
        let sock_path = hrpc_hal::ipc_socket_path();
        if let Some(parent) = sock_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::remove_file(&sock_path);
        match tokio::net::UnixListener::bind(&sock_path) {
            Ok(ul) => {
                let _ = fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600));
                let app_unix = app.clone();
                tokio::spawn(async move {
                    let _ = axum::serve(ul, app_unix).await;
                });
                Some(sock_path)
            }
            Err(_) => None,
        }
    };

    #[cfg(unix)]
    {
        let st_sig = Arc::clone(&state);
        let sock_cleanup = unix_sock_path.clone();
        let shutdown_fut = async move {
            let mut sigterm =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = async {
                    if let Some(ref mut s) = sigterm {
                        s.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {}
            }
            st_sig.stop_slot(SlotId::A).await;
            st_sig.stop_slot(SlotId::B).await;
            if let Some(p) = sock_cleanup {
                let _ = fs::remove_file(p);
            }
        };
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(shutdown_fut)
            .await;
        if let Some(p) = unix_sock_path {
            let _ = fs::remove_file(p);
        }
    }

    #[cfg(not(unix))]
    {
        let _ = axum::serve(listener, app).await;
    }
}
