//! Deterministic compressed save bundle archive (`HRPCBK01`) and directory hashing.

use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use walkdir::WalkDir;

const MAGIC: &[u8; 8] = b"HRPCBK01";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BundleFileEntry {
    pub rel_path: String,
    pub size_bytes: u64,
    pub blake3: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BundleHeader {
    pub version: u32,
    pub game_id: String,
    pub profile_id: String,
    pub created_at_utc: String,
    pub files: Vec<BundleFileEntry>,
    pub empty_dirs: Vec<String>,
    pub total_uncompressed_bytes: u64,
    pub non_zero_entropy_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BundleSummary {
    pub archive_path: PathBuf,
    pub archive_blake3: String,
    pub compressed_bytes: u64,
    pub total_uncompressed_bytes: u64,
    pub file_count: usize,
    pub empty_dir_count: usize,
    pub non_zero_entropy_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirScanSummary {
    pub file_count: usize,
    pub total_bytes: u64,
    pub non_zero_entropy_bytes: u64,
    pub zero_byte_files: Vec<String>,
    pub tree_blake3: String,
}

pub fn normalize_rel_path(rel: &Path) -> Result<String, String> {
    let mut parts = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(p) => {
                let s = p.to_string_lossy();
                if s.contains("..") {
                    return Err(format!("invalid path segment '{s}'"));
                }
                parts.push(s.into_owned());
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "path traversal or rooted component rejected in '{}'",
                    rel.display()
                ));
            }
        }
    }
    if parts.is_empty() {
        return Err("empty relative path".into());
    }
    Ok(parts.join("/"))
}

pub fn matches_any_glob(rel_posix: &str, exclude_globs: &[String]) -> bool {
    let lower = rel_posix.to_ascii_lowercase();
    for pat in exclude_globs {
        let p = pat.trim().replace('\\', "/").to_ascii_lowercase();
        if p.is_empty() {
            continue;
        }
        if let Some(ext) = p.strip_prefix("*.") {
            if lower.ends_with(&format!(".{ext}")) {
                return true;
            }
        } else if let Some(mid) = p.strip_prefix('*').and_then(|s| s.strip_suffix('*')) {
            if lower.contains(mid) {
                return true;
            }
        } else if lower == p
            || lower.starts_with(&format!("{p}/"))
            || lower.contains(&format!("/{p}/"))
            || lower.ends_with(&format!("/{p}"))
        {
            return true;
        }
    }
    false
}

pub fn default_shader_excludes() -> Vec<String> {
    vec![
        "shadercache".into(),
        "shader_cache".into(),
        "dxcache".into(),
        "nv_cache".into(),
        "glcache".into(),
        "d3dscache".into(),
        "*.tmp".into(),
        "*.log".into(),
    ]
}

fn count_non_zero_bytes(bytes: &[u8]) -> u64 {
    bytes.iter().filter(|&&b| b != 0).count() as u64
}

pub fn hash_directory(dir: &Path, exclude_globs: &[String]) -> Result<DirScanSummary, String> {
    if !dir.is_dir() {
        return Err(format!("directory '{}' does not exist", dir.display()));
    }
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for entry in WalkDir::new(dir).follow_links(false).into_iter().flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(dir) else {
            continue;
        };
        let Ok(rel_str) = normalize_rel_path(rel) else {
            continue;
        };
        if matches_any_glob(&rel_str, exclude_globs) {
            continue;
        }
        files.push((rel_str, entry.path().to_path_buf()));
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut tree_hasher = blake3::Hasher::new();
    let mut total_bytes = 0u64;
    let mut non_zero_entropy_bytes = 0u64;
    let mut zero_byte_files = Vec::new();

    for (rel_str, path) in &files {
        let bytes = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        if bytes.is_empty() {
            zero_byte_files.push(rel_str.clone());
        }
        total_bytes = total_bytes.saturating_add(bytes.len() as u64);
        non_zero_entropy_bytes = non_zero_entropy_bytes.saturating_add(count_non_zero_bytes(&bytes));
        let file_hash = blake3::hash(&bytes);
        tree_hasher.update(rel_str.as_bytes());
        tree_hasher.update(&[0]);
        tree_hasher.update(file_hash.as_bytes());
    }

    Ok(DirScanSummary {
        file_count: files.len(),
        total_bytes,
        non_zero_entropy_bytes,
        zero_byte_files,
        tree_blake3: tree_hasher.finalize().to_hex().to_string(),
    })
}

pub fn pack_directory(
    dir: &Path,
    game_id: &str,
    profile_id: &str,
    exclude_globs: &[String],
    out_path: &Path,
) -> Result<BundleSummary, String> {
    if !dir.is_dir() {
        return Err(format!("source dir '{}' does not exist", dir.display()));
    }

    let mut file_paths: Vec<(String, PathBuf)> = Vec::new();
    let mut all_dirs: BTreeSet<String> = BTreeSet::new();
    let mut non_empty_dirs: BTreeSet<String> = BTreeSet::new();

    for entry in WalkDir::new(dir).follow_links(false).into_iter().flatten() {
        let Ok(rel) = entry.path().strip_prefix(dir) else {
            continue;
        };
        if rel.as_os_str().is_empty() {
            continue;
        }
        let Ok(rel_str) = normalize_rel_path(rel) else {
            continue;
        };
        if matches_any_glob(&rel_str, exclude_globs) {
            continue;
        }
        if entry.file_type().is_dir() {
            all_dirs.insert(rel_str);
        } else if entry.file_type().is_file() {
            if let Some((parent, _)) = rel_str.rsplit_once('/') {
                let mut cur = String::new();
                for seg in parent.split('/') {
                    if !cur.is_empty() {
                        cur.push('/');
                    }
                    cur.push_str(seg);
                    non_empty_dirs.insert(cur.clone());
                }
            }
            file_paths.push((rel_str, entry.path().to_path_buf()));
        }
    }

    file_paths.sort_by(|a, b| a.0.cmp(&b.0));
    let empty_dirs: Vec<String> = all_dirs
        .difference(&non_empty_dirs)
        .filter(|d| !all_dirs.iter().any(|other| other.starts_with(&format!("{d}/"))))
        .cloned()
        .collect();

    let mut entries = Vec::with_capacity(file_paths.len());
    let mut payloads: Vec<Vec<u8>> = Vec::with_capacity(file_paths.len());
    let mut total_uncompressed_bytes = 0u64;
    let mut non_zero_entropy_bytes = 0u64;

    for (rel_str, path) in &file_paths {
        let data = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let size_bytes = data.len() as u64;
        total_uncompressed_bytes = total_uncompressed_bytes.saturating_add(size_bytes);
        non_zero_entropy_bytes = non_zero_entropy_bytes.saturating_add(count_non_zero_bytes(&data));
        let blake3 = blake3::hash(&data).to_hex().to_string();
        entries.push(BundleFileEntry {
            rel_path: rel_str.clone(),
            size_bytes,
            blake3,
        });
        payloads.push(data);
    }

    let header = BundleHeader {
        version: 1,
        game_id: game_id.to_string(),
        profile_id: profile_id.to_string(),
        created_at_utc: chrono::Utc::now().to_rfc3339(),
        files: entries,
        empty_dirs: empty_dirs.clone(),
        total_uncompressed_bytes,
        non_zero_entropy_bytes,
    };
    let header_json = serde_json::to_string(&header)
        .map_err(|e| format!("serialize bundle header: {e}"))?;

    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("create dir {}: {e}", parent.display()))?;
    }
    let tmp_path = out_path.with_extension("bkp.tmp");
    {
        let mut raw_file =
            File::create(&tmp_path).map_err(|e| format!("create {}: {e}", tmp_path.display()))?;
        raw_file
            .write_all(MAGIC)
            .map_err(|e| format!("write magic: {e}"))?;
        let mut gz = GzEncoder::new(raw_file, Compression::default());
        gz.write_all(header_json.as_bytes())
            .map_err(|e| format!("write header: {e}"))?;
        gz.write_all(b"\n")
            .map_err(|e| format!("write newline: {e}"))?;
        for data in &payloads {
            gz.write_all(data)
                .map_err(|e| format!("write payload: {e}"))?;
        }
        let raw_file = gz.finish().map_err(|e| format!("finish gzip: {e}"))?;
        raw_file
            .sync_all()
            .map_err(|e| format!("sync {}: {e}", tmp_path.display()))?;
    }
    fs::rename(&tmp_path, out_path)
        .map_err(|e| format!("commit bundle {}: {e}", out_path.display()))?;

    let archive_bytes =
        fs::read(out_path).map_err(|e| format!("read bundle {}: {e}", out_path.display()))?;
    let archive_blake3 = blake3::hash(&archive_bytes).to_hex().to_string();

    Ok(BundleSummary {
        archive_path: out_path.to_path_buf(),
        archive_blake3,
        compressed_bytes: archive_bytes.len() as u64,
        total_uncompressed_bytes,
        file_count: header.files.len(),
        empty_dir_count: empty_dirs.len(),
        non_zero_entropy_bytes,
    })
}

pub fn verify_bundle(
    bundle_path: &Path,
    expected_blake3: Option<&str>,
) -> Result<BundleHeader, String> {
    let raw = fs::read(bundle_path)
        .map_err(|e| format!("read bundle {}: {e}", bundle_path.display()))?;
    if let Some(exp) = expected_blake3 {
        let actual = blake3::hash(&raw).to_hex().to_string();
        if !actual.eq_ignore_ascii_case(exp.trim()) {
            return Err(format!(
                "bundle BLAKE3 mismatch: expected {exp}, got {actual}"
            ));
        }
    }
    read_and_check_stream(&raw, None)
}

pub fn unpack_bundle(bundle_path: &Path, dest_dir: &Path) -> Result<BundleHeader, String> {
    let raw = fs::read(bundle_path)
        .map_err(|e| format!("read bundle {}: {e}", bundle_path.display()))?;
    read_and_check_stream(&raw, Some(dest_dir))
}

fn read_and_check_stream(raw: &[u8], extract_to: Option<&Path>) -> Result<BundleHeader, String> {
    if raw.len() < MAGIC.len() || &raw[..MAGIC.len()] != MAGIC {
        return Err("invalid bundle magic (expected HRPCBK01)".into());
    }
    let gz = GzDecoder::new(&raw[MAGIC.len()..]);
    let mut reader = BufReader::new(gz);
    let mut header_line = String::new();
    reader
        .read_line(&mut header_line)
        .map_err(|e| format!("read bundle header: {e}"))?;
    let header: BundleHeader = serde_json::from_str(header_line.trim_end())
        .map_err(|e| format!("parse bundle header: {e}"))?;

    for d in &header.empty_dirs {
        let clean = normalize_rel_path(Path::new(d))?;
        if let Some(dest) = extract_to {
            fs::create_dir_all(dest.join(&clean))
                .map_err(|e| format!("mkdir {}: {e}", clean))?;
        }
    }
    if let Some(dest) = extract_to {
        fs::create_dir_all(dest).map_err(|e| format!("mkdir {}: {e}", dest.display()))?;
    }

    for f in &header.files {
        let clean = normalize_rel_path(Path::new(&f.rel_path))?;
        let mut buf = vec![0u8; f.size_bytes as usize];
        reader
            .read_exact(&mut buf)
            .map_err(|e| format!("read bundle entry '{clean}': {e}"))?;
        let actual_hash = blake3::hash(&buf).to_hex().to_string();
        if actual_hash != f.blake3 {
            return Err(format!(
                "corrupted bundle entry '{clean}': expected {}, got {actual_hash}",
                f.blake3
            ));
        }
        if let Some(dest) = extract_to {
            let target = dest.join(&clean);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
            }
            fs::write(&target, &buf)
                .map_err(|e| format!("write {}: {e}", target.display()))?;
        }
    }

    Ok(header)
}
