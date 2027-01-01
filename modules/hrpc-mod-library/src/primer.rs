//! Sandboxed First-Boot Priming Engine, Baseline .bkp Capture, and Normal Launch Verifier.

use crate::bundle;
use crate::catalog::{GameEntry, ReadinessChecklist, SavePathSpec};
use crate::profiles;
use crate::redirect;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::SystemTime;
use walkdir::WalkDir;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PrimingMode {
    #[default]
    EnvSandbox,
    LiveObserve,
    CleanRoom,
    Sandboxie,
}

impl PrimingMode {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "live" | "live_observe" | "observe" => Self::LiveObserve,
            "clean_room" | "clean" | "stash" => Self::CleanRoom,
            "sandboxie" | "sbie" => Self::Sandboxie,
            _ => Self::EnvSandbox,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StashRecord {
    pub game_id: String,
    pub original_path: PathBuf,
    pub stashed_path: PathBuf,
    pub created_at_utc: String,
}

fn prime_stash_journal_path(vault: &Path) -> PathBuf {
    vault.join("prime_stash_journal.json")
}

fn load_stash_journal(vault: &Path) -> Vec<StashRecord> {
    fs::read_to_string(prime_stash_journal_path(vault))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_stash_journal(vault: &Path, recs: &[StashRecord]) -> Result<(), String> {
    fs::create_dir_all(vault).map_err(|e| format!("mkdir {}: {e}", vault.display()))?;
    let path = prime_stash_journal_path(vault);
    let tmp = path.with_extension("json.tmp");
    let raw = serde_json::to_string_pretty(recs)
        .map_err(|e| format!("serialize prime_stash_journal.json: {e}"))?;
    fs::write(&tmp, raw.as_bytes()).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, &path).map_err(|e| format!("commit {}: {e}", path.display()))?;
    Ok(())
}

pub fn stash_existing_save_dir(
    vault: &Path,
    game_id: &str,
    original_dir: &Path,
) -> Result<StashRecord, String> {
    if redirect::is_protected_shared_root(original_dir) {
        return Err(format!(
            "refusing to stash protected shared root '{}'",
            original_dir.display()
        ));
    }
    if !original_dir.is_dir() {
        return Err(format!(
            "save directory '{}' does not exist",
            original_dir.display()
        ));
    }
    let parent = original_dir
        .parent()
        .ok_or_else(|| format!("cannot determine parent of '{}'", original_dir.display()))?;
    let fname = original_dir
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("invalid save folder name '{}'", original_dir.display()))?;
    let ts = chrono::Utc::now().timestamp();
    let stashed_path = parent.join(format!("{fname}.__hrpc_prime_stash_{ts}"));
    if stashed_path.exists() {
        return Err(format!(
            "stash path '{}' already exists",
            stashed_path.display()
        ));
    }
    fs::rename(original_dir, &stashed_path).map_err(|e| {
        format!(
            "failed to stash '{}' -> '{}': {e}",
            original_dir.display(),
            stashed_path.display()
        )
    })?;
    let rec = StashRecord {
        game_id: game_id.to_string(),
        original_path: original_dir.to_path_buf(),
        stashed_path,
        created_at_utc: chrono::Utc::now().to_rfc3339(),
    };
    let mut journal = load_stash_journal(vault);
    journal.push(rec.clone());
    save_stash_journal(vault, &journal)?;
    Ok(rec)
}

pub fn restore_stashed_save_dir(vault: &Path, rec: &StashRecord) -> Result<(), String> {
    if rec.stashed_path.exists() {
        if rec.original_path.exists() {
            fs::remove_dir_all(&rec.original_path).map_err(|e| {
                format!(
                    "remove temporary clean-boot dir '{}': {e}",
                    rec.original_path.display()
                )
            })?;
        }
        fs::rename(&rec.stashed_path, &rec.original_path).map_err(|e| {
            format!(
                "restore stashed save '{}' -> '{}': {e}",
                rec.stashed_path.display(),
                rec.original_path.display()
            )
        })?;
    }
    let mut journal = load_stash_journal(vault);
    journal.retain(|r| r.stashed_path != rec.stashed_path);
    save_stash_journal(vault, &journal)?;
    Ok(())
}

pub fn recover_orphaned_stashes(vault: &Path) -> usize {
    let journal = load_stash_journal(vault);
    if journal.is_empty() {
        return 0;
    }
    let mut recovered = 0usize;
    let mut remaining = Vec::new();
    for rec in journal {
        if rec.stashed_path.exists() {
            if rec.original_path.exists() {
                let _ = fs::remove_dir_all(&rec.original_path);
            }
            if fs::rename(&rec.stashed_path, &rec.original_path).is_ok() {
                recovered += 1;
            } else {
                remaining.push(rec);
            }
        }
    }
    let _ = save_stash_journal(vault, &remaining);
    recovered
}

pub fn detect_sandboxie_start_exe() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        for p in [
            r"C:\Program Files\Sandboxie-Plus\Start.exe",
            r"C:\Program Files\Sandboxie\Start.exe",
        ] {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return Some(pb);
            }
        }
        None
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrimingCandidate {
    pub path: String,
    pub portable_template: String,
    pub kind: String, // "save" | "config"
    pub file_count: usize,
    pub total_bytes: u64,
    pub sample_files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaselineFileSig {
    pub rel_path: String,
    pub size_bytes: u64,
    pub blake3: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FirstBootBaseline {
    pub game_id: String,
    pub captured_at_utc: String,
    pub priming_mode: PrimingMode,
    pub save_template: String,
    pub config_templates: Vec<String>,
    pub files: Vec<BaselineFileSig>,
    pub total_bytes: u64,
    pub non_zero_entropy_bytes: u64,
    pub bkp_archive_path: String,
    pub bkp_blake3: String,
}

pub struct PrimingSession {
    pub game_id: String,
    pub mode: PrimingMode,
    pub sandbox_dir: Option<PathBuf>,
    pub game_dir: Option<PathBuf>,
    pub watch_roots: Vec<PathBuf>,
    pub before: BTreeMap<PathBuf, (u64, u64)>,
    pub child: Option<Child>,
    pub pid: Option<u32>,
    pub started_at_utc: String,
    pub stashed_save: Option<StashRecord>,
    pub expected_save_dir: Option<PathBuf>,
}

pub fn is_noise_path(path: &Path) -> bool {
    let low = path.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    let noisy_segments = [
        "/dxcache/",
        "/nv_cache/",
        "/glcache/",
        "/d3dscache/",
        "/shadercache/",
        "/shader_cache/",
        "/computecache/",
        "/crashdumps/",
        "/crashreportclient/",
        "/temp/",
        "/microsoft/windows/",
        "/microsoft/speech/",
        "/microsoft/cryptneturlcache/",
        "/google/chrome/",
        "/nvidia/",
        "/amd/dxcache/",
        "/intel/shadercache/",
    ];
    if noisy_segments.iter().any(|s| low.contains(s)) {
        return true;
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    name.ends_with(".tmp")
        || name.ends_with(".log")
        || name.ends_with(".dmp")
        || name.ends_with(".lock")
}

pub fn is_config_filename(name: &str) -> bool {
    let low = name.trim().to_ascii_lowercase();
    low.ends_with(".ini")
        || low.ends_with(".cfg")
        || low.contains("settings")
        || low.contains("graphics")
        || low.contains("video")
        || low.contains("config")
        || low.starts_with("options.")
}

pub fn default_watch_roots(game_dir: Option<&Path>, extra_roots: &[String]) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(gd) = game_dir {
        roots.push(gd.to_path_buf());
    }
    roots.push(redirect::local_appdata_dir());
    roots.push(redirect::user_home_dir().join("AppData").join("LocalLow"));
    roots.push(redirect::appdata_dir());
    roots.push(redirect::documents_dir());
    roots.push(redirect::saved_games_dir());
    roots.push(redirect::public_documents_dir());
    for extra in extra_roots {
        let p = PathBuf::from(extra.trim());
        if !extra.trim().is_empty() && !roots.contains(&p) {
            roots.push(p);
        }
    }
    roots
}

fn modified_epoch_nanos(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn collect_snapshot(roots: &[PathBuf], max_depth: usize) -> BTreeMap<PathBuf, (u64, u64)> {
    let mut snap = BTreeMap::new();
    for root in roots {
        if !root.is_dir() {
            continue;
        }
        for entry in WalkDir::new(root)
            .max_depth(max_depth)
            .follow_links(false)
            .into_iter()
            .flatten()
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let p = entry.path();
            if is_noise_path(p) {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                snap.insert(p.to_path_buf(), (meta.len(), modified_epoch_nanos(&meta)));
            }
        }
    }
    snap
}

pub fn candidate_portable_template(
    dir: &Path,
    game_dir: Option<&Path>,
    sandbox_dir: Option<&Path>,
) -> String {
    if let Some(sb) = sandbox_dir
        && dir.starts_with(sb)
    {
        let mappings: [(&str, PathBuf); 7] = [
            ("{LOCALAPPDATA}", sb.join("AppData").join("Local")),
            ("{APPDATA}", sb.join("AppData").join("Roaming")),
            ("{USERPROFILE}/AppData/LocalLow", sb.join("AppData").join("LocalLow")),
            ("{DOCUMENTS}", sb.join("Documents")),
            ("{SAVED_GAMES}", sb.join("Saved Games")),
            ("{PUBLIC_DOCUMENTS}", sb.join("Public").join("Documents")),
            ("{PROGRAMDATA}", sb.join("ProgramData")),
        ];
        for (tok, base) in mappings {
            if let Ok(rel) = dir.strip_prefix(&base) {
                let rel_s = rel.to_string_lossy().replace('\\', "/");
                let rel_clean = rel_s.trim_matches('/');
                return if rel_clean.is_empty() {
                    tok.to_string()
                } else {
                    format!("{tok}/{rel_clean}")
                };
            }
        }
    }
    redirect::to_portable_template(dir, game_dir)
}

pub fn diff_snapshots(
    before: &BTreeMap<PathBuf, (u64, u64)>,
    after: &BTreeMap<PathBuf, (u64, u64)>,
    game_dir: Option<&Path>,
) -> Vec<PrimingCandidate> {
    diff_snapshots_with_sandbox(before, after, game_dir, None)
}

pub fn diff_snapshots_with_sandbox(
    before: &BTreeMap<PathBuf, (u64, u64)>,
    after: &BTreeMap<PathBuf, (u64, u64)>,
    game_dir: Option<&Path>,
    sandbox_dir: Option<&Path>,
) -> Vec<PrimingCandidate> {
    let mut by_dir: BTreeMap<PathBuf, Vec<(PathBuf, u64)>> = BTreeMap::new();
    for (path, &(size, mtime)) in after {
        let changed = match before.get(path) {
            None => true,
            Some(&(prev_sz, prev_mt)) => prev_sz != size || prev_mt != mtime,
        };
        if !changed || size == 0 {
            continue;
        }
        if let Some(parent) = path.parent() {
            if redirect::is_protected_shared_root(parent) {
                continue;
            }
            by_dir
                .entry(parent.to_path_buf())
                .or_default()
                .push((path.clone(), size));
        }
    }

    let mut out = Vec::new();
    for (dir, files) in by_dir {
        let total_bytes: u64 = files.iter().map(|(_, s)| *s).sum();
        let cfg_count = files
            .iter()
            .filter(|(p, _)| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(is_config_filename)
            })
            .count();
        let kind = if cfg_count == files.len() {
            "config"
        } else {
            "save"
        }
        .to_string();
        let sample_files: Vec<String> = files
            .iter()
            .take(5)
            .filter_map(|(p, _)| p.file_name().and_then(|n| n.to_str()).map(str::to_string))
            .collect();
        out.push(PrimingCandidate {
            path: dir.to_string_lossy().replace('\\', "/"),
            portable_template: candidate_portable_template(&dir, game_dir, sandbox_dir),
            kind,
            file_count: files.len(),
            total_bytes,
            sample_files,
        });
    }

    // Prefer "save" candidates over "config"-only candidates, then larger/more files.
    out.sort_by(|a, b| {
        let a_score = (a.kind == "save") as u8;
        let b_score = (b.kind == "save") as u8;
        b_score
            .cmp(&a_score)
            .then_with(|| b.file_count.cmp(&a.file_count))
            .then_with(|| b.total_bytes.cmp(&a.total_bytes))
    });
    out
}

pub fn start_priming_session(
    vault: &Path,
    game: &GameEntry,
    mode: PrimingMode,
    extra_watch_roots: &[String],
    target_save_override: Option<&str>,
) -> Result<PrimingSession, String> {
    let exe = game
        .executable_path
        .as_deref()
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .ok_or_else(|| {
            format!(
                "game '{}' has no local executable_path on disk; cannot launch sandbox primer",
                game.title
            )
        })?;

    let game_dir = game
        .install_dir
        .as_deref()
        .map(PathBuf::from)
        .or_else(|| exe.parent().map(Path::to_path_buf));

    let mut sandbox_dir = None;
    let mut stashed_save: Option<StashRecord> = None;
    let mut expected_save_dir: Option<PathBuf> = None;
    let mut watch_roots = default_watch_roots(game_dir.as_deref(), extra_watch_roots);

    let mut cmd = if mode == PrimingMode::Sandboxie {
        let sbie = detect_sandboxie_start_exe().ok_or_else(|| {
            "Sandboxie-Plus (Start.exe) not found. Use Clean-Boot Prime for zero-dependency save isolation."
                .to_string()
        })?;
        let mut c = Command::new(sbie);
        c.arg("/box:HRPC_Prime").arg(&exe);
        if !game.command_line.trim().is_empty() {
            c.args(game.command_line.split_whitespace());
        }
        #[cfg(target_os = "windows")]
        if let Ok(uname) = std::env::var("USERNAME") {
            let sbie_drive = PathBuf::from(format!(r"C:\Sandbox\{uname}\HRPC_Prime\drive"));
            if sbie_drive.is_dir() && !watch_roots.contains(&sbie_drive) {
                watch_roots.insert(0, sbie_drive);
            }
        }
        c
    } else {
        let mut c = Command::new(&exe);
        if !game.command_line.trim().is_empty() {
            c.args(game.command_line.split_whitespace());
        }
        c
    };
    if let Some(ref gd) = game_dir
        && gd.is_dir()
    {
        cmd.current_dir(gd);
    }

    if mode == PrimingMode::EnvSandbox || mode == PrimingMode::CleanRoom {
        let ts = chrono::Utc::now().timestamp();
        let sb = vault.join("sandbox").join(format!("{}_{}", game.id, ts));
        let sb_local = sb.join("AppData").join("Local");
        let sb_locallow = sb.join("AppData").join("LocalLow");
        let sb_roaming = sb.join("AppData").join("Roaming");
        let sb_docs = sb.join("Documents");
        let sb_saved = sb.join("Saved Games");
        let sb_pub_docs = sb.join("Public").join("Documents");
        let sb_prog_data = sb.join("ProgramData");
        let sb_temp = sb.join("Temp");
        for d in [
            &sb_local,
            &sb_locallow,
            &sb_roaming,
            &sb_docs,
            &sb_saved,
            &sb_pub_docs,
            &sb_prog_data,
            &sb_temp,
        ] {
            fs::create_dir_all(d).map_err(|e| format!("create sandbox dir: {e}"))?;
        }
        cmd.env("USERPROFILE", &sb)
            .env("HOME", &sb)
            .env("LOCALAPPDATA", &sb_local)
            .env("APPDATA", &sb_roaming)
            .env("PUBLIC", sb.join("Public"))
            .env("ProgramData", &sb_prog_data)
            .env("XDG_DATA_HOME", &sb_local)
            .env("XDG_CONFIG_HOME", &sb_roaming)
            .env("TEMP", &sb_temp)
            .env("TMP", &sb_temp);
        watch_roots.insert(0, sb.clone());
        sandbox_dir = Some(sb);
    }

    if mode == PrimingMode::CleanRoom {
        let tpl_raw = target_save_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                game.save_spec.as_ref().and_then(|s| {
                    s.windows_override
                        .as_deref()
                        .or(Some(s.canonical_template.as_str()))
                        .map(str::trim)
                        .filter(|x| !x.is_empty())
                        .map(str::to_string)
                })
            })
            .ok_or_else(|| {
                "Clean-Boot Prime needs a known save path first — run Live Observe once (or set Save Path Template), then click Clean-Boot Prime to hide the existing save and capture a fresh baseline."
                    .to_string()
            })?;
        let target_dir = redirect::expand_portable_template(&tpl_raw, game_dir.as_deref(), None)?;
        if target_dir.is_dir() {
            stashed_save = Some(stash_existing_save_dir(vault, &game.id, &target_dir)?);
        }
        if let Some(parent) = target_dir.parent() {
            let p = parent.to_path_buf();
            if p.is_dir() && !watch_roots.contains(&p) {
                watch_roots.insert(0, p);
            }
        }
        expected_save_dir = Some(target_dir);
    }

    let before = collect_snapshot(&watch_roots, 5);
    let child = match cmd.spawn() {
        Ok(ch) => ch,
        Err(e) => {
            if let Some(ref rec) = stashed_save {
                let _ = restore_stashed_save_dir(vault, rec);
            }
            return Err(format!("launch '{}' for priming: {e}", exe.display()));
        }
    };
    let pid = Some(child.id());

    Ok(PrimingSession {
        game_id: game.id.clone(),
        mode,
        sandbox_dir,
        game_dir,
        watch_roots,
        before,
        child: Some(child),
        pid,
        started_at_utc: chrono::Utc::now().to_rfc3339(),
        stashed_save,
        expected_save_dir,
    })
}

pub fn session_live_preview(sess: &mut PrimingSession) -> Value {
    let mut running = false;
    let mut exit_code: Option<i32> = None;
    if let Some(ref mut child) = sess.child {
        match child.try_wait() {
            Ok(Some(st)) => {
                running = false;
                exit_code = st.code();
            }
            Ok(None) => running = true,
            Err(_) => running = false,
        }
    }
    let after = collect_snapshot(&sess.watch_roots, 5);
    let candidates = diff_snapshots_with_sandbox(
        &sess.before,
        &after,
        sess.game_dir.as_deref(),
        sess.sandbox_dir.as_deref(),
    );
    json!({
        "ok": true,
        "game_id": sess.game_id,
        "mode": sess.mode,
        "pid": sess.pid,
        "running": running,
        "exit_code": exit_code,
        "sandbox_dir": sess.sandbox_dir,
        "stashed_save": sess.stashed_save,
        "expected_save_dir": sess.expected_save_dir,
        "started_at_utc": sess.started_at_utc,
        "candidates": candidates,
    })
}

pub fn finish_priming_session(
    vault: &Path,
    sess: &mut PrimingSession,
    game: &mut GameEntry,
    selected_save_path: Option<&str>,
    config_excludes: Vec<String>,
    force_capture: bool,
    relearn: bool,
) -> Result<Value, String> {
    if let Some(ref mut child) = sess.child
        && matches!(child.try_wait(), Ok(None))
        && !force_capture
    {
        return Err(
            "game process is still running; exit the game cleanly first (or pass force_capture=true)"
                .into(),
        );
    }

    let after = collect_snapshot(&sess.watch_roots, 5);
    let candidates = diff_snapshots_with_sandbox(
        &sess.before,
        &after,
        sess.game_dir.as_deref(),
        sess.sandbox_dir.as_deref(),
    );

    let chosen_dir: PathBuf = if let Some(sel) = selected_save_path.map(str::trim).filter(|s| !s.is_empty()) {
        PathBuf::from(sel)
    } else if let Some(ref exp) = sess.expected_save_dir
        && exp.is_dir()
        && WalkDir::new(exp)
            .into_iter()
            .flatten()
            .any(|e| e.file_type().is_file())
    {
        exp.clone()
    } else if let Some(best) = candidates.iter().find(|c| c.kind == "save").or_else(|| candidates.first()) {
        PathBuf::from(&best.path)
    } else {
        return Err(
            "no new save directory detected; try LiveObserve mode or specify selected_save_path manually"
                .into(),
        );
    };

    if redirect::is_protected_shared_root(&chosen_dir) {
        return Err(format!(
            "refusing protected shared root '{}'",
            chosen_dir.display()
        ));
    }
    if !chosen_dir.is_dir() {
        return Err(format!(
            "selected save directory '{}' does not exist",
            chosen_dir.display()
        ));
    }

    let baseline_dir = profiles::vault_baseline_dir(vault, &game.id);
    let bkp_path = baseline_dir.join("baseline.bkp");
    if bkp_path.is_file() && !relearn {
        return Err(format!(
            "immutable baseline '{}' already exists (pass relearn=true to overwrite)",
            bkp_path.display()
        ));
    }

    let mut excludes = bundle::default_shader_excludes();
    for g in &config_excludes {
        if !g.trim().is_empty() && !excludes.contains(g) {
            excludes.push(g.clone());
        }
    }

    let summary = bundle::pack_directory(&chosen_dir, &game.id, "baseline", &excludes, &bkp_path)?;
    let header = bundle::verify_bundle(&bkp_path, Some(&summary.archive_blake3))?;

    let save_template =
        candidate_portable_template(&chosen_dir, sess.game_dir.as_deref(), sess.sandbox_dir.as_deref());

    let config_templates: Vec<String> = candidates
        .iter()
        .filter(|c| c.kind == "config")
        .map(|c| c.portable_template.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let baseline = FirstBootBaseline {
        game_id: game.id.clone(),
        captured_at_utc: chrono::Utc::now().to_rfc3339(),
        priming_mode: sess.mode,
        save_template: save_template.clone(),
        config_templates,
        files: header
            .files
            .iter()
            .map(|f| BaselineFileSig {
                rel_path: f.rel_path.clone(),
                size_bytes: f.size_bytes,
                blake3: f.blake3.clone(),
            })
            .collect(),
        total_bytes: header.total_uncompressed_bytes,
        non_zero_entropy_bytes: header.non_zero_entropy_bytes,
        bkp_archive_path: bkp_path.to_string_lossy().to_string(),
        bkp_blake3: summary.archive_blake3.clone(),
    };

    let b_json_path = baseline_dir.join("baseline.json");
    fs::write(
        &b_json_path,
        serde_json::to_string_pretty(&baseline)
            .unwrap_or_default()
            .as_bytes(),
    )
    .map_err(|e| format!("write {}: {e}", b_json_path.display()))?;

    // Clean up temporary sandbox dir after packing the immutable baseline.
    if let Some(ref sb) = sess.sandbox_dir {
        let _ = fs::remove_dir_all(sb);
    }

    // Restore any real existing save dir stashed during CleanRoom priming.
    let mut restored_real_save = false;
    if let Some(rec) = sess.stashed_save.take() {
        restore_stashed_save_dir(vault, &rec)?;
        restored_real_save = true;
    }

    game.save_spec = Some(SavePathSpec {
        canonical_template: save_template,
        windows_override: None,
        linux_proton_override: None,
        linux_native_override: None,
        proton_appid: game.metadata.steam_app_id.clone(),
        link_mode: "auto".into(),
        config_exclude_globs: config_excludes,
        hand_selected: selected_save_path.is_some(),
    });
    game.baseline_blake3 = Some(summary.archive_blake3.clone());
    game.checklist = ReadinessChecklist {
        primed: true,
        save_located: true,
        compressed_archived: true,
        ..game.checklist.clone()
    };
    game.readiness = game.checklist.compute_stage();
    game.updated_at_utc = chrono::Utc::now().to_rfc3339();

    Ok(json!({
        "ok": true,
        "baseline": baseline,
        "readiness": game.readiness,
        "candidates": candidates,
        "restored_real_save": restored_real_save,
    }))
}
