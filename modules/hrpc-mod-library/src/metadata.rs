//! HRPC Vault-Owned Game Art Management System & Online Metadata Providers.
//!
//! All artwork (covers, backdrops, clear logos) is stored inside `<vault>/artwork/<game_id>/`
//! so HRPC never depends on external frontends like LaunchBox at runtime.
//! Online databases: IGDB (Twitch OAuth2) → SteamGridDB → Steam Storefront (zero-key fallback).

use crate::catalog::{CatalogData, GameEntry};
use crate::config::LibraryConfig;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

const MAX_ART_BYTES: usize = 15 * 1024 * 1024;

pub fn vault_artwork_dir(vault: &Path, game_id: &str) -> PathBuf {
    vault.join("artwork").join(game_id)
}

fn normalize_art_kind(kind: &str) -> Result<&'static str, String> {
    match kind.trim().to_ascii_lowercase().as_str() {
        "cover" | "box" | "poster" => Ok("cover"),
        "backdrop" | "bg" | "fanart" | "hero" => Ok("backdrop"),
        "logo" | "clear_logo" => Ok("logo"),
        other => Err(format!("invalid artwork kind '{other}' (use cover|backdrop|logo)")),
    }
}

fn detect_ext(path_or_url: &str, content_type: Option<&str>) -> &'static str {
    if let Some(ct) = content_type {
        let lower = ct.to_ascii_lowercase();
        if lower.contains("webp") {
            return "webp";
        }
        if lower.contains("png") {
            return "png";
        }
        if lower.contains("jpeg") || lower.contains("jpg") {
            return "jpg";
        }
    }
    let clean = path_or_url.split('?').next().unwrap_or(path_or_url).to_ascii_lowercase();
    if clean.ends_with(".webp") {
        "webp"
    } else if clean.ends_with(".png") {
        "png"
    } else {
        "jpg"
    }
}

/// Copies a local image file into HRPC's owned `<vault>/artwork/<game_id>/<kind>.<ext>` store.
pub fn import_artwork_into_vault(
    vault: &Path,
    game_id: &str,
    kind: &str,
    src_path: &Path,
) -> Result<PathBuf, String> {
    let k = normalize_art_kind(kind)?;
    if !src_path.is_file() {
        return Err(format!("source artwork not found: {}", src_path.display()));
    }
    let ext = detect_ext(&src_path.to_string_lossy(), None);
    let dir = vault_artwork_dir(vault, game_id);
    fs::create_dir_all(&dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    let dest = dir.join(format!("{k}.{ext}"));
    // Avoid copying onto itself if already at exact destination.
    if fs::canonicalize(src_path).ok() == fs::canonicalize(&dest).ok() {
        return Ok(dest);
    }
    fs::copy(src_path, &dest)
        .map_err(|e| format!("copy artwork {} -> {}: {e}", src_path.display(), dest.display()))?;
    Ok(dest)
}

/// Downloads an image from an HTTP(S) URL into `<vault>/artwork/<game_id>/<kind>.<ext>`.
pub fn import_artwork_from_url_blocking(
    rt: &tokio::runtime::Handle,
    vault: &Path,
    game_id: &str,
    kind: &str,
    url: &str,
) -> Result<PathBuf, String> {
    let k = normalize_art_kind(kind)?;
    let trimmed = url.trim();
    if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
        return Err("artwork URL must start with http:// or https://".into());
    }
    let dir = vault_artwork_dir(vault, game_id);
    let owned_url = trimmed.to_string();
    rt.block_on(async move {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| format!("http client: {e}"))?;
        let resp = client
            .get(&owned_url)
            .send()
            .await
            .map_err(|e| format!("download image: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("image HTTP {}", resp.status()));
        }
        let ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let bytes = resp.bytes().await.map_err(|e| format!("read bytes: {e}"))?;
        if bytes.is_empty() {
            return Err("downloaded image is empty".into());
        }
        if bytes.len() > MAX_ART_BYTES {
            return Err(format!("image exceeds {MAX_ART_BYTES} byte limit"));
        }
        let ext = detect_ext(&owned_url, ct.as_deref());
        fs::create_dir_all(&dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
        let dest = dir.join(format!("{k}.{ext}"));
        fs::write(&dest, &bytes).map_err(|e| format!("write {}: {e}", dest.display()))?;
        Ok(dest)
    })
}

/// Migrates any external artwork paths (e.g. from one-time LaunchBox import) into `<vault>/artwork/`.
/// Clears stale missing pointers and removes runtime `launchbox_local` provider labels.
pub fn migrate_external_artwork_to_vault(vault: &Path, catalog: &mut CatalogData) -> Value {
    let art_root = vault.join("artwork");
    let _ = fs::create_dir_all(&art_root);
    let canon_root = fs::canonicalize(&art_root).unwrap_or_else(|_| art_root.clone());

    let mut games_migrated = 0usize;
    let mut files_copied = 0usize;
    let mut stale_cleared = 0usize;

    for game in catalog.games.values_mut() {
        let mut touched = false;
        let slots: [(&str, &mut Option<String>); 3] = [
            ("cover", &mut game.metadata.cover_local_path),
            ("backdrop", &mut game.metadata.backdrop_local_path),
            ("logo", &mut game.metadata.clear_logo_local_path),
        ];
        for (kind, field) in slots {
            let Some(raw) = field.clone() else {
                continue;
            };
            let p = PathBuf::from(&raw);
            if let Ok(cp) = fs::canonicalize(&p) {
                if cp.starts_with(&canon_root) {
                    continue;
                }
                match import_artwork_into_vault(vault, &game.id, kind, &cp) {
                    Ok(new_path) => {
                        *field = Some(new_path.to_string_lossy().to_string());
                        files_copied += 1;
                        touched = true;
                    }
                    Err(_) => {
                        *field = None;
                        stale_cleared += 1;
                        touched = true;
                    }
                }
            } else {
                *field = None;
                stale_cleared += 1;
                touched = true;
            }
        }
        if game.metadata.provider.eq_ignore_ascii_case("launchbox_local") {
            game.metadata.provider = "imported".into();
            touched = true;
        }
        if touched {
            games_migrated += 1;
            game.updated_at_utc = chrono::Utc::now().to_rfc3339();
        }
    }

    json!({
        "ok": true,
        "artwork_vault_dir": art_root,
        "games_migrated": games_migrated,
        "files_copied": files_copied,
        "stale_cleared": stale_cleared,
    })
}

pub fn providers_status_json(cfg: &LibraryConfig) -> Value {
    let igdb_ok = !cfg.metadata.igdb_client_id.trim().is_empty()
        && !cfg.metadata.igdb_client_secret.trim().is_empty();
    let sgdb_ok = !cfg.metadata.steamgriddb_api_key.trim().is_empty();
    json!({
        "providers_order": cfg.metadata.providers_order,
        "recommended_stack": ["igdb", "steamgriddb", "steam_store", "hasheous (future)", "retroachievements (future)"],
        "artwork_store": cfg.vault_path().join("artwork"),
        "providers": [
            {
                "id": "igdb",
                "name": "IGDB (Twitch API)",
                "enabled": igdb_ok,
                "configured": igdb_ok,
                "requires_key": true,
                "role": "Primary cross-platform metadata, release dates, genres, studios, and covers",
            },
            {
                "id": "steamgriddb",
                "name": "SteamGridDB",
                "enabled": sgdb_ok,
                "configured": sgdb_ok,
                "requires_key": true,
                "role": "Uniform 600x900 vertical grid cards, hero backdrops, and clear logos",
            },
            {
                "id": "steam_store",
                "name": "Steam Storefront (Zero-Key Fallback)",
                "enabled": true,
                "configured": true,
                "requires_key": false,
                "role": "Automatic online cover & hero art lookup for PC titles with no API key required",
            },
            {
                "id": "hasheous",
                "name": "Hasheous (ROM Hash Proxy)",
                "enabled": false,
                "configured": false,
                "requires_key": false,
                "role": "Future Phase: hash-based ROM matching for console/emulated libraries",
            },
            {
                "id": "retroachievements",
                "name": "RetroAchievements",
                "enabled": false,
                "configured": false,
                "requires_key": true,
                "role": "Future Phase: retro console achievement tracking",
            }
        ]
    })
}

pub fn enrich_game_blocking(
    rt: &tokio::runtime::Handle,
    cfg: &LibraryConfig,
    game: &mut GameEntry,
) -> Result<Value, String> {
    let vault = cfg.vault_path();
    let art_dir = vault_artwork_dir(&vault, &game.id);
    let igdb_id = cfg.metadata.igdb_client_id.trim().to_string();
    let igdb_secret = cfg.metadata.igdb_client_secret.trim().to_string();
    let sgdb_key = cfg.metadata.steamgriddb_api_key.trim().to_string();
    let title = game.title.clone();
    let steam_app_id = game.metadata.steam_app_id.clone();

    let res = rt.block_on(async {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| format!("http client: {e}"))?;

        let mut out = EnrichmentPatch::default();

        if !igdb_id.is_empty() && !igdb_secret.is_empty() {
            if let Ok(patch) =
                fetch_igdb(&client, &igdb_id, &igdb_secret, &title, &art_dir).await
            {
                out.merge(patch);
                out.sources.push("igdb".into());
            }
        }

        if !sgdb_key.is_empty() {
            if let Ok(patch) =
                fetch_steamgriddb(&client, &sgdb_key, &title, &art_dir).await
            {
                out.merge_art_if_missing(patch);
                out.sources.push("steamgriddb".into());
            }
        }

        // Zero-key online fallback via Steam Storefront for missing cover/backdrop art.
        if out.cover_local_path.is_none() || out.backdrop_local_path.is_none() {
            if let Ok(patch) =
                fetch_steam_store_fallback(&client, &title, steam_app_id.as_deref(), &art_dir).await
            {
                out.merge_art_if_missing(patch);
                if !out.sources.contains(&"steam_store".to_string()) {
                    out.sources.push("steam_store".into());
                }
            }
        }

        Ok::<EnrichmentPatch, String>(out)
    })?;

    if let Some(id) = res.igdb_id {
        game.metadata.igdb_id = Some(id);
    }
    if let Some(id) = res.steamgriddb_id {
        game.metadata.steamgriddb_id = Some(id);
    }
    if let Some(id) = res.steam_app_id
        && game.metadata.steam_app_id.is_none()
    {
        game.metadata.steam_app_id = Some(id);
    }
    if let Some(desc) = res.description
        && !desc.is_empty()
    {
        game.metadata.description = desc;
    }
    if let Some(dev) = res.developer
        && !dev.is_empty()
    {
        game.metadata.developer = dev;
    }
    if let Some(genre) = res.genre
        && !genre.is_empty()
    {
        game.metadata.genre = genre;
    }
    if let Some(c) = res.cover_local_path {
        game.metadata.cover_local_path = Some(c);
    }
    if let Some(b) = res.backdrop_local_path {
        game.metadata.backdrop_local_path = Some(b);
    }

    let used = res.sources;
    if !used.is_empty() {
        game.metadata.provider = used.join("+");
        game.metadata.updated_at_utc = Some(chrono::Utc::now().to_rfc3339());
        game.updated_at_utc = chrono::Utc::now().to_rfc3339();
    }

    Ok(json!({
        "ok": true,
        "game_id": game.id,
        "providers_used": used,
        "metadata": game.metadata,
    }))
}

#[derive(Default)]
struct EnrichmentPatch {
    igdb_id: Option<u64>,
    steamgriddb_id: Option<u64>,
    steam_app_id: Option<String>,
    description: Option<String>,
    developer: Option<String>,
    genre: Option<String>,
    cover_local_path: Option<String>,
    backdrop_local_path: Option<String>,
    sources: Vec<String>,
}

impl EnrichmentPatch {
    fn merge(&mut self, other: Self) {
        self.igdb_id = other.igdb_id.or(self.igdb_id);
        self.steamgriddb_id = other.steamgriddb_id.or(self.steamgriddb_id);
        self.steam_app_id = other.steam_app_id.or_else(|| self.steam_app_id.take());
        self.description = other.description.or_else(|| self.description.take());
        self.developer = other.developer.or_else(|| self.developer.take());
        self.genre = other.genre.or_else(|| self.genre.take());
        self.cover_local_path = other.cover_local_path.or_else(|| self.cover_local_path.take());
        self.backdrop_local_path = other
            .backdrop_local_path
            .or_else(|| self.backdrop_local_path.take());
    }

    fn merge_art_if_missing(&mut self, other: Self) {
        self.steamgriddb_id = other.steamgriddb_id.or(self.steamgriddb_id);
        self.steam_app_id = other.steam_app_id.or_else(|| self.steam_app_id.take());
        if self.cover_local_path.is_none() {
            self.cover_local_path = other.cover_local_path;
        }
        if self.backdrop_local_path.is_none() {
            self.backdrop_local_path = other.backdrop_local_path;
        }
    }
}

async fn download_to_vault(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
) -> Result<String, String> {
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("download image: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("image HTTP {}", resp.status()));
    }
    let bytes = resp.bytes().await.map_err(|e| format!("read bytes: {e}"))?;
    if bytes.is_empty() || bytes.len() > MAX_ART_BYTES {
        return Err("invalid image size".into());
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    fs::write(dest, &bytes).map_err(|e| format!("write {}: {e}", dest.display()))?;
    Ok(dest.to_string_lossy().to_string())
}

async fn fetch_steam_store_fallback(
    client: &reqwest::Client,
    title: &str,
    existing_appid: Option<&str>,
    art_dir: &Path,
) -> Result<EnrichmentPatch, String> {
    let appid = if let Some(id) = existing_appid.map(str::trim).filter(|s| !s.is_empty()) {
        id.to_string()
    } else {
        let encoded = utf8_percent_encode(title, NON_ALPHANUMERIC).to_string();
        let search_url = format!(
            "https://store.steampowered.com/api/storesearch/?term={encoded}&l=english&cc=us"
        );
        let resp = client
            .get(&search_url)
            .send()
            .await
            .map_err(|e| format!("steam search: {e}"))?;
        let val: Value = resp.json().await.map_err(|e| format!("steam json: {e}"))?;
        let first_id = val["items"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|item| item["id"].as_u64())
            .ok_or_else(|| "no steam match".to_string())?;
        first_id.to_string()
    };

    let mut patch = EnrichmentPatch {
        steam_app_id: Some(appid.clone()),
        ..Default::default()
    };
    let cover_url = format!(
        "https://shared.cloudflare.steamstatic.com/store_item_assets/steam/apps/{appid}/library_600x900_2x.jpg"
    );
    if let Ok(local) = download_to_vault(client, &cover_url, &art_dir.join("cover.jpg")).await {
        patch.cover_local_path = Some(local);
    }
    let hero_url = format!(
        "https://shared.cloudflare.steamstatic.com/store_item_assets/steam/apps/{appid}/library_hero.jpg"
    );
    if let Ok(local) = download_to_vault(client, &hero_url, &art_dir.join("backdrop.jpg")).await {
        patch.backdrop_local_path = Some(local);
    }
    if patch.cover_local_path.is_none() && patch.backdrop_local_path.is_none() {
        return Err("no steam cdn artwork available".into());
    }
    Ok(patch)
}

async fn fetch_igdb(
    client: &reqwest::Client,
    client_id: &str,
    client_secret: &str,
    title: &str,
    art_dir: &Path,
) -> Result<EnrichmentPatch, String> {
    let tok_resp = client
        .post("https://id.twitch.tv/oauth2/token")
        .form(&[
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("grant_type", "client_credentials"),
        ])
        .send()
        .await
        .map_err(|e| format!("twitch oauth: {e}"))?;
    let tok_json: Value = tok_resp.json().await.map_err(|e| format!("token json: {e}"))?;
    let token = tok_json["access_token"]
        .as_str()
        .ok_or_else(|| "twitch token missing access_token".to_string())?;

    let escaped = title.replace('"', "\\\"");
    let query = format!(
        "search \"{escaped}\"; fields name,summary,cover.image_id,genres.name,involved_companies.company.name,involved_companies.developer,screenshots.image_id; limit 3;"
    );
    let resp = client
        .post("https://api.igdb.com/v4/games")
        .header("Client-ID", client_id)
        .header("Authorization", format!("Bearer {token}"))
        .body(query)
        .send()
        .await
        .map_err(|e| format!("igdb query: {e}"))?;
    let arr: Vec<Value> = resp.json().await.map_err(|e| format!("igdb json: {e}"))?;
    let first = arr.into_iter().next().ok_or_else(|| "no igdb match".to_string())?;

    let mut patch = EnrichmentPatch {
        igdb_id: first["id"].as_u64(),
        description: first["summary"].as_str().map(str::to_string),
        genre: first["genres"]
            .as_array()
            .and_then(|g| g.first())
            .and_then(|x| x["name"].as_str())
            .map(str::to_string),
        developer: first["involved_companies"]
            .as_array()
            .and_then(|c| {
                c.iter()
                    .find(|item| item["developer"].as_bool() == Some(true))
                    .or_else(|| c.first())
            })
            .and_then(|c| c["company"]["name"].as_str())
            .map(str::to_string),
        ..Default::default()
    };

    if let Some(img_id) = first["cover"]["image_id"].as_str() {
        let url = format!("https://images.igdb.com/igdb/image/upload/t_cover_big/{img_id}.jpg");
        if let Ok(local) = download_to_vault(client, &url, &art_dir.join("cover.jpg")).await {
            patch.cover_local_path = Some(local);
        }
    }
    if let Some(img_id) = first["screenshots"]
        .as_array()
        .and_then(|s| s.first())
        .and_then(|x| x["image_id"].as_str())
    {
        let url = format!("https://images.igdb.com/igdb/image/upload/t_screenshot_big/{img_id}.jpg");
        if let Ok(local) = download_to_vault(client, &url, &art_dir.join("backdrop.jpg")).await {
            patch.backdrop_local_path = Some(local);
        }
    }

    Ok(patch)
}

async fn fetch_steamgriddb(
    client: &reqwest::Client,
    api_key: &str,
    title: &str,
    art_dir: &Path,
) -> Result<EnrichmentPatch, String> {
    let encoded = utf8_percent_encode(title, NON_ALPHANUMERIC).to_string();
    let search_url = format!("https://www.steamgriddb.com/api/v2/search/autocomplete/{encoded}");
    let resp = client
        .get(&search_url)
        .bearer_auth(api_key)
        .send()
        .await
        .map_err(|e| format!("sgdb search: {e}"))?;
    let val: Value = resp.json().await.map_err(|e| format!("sgdb json: {e}"))?;
    let game_id = val["data"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|g| g["id"].as_u64())
        .ok_or_else(|| "no steamgriddb match".to_string())?;

    let mut patch = EnrichmentPatch {
        steamgriddb_id: Some(game_id),
        ..Default::default()
    };

    let grid_url = format!(
        "https://www.steamgriddb.com/api/v2/grids/game/{game_id}?dimensions=600x900"
    );
    if let Ok(r) = client.get(&grid_url).bearer_auth(api_key).send().await
        && let Ok(j) = r.json::<Value>().await
        && let Some(img_url) = j["data"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|x| x["url"].as_str())
        && let Ok(local) = download_to_vault(client, img_url, &art_dir.join("cover.png")).await
    {
        patch.cover_local_path = Some(local);
    }

    let hero_url = format!("https://www.steamgriddb.com/api/v2/heroes/game/{game_id}");
    if let Ok(r) = client.get(&hero_url).bearer_auth(api_key).send().await
        && let Ok(j) = r.json::<Value>().await
        && let Some(img_url) = j["data"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|x| x["url"].as_str())
        && let Ok(local) = download_to_vault(client, img_url, &art_dir.join("backdrop.png")).await
    {
        patch.backdrop_local_path = Some(local);
    }

    Ok(patch)
}
