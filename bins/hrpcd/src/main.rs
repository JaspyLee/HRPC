#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Ultra-light headless HRPC background service daemon (`slot-a` or `slot-b`).

mod client_modules;
mod drop_portal;
mod fleet_kb;
mod hub;
mod mesh_lite;
mod module_service;
mod setup;

use axum::extract::Query;
use axum::body::Body;
use axum::extract::{Path as AxumPath, Request, State};
#[cfg(feature = "ai")]
use axum::http::header;
#[cfg(not(feature = "ai"))]
use axum::http::header;
use axum::http::StatusCode;
#[cfg(feature = "web")]
use axum::response::Html;
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use clap::Parser;
use hrpc_core::{
    load_or_create_node_id, ComputeConfig, ComputeModule, HrpcConfig, ModuleManager,
};
use hrpc_mesh::PeerTable;
#[cfg(feature = "ai")]
use hrpc_mod_ai::AiModule;
#[cfg(feature = "energy")]
use hrpc_mod_energy::EnergyModule;
#[cfg(feature = "lora-mesh")]
use hrpc_mod_lora_mesh::LoraMeshModule;
#[cfg(feature = "wire")]
use hrpc_mod_wire::WireModule;
#[cfg(feature = "lmrunner")]
use hrpc_mod_lmrunner::LmRunnerModule;
#[cfg(feature = "update")]
use hrpc_mod_update::{BuildIdentity, InterlockHooks, UpdateModule};
#[cfg(feature = "oem-updates")]
use hrpc_mod_oem_updates::{
    register_applicable_advisors, AdvisorKind, OemInterlockHooks, OemUpdatesModule,
};
use hrpc_mod_power::{PlatformPreset, PowerModule, PowerModuleConfig};
use hrpc_proto::{
    HardwareSummary, ModuleToggleRequest, NodeManifest, PeerInfo, RpcRequest, RpcResponse, SlotId,
    SlotRole, PROTOCOL_VERSION,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Parser, Debug)]
#[command(name = "hrpcd", about = "HRPC modular headless daemon")]
struct Args {
    #[arg(long, default_value = "a")]
    slot: String,
    #[arg(long, default_value = "active")]
    role: String,
    #[arg(long, default_value_t = 7473)]
    port: u16,
    #[arg(long)]
    check: bool,
}

pub(crate) struct DaemonState {
    pub(crate) node_id: String,
    pub(crate) hostname: String,
    pub(crate) slot: SlotId,
    pub(crate) role_tags: Vec<String>,
    pub(crate) hardware: HardwareSummary,
    pub(crate) modules: Arc<ModuleManager>,
    pub(crate) compute_mod: Arc<ComputeModule>,
    pub(crate) ai_busy: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(feature = "ai")]
    pub(crate) ai_mod: Arc<AiModule>,
    #[cfg(feature = "lmrunner")]
    pub(crate) lmrunner_mod: Arc<LmRunnerModule>,
    #[cfg(feature = "library")]
    pub(crate) library_mod: Arc<hrpc_mod_library::LibraryModule>,
    #[cfg(feature = "update")]
    pub(crate) update_mod: Arc<UpdateModule>,
    #[cfg(feature = "ecosystem")]
    pub(crate) ecosystem_handles: hrpc_mod_ecosystem::EcosystemHandles,
    #[cfg(feature = "ecosystem")]
    pub(crate) ecosystem_is_active: Arc<std::sync::atomic::AtomicBool>,
    pub(crate) proxy_client: reqwest::Client,
    pub(crate) peers: PeerTable,
    pub(crate) peer_refresh_notify: Arc<tokio::sync::Notify>,
    pub(crate) module_svc: Arc<module_service::ModuleService>,
    pub(crate) fleet_kb: Arc<fleet_kb::FleetKbHandle>,
    pub(crate) web_enabled: bool,
    pub(crate) hub_priority: Option<u32>,
    pub(crate) started_at: Instant,
    pub(crate) mesh_ai_history: std::sync::Mutex<Vec<mesh_lite::MeshAiEntry>>,
    pub(crate) mesh_ai_auto_bridge: std::sync::atomic::AtomicBool,
    pub(crate) is_active: std::sync::atomic::AtomicBool,
    #[allow(dead_code)]
    pub(crate) drop_listener: std::sync::Mutex<Option<(String, tokio::task::JoinHandle<()>)>>,
}

fn sync_dedicated_drop_listener(state: &Arc<DaemonState>) {
    #[cfg(feature = "library")]
    {
        let want = if state.is_active.load(std::sync::atomic::Ordering::SeqCst) {
            state.library_mod.portal_dedicated_bind()
        } else {
            None
        };
        let mut slot = state.drop_listener.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((ref cur_bind, _)) = *slot
            && want.as_deref() == Some(cur_bind.as_str())
        {
            return;
        }
        if let Some((_, old_handle)) = slot.take() {
            old_handle.abort();
        }
        if let Some(bind_addr) = want {
            let st_clone = Arc::clone(state);
            let bind_clone = bind_addr.clone();
            let handle = tokio::spawn(async move {
                match tokio::net::TcpListener::bind(&bind_clone).await {
                    Ok(pub_listener) => {
                        let pub_app = drop_portal::dedicated_public_router(st_clone);
                        let _ = axum::serve(
                            pub_listener,
                            pub_app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
                        )
                        .await;
                    }
                    Err(e) => {
                        eprintln!("[hrpcd] dedicated drop portal bind '{bind_clone}' failed: {e}");
                    }
                }
            });
            *slot = Some((bind_addr, handle));
        }
    }
    #[cfg(not(feature = "library"))]
    {
        let _ = state;
    }
}

impl DaemonState {
    pub(crate) fn workload_state(&self) -> (bool, Option<String>) {
        if let Some(reason) = self.compute_mod.arbiter().is_workload_busy() {
            return (true, Some(reason));
        }
        if self.ai_busy.load(std::sync::atomic::Ordering::Relaxed) {
            return (true, Some("ai_generation".to_string()));
        }
        (false, None)
    }

    pub(crate) fn manifest(&self) -> NodeManifest {
        let (workload_quiesced, workload_reason) = self.workload_state();
        NodeManifest {
            protocol_version: PROTOCOL_VERSION,
            node_id: self.node_id.clone(),
            hostname: self.hostname.clone(),
            os: hrpc_hal::os_name().to_string(),
            arch: hrpc_hal::arch_name().to_string(),
            slot: self.slot,
            role: self.modules.role(),
            daemon_version: env!("CARGO_PKG_VERSION").to_string(),
            pid: std::process::id(),
            rss_bytes: hrpc_hal::process_rss_bytes(),
            uptime_secs: self.started_at.elapsed().as_secs(),
            tags: self.role_tags.clone(),
            hardware: self.hardware.clone(),
            modules: self.modules.list_statuses(),
            #[cfg(feature = "update")]
            update: if self.modules.is_registered("update") {
                Some(self.update_mod.current_summary())
            } else {
                None
            },
            #[cfg(not(feature = "update"))]
            update: None,
            fleet_address: hrpc_mesh::cached_self_address(),
            fleet_dns_name: hrpc_mesh::cached_self_dns_name(),
            serve_routes: hrpc_mesh::cached_self_serve_routes(),
            workload_quiesced,
            workload_reason,
            hub_priority: self.hub_priority,
        }
    }
}

async fn serve_hub(State(st): State<Arc<DaemonState>>) -> Response {
    #[cfg(feature = "web")]
    {
        if !st.web_enabled {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "ok": false, "error": "web UI disabled in hrpc.toml" })),
            )
                .into_response();
        }
        return Html(hrpc_web::HUB_HTML).into_response();
    }
    #[cfg(not(feature = "web"))]
    {
        let _ = st.web_enabled;
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "web UI not compiled in this build" })),
        )
            .into_response()
    }
}

async fn serve_index(State(st): State<Arc<DaemonState>>) -> Response {
    #[cfg(feature = "web")]
    {
        if !st.web_enabled {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "ok": false, "error": "web UI disabled in hrpc.toml" })),
            )
                .into_response();
        }
        return Html(hrpc_web::INDEX_HTML).into_response();
    }
    #[cfg(not(feature = "web"))]
    {
        let _ = st.web_enabled;
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "web UI not compiled in this build" })),
        )
            .into_response()
    }
}

async fn serve_welcome(State(st): State<Arc<DaemonState>>) -> Response {
    #[cfg(feature = "web")]
    {
        if !st.web_enabled {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "ok": false, "error": "web UI disabled in hrpc.toml" })),
            )
                .into_response();
        }
        return Html(hrpc_web::WELCOME_HTML).into_response();
    }
    #[cfg(not(feature = "web"))]
    {
        let _ = st.web_enabled;
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "web UI not compiled in this build" })),
        )
            .into_response()
    }
}

async fn serve_models_studio(State(st): State<Arc<DaemonState>>) -> Response {
    #[cfg(feature = "web")]
    {
        if !st.web_enabled {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "ok": false, "error": "web UI disabled in hrpc.toml" })),
            )
                .into_response();
        }
        return Html(hrpc_web::MODELS_STUDIO_HTML).into_response();
    }
    #[cfg(not(feature = "web"))]
    {
        let _ = st.web_enabled;
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "web UI not compiled in this build" })),
        )
            .into_response()
    }
}

async fn serve_mesh(State(st): State<Arc<DaemonState>>) -> Response {
    #[cfg(feature = "web")]
    {
        if !st.web_enabled {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "ok": false, "error": "web UI disabled in hrpc.toml" })),
            )
                .into_response();
        }
        return Html(hrpc_web::MESH_HTML).into_response();
    }
    #[cfg(not(feature = "web"))]
    {
        let _ = st.web_enabled;
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "web UI not compiled in this build" })),
        )
            .into_response()
    }
}

async fn serve_games_library(State(st): State<Arc<DaemonState>>) -> Response {
    #[cfg(feature = "web")]
    {
        if !st.web_enabled {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "ok": false, "error": "web UI disabled in hrpc.toml" })),
            )
                .into_response();
        }
        return Html(hrpc_web::GAMES_LIBRARY_HTML).into_response();
    }
    #[cfg(not(feature = "web"))]
    {
        let _ = st.web_enabled;
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "web UI not compiled in this build" })),
        )
            .into_response()
    }
}

async fn serve_modules_studio(State(st): State<Arc<DaemonState>>) -> Response {
    #[cfg(feature = "web")]
    {
        if !st.web_enabled {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "ok": false, "error": "web UI disabled in hrpc.toml" })),
            )
                .into_response();
        }
        return Html(hrpc_web::MODULES_STUDIO_HTML).into_response();
    }
    #[cfg(not(feature = "web"))]
    {
        let _ = st.web_enabled;
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "web UI not compiled in this build" })),
        )
            .into_response()
    }
}

async fn get_module_hero(AxumPath(id): AxumPath<String>) -> Response {
    #[cfg(feature = "web")]
    {
        if let Some(bytes) = hrpc_web::module_hero_webp(&id) {
            return Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "image/webp")
                .header(header::CACHE_CONTROL, "public, max-age=86400")
                .body(Body::from(bytes))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
        }
    }
    #[cfg(not(feature = "web"))]
    {
        let _ = id;
    }
    StatusCode::NOT_FOUND.into_response()
}

#[derive(Deserialize, Default)]
struct ModuleCatalogQuery {
    target: Option<String>,
    refresh: Option<String>,
}

async fn get_module_catalog(
    State(st): State<Arc<DaemonState>>,
    Query(q): Query<ModuleCatalogQuery>,
) -> Json<Value> {
    let refresh = q
        .refresh
        .as_deref()
        .map(|v| matches!(v, "1" | "true" | "yes"))
        .unwrap_or(false);
    if let Some(target) = q.target.as_deref().and_then(|t| remote_target(&st, t)) {
        let resp = hrpc_mesh::forward_rpc(
            &st.peers,
            &target,
            "core.modules_catalog",
            json!({ "refresh": refresh }),
        )
        .await;
        if resp.ok {
            return Json(resp.result);
        }
        return Json(json!({ "ok": false, "error": resp.error.unwrap_or_else(|| "peer catalog failed".into()) }));
    }
    let st_bg = Arc::clone(&st);
    let val = tokio::task::spawn_blocking(move || st_bg.module_svc.catalog_for_host(&st_bg, refresh))
        .await
        .unwrap_or_else(|e| json!({ "ok": false, "error": format!("join error: {e}") }));
    Json(val)
}

#[derive(Deserialize, Default)]
struct TargetQuery {
    target: Option<String>,
}

async fn post_install_module(
    State(st): State<Arc<DaemonState>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<TargetQuery>,
) -> Json<Value> {
    if let Some(target) = q.target.as_deref().and_then(|t| remote_target(&st, t)) {
        let resp = hrpc_mesh::forward_rpc(
            &st.peers,
            &target,
            "core.module_install",
            json!({ "id": id }),
        )
        .await;
        return if resp.ok {
            Json(resp.result)
        } else {
            Json(json!({ "ok": false, "error": resp.error.unwrap_or_else(|| "remote install failed".into()) }))
        };
    }
    let st_bg = Arc::clone(&st);
    let res = tokio::task::spawn_blocking(move || st_bg.module_svc.install_module(&st_bg, &id))
        .await
        .unwrap_or_else(|e| Err(format!("join error: {e}")));
    match res {
        Ok(status) => Json(serde_json::to_value(status).unwrap_or(Value::Null)),
        Err(e) => Json(json!({ "ok": false, "error": e })),
    }
}

async fn post_uninstall_module(
    State(st): State<Arc<DaemonState>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<TargetQuery>,
) -> Json<Value> {
    if let Some(target) = q.target.as_deref().and_then(|t| remote_target(&st, t)) {
        let resp = hrpc_mesh::forward_rpc(
            &st.peers,
            &target,
            "core.module_uninstall",
            json!({ "id": id }),
        )
        .await;
        return if resp.ok {
            Json(resp.result)
        } else {
            Json(json!({ "ok": false, "error": resp.error.unwrap_or_else(|| "remote uninstall failed".into()) }))
        };
    }
    let st_bg = Arc::clone(&st);
    let res = tokio::task::spawn_blocking(move || st_bg.module_svc.uninstall_module(&st_bg, &id))
        .await
        .unwrap_or_else(|e| Err(format!("join error: {e}")));
    match res {
        Ok(val) => Json(val),
        Err(e) => Json(json!({ "ok": false, "error": e })),
    }
}

async fn post_peers_notify(State(st): State<Arc<DaemonState>>) -> Json<Value> {
    st.peer_refresh_notify.notify_one();
    let st_kb = Arc::clone(&st);
    tokio::spawn(async move {
        fleet_kb::FleetKbHandle::refresh(&st_kb).await;
    });
    Json(json!({ "ok": true }))
}

async fn get_manifest(State(st): State<Arc<DaemonState>>) -> Json<NodeManifest> {
    Json(st.manifest())
}

async fn get_peers(State(st): State<Arc<DaemonState>>) -> Json<Vec<PeerInfo>> {
    Json(st.peers.read().clone())
}

async fn get_modules(State(st): State<Arc<DaemonState>>) -> Json<Value> {
    Json(serde_json::to_value(st.modules.list_statuses()).unwrap_or(Value::Null))
}

async fn post_toggle_module(
    State(st): State<Arc<DaemonState>>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<ModuleToggleRequest>,
) -> Json<Value> {
    let mgr = Arc::clone(&st.modules);
    let res = tokio::task::spawn_blocking(move || {
        if let Some(ref action) = req.action {
            match action.to_ascii_lowercase().as_str() {
                "restart" => mgr.restart(&id),
                "enable" | "start" => mgr.enable(&id),
                "disable" | "stop" => mgr.disable(&id),
                _ => Err(format!("unknown action '{action}'")),
            }
        } else if let Some(en) = req.enabled {
            if en { mgr.enable(&id) } else { mgr.disable(&id) }
        } else {
            Err("provide 'enabled' or 'action'".into())
        }
    })
    .await
    .unwrap_or_else(|e| Err(format!("join error: {e}")));

    match res {
        Ok(status) => {
            module_service::announce_module_change(&st);
            Json(serde_json::to_value(status).unwrap_or(Value::Null))
        }
        Err(e) => Json(json!({ "ok": false, "error": e })),
    }
}

fn remote_target(st: &DaemonState, raw: &str) -> Option<String> {
    let target = raw.trim();
    if !target.is_empty()
        && !target.eq_ignore_ascii_case("local")
        && target != st.hostname
        && target != st.node_id
    {
        Some(target.to_string())
    } else {
        None
    }
}

async fn post_call(
    State(st): State<Arc<DaemonState>>,
    Json(req): Json<RpcRequest>,
) -> Json<RpcResponse> {
    if let Some(target) = remote_target(&st, &req.target) {
        let resp = hrpc_mesh::forward_rpc(&st.peers, &target, &req.method, req.params).await;
        return Json(resp);
    }

    let mgr = Arc::clone(&st.modules);
    let method = req.method;
    if matches!(
        method.as_str(),
        "core.tailscale_serve_status" | "core.tailscale_serve_enable"
    ) {
        let st_bg = Arc::clone(&st);
        let params = req.params;
        let hostname = st.hostname.clone();
        let mut resp = tokio::task::spawn_blocking(move || match method.as_str() {
            "core.tailscale_serve_status" => {
                let _ = hrpc_mesh::refresh_self_address_now();
                RpcResponse::ok(json!({
                    "ok": true,
                    "fleet_dns_name": hrpc_mesh::cached_self_dns_name(),
                    "fleet_address": hrpc_mesh::cached_self_address(),
                    "serve_routes": hrpc_mesh::cached_self_serve_routes(),
                }))
            }
            "core.tailscale_serve_enable" => {
                let local_port = params
                    .get("local_port")
                    .and_then(|v| v.as_u64())
                    .map(|p| p as u16)
                    .unwrap_or(hrpc_proto::DEFAULT_EDGE_PORT);
                let https_port = params
                    .get("https_port")
                    .and_then(|v| v.as_u64())
                    .map(|p| p as u16);
                match hrpc_mesh::ensure_https_serve_for_port(local_port, https_port) {
                    Ok((chosen_port, url, routes)) => {
                        module_service::announce_module_change(&st_bg);
                        RpcResponse::ok(json!({
                            "ok": true,
                            "local_port": local_port,
                            "https_port": chosen_port,
                            "url": url,
                            "fleet_dns_name": hrpc_mesh::cached_self_dns_name(),
                            "serve_routes": routes,
                        }))
                    }
                    Err(e) => RpcResponse::err(e),
                }
            }
            _ => RpcResponse::err("unknown tailscale serve rpc"),
        })
        .await
        .unwrap_or_else(|e| RpcResponse::err(format!("worker join error: {e}")));
        resp.handled_by = Some(hostname);
        return Json(resp);
    }
    if matches!(
        method.as_str(),
        "core.modules_catalog" | "core.module_install" | "core.module_uninstall"
    ) {
        let st_bg = Arc::clone(&st);
        let params = req.params;
        let hostname = st.hostname.clone();
        let mut resp = tokio::task::spawn_blocking(move || match method.as_str() {
            "core.modules_catalog" => {
                let refresh = params
                    .get("refresh")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                RpcResponse::ok(st_bg.module_svc.catalog_for_host(&st_bg, refresh))
            }
            "core.module_install" => {
                let Some(id) = params.get("id").and_then(|v| v.as_str()) else {
                    return RpcResponse::err("missing 'id'");
                };
                match st_bg.module_svc.install_module(&st_bg, id) {
                    Ok(s) => RpcResponse::ok(serde_json::to_value(s).unwrap_or(Value::Null)),
                    Err(e) => RpcResponse::err(e),
                }
            }
            "core.module_uninstall" => {
                let Some(id) = params.get("id").and_then(|v| v.as_str()) else {
                    return RpcResponse::err("missing 'id'");
                };
                match st_bg.module_svc.uninstall_module(&st_bg, id) {
                    Ok(v) => RpcResponse::ok(v),
                    Err(e) => RpcResponse::err(e),
                }
            }
            _ => RpcResponse::err("unknown core module rpc"),
        })
        .await
        .unwrap_or_else(|e| RpcResponse::err(format!("worker join error: {e}")));
        resp.handled_by = Some(hostname);
        return Json(resp);
    }
    if method == "core.hub_status" {
        let election = hub::compute_hub_election(&st);
        let mut resp = RpcResponse::ok(json!({
            "ok": true,
            "self_node": st.hostname,
            "self_node_id": st.node_id,
            "is_self_leader": election.is_self_leader,
            "leader": election.leader,
            "chain": election.chain,
        }));
        resp.handled_by = Some(st.hostname.clone());
        return Json(resp);
    }
    if matches!(method.as_str(), "kb.status" | "kb.snapshot" | "kb.insights" | "kb.refresh") {
        let resp = match method.as_str() {
            "kb.status" => RpcResponse::ok(st.fleet_kb.status_json()),
            "kb.insights" => RpcResponse::ok(st.fleet_kb.insights_json()),
            "kb.refresh" => {
                fleet_kb::FleetKbHandle::refresh(&st).await;
                RpcResponse::ok(st.fleet_kb.status_json())
            }
            _ => {
                let tier = req
                    .params
                    .get("tier")
                    .and_then(|v| v.as_str())
                    .unwrap_or("standard");
                let topics = req
                    .params
                    .get("topics")
                    .and_then(|v| v.as_str())
                    .unwrap_or("all");
                RpcResponse::ok(st.fleet_kb.snapshot_json(tier, topics))
            }
        };
        return Json(resp);
    }
    let is_portal_cfg = method == "library.portal_config_set";
    let params = req.params;
    let hostname = st.hostname.clone();
    let mut resp = tokio::task::spawn_blocking(move || match method.as_str() {
        "modules.list" => {
            RpcResponse::ok(serde_json::to_value(mgr.list_statuses()).unwrap_or(Value::Null))
        }
        "modules.toggle" => {
            let Some(id) = params
                .get("id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return RpcResponse::err("missing 'id' string");
            };
            let res = if let Some(action) = params.get("action").and_then(|v| v.as_str()) {
                match action.to_ascii_lowercase().as_str() {
                    "restart" => mgr.restart(id),
                    "enable" | "start" => mgr.enable(id),
                    "disable" | "stop" => mgr.disable(id),
                    other => Err(format!("unknown action '{other}'")),
                }
            } else if let Some(en) = params.get("enabled").and_then(|v| v.as_bool()) {
                if en { mgr.enable(id) } else { mgr.disable(id) }
            } else {
                Err("provide 'enabled' (bool) or 'action' (start|stop|restart)".into())
            };
            match res {
                Ok(status) => {
                    RpcResponse::ok(serde_json::to_value(status).unwrap_or(Value::Null))
                }
                Err(e) => RpcResponse::err(e),
            }
        }
        _ => mgr.dispatch_rpc(&method, params),
    })
    .await
    .unwrap_or_else(|e| RpcResponse::err(format!("worker join error: {e}")));
    if is_portal_cfg && resp.ok {
        sync_dedicated_drop_listener(&st);
    }
    resp.handled_by = Some(hostname);
    Json(resp)
}

#[derive(Deserialize)]
struct PreviewQuery {
    path: String,
    #[serde(default)]
    target: Option<String>,
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct LibraryProfileContainerQuery {
    #[serde(default)]
    profile_id: Option<String>,
}

async fn get_library_profile_container(
    State(st): State<Arc<DaemonState>>,
    Query(q): Query<LibraryProfileContainerQuery>,
) -> Response {
    #[cfg(feature = "library")]
    {
        let pid = q
            .profile_id
            .unwrap_or_else(|| "owner".into())
            .trim()
            .to_string();
        let lib = Arc::clone(&st.library_mod);
        let res = tokio::task::spawn_blocking(move || lib.export_profile_container_bytes(&pid, &[]))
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
            Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response(),
        };
    }
    #[cfg(not(feature = "library"))]
    {
        let _ = (st, q);
        (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": "library not compiled" }))).into_response()
    }
}

#[derive(Deserialize)]
struct LibraryArtQuery {
    game_id: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    target: Option<String>,
}

async fn get_library_artwork(
    State(st): State<Arc<DaemonState>>,
    Query(q): Query<LibraryArtQuery>,
) -> Response {
    let kind = q.kind.clone().unwrap_or_else(|| "cover".into());
    if let Some(ref raw_target) = q.target
        && let Some(target) = remote_target(&st, raw_target)
    {
        match hrpc_mesh::forward_get_bytes(
            &st.peers,
            &target,
            "/hrpc/v1/library/artwork",
            &[("game_id", &q.game_id), ("kind", &kind)],
        )
        .await
        {
            Ok((200, content_type, bytes)) => {
                return (
                    StatusCode::OK,
                    [
                        (header::CONTENT_TYPE, content_type),
                        (header::CACHE_CONTROL, "private, max-age=300".to_string()),
                    ],
                    bytes,
                )
                    .into_response();
            }
            Ok((status, _, _)) => {
                return StatusCode::from_u16(status)
                    .unwrap_or(StatusCode::NOT_FOUND)
                    .into_response();
            }
            Err(_) => return StatusCode::BAD_GATEWAY.into_response(),
        }
    }
    #[cfg(feature = "library")]
    {
        let Ok(file_path) = st.library_mod.resolve_artwork_file(&q.game_id, &kind) else {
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
        let _ = (st, q, kind);
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "library module not compiled on this node; pass ?target=<library-host>" })),
        )
            .into_response()
    }
}

async fn proxy_ai_media(
    st: &DaemonState,
    target: &str,
    endpoint_path: &str,
    path: &str,
) -> Response {
    match hrpc_mesh::forward_get_bytes(&st.peers, target, endpoint_path, &[("path", path)]).await {
        Ok((200, content_type, bytes)) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, content_type),
                (header::CACHE_CONTROL, "private, max-age=300".to_string()),
            ],
            bytes,
        )
            .into_response(),
        Ok((status, _, _)) => {
            StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY).into_response()
        }
        Err(_) => StatusCode::BAD_GATEWAY.into_response(),
    }
}

async fn get_ai_preview(
    State(st): State<Arc<DaemonState>>,
    Query(q): Query<PreviewQuery>,
) -> Response {
    if let Some(ref raw_target) = q.target
        && let Some(target) = remote_target(&st, raw_target)
    {
        return proxy_ai_media(&st, &target, "/hrpc/v1/ai/preview", &q.path).await;
    }
    #[cfg(feature = "ai")]
    {
        let Ok(file_path) = st.ai_mod.resolve_preview_file(&q.path) else {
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
            "jpg" | "jpeg" => "image/jpeg",
            _ => "image/png",
        };
        ([(header::CONTENT_TYPE, mime)], bytes).into_response()
    }
    #[cfg(not(feature = "ai"))]
    {
        let _ = (st, q);
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "ai module not compiled on this node; pass ?target=<ai-peer>" })),
        )
            .into_response()
    }
}

async fn get_ai_image(
    State(st): State<Arc<DaemonState>>,
    Query(q): Query<PreviewQuery>,
) -> Response {
    if let Some(ref raw_target) = q.target
        && let Some(target) = remote_target(&st, raw_target)
    {
        return proxy_ai_media(&st, &target, "/hrpc/v1/ai/image", &q.path).await;
    }
    #[cfg(feature = "ai")]
    {
        let Ok(file_path) = st.ai_mod.resolve_image_file(&q.path) else {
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
            "jpg" | "jpeg" => "image/jpeg",
            _ => "image/png",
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
    #[cfg(not(feature = "ai"))]
    {
        let _ = (st, q);
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "ai module not compiled on this node; pass ?target=<ai-peer>" })),
        )
            .into_response()
    }
}

fn resolve_allowlisted_proxy_port(st: &DaemonState, service: &str) -> Option<u16> {
    let svc = service.trim().to_ascii_lowercase();
    if svc == "comfy" || svc == "comfyui" {
        #[cfg(feature = "ai")]
        {
            return Some(st.ai_mod.comfy_port());
        }
        #[cfg(not(feature = "ai"))]
        {
            return None;
        }
    }
    if svc == "macos_ai" || svc == "mlx" {
        #[cfg(target_os = "macos")]
        {
            return Some(18080);
        }
        #[cfg(not(target_os = "macos"))]
        {
            return None;
        }
    }
    #[cfg(feature = "lmrunner")]
    {
        if let Some(p) = st.lmrunner_mod.resolve_proxy_port(&svc) {
            return Some(p);
        }
    }
    #[cfg(target_os = "macos")]
    if svc == "openai" {
        let has_mac_ai = st.modules.list_statuses().iter().any(|m| {
            m.id == "macos_ai" && m.enabled && m.capabilities.iter().any(|c| c == "openai_compat")
        });
        if has_mac_ai {
            return Some(18080);
        }
    }
    let _ = st;
    None
}

fn inject_lmchat_proxy_shim(html: &str) -> String {
    const SHIM: &str = r##"<script>(function(){const P="/proxy/lmchat";function rw(u){if(typeof u!=="string")return u;if(u.startsWith("/")&&!u.startsWith("//")&&!u.startsWith(P+"/")&&u!==P)return P+u;return u;}function kbOn(){try{return localStorage.getItem("hrpc_fleet_kb")==="1";}catch(_){return false;}}const origFetch=window.fetch;if(origFetch){window.fetch=async function(input,init){let uStr="";if(typeof input==="string"){input=rw(input);uStr=input;}else if(input instanceof Request){const nu=rw(new URL(input.url).pathname+new URL(input.url).search);uStr=nu;if(nu!==new URL(input.url).pathname+new URL(input.url).search&&input.url.startsWith(window.location.origin)){input=new Request(nu,input);}}if(kbOn()&&init&&String(init.method||"GET").toUpperCase()==="POST"&&/\/chat\/completions/i.test(uStr)&&typeof init.body==="string"){try{const kr=await origFetch("/hrpc/v1/kb.txt?tier=standard");if(kr.ok){const kb=await kr.text();if(kb){const b=JSON.parse(init.body);if(Array.isArray(b.messages)){b.messages=[{role:"system",content:"[HRPC Live Fleet Knowledge Base]\n"+kb}].concat(b.messages);init=Object.assign({},init,{body:JSON.stringify(b)});}}}}catch(_){}}return origFetch.call(this,input,init);};}const OrigES=window.EventSource;if(OrigES){window.EventSource=function(u,cfg){return new OrigES(rw(String(u)),cfg);};window.EventSource.prototype=OrigES.prototype;}const origOpen=XMLHttpRequest.prototype.open;XMLHttpRequest.prototype.open=function(m,u){const args=Array.from(arguments);args[1]=rw(String(u));return origOpen.apply(this,args);};window.addEventListener("DOMContentLoaded",function(){if(document.getElementById("hrpc-kb-btn"))return;const b=document.createElement("button");b.id="hrpc-kb-btn";b.type="button";function paint(){const on=kbOn();b.textContent=on?"\uD83E\uDDE0 Fleet KB: ON":"\uD83E\uDDE0 Fleet KB: OFF";b.style.background=on?"rgba(16,185,129,.22)":"rgba(15,23,42,.82)";b.style.borderColor=on?"rgba(16,185,129,.65)":"rgba(148,163,184,.35)";b.style.color=on?"#6ee7b7":"#e2e8f0";}b.style.cssText="position:fixed;right:14px;bottom:14px;z-index:99999;padding:6px 11px;border-radius:999px;border:1px solid rgba(148,163,184,.35);font:600 12px/1.2 system-ui,sans-serif;cursor:pointer;backdrop-filter:blur(10px)";b.onclick=function(){try{localStorage.setItem("hrpc_fleet_kb",kbOn()?"0":"1");}catch(_){}paint();};paint();document.body.appendChild(b);});})();</script>"##;
    let mut out = html
        .replace("href=\"/", "href=\"/proxy/lmchat/")
        .replace("src=\"/", "src=\"/proxy/lmchat/")
        .replace("href=\"/proxy/lmchat/proxy/lmchat/", "href=\"/proxy/lmchat/")
        .replace("src=\"/proxy/lmchat/proxy/lmchat/", "src=\"/proxy/lmchat/");
    if let Some(pos) = out.find("<head>") {
        out.insert_str(pos + 6, SHIM);
    } else if let Some(pos) = out.find("<HEAD>") {
        out.insert_str(pos + 6, SHIM);
    } else {
        out = format!("{SHIM}{out}");
    }
    out
}

async fn forward_proxy_to_loopback(
    st: &DaemonState,
    service: &str,
    port: u16,
    rest: &str,
    req: Request,
) -> Response {
    let query = req
        .uri()
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let trimmed = rest.trim_start_matches('/');
    let target_url = if trimmed.is_empty() {
        format!("http://127.0.0.1:{port}/{query}")
    } else {
        format!("http://127.0.0.1:{port}/{trimmed}{query}")
    };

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
    let cookie = req
        .headers()
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let body_bytes = match axum::body::to_bytes(req.into_body(), 16 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => {
            return (StatusCode::BAD_REQUEST, format!("proxy body read error: {e}")).into_response();
        }
    };

    let mut out_req = st.proxy_client.request(method, &target_url);
    if let Some(ct) = content_type {
        out_req = out_req.header(reqwest::header::CONTENT_TYPE, ct);
    }
    if let Some(acc) = accept {
        out_req = out_req.header(reqwest::header::ACCEPT, acc);
    }
    if let Some(auth) = authorization {
        out_req = out_req.header(reqwest::header::AUTHORIZATION, auth);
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
            let set_cookies: Vec<String> = resp
                .headers()
                .get_all(reqwest::header::SET_COOKIE)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .map(|s| s.to_string())
                .collect();

            let mut builder = Response::builder().status(status);
            if let Some(ref ct_val) = ct {
                builder = builder.header(header::CONTENT_TYPE, ct_val.as_str());
            }
            if let Some(loc_val) = loc {
                let prefix = format!("/proxy/{service}");
                let rewritten = if loc_val.starts_with('/') && !loc_val.starts_with(&prefix) {
                    format!("{prefix}{loc_val}")
                } else {
                    loc_val
                };
                builder = builder.header(header::LOCATION, rewritten);
            }
            for sc in set_cookies {
                builder = builder.header(header::SET_COOKIE, sc);
            }

            let is_lmchat_html = service.eq_ignore_ascii_case("lmchat")
                && ct.as_deref().is_some_and(|c| c.contains("text/html"));
            if is_lmchat_html {
                let bytes = resp.bytes().await.unwrap_or_default();
                let html = String::from_utf8_lossy(&bytes);
                let patched = inject_lmchat_proxy_shim(&html);
                return builder
                    .body(Body::from(patched))
                    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
            }

            builder
                .body(Body::from_stream(resp.bytes_stream()))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "error": format!("runner service unreachable: {e}") })),
        )
            .into_response(),
    }
}

async fn proxy_runner_root(
    State(st): State<Arc<DaemonState>>,
    AxumPath(service): AxumPath<String>,
    req: Request,
) -> Response {
    let Some(port) = resolve_allowlisted_proxy_port(&st, &service) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": format!("unknown proxy service '{service}'") })),
        )
            .into_response();
    };
    forward_proxy_to_loopback(&st, &service, port, "", req).await
}

async fn proxy_runner_path(
    State(st): State<Arc<DaemonState>>,
    AxumPath((service, rest)): AxumPath<(String, String)>,
    req: Request,
) -> Response {
    let Some(port) = resolve_allowlisted_proxy_port(&st, &service) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": format!("unknown proxy service '{service}'") })),
        )
            .into_response();
    };
    forward_proxy_to_loopback(&st, &service, port, &rest, req).await
}

async fn get_ai_router_models(State(st): State<Arc<DaemonState>>) -> Response {
    #[cfg(feature = "ecosystem")]
    {
        return Json(st.ecosystem_handles.ai_router.status_json()).into_response();
    }
    #[cfg(not(feature = "ecosystem"))]
    {
        let _ = st;
        (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": "ecosystem feature disabled" }))).into_response()
    }
}

async fn post_ai_router_chat(
    State(st): State<Arc<DaemonState>>,
    Json(body): Json<Value>,
) -> Response {
    #[cfg(feature = "ecosystem")]
    {
        let router = Arc::clone(&st.ecosystem_handles.ai_router);
        match tokio::task::spawn_blocking(move || router.route_chat_internal(body)).await {
            Ok(Ok(v)) => Json(v).into_response(),
            Ok(Err(e)) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e }))).into_response(),
            Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e.to_string() }))).into_response(),
        }
    }
    #[cfg(not(feature = "ecosystem"))]
    {
        let _ = (st, body);
        (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": "ecosystem feature disabled" }))).into_response()
    }
}

async fn get_capture_file(
    State(st): State<Arc<DaemonState>>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    #[cfg(feature = "ecosystem")]
    {
        let Some((path, mime)) = st.ecosystem_handles.capture_studio.resolve_indexed_path(&id) else {
            return (StatusCode::NOT_FOUND, "capture not found").into_response();
        };
        match tokio::fs::read(&path).await {
            Ok(bytes) => Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, mime)
                .header(header::CACHE_CONTROL, "public, max-age=3600")
                .body(Body::from(bytes))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
            Err(_) => (StatusCode::NOT_FOUND, "file unreadable").into_response(),
        }
    }
    #[cfg(not(feature = "ecosystem"))]
    {
        let _ = (st, id);
        (StatusCode::NOT_FOUND, "ecosystem feature disabled").into_response()
    }
}

async fn internal_health(State(st): State<Arc<DaemonState>>) -> Json<Value> {
    Json(json!({
        "ok": true,
        "slot": st.slot.as_str(),
        "role": st.modules.role().as_str(),
        "pid": std::process::id(),
        "rss_bytes": hrpc_hal::process_rss_bytes(),
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

async fn internal_assume_active(State(st): State<Arc<DaemonState>>) -> (StatusCode, Json<Value>) {
    let mgr = Arc::clone(&st.modules);
    let res = tokio::task::spawn_blocking(move || mgr.assume_active())
        .await
        .unwrap_or_else(|e| Err(format!("join error: {e}")));
    st.is_active.store(true, std::sync::atomic::Ordering::SeqCst);
    #[cfg(feature = "ecosystem")]
    st.ecosystem_is_active.store(true, std::sync::atomic::Ordering::SeqCst);
    sync_dedicated_drop_listener(&st);
    match res {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true, "role": "active" }))),
        Err(e) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "role": "active", "warnings": e })),
        ),
    }
}

async fn internal_yield_exclusive(State(st): State<Arc<DaemonState>>) -> (StatusCode, Json<Value>) {
    // Release dedicated LAN drop listener FIRST so the incoming active slot can bind immediately.
    st.is_active.store(false, std::sync::atomic::Ordering::SeqCst);
    #[cfg(feature = "ecosystem")]
    st.ecosystem_is_active.store(false, std::sync::atomic::Ordering::SeqCst);
    sync_dedicated_drop_listener(&st);
    let mgr = Arc::clone(&st.modules);
    let res = tokio::task::spawn_blocking(move || mgr.yield_exclusive())
        .await
        .unwrap_or_else(|e| Err(format!("join error: {e}")));
    match res {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true, "role": "standby" }))),
        Err(e) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "role": "standby", "warnings": e })),
        ),
    }
}

async fn internal_shutdown(State(st): State<Arc<DaemonState>>) -> Json<Value> {
    let mgr = Arc::clone(&st.modules);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        let _ = tokio::task::spawn_blocking(move || mgr.stop_all()).await;
        std::process::exit(0);
    });
    Json(json!({ "ok": true }))
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    hrpc_hal::lower_background_priority();
    let args = Args::parse();
    let slot = SlotId::parse(&args.slot).unwrap_or(SlotId::A);
    let role = SlotRole::parse(&args.role).unwrap_or(SlotRole::Active);

    let cfg = HrpcConfig::load();
    let node_id = load_or_create_node_id();
    let modules = Arc::new(ModuleManager::new(role));
    let ai_busy = Arc::new(std::sync::atomic::AtomicBool::new(false));

    // Peer table created before modules so mesh-aware modules (e.g. lmrunner) can dispatch RPCs.
    let peers = hrpc_mesh::new_peer_table();

    // Register cross-platform Wall Power Estimator module.
    #[cfg(feature = "rpi-ext")]
    let is_rpi = hrpc_mod_rpi_ext::is_rpi_hardware();
    #[cfg(not(feature = "rpi-ext"))]
    let is_rpi = false;
    let default_preset = if is_rpi || cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        PlatformPreset::ArmSbc
    } else if cfg!(target_os = "macos") {
        PlatformPreset::AppleSiliconDesktop
    } else if cfg!(not(target_os = "windows")) || cfg.module_table("power").is_some() {
        PlatformPreset::GenericDesktop
    } else {
        PlatformPreset::Desktop9800x3d
    };
    let power_mod = PowerModule::new(PowerModuleConfig::from_hrpc_config(&cfg, default_preset));
    modules.register(power_mod.clone(), cfg.default_module_enabled("power", true));

    // Register cross-platform Compute Arbiter & external storage guard.
    let compute_mod = ComputeModule::new(ComputeConfig::from_hrpc_config(&cfg));
    modules.register(compute_mod.clone(), cfg.module_enabled("compute").unwrap_or(true));

    // Register optional Bluetti Elite 300 / generic energy storage reader when configured.
    #[cfg(feature = "energy")]
    let energy_mod_opt: Option<Arc<EnergyModule>> = if cfg.module_table("energy").is_some() {
        let energy_mod = EnergyModule::from_config(&cfg);
        modules.register(energy_mod.clone(), cfg.default_module_enabled("energy", true));
        Some(energy_mod)
    } else {
        None
    };

    // Register optional LoRa Mesh / B&Q Station G3 (Meshtastic) bridge when configured.
    #[cfg(feature = "lora-mesh")]
    if cfg.module_table("lora_mesh").is_some() {
        let lora_mod = LoraMeshModule::from_config(&cfg);
        modules.register(lora_mod, cfg.default_module_enabled("lora_mesh", true));
    }

    // Register fleet version gossip & quorum-gated dual-slot updater (defaults to safe `notify` mode).
    #[cfg(feature = "update")]
    let update_mod = {
        let binary_hash = std::env::current_exe()
            .ok()
            .and_then(|p| hrpc_mod_update::hash_file_blake3_short(&p).ok())
            .unwrap_or_else(|| "unknown".into());
        let identity = BuildIdentity {
            git_sha: env!("HRPC_GIT_SHA").to_string(),
            git_branch: env!("HRPC_GIT_BRANCH").to_string(),
            build_target: env!("HRPC_BUILD_TARGET").to_string(),
            binary_hash,
        };
        let power_for_hook = power_mod.clone();
        let compute_for_hook = compute_mod.clone();
        let ai_busy_for_upd = Arc::clone(&ai_busy);
        #[cfg(feature = "energy")]
        let energy_for_hook = energy_mod_opt.clone();
        let hooks = InterlockHooks {
            is_on_battery: Arc::new(move || {
                hrpc_hal::is_on_battery() || power_for_hook.is_battery_supply()
            }),
            is_off_grid: Arc::new(move || {
                #[cfg(feature = "energy")]
                {
                    if let Some(ref em) = energy_for_hook {
                        return em.is_off_grid_restricted();
                    }
                }
                false
            }),
            has_heavy_compute: Arc::new(move || {
                compute_for_hook.arbiter().is_workload_busy().is_some()
                    || ai_busy_for_upd.load(std::sync::atomic::Ordering::Relaxed)
            }),
        };
        let m = UpdateModule::new(&cfg, identity, node_id.clone(), Arc::clone(&peers), hooks);
        modules.register(m.clone(), cfg.module_enabled("update").unwrap_or(true));
        m
    };

    // Auto-detect ASUS portable hardware first, then macOS Apple Silicon, then Linux handheld,
    // otherwise platform desktop/stub modules.
    #[cfg(feature = "desktop-hw")]
    let hardware = if hrpc_mod_z13_hw::is_asus_portable_hardware() {
        hrpc_mod_z13_hw::register_z13_modules(&modules, power_mod.clone(), &cfg)
    } else if let Some(mac_hw) =
        hrpc_mod_macos_hw::register_macos_modules(&modules, power_mod.clone(), &cfg)
    {
        mac_hw
    } else {
        hrpc_mod_ally_hw::register_linux_handheld_modules(
            &modules,
            power_mod.clone(),
            &cfg,
        )
        .unwrap_or_else(|| hrpc_mod_x3d_hw::register_platform_modules(&modules, power_mod.clone(), &cfg))
    };
    #[cfg(not(feature = "desktop-hw"))]
    let hardware = {
        let _ = &power_mod;
        HardwareSummary {
            cpu: hrpc_hal::arch_name().to_string(),
            board: format!("{} headless", hrpc_hal::os_name()),
            bios: String::new(),
            gpus: Vec::new(),
            is_admin: hrpc_hal::is_elevated(),
        }
    };

    // Register optional lightweight client-only vault mirror & save-sync modules when configured.
    if cfg.module_table("assets").is_some() {
        modules.register(
            client_modules::AssetsClientModule::from_config(&cfg),
            cfg.default_module_enabled("assets", true),
        );
    }
    #[cfg(feature = "library")]
    let library_mod = {
        let m = hrpc_mod_library::LibraryModule::new(
            &cfg,
            Arc::clone(&peers),
            node_id.clone(),
            cfg.node_name.clone(),
            tokio::runtime::Handle::current(),
        );
        modules.register(m.clone(), cfg.default_module_enabled("library", true));
        m
    };

    // Register Raspberry Pi-exclusive Ext. fleet modules when running on RPi or configured.
    #[cfg(feature = "rpi-ext")]
    hrpc_mod_rpi_ext::register_rpi_ext_modules(&modules, &cfg);

    // Register cross-platform AI / ComfyUI & CivitAI module (opt-in when [modules] is configured).
    #[cfg(feature = "ai")]
    let ai_mod = {
        let m = AiModule::new(tokio::runtime::Handle::current());
        modules.register(m.clone(), cfg.default_module_enabled("ai", true));
        m
    };

    // Register cross-platform zero-copy LM-Runner / Local LLM module.
    #[cfg(feature = "lmrunner")]
    let lmrunner_mod = {
        let m = LmRunnerModule::new(tokio::runtime::Handle::current(), Arc::clone(&peers));
        m.attach_compute_arbiter(compute_mod.arbiter().clone());
        modules.register(m.clone(), cfg.module_enabled("lmrunner").unwrap_or(true));
        m
    };

    // Register Fleet Wire ecosystem messaging & alert bus (after all other modules so watchdog sees all).
    #[cfg(feature = "wire")]
    let wire_mod = {
        #[cfg(feature = "update")]
        let git_sha = env!("HRPC_GIT_SHA").to_string();
        #[cfg(not(feature = "update"))]
        let git_sha = String::new();
        let m = WireModule::new(
            &cfg,
            Arc::clone(&modules),
            Arc::clone(&peers),
            tokio::runtime::Handle::current(),
            node_id.clone(),
            cfg.node_name.clone(),
            slot,
            git_sha,
        );
        modules.register(m.clone(), cfg.module_enabled("wire").unwrap_or(true));
        m
    };

    // Register single-purpose firmware, component driver & OS update advisors (excluded from rpi-minimal).
    #[cfg(feature = "oem-updates")]
    let (oem_mods, oem_hooks_for_svc) = {
        let power_for_oem = power_mod.clone();
        let compute_for_oem = compute_mod.clone();
        let ai_busy_for_oem = Arc::clone(&ai_busy);
        #[cfg(feature = "energy")]
        let energy_for_oem = energy_mod_opt.clone();
        let hooks = OemInterlockHooks {
            is_on_battery: Arc::new(move || {
                hrpc_hal::is_on_battery() || power_for_oem.is_battery_supply()
            }),
            is_off_grid: Arc::new(move || {
                #[cfg(feature = "energy")]
                {
                    if let Some(ref em) = energy_for_oem {
                        return em.is_off_grid_restricted();
                    }
                }
                false
            }),
            is_busy: Arc::new(move || {
                compute_for_oem.arbiter().is_workload_busy().is_some()
                    || ai_busy_for_oem.load(std::sync::atomic::Ordering::Relaxed)
            }),
        };
        let registered = register_applicable_advisors(&cfg, &hardware, &modules, hooks.clone());
        (registered, hooks)
    };

    // Register all 10 cooperative ecosystem modules (excluded from rpi-minimal).
    #[cfg(feature = "ecosystem")]
    let ecosystem_is_active = Arc::new(std::sync::atomic::AtomicBool::new(role == SlotRole::Active));
    #[cfg(feature = "ecosystem")]
    let ecosystem_handles = {
        let compute_for_eco = compute_mod.clone();
        let ai_busy_for_eco = Arc::clone(&ai_busy);
        let eco_ctx = hrpc_mod_ecosystem::EcosystemContext {
            node_id: node_id.clone(),
            hostname: cfg.node_name.clone(),
            os: hrpc_hal::os_name().to_string(),
            arch: hrpc_hal::arch_name().to_string(),
            modules: Arc::clone(&modules),
            peers: Arc::clone(&peers),
            rt: tokio::runtime::Handle::current(),
            is_busy: Arc::new(move || {
                compute_for_eco.arbiter().is_workload_busy().is_some()
                    || ai_busy_for_eco.load(std::sync::atomic::Ordering::Relaxed)
            }),
            is_active: Arc::clone(&ecosystem_is_active),
        };
        hrpc_mod_ecosystem::register_ecosystem_modules(&cfg, eco_ctx, &modules)
    };

    if cfg.tailscale_discovery {
        let _ = hrpc_mesh::refresh_self_address_now();
    }

    let proxy_client = reqwest::Client::builder()
        .timeout(Duration::from_secs(300))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build runner proxy client");

    let boot_handles = modules.snapshot_handles();
    let mod_profile = module_service::InstalledModulesProfile::load();
    for rem_id in &mod_profile.removed {
        let _ = modules.remove_before_start(rem_id);
    }
    let advisor_factory: module_service::AdvisorFactory = {
        #[cfg(feature = "oem-updates")]
        {
            let f_cfg = cfg.clone();
            let f_hw = hardware.clone();
            let f_mgr = Arc::clone(&modules);
            let f_hooks = oem_hooks_for_svc.clone();
            Some(Arc::new(move |id: &str| {
                let kind = AdvisorKind::from_id(id)?;
                if !kind.is_os_compatible(hrpc_hal::os_name()) {
                    return None;
                }
                Some(
                    OemUpdatesModule::new_for_kind(
                        kind,
                        &f_cfg,
                        &f_hw,
                        Arc::clone(&f_mgr),
                        f_hooks.clone(),
                    ) as Arc<dyn hrpc_core::HrpcModule>,
                )
            }))
        }
        #[cfg(not(feature = "oem-updates"))]
        {
            None
        }
    };
    let module_svc = module_service::ModuleService::new(
        cfg.clone(),
        boot_handles,
        mod_profile,
        advisor_factory,
    );

    if args.check {
        let m = NodeManifest {
            protocol_version: PROTOCOL_VERSION,
            node_id,
            hostname: cfg.node_name,
            os: hrpc_hal::os_name().to_string(),
            arch: hrpc_hal::arch_name().to_string(),
            slot,
            role,
            daemon_version: env!("CARGO_PKG_VERSION").to_string(),
            pid: std::process::id(),
            rss_bytes: hrpc_hal::process_rss_bytes(),
            uptime_secs: 0,
            tags: cfg.tags,
            hardware,
            modules: modules.list_statuses(),
            #[cfg(feature = "update")]
            update: if modules.is_registered("update") {
                Some(update_mod.current_summary())
            } else {
                None
            },
            #[cfg(not(feature = "update"))]
            update: None,
            fleet_address: hrpc_mesh::cached_self_address(),
            fleet_dns_name: hrpc_mesh::cached_self_dns_name(),
            serve_routes: hrpc_mesh::cached_self_serve_routes(),
            workload_quiesced: false,
            workload_reason: None,
            hub_priority: cfg.hub_priority,
        };
        println!("{}", serde_json::to_string_pretty(&m).unwrap());
        return;
    }

    let mgr_start = Arc::clone(&modules);
    let _ = tokio::task::spawn_blocking(move || mgr_start.start_all()).await;

    #[cfg(feature = "wire")]
    wire_mod.start_watchdog();

    #[cfg(feature = "oem-updates")]
    for oem_m in &oem_mods {
        if modules.is_registered(oem_m.kind().id()) {
            oem_m.start_scheduler();
        }
    }

    #[cfg(feature = "update")]
    hrpc_mod_update::start_background_monitor(&update_mod);

    #[cfg(feature = "ecosystem")]
    hrpc_mod_ecosystem::start_ecosystem_background_tasks(&ecosystem_handles);

    let peer_hook: Option<Arc<dyn Fn(bool) + Send + Sync>> = {
        #[cfg(feature = "update")]
        let upd_hook = Some(update_mod.reconnect_hook());
        #[cfg(not(feature = "update"))]
        let upd_hook: Option<Arc<dyn Fn(bool) + Send + Sync>> = None;

        #[cfg(feature = "wire")]
        let wire_hook = Some(wire_mod.reconnect_hook());
        #[cfg(not(feature = "wire"))]
        let wire_hook: Option<Arc<dyn Fn(bool) + Send + Sync>> = None;

        match (upd_hook, wire_hook) {
            (Some(u), Some(w)) => Some(Arc::new(move |reconn| {
                u(reconn);
                w(reconn);
            })),
            (Some(u), None) => Some(u),
            (None, Some(w)) => Some(w),
            (None, None) => None,
        }
    };

    let peer_refresh_notify = Arc::new(tokio::sync::Notify::new());
    let compute_for_disc = compute_mod.clone();
    let ai_busy_for_disc = Arc::clone(&ai_busy);
    hrpc_mesh::spawn_discovery_loop_adaptive(
        Arc::clone(&peers),
        cfg.tailscale_discovery,
        cfg.static_peers.clone(),
        peer_hook,
        Arc::clone(&peer_refresh_notify),
        Some(Arc::new(move || {
            compute_for_disc.arbiter().is_workload_busy().is_some()
                || ai_busy_for_disc.load(std::sync::atomic::Ordering::Relaxed)
        })),
    );

    let state = Arc::new(DaemonState {
        node_id,
        hostname: cfg.node_name,
        slot,
        role_tags: cfg.tags,
        hardware,
        modules,
        compute_mod,
        ai_busy,
        #[cfg(feature = "ai")]
        ai_mod,
        #[cfg(feature = "lmrunner")]
        lmrunner_mod,
        #[cfg(feature = "library")]
        library_mod,
        #[cfg(feature = "update")]
        update_mod,
        #[cfg(feature = "ecosystem")]
        ecosystem_handles,
        #[cfg(feature = "ecosystem")]
        ecosystem_is_active,
        proxy_client,
        peers,
        peer_refresh_notify,
        module_svc,
        fleet_kb: Arc::new(fleet_kb::FleetKbHandle::new()),
        web_enabled: cfg.web_enabled,
        hub_priority: cfg.hub_priority,
        started_at: Instant::now(),
        mesh_ai_history: std::sync::Mutex::new(Vec::new()),
        mesh_ai_auto_bridge: std::sync::atomic::AtomicBool::new(false),
        is_active: std::sync::atomic::AtomicBool::new(role == SlotRole::Active),
        drop_listener: std::sync::Mutex::new(None),
    });

    // Lightweight async AI queue detector (sets `ai_busy` without blocking /manifest).
    #[cfg(feature = "ai")]
    {
        let st_ai_busy = Arc::clone(&state);
        tokio::spawn(async move {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_millis(450))
                .build()
                .ok();
            loop {
                tokio::time::sleep(Duration::from_secs(12)).await;
                if !st_ai_busy.is_active.load(std::sync::atomic::Ordering::SeqCst)
                    || !st_ai_busy.modules.is_registered("ai")
                {
                    st_ai_busy
                        .ai_busy
                        .store(false, std::sync::atomic::Ordering::Relaxed);
                    continue;
                }
                let busy = if let Some(ref c) = client {
                    let port = st_ai_busy.ai_mod.comfy_port();
                    let url = format!("http://127.0.0.1:{port}/queue");
                    match c.get(&url).send().await {
                        Ok(resp) if resp.status().is_success() => resp
                            .json::<Value>()
                            .await
                            .ok()
                            .and_then(|v| v.get("queue_running").and_then(|q| q.as_array()).map(|a| !a.is_empty()))
                            .unwrap_or(false),
                        _ => false,
                    }
                } else {
                    false
                };
                st_ai_busy
                    .ai_busy
                    .store(busy, std::sync::atomic::Ordering::Relaxed);
            }
        });
    }

    // Live in-RAM Fleet Knowledge Base refresh loop (Active slot only: 30s idle, 180s when busy).
    {
        let st_kb = Arc::clone(&state);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            loop {
                if st_kb.is_active.load(std::sync::atomic::Ordering::SeqCst) {
                    fleet_kb::FleetKbHandle::refresh(&st_kb).await;
                }
                let sleep_s = if st_kb.workload_state().0 { 180 } else { 30 };
                tokio::time::sleep(Duration::from_secs(sleep_s)).await;
            }
        });
    }

    // Opt-in inbound @ai / ?ai Meshtastic DM bridge (only active when enabled AND TX armed).
    {
        let st_ai = Arc::clone(&state);
        tokio::spawn(async move {
            let mut last_seen_id: u64 = 0;
            loop {
                tokio::time::sleep(Duration::from_secs(6)).await;
                if !st_ai
                    .mesh_ai_auto_bridge
                    .load(std::sync::atomic::Ordering::Relaxed)
                {
                    continue;
                }
                let status_resp = st_ai.modules.dispatch_rpc("lora_mesh.status", json!({}));
                let tx_ok = status_resp.ok
                    && status_resp
                        .result
                        .get("tx_enabled")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                    && status_resp
                        .result
                        .get("antenna_confirmed")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                if !tx_ok {
                    continue;
                }
                let msgs_resp = st_ai.modules.dispatch_rpc("lora_mesh.messages", json!({}));
                let Some(arr) = msgs_resp
                    .result
                    .get("messages")
                    .and_then(|v| v.as_array())
                    .cloned()
                else {
                    continue;
                };
                if last_seen_id == 0 {
                    last_seen_id = arr
                        .iter()
                        .filter_map(|m| m.get("id").and_then(|v| v.as_u64()))
                        .max()
                        .unwrap_or(1);
                    continue;
                }
                for m in arr {
                    let mid = m.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
                    if mid <= last_seen_id {
                        continue;
                    }
                    last_seen_id = mid;
                    if m.get("outgoing").and_then(|v| v.as_bool()).unwrap_or(false) {
                        continue;
                    }
                    let text = m.get("text").and_then(|v| v.as_str()).unwrap_or("").trim();
                    let query = text
                        .strip_prefix("@ai ")
                        .or_else(|| text.strip_prefix("?ai "))
                        .map(str::trim);
                    let Some(q) = query.filter(|s| !s.is_empty()) else {
                        continue;
                    };
                    let from_id = m
                        .get("from_id")
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                    let ch = m.get("channel").and_then(|v| v.as_u64()).unwrap_or(0);
                    if let Ok(entry) = mesh_lite::run_mesh_ai_agent(&st_ai, q, false).await {
                        let _ = mesh_lite::dispatch_lora_text(
                            &st_ai,
                            from_id.as_deref(),
                            ch,
                            &entry.brief,
                        )
                        .await;
                    }
                }
            }
        });
    }

    let app = Router::new()
        .route("/", get(serve_hub))
        .route("/hub", get(serve_hub))
        .route("/welcome", get(serve_welcome))
        .route("/hub/go", get(hub::redirect_to_leader))
        .route("/node", get(serve_index))
        .route("/hrpc/v1/hub/status", get(hub::get_hub_status))
        .route("/hrpc/v1/hub/overview", get(hub::get_hub_overview))
        .route("/setup", get(setup::serve_setup))
        .route("/mesh", get(serve_mesh))
        .route("/lora", get(|| async { axum::response::Redirect::permanent("/mesh") }))
        .route("/m", get(mesh_lite::serve_lite_html))
        .route("/m/ai", get(mesh_lite::serve_lite_ai_html))
        .route("/m/ai/ask", post(mesh_lite::post_lite_ai_ask))
        .route("/m/ai/relay", post(mesh_lite::post_lite_ai_relay))
        .route("/m/ai/autobridge", post(mesh_lite::post_lite_ai_autobridge))
        .route("/m.txt", get(mesh_lite::serve_beacon_txt))
        .route("/m/nodes.txt", get(mesh_lite::serve_nodes_txt))
        .route("/m/send", post(mesh_lite::post_lite_send))
        .route("/m/energy", post(mesh_lite::post_lite_energy_toggle))
        .route("/models", get(serve_models_studio))
        .route("/smart-sorter", get(|| async { axum::response::Redirect::permanent("/models") }))
        .route("/games", get(serve_games_library))
        .route("/modules", get(serve_modules_studio))
        .route("/hrpc/v1/module-hero/{id}", get(get_module_hero))
        .route("/hrpc/v1/module-catalog", get(get_module_catalog))
        .route("/hrpc/v1/manifest", get(get_manifest))
        .route("/hrpc/v1/kb", get(fleet_kb::serve_kb_json))
        .route("/hrpc/v1/kb.txt", get(fleet_kb::serve_kb_txt))
        .route("/hrpc/v1/setup/status", get(setup::get_setup_status))
        .route("/hrpc/v1/setup/verify", post(setup::post_setup_verify))
        .route("/hrpc/v1/setup/wifi/scan", post(setup::post_wifi_scan))
        .route("/hrpc/v1/setup/wifi/connect", post(setup::post_wifi_connect))
        .route("/hrpc/v1/setup/tailscale/install", post(setup::post_tailscale_install))
        .route("/hrpc/v1/setup/tailscale/login", post(setup::post_tailscale_login))
        .route("/hrpc/v1/setup/tailscale/logout", post(setup::post_tailscale_logout))
        .route("/hrpc/v1/setup/ssh/add-key", post(setup::post_ssh_add_key))
        .route("/hrpc/v1/setup/hostname", post(setup::post_set_hostname))
        .route("/hrpc/v1/setup/ble/scan", post(setup::post_ble_scan))
        .route("/hrpc/v1/setup/config/save", post(setup::post_config_save))
        .route("/hrpc/v1/setup/reboot", post(setup::post_reboot))
        .route("/hrpc/v1/setup/os/check", post(setup::post_os_update_check))
        .route("/hrpc/v1/setup/os/apply", post(setup::post_os_update_apply))
        .route("/hrpc/v1/peers", get(get_peers))
        .route("/hrpc/v1/peers/notify", post(post_peers_notify))
        .route("/hrpc/v1/modules", get(get_modules))
        .route("/hrpc/v1/modules/{id}/toggle", post(post_toggle_module))
        .route("/hrpc/v1/modules/{id}/install", post(post_install_module))
        .route("/hrpc/v1/modules/{id}/uninstall", post(post_uninstall_module))
        .route("/hrpc/v1/call", post(post_call))
        .route("/proxy/{service}", any(proxy_runner_root))
        .route("/proxy/{service}/", any(proxy_runner_root))
        .route("/proxy/{service}/{*rest}", any(proxy_runner_path))
        .route("/hrpc/v1/ai/preview", get(get_ai_preview))
        .route("/hrpc/v1/ai/image", get(get_ai_image))
        .route("/hrpc/v1/ai/models", get(get_ai_router_models))
        .route("/hrpc/v1/ai/chat/completions", post(post_ai_router_chat))
        .route("/hrpc/v1/captures/file/{id}", get(get_capture_file))
        .route("/hrpc/v1/library/artwork", get(get_library_artwork))
        .route("/hrpc/v1/library/profile-container", get(get_library_profile_container));
    let app = drop_portal::attach_drop_routes(app);
    let app = app
        .route("/internal/health", get(internal_health))
        .route("/internal/assume_active", post(internal_assume_active))
        .route("/internal/yield_exclusive", post(internal_yield_exclusive))
        .route("/internal/shutdown", post(internal_shutdown))
        .with_state(Arc::clone(&state));

    sync_dedicated_drop_listener(&state);

    let bind = format!("127.0.0.1:{}", args.port);
    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .expect("bind hrpcd loopback port");
    let _ = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inject_lmchat_proxy_shim_rewrites_head_and_paths() {
        let raw = r#"<html><head><link rel="manifest" href="/manifest.webmanifest"><script src="/app.js"></script></head><body></body></html>"#;
        let out = inject_lmchat_proxy_shim(raw);
        assert!(out.contains(r#"href="/proxy/lmchat/manifest.webmanifest""#));
        assert!(out.contains(r#"src="/proxy/lmchat/app.js""#));
        assert!(out.contains("window.fetch"));
        assert!(out.contains("window.EventSource"));
        assert!(out.contains("XMLHttpRequest.prototype.open"));
    }
}
