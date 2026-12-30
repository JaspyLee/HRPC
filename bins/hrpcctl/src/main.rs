//! Lightweight CLI control plane for HRPC (`hrpc-edge`, `hrpcd`, modules, peers, and A/B deploys).

use clap::{Parser, Subcommand};
use hrpc_proto::{DeployRequest, DeployResponse, EdgeStatus, ModuleStatus, PeerInfo};
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Parser)]
#[command(name = "hrpcctl", about = "Control local and remote HRPC daemons")]
struct Cli {
    #[arg(long, default_value = "http://127.0.0.1:7472")]
    url: String,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show edge router & dual-slot (A/B) status and memory footprint
    Status,
    /// List discovered HRPC/Tailscale peers
    Peers,
    /// List registered hot-pluggable modules
    Modules,
    /// Hot-plug enable, disable, or restart a module live
    Module {
        action: String,
        id: String,
    },
    /// Call any local or remote RPC (`hrpcctl call local power.status`)
    Call {
        target: String,
        method: String,
        #[arg(default_value = "{}")]
        params: String,
    },
    /// Zero-downtime dual-slot deploy (`hrpcctl deploy --from target/release/hrpcd.exe --sync-both`)
    Deploy {
        #[arg(long)]
        from: String,
        #[arg(long, default_value_t = false)]
        sync_both: bool,
    },
    /// Swap active and standby daemon slots
    Swap,
    /// Roll back to the previous daemon slot
    Rollback,
    /// Gracefully shut down hrpc-edge and both daemon slots
    Shutdown,
}

fn main() {
    let cli = Cli::parse();
    let base = cli.url.trim_end_matches('/');
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()
        .expect("build client");

    match cli.cmd {
        Cmd::Status => {
            let st: EdgeStatus = client
                .get(format!("{base}/edge/v1/status"))
                .send()
                .expect("edge unreachable")
                .json()
                .expect("bad status json");
            println!(
                "HRPC Edge v{} (PID {}, RSS {:.2} MB) | Total RSS: {:.2} MB | Active Slot: {} ({}) | Uptime: {}s",
                st.edge_version,
                st.edge_pid,
                st.edge_rss_bytes as f64 / 1_048_576.0,
                st.total_rss_bytes as f64 / 1_048_576.0,
                st.active_slot.as_str().to_uppercase(),
                st.standby_mode,
                st.uptime_secs
            );
            for s in st.slots {
                println!(
                    "  Slot {} [{:?}] port={} pid={:?} healthy={} rss={:.2} MB hash={:?}",
                    s.slot.as_str().to_uppercase(),
                    s.role,
                    s.port,
                    s.pid,
                    s.healthy,
                    s.rss_bytes as f64 / 1_048_576.0,
                    s.binary_hash
                );
            }
            if let Some(ld) = st.last_deploy {
                println!("  Last deploy: {ld}");
            }
        }
        Cmd::Peers => {
            let peers: Vec<PeerInfo> = client
                .get(format!("{base}/hrpc/v1/peers"))
                .send()
                .expect("daemon unreachable")
                .json()
                .expect("bad peers json");
            if peers.is_empty() {
                println!("No peers discovered yet.");
            }
            for p in peers {
                println!(
                    "  [{}] {} ({}) {}:{} rtt={:?}ms caps={:?}",
                    if p.online { "ON " } else { "OFF" },
                    p.name,
                    p.os,
                    p.address,
                    p.port,
                    p.rtt_ms,
                    p.capabilities
                );
            }
        }
        Cmd::Modules => {
            let mods: Vec<ModuleStatus> = client
                .get(format!("{base}/hrpc/v1/modules"))
                .send()
                .expect("daemon unreachable")
                .json()
                .expect("bad modules json");
            for m in mods {
                println!(
                    "  {:<13} [{:<8}] enabled={:<5} excl={:<5} {}",
                    m.id,
                    m.state.as_str(),
                    m.enabled,
                    m.exclusive_hardware,
                    m.name
                );
                if let Some(err) = m.last_error {
                    println!("      error: {err}");
                }
            }
        }
        Cmd::Module { action, id } => {
            let body = match action.to_ascii_lowercase().as_str() {
                "enable" | "start" => json!({ "enabled": true }),
                "disable" | "stop" => json!({ "enabled": false }),
                "restart" => json!({ "action": "restart" }),
                other => {
                    eprintln!("unknown action '{other}' (use enable|disable|restart)");
                    std::process::exit(2);
                }
            };
            let v: Value = client
                .post(format!("{base}/hrpc/v1/modules/{id}/toggle"))
                .json(&body)
                .send()
                .expect("toggle request failed")
                .json()
                .expect("bad response json");
            println!("{}", serde_json::to_string_pretty(&v).unwrap());
        }
        Cmd::Call {
            target,
            method,
            params,
        } => {
            let parsed: Value = serde_json::from_str(&params).unwrap_or_else(|e| {
                eprintln!("invalid JSON params: {e}");
                std::process::exit(2);
            });
            let v: Value = client
                .post(format!("{base}/hrpc/v1/call"))
                .json(&json!({ "target": target, "method": method, "params": parsed }))
                .send()
                .expect("rpc call failed")
                .json()
                .expect("bad rpc response");
            println!("{}", serde_json::to_string_pretty(&v).unwrap());
            if !v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false) {
                std::process::exit(1);
            }
        }
        Cmd::Deploy { from, sync_both } => {
            let abs = std::fs::canonicalize(&from)
                .unwrap_or_else(|_| std::path::PathBuf::from(&from))
                .to_string_lossy()
                .into_owned();
            // Strip Windows \\?\ extended prefix so standard fs::copy handles it cleanly.
            let clean = abs.strip_prefix(r"\\?\").unwrap_or(&abs).to_string();
            let req = DeployRequest {
                binary_path: clean,
                sync_both,
            };
            let resp: DeployResponse = client
                .post(format!("{base}/edge/v1/deploy"))
                .json(&req)
                .send()
                .expect("deploy request failed")
                .json()
                .expect("bad deploy response");
            println!("{}", serde_json::to_string_pretty(&resp).unwrap());
            if !resp.ok {
                std::process::exit(1);
            }
        }
        Cmd::Swap => {
            let resp: DeployResponse = client
                .post(format!("{base}/edge/v1/swap"))
                .json(&json!({}))
                .send()
                .expect("swap failed")
                .json()
                .expect("bad swap response");
            println!("{}", serde_json::to_string_pretty(&resp).unwrap());
            if !resp.ok {
                std::process::exit(1);
            }
        }
        Cmd::Rollback => {
            let resp: DeployResponse = client
                .post(format!("{base}/edge/v1/rollback"))
                .json(&json!({}))
                .send()
                .expect("rollback failed")
                .json()
                .expect("bad rollback response");
            println!("{}", serde_json::to_string_pretty(&resp).unwrap());
            if !resp.ok {
                std::process::exit(1);
            }
        }
        Cmd::Shutdown => {
            let v: Value = client
                .post(format!("{base}/edge/v1/shutdown"))
                .json(&json!({}))
                .send()
                .expect("shutdown failed")
                .json()
                .expect("bad shutdown response");
            println!("{}", serde_json::to_string_pretty(&v).unwrap());
        }
    }
}
