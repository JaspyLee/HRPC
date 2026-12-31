//! Singular Profile Backup Containers (`.hrpcpack.zip`) & USB Drive Carry-Pack Exporter.
//!
//! Uses a compact, zero-extra-dependency PKZIP reader/writer built on `flate2` (DEFLATE + CRC-32)
//! so containers open natively in Windows `Expand-Archive` / `ZipFile`, macOS Finder, Linux `unzip`,
//! and Python `zipfile`. Games and saves can ride together on a USB drive, unpack offline on a
//! friend's PC via the bundled applet, and configure internet/LAN multiplayer per game outside HRPC.

use crate::bundle;
use crate::catalog::{CatalogData, RuntimeKind};
use crate::portal;
use crate::profiles::{self, ProfileInfo};
use crate::spool::validate_id;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::{Compression, Crc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

pub const CONTAINER_MANIFEST_NAME: &str = "hrpc-profile-container.json";
pub const CARRY_MANIFEST_NAME: &str = "hrpc-carry-manifest.json";

#[derive(Debug, Clone)]
pub struct ZipEntryData {
    pub name: String,
    pub data: Vec<u8>,
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut c = Crc::new();
    c.update(bytes);
    c.sum()
}

/// Writes a standard PKZIP archive atomically via `.tmp` + rename.
/// Uses `method = 8` (DEFLATE) for non-empty files and `method = 0` (STORE) for empty files,
/// with UTF-8 flag (`0x0800`) and standard 32-bit CRC so Windows/macOS/Linux unpack natively.
pub fn write_zip(dest: &Path, entries: &[ZipEntryData]) -> Result<u64, String> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let tmp = dest.with_extension("zip.tmp");
    let mut out = File::create(&tmp).map_err(|e| format!("create {}: {e}", tmp.display()))?;
    let mut offset: u32 = 0;
    let mut cd: Vec<u8> = Vec::new();
    let mut written_count: u16 = 0;

    for e in entries {
        let clean_name = e.name.replace('\\', "/");
        let name_bytes = clean_name.as_bytes();
        let name_len = name_bytes.len() as u16;
        let uncomp_len = e.data.len() as u32;
        let crc = crc32(&e.data);
        let (method, payload): (u16, Vec<u8>) = if e.data.is_empty() {
            (0, Vec::new())
        } else {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
            enc.write_all(&e.data).map_err(|err| format!("deflate {clean_name}: {err}"))?;
            let comp = enc.finish().map_err(|err| format!("deflate finish {clean_name}: {err}"))?;
            if comp.len() < e.data.len() {
                (8, comp)
            } else {
                (0, e.data.clone())
            }
        };
        let comp_len = payload.len() as u32;
        let local_offset = offset;
        let flags: u16 = 0x0800; // UTF-8 filename

        // Local file header (30 bytes + filename)
        out.write_all(&0x04034b50u32.to_le_bytes()).map_err(|err| err.to_string())?;
        out.write_all(&20u16.to_le_bytes()).map_err(|err| err.to_string())?; // version needed
        out.write_all(&flags.to_le_bytes()).map_err(|err| err.to_string())?;
        out.write_all(&method.to_le_bytes()).map_err(|err| err.to_string())?;
        out.write_all(&0u16.to_le_bytes()).map_err(|err| err.to_string())?; // mod time
        out.write_all(&0x0021u16.to_le_bytes()).map_err(|err| err.to_string())?; // mod date (1980-01-01)
        out.write_all(&crc.to_le_bytes()).map_err(|err| err.to_string())?;
        out.write_all(&comp_len.to_le_bytes()).map_err(|err| err.to_string())?;
        out.write_all(&uncomp_len.to_le_bytes()).map_err(|err| err.to_string())?;
        out.write_all(&name_len.to_le_bytes()).map_err(|err| err.to_string())?;
        out.write_all(&0u16.to_le_bytes()).map_err(|err| err.to_string())?; // extra len
        out.write_all(name_bytes).map_err(|err| err.to_string())?;
        out.write_all(&payload).map_err(|err| err.to_string())?;

        offset = offset
            .checked_add(30 + name_bytes.len() as u32 + comp_len)
            .ok_or_else(|| "zip archive exceeded 4 GiB ZIP32 limit".to_string())?;

        // Central directory header (46 bytes + filename)
        cd.extend_from_slice(&0x02014b50u32.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes()); // version made by
        cd.extend_from_slice(&20u16.to_le_bytes()); // version needed
        cd.extend_from_slice(&flags.to_le_bytes());
        cd.extend_from_slice(&method.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes()); // mod time
        cd.extend_from_slice(&0x0021u16.to_le_bytes()); // mod date
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&comp_len.to_le_bytes());
        cd.extend_from_slice(&uncomp_len.to_le_bytes());
        cd.extend_from_slice(&name_len.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes()); // extra len
        cd.extend_from_slice(&0u16.to_le_bytes()); // comment len
        cd.extend_from_slice(&0u16.to_le_bytes()); // disk start
        cd.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        cd.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        cd.extend_from_slice(&local_offset.to_le_bytes());
        cd.extend_from_slice(name_bytes);
        written_count = written_count
            .checked_add(1)
            .ok_or_else(|| "zip archive exceeded 65535 entry limit".to_string())?;
    }

    let cd_offset = offset;
    let cd_size = cd.len() as u32;
    out.write_all(&cd).map_err(|err| err.to_string())?;

    // End of central directory record (22 bytes)
    out.write_all(&0x06054b50u32.to_le_bytes()).map_err(|err| err.to_string())?;
    out.write_all(&0u16.to_le_bytes()).map_err(|err| err.to_string())?; // disk #
    out.write_all(&0u16.to_le_bytes()).map_err(|err| err.to_string())?; // cd disk #
    out.write_all(&written_count.to_le_bytes()).map_err(|err| err.to_string())?;
    out.write_all(&written_count.to_le_bytes()).map_err(|err| err.to_string())?;
    out.write_all(&cd_size.to_le_bytes()).map_err(|err| err.to_string())?;
    out.write_all(&cd_offset.to_le_bytes()).map_err(|err| err.to_string())?;
    out.write_all(&0u16.to_le_bytes()).map_err(|err| err.to_string())?; // comment len
    out.flush().map_err(|err| err.to_string())?;
    drop(out);

    let total_size = fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
    fs::rename(&tmp, dest).map_err(|e| format!("commit {}: {e}", dest.display()))?;
    Ok(total_size)
}

fn read_u16(b: &[u8], i: usize) -> Result<u16, String> {
    let s = b.get(i..i + 2).ok_or_else(|| "truncated zip".to_string())?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn read_u32(b: &[u8], i: usize) -> Result<u32, String> {
    let s = b.get(i..i + 4).ok_or_else(|| "truncated zip".to_string())?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// Reads and verifies a PKZIP archive with strict ZIP-slip rejection and CRC-32 validation.
pub fn read_zip(src: &Path) -> Result<Vec<ZipEntryData>, String> {
    let bytes = fs::read(src).map_err(|e| format!("read zip {}: {e}", src.display()))?;
    if bytes.len() < 22 {
        return Err("invalid zip archive (too short)".into());
    }
    let search_start = bytes.len().saturating_sub(22 + 65535);
    let mut eocd_pos = None;
    for i in (search_start..=bytes.len() - 22).rev() {
        if &bytes[i..i + 4] == 0x06054b50u32.to_le_bytes() {
            eocd_pos = Some(i);
            break;
        }
    }
    let eocd = eocd_pos.ok_or_else(|| "zip EOCD record not found".to_string())?;
    let entry_count = read_u16(&bytes, eocd + 10)? as usize;
    let cd_offset = read_u32(&bytes, eocd + 16)? as usize;

    let mut pos = cd_offset;
    let mut out = Vec::with_capacity(entry_count);
    for _ in 0..entry_count {
        if read_u32(&bytes, pos)? != 0x02014b50 {
            return Err("invalid zip central directory signature".into());
        }
        let method = read_u16(&bytes, pos + 10)?;
        let expected_crc = read_u32(&bytes, pos + 16)?;
        let comp_len = read_u32(&bytes, pos + 20)? as usize;
        let name_len = read_u16(&bytes, pos + 28)? as usize;
        let extra_len = read_u16(&bytes, pos + 30)? as usize;
        let comment_len = read_u16(&bytes, pos + 32)? as usize;
        let local_off = read_u32(&bytes, pos + 42)? as usize;
        let raw_name = std::str::from_utf8(
            bytes
                .get(pos + 46..pos + 46 + name_len)
                .ok_or_else(|| "truncated zip entry name".to_string())?,
        )
        .map_err(|_| "invalid UTF-8 zip entry name".to_string())?;
        pos += 46 + name_len + extra_len + comment_len;

        // Skip directory entries
        if raw_name.ends_with('/') {
            continue;
        }
        let clean_name = bundle::normalize_rel_path(Path::new(&raw_name.replace('\\', "/")))?;

        if read_u32(&bytes, local_off)? != 0x04034b50 {
            return Err(format!("invalid local header for '{clean_name}'"));
        }
        let l_name_len = read_u16(&bytes, local_off + 26)? as usize;
        let l_extra_len = read_u16(&bytes, local_off + 28)? as usize;
        let data_start = local_off + 30 + l_name_len + l_extra_len;
        let comp_slice = bytes
            .get(data_start..data_start + comp_len)
            .ok_or_else(|| format!("truncated payload for '{clean_name}'"))?;

        let data = match method {
            0 => comp_slice.to_vec(),
            8 => {
                let mut dec = DeflateDecoder::new(comp_slice);
                let mut buf = Vec::new();
                dec.read_to_end(&mut buf)
                    .map_err(|e| format!("inflate '{clean_name}': {e}"))?;
                buf
            }
            other => return Err(format!("unsupported zip compression method {other} in '{clean_name}'")),
        };
        let got_crc = crc32(&data);
        if got_crc != expected_crc {
            return Err(format!(
                "CRC-32 mismatch for '{clean_name}': expected {expected_crc:#x}, got {got_crc:#x}"
            ));
        }
        out.push(ZipEntryData {
            name: clean_name,
            data,
        });
    }
    Ok(out)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileContainerGame {
    pub game_id: String,
    pub title: String,
    pub platform: String,
    pub runtime_kind: RuntimeKind,
    #[serde(default)]
    pub parity_code: Option<String>,
    #[serde(default)]
    pub save_template: String,
    #[serde(default)]
    pub windows_override: Option<String>,
    #[serde(default)]
    pub linux_override: Option<String>,
    pub archive_prefix: String,
    pub file_count: usize,
    pub total_bytes: u64,
    pub content_blake3: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileContainerManifest {
    pub format: String, // "hrpc-profile-container-v1"
    pub created_at_utc: String,
    pub host_name: String,
    pub profile: ProfileInfo,
    pub games: Vec<ProfileContainerGame>,
}

fn gather_dir_entries(root: &Path, archive_prefix: &str, excludes: &[String]) -> Result<(Vec<ZipEntryData>, usize, u64, String), String> {
    let mut rows: Vec<(String, PathBuf)> = Vec::new();
    for entry in WalkDir::new(root).follow_links(false).into_iter().flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(root) else {
            continue;
        };
        let Ok(rel_posix) = bundle::normalize_rel_path(rel) else {
            continue;
        };
        if bundle::matches_any_glob(&rel_posix, excludes) {
            continue;
        }
        rows.push((rel_posix, entry.path().to_path_buf()));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));

    let mut out = Vec::with_capacity(rows.len());
    let mut total_bytes = 0u64;
    let mut h = blake3::Hasher::new();
    for (rel, path) in rows {
        let data = fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let fh = blake3::hash(&data);
        h.update(rel.as_bytes());
        h.update(&[0]);
        h.update(fh.as_bytes());
        total_bytes = total_bytes.saturating_add(data.len() as u64);
        out.push(ZipEntryData {
            name: format!("{archive_prefix}{rel}"),
            data,
        });
    }
    let count = out.len();
    Ok((out, count, total_bytes, h.finalize().to_hex().to_string()))
}

/// Builds a singular `.hrpcpack.zip` backup container holding one profile + all its selected game saves.
pub fn export_profile_container(
    vault: &Path,
    catalog: &CatalogData,
    profile_id: &str,
    game_ids_filter: &[String],
    host_name: &str,
    dest_zip: &Path,
) -> Result<Value, String> {
    let profile_id = validate_id(profile_id, "profile_id")?;
    let profile = profiles::load_profiles(vault)
        .into_iter()
        .find(|p| p.id == profile_id)
        .ok_or_else(|| format!("profile '{profile_id}' not found"))?;

    let excludes = bundle::default_shader_excludes();
    let mut target_ids: Vec<String> = if !game_ids_filter.is_empty() {
        game_ids_filter.to_vec()
    } else {
        let mut ids = Vec::new();
        let prof_dir = vault.join("profiles").join(profile_id);
        if prof_dir.is_dir() {
            for e in fs::read_dir(&prof_dir).into_iter().flatten().flatten() {
                if e.path().is_dir()
                    && let Some(name) = e.file_name().to_str()
                {
                    ids.push(name.to_string());
                }
            }
        }
        ids.sort();
        ids
    };
    target_ids.dedup();

    let mut zip_entries = Vec::new();
    let mut games_meta = Vec::new();

    for gid in target_ids {
        let save_dir = profiles::vault_save_dir(vault, profile_id, &gid);
        let prefix = format!("saves/{gid}/");
        let (entries, file_count, total_bytes, content_b3) = if save_dir.is_dir() {
            gather_dir_entries(&save_dir, &prefix, &excludes)?
        } else {
            let bkp = profiles::vault_baseline_dir(vault, &gid).join("baseline.bkp");
            if bkp.is_file() {
                let stage = std::env::temp_dir().join(format!(
                    "hrpc_carry_base_{}_{}_{}",
                    profile_id,
                    gid,
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_nanos())
                        .unwrap_or(0)
                ));
                let _ = bundle::unpack_bundle(&bkp, &stage);
                let g = gather_dir_entries(&stage, &prefix, &excludes);
                let _ = fs::remove_dir_all(&stage);
                g?
            } else {
                (Vec::new(), 0, 0, String::new())
            }
        };

        let game_opt = catalog.games.get(&gid);
        if file_count == 0 && game_ids_filter.is_empty() {
            continue;
        }
        zip_entries.extend(entries);
        games_meta.push(ProfileContainerGame {
            game_id: gid.clone(),
            title: game_opt.map(|g| g.title.clone()).unwrap_or_else(|| gid.clone()),
            platform: game_opt.map(|g| g.platform.clone()).unwrap_or_else(|| "Windows".into()),
            runtime_kind: game_opt.map(|g| g.runtime_kind).unwrap_or(RuntimeKind::WindowsNativeProton),
            parity_code: game_opt.and_then(|g| g.parity_fingerprint.clone()),
            save_template: game_opt
                .and_then(|g| g.save_spec.as_ref().map(|s| s.canonical_template.clone()))
                .unwrap_or_default(),
            windows_override: game_opt
                .and_then(|g| g.save_spec.as_ref().and_then(|s| s.windows_override.clone())),
            linux_override: game_opt
                .and_then(|g| g.save_spec.as_ref().and_then(|s| s.linux_native_override.clone())),
            archive_prefix: prefix,
            file_count,
            total_bytes,
            content_blake3: content_b3,
        });
    }

    let manifest = ProfileContainerManifest {
        format: "hrpc-profile-container-v1".into(),
        created_at_utc: chrono::Utc::now().to_rfc3339(),
        host_name: host_name.to_string(),
        profile: profile.clone(),
        games: games_meta,
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| format!("serialize container manifest: {e}"))?;
    zip_entries.insert(
        0,
        ZipEntryData {
            name: CONTAINER_MANIFEST_NAME.into(),
            data: manifest_bytes,
        },
    );

    let zip_bytes = write_zip(dest_zip, &zip_entries)?;
    let raw_zip = fs::read(dest_zip).unwrap_or_default();
    let archive_blake3 = blake3::hash(&raw_zip).to_hex().to_string();

    Ok(json!({
        "ok": true,
        "profile_id": profile.id,
        "dest_path": dest_zip,
        "zip_bytes": zip_bytes,
        "archive_blake3": archive_blake3,
        "game_count": manifest.games.len(),
        "entry_count": zip_entries.len(),
        "manifest": manifest,
    }))
}

/// Imports a singular `.hrpcpack.zip` container into the local vault with generation snapshot & guard.
pub fn import_profile_container(
    vault: &Path,
    src_zip: &Path,
    target_profile_override: Option<&str>,
    peer_id: &str,
    corruption_guard: bool,
) -> Result<Value, String> {
    if !src_zip.is_file() {
        return Err(format!("container not found: {}", src_zip.display()));
    }
    let entries = read_zip(src_zip)?;
    let man_entry = entries
        .iter()
        .find(|e| e.name == CONTAINER_MANIFEST_NAME)
        .ok_or_else(|| format!("missing {CONTAINER_MANIFEST_NAME} in container"))?;
    let manifest: ProfileContainerManifest = serde_json::from_slice(&man_entry.data)
        .map_err(|e| format!("invalid {CONTAINER_MANIFEST_NAME}: {e}"))?;
    if manifest.format != "hrpc-profile-container-v1" {
        return Err(format!("unsupported container format '{}'", manifest.format));
    }

    let profile_id = target_profile_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&manifest.profile.id)
        .to_string();
    let profile_id = validate_id(&profile_id, "profile_id")?.to_string();
    profiles::ensure_profile_with_style(
        vault,
        &profile_id,
        Some(&manifest.profile.display_name),
        Some(&manifest.profile.kind),
        Some(&manifest.profile.avatar_color),
        Some(&manifest.profile.avatar_badge),
        manifest.profile.home_node.as_deref(),
    )?;

    let stage_root = std::env::temp_dir().join(format!(
        "hrpc_import_{}_{}",
        profile_id,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let mut grouped: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for e in &entries {
        if let Some(rest) = e.name.strip_prefix("saves/")
            && let Some((gid, rel)) = rest.split_once('/')
        {
            if validate_id(gid, "game_id").is_err() {
                continue;
            }
            let out_path = stage_root.join(gid).join(rel);
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(|err| format!("mkdir {}: {err}", parent.display()))?;
            }
            fs::write(&out_path, &e.data)
                .map_err(|err| format!("write {}: {err}", out_path.display()))?;
            *grouped.entry(gid.to_string()).or_insert(0) += 1;
        }
    }

    let mut imported = Vec::new();
    let excludes = bundle::default_shader_excludes();
    for (gid, count) in grouped {
        let gdir = stage_root.join(&gid);
        match profiles::snapshot_save(vault, &profile_id, &gid, &gdir, &excludes, peer_id, corruption_guard) {
            Ok(_) => imported.push(json!({ "game_id": gid, "files": count, "ok": true })),
            Err(err) => imported.push(json!({ "game_id": gid, "files": count, "ok": false, "error": err })),
        }
    }
    let _ = fs::remove_dir_all(&stage_root);

    Ok(json!({
        "ok": true,
        "profile_id": profile_id,
        "imported_games": imported,
        "imported_count": imported.iter().filter(|x| x["ok"] == true).count(),
    }))
}

pub fn detect_removable_roots() -> Vec<Value> {
    let mut out = Vec::new();
    #[cfg(target_os = "windows")]
    {
        for letter in b'D'..=b'Z' {
            let root = format!("{}:\\", letter as char);
            let p = Path::new(&root);
            if p.is_dir() {
                out.push(json!({ "path": root, "label": format!("Drive ({}:)", letter as char) }));
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(rd) = fs::read_dir("/Volumes") {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name != "Macintosh HD" && e.path().is_dir() {
                    out.push(json!({ "path": e.path().to_string_lossy(), "label": name }));
                }
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        for base in ["/media", "/run/media", "/mnt"] {
            let bp = Path::new(base);
            if !bp.is_dir() {
                continue;
            }
            for e in fs::read_dir(bp).into_iter().flatten().flatten() {
                let p = e.path();
                if !p.is_dir() {
                    continue;
                }
                if base == "/mnt" {
                    out.push(json!({ "path": p.to_string_lossy(), "label": e.file_name().to_string_lossy() }));
                } else {
                    for sub in fs::read_dir(&p).into_iter().flatten().flatten() {
                        if sub.path().is_dir() {
                            out.push(json!({ "path": sub.path().to_string_lossy(), "label": sub.file_name().to_string_lossy() }));
                        }
                    }
                }
            }
        }
    }
    out
}

fn copy_game_incremental(src: &Path, dst: &Path, excludes: &[String]) -> Result<(usize, u64), String> {
    if !src.is_dir() {
        return Err(format!("game install_dir missing: {}", src.display()));
    }
    fs::create_dir_all(dst).map_err(|e| format!("mkdir {}: {e}", dst.display()))?;
    let mut copied = 0usize;
    let mut bytes = 0u64;
    for entry in WalkDir::new(src).follow_links(false).into_iter().flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(src) else {
            continue;
        };
        let Ok(rel_posix) = bundle::normalize_rel_path(rel) else {
            continue;
        };
        if bundle::matches_any_glob(&rel_posix, excludes) {
            continue;
        }
        let target = dst.join(rel);
        let src_len = entry.metadata().map(|m| m.len()).unwrap_or(0);
        if target.is_file() && fs::metadata(&target).map(|m| m.len()).unwrap_or(u64::MAX) == src_len {
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
        fs::copy(entry.path(), &target)
            .map_err(|e| format!("copy {} -> {}: {e}", entry.path().display(), target.display()))?;
        copied += 1;
        bytes = bytes.saturating_add(src_len);
    }
    Ok((copied, bytes))
}

#[allow(clippy::too_many_arguments)]
pub fn export_usb_carry_pack(
    vault: &Path,
    catalog: &CatalogData,
    profile_id: &str,
    game_ids: &[String],
    dest_dir: &Path,
    copy_game_files: bool,
    host_name: &str,
) -> Result<Value, String> {
    let profile_id = validate_id(profile_id, "profile_id")?;
    fs::create_dir_all(dest_dir).map_err(|e| format!("mkdir {}: {e}", dest_dir.display()))?;
    let profile_dir = dest_dir.join("profile");
    fs::create_dir_all(&profile_dir).map_err(|e| format!("mkdir {}: {e}", profile_dir.display()))?;

    let container_filename = format!("{profile_id}-profile.hrpcpack.zip");
    let container_path = profile_dir.join(&container_filename);
    let container_res = export_profile_container(
        vault,
        catalog,
        profile_id,
        game_ids,
        host_name,
        &container_path,
    )?;
    let display_name = container_res["manifest"]["profile"]["display_name"]
        .as_str()
        .unwrap_or(profile_id);

    let excludes = portal::parity_exclude_globs();
    let mut games_out = Vec::new();
    let mut total_copied_files = 0usize;
    let mut total_copied_bytes = 0u64;

    for gid in game_ids {
        let Some(game) = catalog.games.get(gid) else {
            continue;
        };
        let mut parity = game.parity_fingerprint.clone();
        let mut usb_rel = String::new();
        let mut game_copied = 0usize;
        let mut game_bytes = 0u64;
        if let Some(ref dir_str) = game.install_dir {
            let src = Path::new(dir_str);
            if src.is_dir() {
                if parity.is_none()
                    && let Ok(man) = portal::list_game_files(&game.id, &game.title, src, false)
                {
                    parity = Some(man.parity_code);
                }
                if copy_game_files {
                    let dst_game = dest_dir.join("games").join(&game.id);
                    let (c, b) = copy_game_incremental(src, &dst_game, &excludes)?;
                    game_copied = c;
                    game_bytes = b;
                    total_copied_files += c;
                    total_copied_bytes = total_copied_bytes.saturating_add(b);
                    usb_rel = format!("games/{}", game.id);
                }
            }
        }
        games_out.push(json!({
            "game_id": game.id,
            "title": game.title,
            "platform": game.platform,
            "parity_code": parity,
            "usb_game_dir": usb_rel,
            "copied_files": game_copied,
            "copied_bytes": game_bytes,
            "save_template": game.save_spec.as_ref().map(|s| s.canonical_template.clone()).unwrap_or_default(),
            "windows_override": game.save_spec.as_ref().and_then(|s| s.windows_override.clone()),
            "linux_override": game.save_spec.as_ref().and_then(|s| s.linux_native_override.clone()),
        }));
    }

    let carry_manifest = json!({
        "format": "hrpc-usb-carry-v1",
        "created_at_utc": chrono::Utc::now().to_rfc3339(),
        "host_name": host_name,
        "profile_id": profile_id,
        "display_name": display_name,
        "profile_container": format!("profile/{container_filename}"),
        "copy_game_files": copy_game_files,
        "games": games_out,
        "note": "Multiplayer over the internet or LAN is configured per game after unpacking.",
    });
    fs::write(
        dest_dir.join(CARRY_MANIFEST_NAME),
        serde_json::to_string_pretty(&carry_manifest).unwrap_or_default(),
    )
    .map_err(|e| format!("write {CARRY_MANIFEST_NAME}: {e}"))?;

    // Bundle offline dual-mode unpack / pack-back applets!
    fs::write(
        dest_dir.join("HRPC-Unpack-Windows.ps1"),
        render_usb_unpack_ps1(profile_id, display_name),
    )
    .map_err(|e| format!("write HRPC-Unpack-Windows.ps1: {e}"))?;
    fs::write(
        dest_dir.join("Run-HRPC-Unpack.bat"),
        "@echo off\r\npowershell -NoProfile -ExecutionPolicy Bypass -File \"%~dp0HRPC-Unpack-Windows.ps1\" %*\r\npause\r\n",
    )
    .map_err(|e| format!("write Run-HRPC-Unpack.bat: {e}"))?;
    let sh_path = dest_dir.join("HRPC-Unpack-Unix.sh");
    fs::write(&sh_path, render_usb_unpack_sh(profile_id, display_name))
        .map_err(|e| format!("write HRPC-Unpack-Unix.sh: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&sh_path, fs::Permissions::from_mode(0o755));
    }
    fs::write(
        dest_dir.join("README-CARRY.txt"),
        format!(
            "HRPC USB Carry-Pack for {display_name} ({profile_id})\r\n\
             ====================================================\r\n\
             Contents:\r\n\
               - profile/{container_filename}  (singular profile backup container)\r\n\
               - games/<game_id>/              (bundled game files, if included)\r\n\
               - HRPC-Unpack-Windows.ps1       (offline Windows unpack & pack-back applet)\r\n\
               - Run-HRPC-Unpack.bat           (double-click launcher for Windows)\r\n\
               - HRPC-Unpack-Unix.sh           (offline Linux/macOS unpack & pack-back applet)\r\n\
             \r\n\
             How to use on a friend's PC (100% offline, no server required):\r\n\
               Windows: Double-click Run-HRPC-Unpack.bat\r\n\
               Linux/macOS: ./HRPC-Unpack-Unix.sh\r\n\
             \r\n\
             To bring updated saves back home on this USB drive:\r\n\
               Windows: powershell -ExecutionPolicy Bypass -File HRPC-Unpack-Windows.ps1 -Action pack-saves\r\n\
               Linux/macOS: ./HRPC-Unpack-Unix.sh pack-saves\r\n\
             \r\n\
             Note: Internet or LAN multiplayer is configured per game outside this applet.\r\n"
        ),
    )
    .map_err(|e| format!("write README-CARRY.txt: {e}"))?;

    Ok(json!({
        "ok": true,
        "dest_dir": dest_dir,
        "profile_id": profile_id,
        "container_path": container_path,
        "container_zip_bytes": container_res["zip_bytes"],
        "game_count": games_out.len(),
        "copied_files": total_copied_files,
        "copied_bytes": total_copied_bytes,
        "games": games_out,
        "applets": ["Run-HRPC-Unpack.bat", "HRPC-Unpack-Windows.ps1", "HRPC-Unpack-Unix.sh"],
    }))
}

pub fn render_usb_unpack_ps1(profile_id: &str, display_name: &str) -> String {
    let pid = profile_id.replace('\'', "''");
    let disp = display_name.replace('\'', "''");
    format!(
        r#"<#
  HRPC Offline USB Carry-Pack Applet (Windows PowerShell 5.1+)
  Profile: {disp} ({pid})
  100% offline — unpacks bundled games & singular .hrpcpack.zip profile saves.
  Multiplayer over the internet or LAN is configured per game outside this applet.
#>
param(
  [ValidateSet('unpack','pack-saves')]
  [string]$Action = 'unpack',
  [string]$DestDir = (Join-Path $env:USERPROFILE 'HRPC-Games'),
  [switch]$Force
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem
$UsbRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
$ManifestPath = Join-Path $UsbRoot 'hrpc-carry-manifest.json'
if (-not (Test-Path $ManifestPath)) {{ throw "Missing hrpc-carry-manifest.json in $UsbRoot" }}
$Carry = Get-Content $ManifestPath -Raw | ConvertFrom-Json
$ContainerPath = Join-Path $UsbRoot ($Carry.profile_container -replace '/', '\')

function Resolve-SaveTemplate([string]$Tpl, [string]$GameDir) {{
  if (-not $Tpl) {{ return $null }}
  $p = $Tpl `
    -replace '\{{LOCALAPPDATA\}}', $env:LOCALAPPDATA `
    -replace '\{{APPDATA\}}', $env:APPDATA `
    -replace '\{{DOCUMENTS\}}', ([Environment]::GetFolderPath('MyDocuments')) `
    -replace '\{{SAVEDGAMES\}}', (Join-Path $env:USERPROFILE 'Saved Games') `
    -replace '\{{PUBLIC_DOCUMENTS\}}', (Join-Path $env:PUBLIC 'Documents') `
    -replace '\{{USERPROFILE\}}', $env:USERPROFILE `
    -replace '\{{GAME_DIR\}}', $GameDir
  return ($p -replace '/', '\')
}}

if ($Action -eq 'pack-saves') {{
  $ts = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
  $stage = Join-Path $env:TEMP "hrpc_return_$ts"
  New-Item -ItemType Directory -Force -Path $stage | Out-Null
  $gamesMeta = @()
  foreach ($g in $Carry.games) {{
    $gameDir = Join-Path $DestDir ($g.title -replace '[<>:"/\\|?*]', '_')
    $tpl = if ($g.windows_override) {{ $g.windows_override }} else {{ $g.save_template }}
    $saveSrc = Resolve-SaveTemplate $tpl $gameDir
    if ($saveSrc -and (Test-Path $saveSrc)) {{
      $dst = Join-Path $stage "saves\$($g.game_id)"
      New-Item -ItemType Directory -Force -Path $dst | Out-Null
      Copy-Item -Path (Join-Path $saveSrc '*') -Destination $dst -Recurse -Force
      $gamesMeta += @{{ game_id = $g.game_id; title = $g.title; platform = $g.platform; runtime_kind = 'windows_native_proton'; save_template = $tpl; archive_prefix = "saves/$($g.game_id)/"; file_count = (Get-ChildItem $dst -Recurse -File).Count; total_bytes = ((Get-ChildItem $dst -Recurse -File | Measure-Object Length -Sum).Sum); content_blake3 = '' }}
      Write-Host "Packed saves for $($g.title) from $saveSrc" -ForegroundColor Cyan
    }}
  }}
  $pMan = @{{
    format = 'hrpc-profile-container-v1'
    created_at_utc = ([DateTime]::UtcNow.ToString('o'))
    host_name = $env:COMPUTERNAME
    profile = @{{ id = $Carry.profile_id; display_name = $Carry.display_name; kind = 'friend'; created_at_utc = ([DateTime]::UtcNow.ToString('o')) }}
    games = $gamesMeta
  }}
  [IO.File]::WriteAllText((Join-Path $stage 'hrpc-profile-container.json'), ($pMan | ConvertTo-Json -Depth 6), (New-Object System.Text.UTF8Encoding($false)))
  $outZip = Join-Path $UsbRoot "profile\$($Carry.profile_id)-return-$ts.hrpcpack.zip"
  if (Test-Path $outZip) {{ Remove-Item $outZip -Force }}
  [System.IO.Compression.ZipFile]::CreateFromDirectory($stage, $outZip)
  Remove-Item $stage -Recurse -Force
  Write-Host "Saved return container -> $outZip" -ForegroundColor Green
  exit 0
}}

Write-Host "=== HRPC Offline USB Unpack: $($Carry.display_name) ($($Carry.profile_id)) ===" -ForegroundColor Green
New-Item -ItemType Directory -Force -Path $DestDir | Out-Null

# 1. Copy bundled games (skipping matching-size files)
$GameDirs = @{{}}
foreach ($g in $Carry.games) {{
  $safeTitle = $g.title -replace '[<>:"/\\|?*]', '_'
  $targetDir = Join-Path $DestDir $safeTitle
  $GameDirs[$g.game_id] = $targetDir
  if ($g.usb_game_dir) {{
    $srcDir = Join-Path $UsbRoot ($g.usb_game_dir -replace '/', '\')
    if (Test-Path $srcDir) {{
      Write-Host "Copying game: $($g.title) [$($g.parity_code)] -> $targetDir" -ForegroundColor Cyan
      $files = Get-ChildItem $srcDir -Recurse -File
      foreach ($f in $files) {{
        $rel = $f.FullName.Substring($srcDir.Length).TrimStart('\')
        $outFile = Join-Path $targetDir $rel
        $parent = Split-Path -Parent $outFile
        if (-not (Test-Path $parent)) {{ New-Item -ItemType Directory -Force -Path $parent | Out-Null }}
        if (-not $Force -and (Test-Path $outFile) -and ((Get-Item $outFile).Length -eq $f.Length)) {{ continue }}
        Copy-Item $f.FullName $outFile -Force
      }}
    }}
  }}
}}

# 2. Extract singular profile backup container & place saves
if (Test-Path $ContainerPath) {{
  $ts = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
  $stage = Join-Path $env:TEMP "hrpc_unpack_$ts"
  [System.IO.Compression.ZipFile]::ExtractToDirectory($ContainerPath, $stage)
  foreach ($g in $Carry.games) {{
    $srcSave = Join-Path $stage "saves\$($g.game_id)"
    if (-not (Test-Path $srcSave)) {{ continue }}
    $tpl = if ($g.windows_override) {{ $g.windows_override }} else {{ $g.save_template }}
    $destSave = Resolve-SaveTemplate $tpl $GameDirs[$g.game_id]
    if (-not $destSave) {{
      Write-Host "  (No save path template for $($g.title); staged copy kept under $DestDir\_Saves\$($g.game_id))" -ForegroundColor Yellow
      $destSave = Join-Path $DestDir "_Saves\$($g.game_id)"
    }}
    if (Test-Path $destSave) {{
      $bak = "$destSave.pre-hrpc-$ts"
      Copy-Item $destSave $bak -Recurse -Force
      Write-Host "  Backed up existing saves -> $bak" -ForegroundColor DarkGray
    }}
    New-Item -ItemType Directory -Force -Path $destSave | Out-Null
    Copy-Item -Path (Join-Path $srcSave '*') -Destination $destSave -Recurse -Force
    Write-Host "  Unpacked saves for $($g.title) -> $destSave" -ForegroundColor Green
  }}
  Remove-Item $stage -Recurse -Force
}}

Write-Host ""
Write-Host "All set! Configure internet/LAN multiplayer per game as needed." -ForegroundColor Green
foreach ($g in $Carry.games) {{
  Write-Host ("  - {{0}}  [{{1}}]  -> {{2}}" -f $g.title, $g.parity_code, $GameDirs[$g.game_id])
}}
"#
    )
}

pub fn render_usb_unpack_sh(profile_id: &str, display_name: &str) -> String {
    let pid = profile_id.replace('\'', "'\\''");
    let disp = display_name.replace('\'', "'\\''");
    format!(
        r#"#!/usr/bin/env bash
# HRPC Offline USB Carry-Pack Applet (Linux / macOS)
# Profile: {disp} ({pid})
set -euo pipefail
USB_ROOT="$(cd "$(dirname "$0")" && pwd)"
ACTION="${{1:-unpack}}"
DEST_DIR="${{2:-$HOME/HRPC-Games}}"

python3 - "$USB_ROOT" "$ACTION" "$DEST_DIR" <<'PY'
import json, os, re, shutil, sys, tempfile, time, zipfile

usb_root, action, dest_dir = sys.argv[1], sys.argv[2], sys.argv[3]
man_path = os.path.join(usb_root, "hrpc-carry-manifest.json")
with open(man_path, "r", encoding="utf-8") as f:
    carry = json.load(f)

container_path = os.path.join(usb_root, carry["profile_container"])

def resolve_tpl(tpl, game_dir):
    if not tpl:
        return None
    home = os.path.expanduser("~")
    xdg = os.environ.get("XDG_DATA_HOME", os.path.join(home, ".local", "share"))
    out = (tpl
        .replace("{{LOCALAPPDATA}}", xdg)
        .replace("{{APPDATA}}", os.environ.get("XDG_CONFIG_HOME", os.path.join(home, ".config")))
        .replace("{{DOCUMENTS}}", os.path.join(home, "Documents"))
        .replace("{{SAVEDGAMES}}", os.path.join(xdg, "saved-games"))
        .replace("{{PUBLIC_DOCUMENTS}}", os.path.join(home, "Public", "Documents"))
        .replace("{{USERPROFILE}}", home)
        .replace("{{GAME_DIR}}", game_dir))
    return out.replace("\\", "/")

if action == "pack-saves":
    ts = int(time.time())
    out_zip = os.path.join(usb_root, "profile", f"{{carry['profile_id']}}-return-{{ts}}.hrpcpack.zip")
    games_meta = []
    with zipfile.ZipFile(out_zip, "w", zipfile.ZIP_DEFLATED) as zf:
        for g in carry["games"]:
            safe = re.sub(r'[^A-Za-z0-9._ -]+', '_', g["title"])
            gdir = os.path.join(dest_dir, safe)
            tpl = g.get("linux_override") or g.get("save_template") or ""
            src = resolve_tpl(tpl, gdir)
            if src and os.path.isdir(src):
                count = 0
                total = 0
                for root, _, files in os.walk(src):
                    for fn in files:
                        fp = os.path.join(root, fn)
                        rel = os.path.relpath(fp, src).replace("\\", "/")
                        zf.write(fp, f"saves/{{g['game_id']}}/{{rel}}")
                        count += 1
                        total += os.path.getsize(fp)
                games_meta.append({{"game_id": g["game_id"], "title": g["title"], "platform": g["platform"], "runtime_kind": "windows_native_proton", "save_template": tpl, "archive_prefix": f"saves/{{g['game_id']}}/", "file_count": count, "total_bytes": total, "content_blake3": ""}})
        pman = {{"format": "hrpc-profile-container-v1", "created_at_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), "host_name": os.uname().nodename, "profile": {{"id": carry["profile_id"], "display_name": carry["display_name"], "kind": "friend", "created_at_utc": ""}}, "games": games_meta}}
        zf.writestr("hrpc-profile-container.json", json.dumps(pman, indent=2))
    print(f"Saved return container -> {{out_zip}}")
    sys.exit(0)

print(f"=== HRPC Offline USB Unpack: {{carry['display_name']}} ({{carry['profile_id']}}) ===")
os.makedirs(dest_dir, exist_ok=True)
game_dirs = {{}}
for g in carry["games"]:
    safe = re.sub(r'[^A-Za-z0-9._ -]+', '_', g["title"])
    tdir = os.path.join(dest_dir, safe)
    game_dirs[g["game_id"]] = tdir
    usb_rel = g.get("usb_game_dir") or ""
    if usb_rel:
        sdir = os.path.join(usb_root, usb_rel)
        if os.path.isdir(sdir):
            print(f"Copying game: {{g['title']}} [{{g.get('parity_code','')}}] -> {{tdir}}")
            for root, _, files in os.walk(sdir):
                for fn in files:
                    sf = os.path.join(root, fn)
                    rel = os.path.relpath(sf, sdir)
                    df = os.path.join(tdir, rel)
                    os.makedirs(os.path.dirname(df), exist_ok=True)
                    if os.path.isfile(df) and os.path.getsize(df) == os.path.getsize(sf):
                        continue
                    shutil.copy2(sf, df)

if os.path.isfile(container_path):
    ts = int(time.time())
    with tempfile.TemporaryDirectory() as stage:
        with zipfile.ZipFile(container_path, "r") as zf:
            zf.extractall(stage)
        for g in carry["games"]:
            ss = os.path.join(stage, "saves", g["game_id"])
            if not os.path.isdir(ss):
                continue
            tpl = g.get("linux_override") or g.get("save_template") or ""
            ds = resolve_tpl(tpl, game_dirs[g["game_id"]]) or os.path.join(dest_dir, "_Saves", g["game_id"])
            if os.path.isdir(ds):
                bak = f"{{ds}}.pre-hrpc-{{ts}}"
                shutil.copytree(ds, bak)
                print(f"  Backed up existing saves -> {{bak}}")
            os.makedirs(ds, exist_ok=True)
            shutil.copytree(ss, ds, dirs_exist_ok=True)
            print(f"  Unpacked saves for {{g['title']}} -> {{ds}}")

print("\nAll set! Configure internet/LAN multiplayer per game as needed.")
for g in carry["games"]:
    print(f"  - {{g['title']}}  [{{g.get('parity_code','')}}]  -> {{game_dirs[g['game_id']]}}")
PY
"#
    )
}
