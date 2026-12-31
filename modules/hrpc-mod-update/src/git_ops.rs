//! Git repository inspection, signed release staging, and `hrpc-edge` slot deployment.

use crate::types::SignedReleaseManifest;
use crate::verify::{verify_file_blake3, verify_manifest_signature};
use hrpc_proto::{DeployRequest, DeployResponse};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Default)]
pub struct GitRepoStatus {
    pub head_sha: String,
    pub remote_sha: Option<String>,
    pub commits_behind: Option<u32>,
    pub dirty_tree: bool,
}

fn git_cmd(repo_dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(repo_dir)
        .env("GIT_TERMINAL_PROMPT", "0");
    hrpc_hal::hide_console_command(&mut cmd);
    cmd
}

/// Attempts to locate an HRPC git checkout for source inspection / git-source updates.
pub fn detect_repo_dir(configured: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = configured
        && p.join(".git").exists()
    {
        return Some(p.to_path_buf());
    }
    let mut roots = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        roots.push(dir.to_path_buf());
    }
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd);
    }
    for root in roots {
        for anc in root.ancestors() {
            if anc.join(".git").exists() && anc.join("Cargo.toml").exists() {
                return Some(anc.to_path_buf());
            }
        }
    }
    None
}

/// Returns `true` when `ancestor_sha` is an ancestor of (or identical to) `descendant_sha`.
pub fn is_ancestor(repo_dir: &Path, ancestor_sha: &str, descendant_sha: &str) -> bool {
    let anc = ancestor_sha.trim();
    let desc = descendant_sha.trim();
    if anc.is_empty()
        || desc.is_empty()
        || anc.eq_ignore_ascii_case("unknown")
        || desc.eq_ignore_ascii_case("unknown")
    {
        return false;
    }
    git_cmd(repo_dir)
        .args(["merge-base", "--is-ancestor", anc, desc])
        .status()
        .is_ok_and(|s| s.success())
}

pub fn inspect_git_repo(
    repo_dir: &Path,
    remote: &str,
    branch: &str,
    fetch: bool,
) -> Result<GitRepoStatus, String> {
    let status_out = git_cmd(repo_dir)
        .args(["status", "--porcelain"])
        .output()
        .map_err(|e| format!("git status failed: {e}"))?;
    if !status_out.status.success() {
        return Err(format!(
            "git status returned {}",
            String::from_utf8_lossy(&status_out.stderr).trim()
        ));
    }
    let dirty_tree = !String::from_utf8_lossy(&status_out.stdout).trim().is_empty();

    let head_out = git_cmd(repo_dir)
        .args(["rev-parse", "--short=7", "HEAD"])
        .output()
        .map_err(|e| format!("git rev-parse HEAD failed: {e}"))?;
    if !head_out.status.success() {
        return Err(format!(
            "git rev-parse HEAD returned {}",
            String::from_utf8_lossy(&head_out.stderr).trim()
        ));
    }
    let head_sha = String::from_utf8_lossy(&head_out.stdout).trim().to_string();

    if fetch {
        let fetch_out = git_cmd(repo_dir)
            .args(["fetch", "--no-tags", "--quiet", remote, branch])
            .output()
            .map_err(|e| format!("git fetch failed: {e}"))?;
        if !fetch_out.status.success() {
            let err = String::from_utf8_lossy(&fetch_out.stderr).trim().to_string();
            return Err(format!("git fetch {remote}/{branch} failed: {err}"));
        }
    }

    let remote_ref = format!("{remote}/{branch}");
    let remote_sha = git_cmd(repo_dir)
        .args(["rev-parse", "--short=7", &remote_ref])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());

    let commits_behind = if remote_sha.is_some() {
        let range = format!("HEAD..{remote_ref}");
        git_cmd(repo_dir)
            .args(["rev-list", "--count", &range])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u32>().ok())
    } else {
        None
    };

    Ok(GitRepoStatus {
        head_sha,
        remote_sha,
        commits_behind,
        dirty_tree,
    })
}

pub fn fetch_verified_release_manifest(
    manifest_url: &str,
    pubkey_hex: &str,
    client: &reqwest::blocking::Client,
) -> Result<SignedReleaseManifest, String> {
    if pubkey_hex.trim().is_empty() {
        return Err("release_public_key_hex is not configured".to_string());
    }
    let resolved_url = resolve_github_latest_manifest_url(manifest_url, client)
        .unwrap_or_else(|| manifest_url.to_string());
    let manifest_bytes = client
        .get(&resolved_url)
        .send()
        .map_err(|e| format!("fetch manifest failed: {e}"))?
        .error_for_status()
        .map_err(|e| format!("manifest HTTP error: {e}"))?
        .bytes()
        .map_err(|e| format!("read manifest body failed: {e}"))?;

    let sig_url = format!("{resolved_url}.sig");
    let sig_text = client
        .get(&sig_url)
        .send()
        .map_err(|e| format!("fetch manifest signature failed: {e}"))?
        .error_for_status()
        .map_err(|e| format!("signature HTTP error: {e}"))?
        .text()
        .map_err(|e| format!("read signature body failed: {e}"))?;

    verify_manifest_signature(&manifest_bytes, &sig_text, pubkey_hex)
}

fn resolve_github_latest_manifest_url(
    manifest_url: &str,
    client: &reqwest::blocking::Client,
) -> Option<String> {
    let prefix = "https://github.com/";
    let marker = "/releases/latest/download/";
    let rest = manifest_url.strip_prefix(prefix)?;
    let (repo_path, file_name) = rest.split_once(marker)?;
    let api_url = format!("https://api.github.com/repos/{repo_path}/releases/latest");
    let resp = client
        .get(&api_url)
        .header("User-Agent", "hrpc-updater/0.1")
        .timeout(std::time::Duration::from_secs(5))
        .send()
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: serde_json::Value = resp.json().ok()?;
    let tag = body.get("tag_name").and_then(|v| v.as_str())?.trim();
    if tag.is_empty() {
        return None;
    }
    Some(format!("{prefix}{repo_path}/releases/download/{tag}/{file_name}"))
}

pub fn stage_from_signed_release(
    manifest: &SignedReleaseManifest,
    target: &str,
    staging_dir: &Path,
    client: &reqwest::blocking::Client,
) -> Result<PathBuf, String> {
    let artifact = manifest
        .artifacts
        .iter()
        .find(|a| a.target.eq_ignore_ascii_case(target))
        .ok_or_else(|| format!("no release artifact for target '{target}' in {}", manifest.tag))?;

    fs::create_dir_all(staging_dir).map_err(|e| format!("create staging dir: {e}"))?;
    let bin_name = if cfg!(target_os = "windows") {
        "hrpcd.exe"
    } else {
        "hrpcd"
    };
    let tmp_path = staging_dir.join(format!("{bin_name}.download"));
    let final_path = staging_dir.join(bin_name);

    let bytes = client
        .get(&artifact.url)
        .send()
        .map_err(|e| format!("download artifact failed: {e}"))?
        .error_for_status()
        .map_err(|e| format!("artifact HTTP error: {e}"))?
        .bytes()
        .map_err(|e| format!("read artifact body failed: {e}"))?;

    if artifact.size_bytes > 0 && bytes.len() as u64 != artifact.size_bytes {
        return Err(format!(
            "artifact size mismatch: expected {} bytes, got {}",
            artifact.size_bytes,
            bytes.len()
        ));
    }

    fs::write(&tmp_path, &bytes).map_err(|e| format!("write temp artifact: {e}"))?;
    if let Err(e) = verify_file_blake3(&tmp_path, &artifact.blake3) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(&tmp_path) {
            let mut perm = meta.permissions();
            perm.set_mode(0o755);
            let _ = fs::set_permissions(&tmp_path, perm);
        }
    }

    fs::rename(&tmp_path, &final_path).map_err(|e| format!("finalize staged binary: {e}"))?;
    Ok(final_path)
}

pub fn stage_from_git_source(
    repo_dir: &Path,
    remote: &str,
    branch: &str,
) -> Result<PathBuf, String> {
    let pre = inspect_git_repo(repo_dir, remote, branch, false)?;
    if pre.dirty_tree {
        return Err("refusing git pull: working tree has uncommitted changes".to_string());
    }

    let pull = git_cmd(repo_dir)
        .args(["pull", "--ff-only", remote, branch])
        .output()
        .map_err(|e| format!("git pull failed: {e}"))?;
    if !pull.status.success() {
        return Err(format!(
            "git pull --ff-only failed: {}",
            String::from_utf8_lossy(&pull.stderr).trim()
        ));
    }

    let mut build = Command::new("cargo");
    build
        .current_dir(repo_dir)
        .args(["build", "--release", "-p", "hrpcd"]);
    hrpc_hal::hide_console_command(&mut build);
    let build_out = build
        .output()
        .map_err(|e| format!("cargo build failed to start: {e}"))?;
    if !build_out.status.success() {
        let stderr = String::from_utf8_lossy(&build_out.stderr);
        let tail: Vec<&str> = stderr.lines().rev().take(8).collect();
        let tail_joined = tail.into_iter().rev().collect::<Vec<_>>().join(" | ");
        return Err(format!("cargo build --release -p hrpcd failed: {tail_joined}"));
    }

    let bin_name = if cfg!(target_os = "windows") {
        "hrpcd.exe"
    } else {
        "hrpcd"
    };
    let built = repo_dir.join("target").join("release").join(bin_name);
    if !built.is_file() {
        return Err(format!("built binary missing at {}", built.display()));
    }
    Ok(built)
}

pub fn deploy_via_edge(
    edge_url: &str,
    binary_path: &Path,
    sync_both: bool,
    deploy_sha: &str,
) -> Result<DeployResponse, String> {
    let abs = fs::canonicalize(binary_path)
        .unwrap_or_else(|_| binary_path.to_path_buf())
        .to_string_lossy()
        .into_owned();
    let clean = abs.strip_prefix(r"\\?\").unwrap_or(&abs).to_string();
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(90))
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let req = DeployRequest {
        binary_path: clean,
        sync_both,
        deploy_sha: Some(deploy_sha.to_string()),
    };
    let url = format!("{}/edge/v1/deploy", edge_url.trim_end_matches('/'));
    client
        .post(&url)
        .json(&req)
        .send()
        .map_err(|e| format!("edge deploy request failed: {e}"))?
        .json::<DeployResponse>()
        .map_err(|e| format!("invalid edge deploy response: {e}"))
}

/// Resolves the target directory where companion binaries (`hrpcctl`, `hrpc-ui-glass`, `hrpc-tray`)
/// are atomically installed on this node.
pub fn resolve_companion_bin_dir(cfg: &crate::types::UpdateConfig, repo_dir: Option<&Path>) -> PathBuf {
    if let Some(ref explicit) = cfg.bin_dir {
        return explicit.clone();
    }
    #[cfg(unix)]
    {
        if let Ok(home) = std::env::var("HOME")
            && !home.trim().is_empty()
        {
            return PathBuf::from(home).join(".local").join("bin");
        }
        hrpc_hal::data_dir().join("bin")
    }
    #[cfg(windows)]
    {
        if let Some(repo) = repo_dir {
            let rel = repo.join("target").join("release");
            if rel.is_dir() {
                return rel;
            }
        }
        hrpc_hal::data_dir().join("bin")
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = repo_dir;
        hrpc_hal::data_dir().join("bin")
    }
}

/// Installs `src` to `dest` atomically, handling running-binary replacement on both Unix
/// and Windows (rename running `.exe` to `.exe.old` before moving the new binary into place).
pub fn atomic_install_binary(src: &Path, dest: &Path) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create bin dir {}: {e}", parent.display()))?;
    }
    let tmp_name = format!(
        "{}.new",
        dest.file_name().and_then(|n| n.to_str()).unwrap_or("bin")
    );
    let tmp_path = dest.with_file_name(tmp_name);
    fs::copy(src, &tmp_path).map_err(|e| format!("copy temp binary: {e}"))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(&tmp_path) {
            let mut perm = meta.permissions();
            perm.set_mode(0o755);
            let _ = fs::set_permissions(&tmp_path, perm);
        }
        fs::rename(&tmp_path, dest).map_err(|e| {
            let _ = fs::remove_file(&tmp_path);
            format!("atomic rename to {}: {e}", dest.display())
        })?;
        return Ok(());
    }

    #[cfg(windows)]
    {
        if fs::rename(&tmp_path, dest).is_ok() {
            return Ok(());
        }
        // On Windows, a running .exe cannot be overwritten directly, but it can be renamed aside.
        let old_name = format!(
            "{}.old",
            dest.file_name().and_then(|n| n.to_str()).unwrap_or("bin.exe")
        );
        let old_path = dest.with_file_name(old_name);
        let _ = fs::remove_file(&old_path);
        if dest.exists() {
            fs::rename(dest, &old_path).map_err(|e| {
                let _ = fs::remove_file(&tmp_path);
                format!("rename running binary aside ({}): {e}", dest.display())
            })?;
        }
        if let Err(e) = fs::rename(&tmp_path, dest) {
            // Best-effort restore of previous binary if final move fails.
            let _ = fs::rename(&old_path, dest);
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("finalize binary at {}: {e}", dest.display()));
        }
        return Ok(());
    }

    #[cfg(not(any(unix, windows)))]
    {
        fs::rename(&tmp_path, dest).map_err(|e| {
            let _ = fs::remove_file(&tmp_path);
            format!("atomic rename to {}: {e}", dest.display())
        })
    }
}

/// Downloads, BLAKE3-verifies, and atomically installs all companion binaries matching `build_target`
/// from an already Ed25519-verified `SignedReleaseManifest`.
pub fn stage_and_install_companions(
    manifest: &SignedReleaseManifest,
    build_target: &str,
    staging_dir: &Path,
    bin_dir: &Path,
    client: &reqwest::blocking::Client,
) -> Vec<crate::types::CompanionInstallResult> {
    let mut results = Vec::new();
    let matching: Vec<_> = manifest
        .companions
        .iter()
        .filter(|c| c.target == build_target)
        .collect();
    if matching.is_empty() {
        return results;
    }
    if let Err(e) = fs::create_dir_all(staging_dir) {
        for c in matching {
            results.push(crate::types::CompanionInstallResult {
                name: c.name.clone(),
                path: bin_dir.join(&c.name).to_string_lossy().into_owned(),
                ok: false,
                message: format!("create staging dir: {e}"),
            });
        }
        return results;
    }

    let handles_results = std::thread::scope(|s| {
        let handles: Vec<_> = matching
            .into_iter()
            .map(|comp| {
                s.spawn(move || {
                    let local_name = if cfg!(target_os = "windows") && !comp.name.ends_with(".exe") {
                        format!("{}.exe", comp.name)
                    } else {
                        comp.name.clone()
                    };
                    let dest_path = bin_dir.join(&local_name);
                    let dl_path = staging_dir.join(format!("{local_name}.download"));

                    let res = (|| -> Result<String, String> {
                        let bytes = client
                            .get(&comp.url)
                            .send()
                            .map_err(|e| format!("download failed: {e}"))?
                            .error_for_status()
                            .map_err(|e| format!("HTTP error: {e}"))?
                            .bytes()
                            .map_err(|e| format!("read body failed: {e}"))?;
                        if comp.size_bytes > 0 && bytes.len() as u64 != comp.size_bytes {
                            return Err(format!(
                                "size mismatch: expected {}, got {}",
                                comp.size_bytes,
                                bytes.len()
                            ));
                        }
                        fs::write(&dl_path, &bytes)
                            .map_err(|e| format!("write staging file: {e}"))?;
                        if let Err(e) = verify_file_blake3(&dl_path, &comp.blake3) {
                            let _ = fs::remove_file(&dl_path);
                            return Err(e);
                        }
                        atomic_install_binary(&dl_path, &dest_path)?;
                        let _ = fs::remove_file(&dl_path);
                        Ok(format!("installed {} bytes", bytes.len()))
                    })();

                    match res {
                        Ok(msg) => crate::types::CompanionInstallResult {
                            name: comp.name.clone(),
                            path: dest_path.to_string_lossy().into_owned(),
                            ok: true,
                            message: msg,
                        },
                        Err(err) => {
                            let _ = fs::remove_file(&dl_path);
                            crate::types::CompanionInstallResult {
                                name: comp.name.clone(),
                                path: dest_path.to_string_lossy().into_owned(),
                                ok: false,
                                message: err,
                            }
                        }
                    }
                })
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|h| h.join().ok())
            .collect::<Vec<_>>()
    });
    results.extend(handles_results);
    results
}
