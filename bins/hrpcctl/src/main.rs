//! Lightweight CLI control plane for HRPC (`hrpc-edge`, `hrpcd`, modules, peers, and A/B deploys).

use clap::{Parser, Subcommand};
use hrpc_mod_update::{
    generate_ed25519_keypair_hex, hash_file_blake3, sign_manifest_bytes, ReleaseArtifact,
    SignedReleaseManifest,
};
use hrpc_proto::{
    DeployRequest, DeployResponse, EdgeStatus, ModuleStatus, PeerInfo, PROTOCOL_VERSION,
};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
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
    /// Manage fleet version gossip, quorum updates, and quarantine
    Update {
        #[command(subcommand)]
        action: UpdateCmd,
    },
    /// Check OEM firmware, component driver & framework updates (read-only advisor)
    Oem {
        #[command(subcommand)]
        action: OemCmd,
    },
    /// Generate a new Ed25519 signing keypair for signed GitHub Releases
    ReleaseKeygen,
    /// Hash artifacts and write a signed `hrpc-release-manifest.json` + `.sig`
    ReleaseSign {
        #[arg(long)]
        key_env: Option<String>,
        #[arg(long)]
        key_file: Option<String>,
        #[arg(long)]
        tag: String,
        #[arg(long)]
        sha: String,
        #[arg(long)]
        base_url: String,
        #[arg(long, default_value = ".")]
        out_dir: String,
        /// Artifact specs in `<target>:<path>` format
        artifacts: Vec<String>,
    },
    /// Gracefully shut down hrpc-edge and both daemon slots
    Shutdown,
}

#[derive(Subcommand)]
enum UpdateCmd {
    /// Show update status, build identity, interlocks, and peer consensus
    Status {
        #[arg(long, default_value = "local")]
        target: String,
    },
    /// Fetch remote/release status and re-evaluate quorum
    Check {
        #[arg(long, default_value = "local")]
        target: String,
        #[arg(long, default_value_t = false)]
        no_fetch: bool,
    },
    /// Set update mode (notify | canary | quorum_auto)
    Mode {
        mode: String,
        #[arg(long, default_value = "local")]
        target: String,
    },
    /// Stage and hot-swap hrpcd via hrpc-edge
    Apply {
        #[arg(long, default_value = "local")]
        target: String,
        #[arg(long, default_value_t = true)]
        force: bool,
    },
    /// Mark running (or specified) SHA as verified for peer quorum
    Verify {
        #[arg(long)]
        sha: Option<String>,
        #[arg(long, default_value = "local")]
        target: String,
    },
    /// Clear quarantined SHAs (all or a specific SHA)
    ClearQuarantine {
        #[arg(long)]
        sha: Option<String>,
        #[arg(long, default_value = "local")]
        target: String,
    },
}

#[derive(Subcommand)]
enum OemCmd {
    /// Show cached OEM firmware, driver & framework update status
    Status {
        #[arg(long, default_value = "local")]
        target: String,
    },
    /// Trigger a lightweight check against matching OEM/driver endpoints
    Check {
        #[arg(long, default_value = "local")]
        target: String,
    },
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
                let upd_str = p
                    .update
                    .as_ref()
                    .map(|u| format!(" sha={} state={}", u.git_sha, u.state))
                    .unwrap_or_default();
                println!(
                    "  [{}] {} ({}) {}:{} rtt={:?}ms{upd_str} caps={:?}",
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
                deploy_sha: None,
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
        Cmd::Update { action } => {
            let (target, method, params) = match action {
                UpdateCmd::Status { target } => (target, "update.status", json!({})),
                UpdateCmd::Check { target, no_fetch } => {
                    (target, "update.check", json!({ "fetch": !no_fetch }))
                }
                UpdateCmd::Mode { mode, target } => {
                    (target, "update.set_mode", json!({ "mode": mode }))
                }
                UpdateCmd::Apply { target, force } => {
                    (target, "update.apply", json!({ "force": force }))
                }
                UpdateCmd::Verify { sha, target } => {
                    let p = match sha {
                        Some(s) => json!({ "sha": s }),
                        None => json!({}),
                    };
                    (target, "update.verify_now", p)
                }
                UpdateCmd::ClearQuarantine { sha, target } => {
                    let p = match sha {
                        Some(s) => json!({ "sha": s }),
                        None => json!({}),
                    };
                    (target, "update.clear_quarantine", p)
                }
            };
            let v: Value = client
                .post(format!("{base}/hrpc/v1/call"))
                .json(&json!({ "target": target, "method": method, "params": params }))
                .send()
                .expect("update rpc failed")
                .json()
                .expect("bad rpc response");
            println!("{}", serde_json::to_string_pretty(&v).unwrap());
            if !v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false) {
                std::process::exit(1);
            }
        }
        Cmd::Oem { action } => {
            let (target, method, params) = match action {
                OemCmd::Status { target } => (target, "oem_updates.status", json!({})),
                OemCmd::Check { target } => (target, "oem_updates.check", json!({ "force": true })),
            };
            let v: Value = client
                .post(format!("{base}/hrpc/v1/call"))
                .json(&json!({ "target": target, "method": method, "params": params }))
                .send()
                .expect("oem rpc failed")
                .json()
                .expect("bad rpc response");
            if !v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false) {
                println!("{}", serde_json::to_string_pretty(&v).unwrap());
                std::process::exit(1);
            }
            if method == "oem_updates.status"
                && let Some(data) = v.get("data")
            {
                let plat = data.get("platform");
                let vendor = plat.and_then(|p| p.get("vendor")).and_then(|x| x.as_str()).unwrap_or("—");
                let model = plat.and_then(|p| p.get("model")).and_then(|x| x.as_str()).unwrap_or("—");
                let bios = plat.and_then(|p| p.get("bios_version")).and_then(|x| x.as_str()).unwrap_or("—");
                let pending = data.get("pending_count").and_then(|x| x.as_u64()).unwrap_or(0);
                let loading = data.get("loading").and_then(|x| x.as_bool()).unwrap_or(false);
                println!("OEM Advisor: {vendor} {model} (BIOS {bios}) | pending={pending} | loading={loading}");
                if let Some(provs) = data.get("providers").and_then(|x| x.as_array()) {
                    for p in provs {
                        let lbl = p.get("label").and_then(|x| x.as_str()).unwrap_or("?");
                        let st = p.get("status").and_then(|x| x.as_str()).unwrap_or("?");
                        let upd = p.get("update_count").and_then(|x| x.as_u64()).unwrap_or(0);
                        let chk = p.get("checked_count").and_then(|x| x.as_u64()).unwrap_or(0);
                        let note = p.get("note").and_then(|x| x.as_str()).unwrap_or("");
                        println!("  [{st}] {lbl}: {upd} update(s) / {chk} checked {}", if note.is_empty() { String::new() } else { format!("({note})") });
                    }
                }
                if let Some(items) = data.get("items").and_then(|x| x.as_array()) {
                    for it in items {
                        let st = it.get("status").and_then(|x| x.as_str()).unwrap_or("?");
                        if st == "update_available" || st == "advisory" {
                            let cat = it.get("category").and_then(|x| x.as_str()).unwrap_or("?");
                            let title = it.get("title").and_then(|x| x.as_str()).unwrap_or("?");
                            let iv = it.get("installed_version").and_then(|x| x.as_str()).unwrap_or("—");
                            let av = it.get("available_version").and_then(|x| x.as_str()).unwrap_or("—");
                            let dl = it.get("download_url").and_then(|x| x.as_str()).unwrap_or("");
                            println!("  * [{cat}] {title}: {iv} -> {av} {dl}");
                        }
                    }
                }
                if let Some(err) = data.get("last_error").and_then(|x| x.as_str()) {
                    println!("  last_error: {err}");
                }
            } else {
                println!("{}", serde_json::to_string_pretty(&v).unwrap());
            }
        }
        Cmd::ReleaseKeygen => {
            let (priv_hex, pub_hex) =
                generate_ed25519_keypair_hex().expect("failed to generate Ed25519 keypair");
            println!("HRPC_RELEASE_SIGNING_KEY (store in GitHub Actions secret — keep private!):");
            println!("{priv_hex}");
            println!();
            println!("release_public_key_hex (paste into [modules.update] in hrpc.toml):");
            println!("{pub_hex}");
        }
        Cmd::ReleaseSign {
            key_env,
            key_file,
            tag,
            sha,
            base_url,
            out_dir,
            artifacts,
        } => {
            let key_hex = if let Some(env_name) = key_env {
                std::env::var(&env_name)
                    .unwrap_or_else(|_| panic!("env var '{env_name}' not set"))
            } else if let Some(kf) = key_file {
                fs::read_to_string(&kf).expect("read key file")
            } else {
                eprintln!("provide --key-env <ENV> or --key-file <PATH>");
                std::process::exit(2);
            };
            let base_clean = base_url.trim_end_matches('/');
            let mut entries = Vec::new();
            for spec in artifacts {
                let Some((target, path_str)) = spec.split_once(':') else {
                    eprintln!("invalid artifact spec '{spec}' (expected <target>:<path>)");
                    std::process::exit(2);
                };
                let path = PathBuf::from(path_str);
                let size_bytes = fs::metadata(&path)
                    .unwrap_or_else(|e| panic!("stat {}: {e}", path.display()))
                    .len();
                let blake3 = hash_file_blake3(&path).expect("hash artifact");
                let filename = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("hrpcd")
                    .to_string();
                entries.push(ReleaseArtifact {
                    target: target.to_string(),
                    binary: filename.clone(),
                    url: format!("{base_clean}/{filename}"),
                    blake3,
                    size_bytes,
                });
            }
            let manifest = SignedReleaseManifest {
                schema_version: 1,
                tag,
                git_sha: sha,
                created_at_utc: chrono::Utc::now().to_rfc3339(),
                min_protocol_version: PROTOCOL_VERSION,
                artifacts: entries,
            };
            let bytes =
                serde_json::to_vec_pretty(&manifest).expect("serialize release manifest");
            let sig_hex = sign_manifest_bytes(&bytes, &key_hex).expect("sign release manifest");
            let out = PathBuf::from(&out_dir);
            fs::create_dir_all(&out).expect("create out dir");
            let m_path = out.join("hrpc-release-manifest.json");
            let s_path = out.join("hrpc-release-manifest.json.sig");
            fs::write(&m_path, &bytes).expect("write manifest");
            fs::write(&s_path, &sig_hex).expect("write signature");
            println!("Wrote {} and {}", m_path.display(), s_path.display());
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
