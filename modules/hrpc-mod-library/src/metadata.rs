//! Pluggable Metadata Enrichment: LaunchBox Local + IGDB (Twitch OAuth2) + SteamGridDB.

use crate::catalog::{self, GameEntry};
use crate::config::LibraryConfig;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub fn providers_status_json(cfg: &LibraryConfig) -> Value {
    let igdb_ok = !cfg.metadata.igdb_client_id.trim().is_empty()
        && !cfg.metadata.igdb_client_secret.trim().is_empty();
    let sgdb_ok = !cfg.metadata.steamgriddb_api_key.trim().is_empty();
    json!({
        "providers_order": cfg.metadata.providers_order,
        "recommended_stack": ["launchbox_local", "igdb", "steamgriddb", "hasheous (future)", "retroachievements (future)"],
        "providers": [
            {
                "id": "launchbox_local",
                "name": "LaunchBox Local XML + Images",
                "enabled": cfg.metadata.launchbox_local_enabled,
                "configured": !cfg.launchbox_root.trim().is_empty(),
                "requires_key": false,
                "role": "Zero-latency offline baseline metadata, DB IDs, and local cover/fanart",
            },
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
                "role": "Uniform 600x900 vertical grid cards and hero backdrops",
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
    let mut used = Vec::new();

    if cfg.metadata.launchbox_local_enabled && !cfg.launchbox_root.trim().is_empty() {
        let lb_root = PathBuf::from(cfg.launchbox_root.trim());
        let (cover, bg, logo) =
            catalog::resolve_launchbox_artwork(&lb_root, &game.platform, &game.title);
        if cover.is_some() {
            game.metadata.cover_local_path = cover;
        }
        if bg.is_some() {
            game.metadata.backdrop_local_path = bg;
        }
        if logo.is_some() {
            game.metadata.clear_logo_local_path = logo;
        }
        used.push("launchbox_local".to_string());
    }

    let vault = cfg.vault_path();
    let cache_dir = vault.join("metadata_cache").join(&game.id);
    let igdb_id = cfg.metadata.igdb_client_id.trim().to_string();
    let igdb_secret = cfg.metadata.igdb_client_secret.trim().to_string();
    let sgdb_key = cfg.metadata.steamgriddb_api_key.trim().to_string();
    let title = game.title.clone();

    if (!igdb_id.is_empty() && !igdb_secret.is_empty()) || !sgdb_key.is_empty() {
        let res = rt.block_on(async {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .build()
                .map_err(|e| format!("http client: {e}"))?;

            let mut out = EnrichmentPatch::default();

            if !igdb_id.is_empty() && !igdb_secret.is_empty() {
                if let Ok(patch) =
                    fetch_igdb(&client, &igdb_id, &igdb_secret, &title, &cache_dir).await
                {
                    out.merge(patch);
                    out.sources.push("igdb".into());
                }
            }

            if !sgdb_key.is_empty() {
                if let Ok(patch) =
                    fetch_steamgriddb(&client, &sgdb_key, &title, &cache_dir).await
                {
                    out.merge_art_if_missing(patch);
                    out.sources.push("steamgriddb".into());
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
        used.extend(res.sources);
    }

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
        if self.cover_local_path.is_none() {
            self.cover_local_path = other.cover_local_path;
        }
        if self.backdrop_local_path.is_none() {
            self.backdrop_local_path = other.backdrop_local_path;
        }
    }
}

async fn download_to_cache(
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
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    fs::write(dest, &bytes).map_err(|e| format!("write {}: {e}", dest.display()))?;
    Ok(dest.to_string_lossy().to_string())
}

async fn fetch_igdb(
    client: &reqwest::Client,
    client_id: &str,
    client_secret: &str,
    title: &str,
    cache_dir: &Path,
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
        if let Ok(local) = download_to_cache(client, &url, &cache_dir.join("igdb_cover.jpg")).await {
            patch.cover_local_path = Some(local);
        }
    }
    if let Some(img_id) = first["screenshots"]
        .as_array()
        .and_then(|s| s.first())
        .and_then(|x| x["image_id"].as_str())
    {
        let url = format!("https://images.igdb.com/igdb/image/upload/t_screenshot_big/{img_id}.jpg");
        if let Ok(local) = download_to_cache(client, &url, &cache_dir.join("igdb_bg.jpg")).await {
            patch.backdrop_local_path = Some(local);
        }
    }

    Ok(patch)
}

async fn fetch_steamgriddb(
    client: &reqwest::Client,
    api_key: &str,
    title: &str,
    cache_dir: &Path,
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
        && let Ok(local) = download_to_cache(client, img_url, &cache_dir.join("sgdb_cover.png")).await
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
        && let Ok(local) = download_to_cache(client, img_url, &cache_dir.join("sgdb_hero.png")).await
    {
        patch.backdrop_local_path = Some(local);
    }

    Ok(patch)
}
