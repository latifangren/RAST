//! CasaOS-compatible App Store (separate second app market alongside
//! RAST's native Package Center).
//!
//! Syncs `.zip` store feeds (`casaos.app/store/main.zip`, BigBearCasaOS,
//! LinuxServer, or admin-added custom URLs), parses `category-list.json`,
//! `recommend-list.json`, and `Apps/<App>/docker-compose.yml` (`x-casaos`
//! metadata), and stores the catalog in SQLite without needing any running
//! CasaOS service.

pub mod template;
pub mod yaml;

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Cursor, Read},
    net::{IpAddr, SocketAddr, ToSocketAddrs},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqlitePool};
use zip::ZipArchive;

use crate::{
    db::now_secs,
    error::{AppError, AppResult},
};

const MAX_ZIP_BYTES: usize = 64 * 1024 * 1024;
const MAX_ZIP_ENTRIES: usize = 20_000;
const MAX_ENTRY_BYTES: usize = 2 * 1024 * 1024;
const MAX_REDIRECTS: usize = 6;
const USER_AGENT: &str = concat!("rast/", env!("CARGO_PKG_VERSION"), " (casaos-store)");

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CasaStoreSource {
    pub id: String,
    pub name: String,
    pub url: String,
    pub kind: String,
    pub enabled: bool,
    pub last_synced_at: Option<i64>,
    pub last_error: String,
    pub app_count: i64,
    pub sha256: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CasaStoreCategory {
    pub name: String,
    pub font: String,
    pub description: String,
    pub app_count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CasaStoreAppSummary {
    pub id: String,
    pub source_id: String,
    pub source_name: String,
    pub app_id: String,
    pub title: String,
    pub tagline: String,
    pub category: String,
    pub developer: String,
    pub icon_url: String,
    pub thumbnail_url: String,
    pub architectures: Vec<String>,
    pub port_map: String,
    pub scheme: String,
    pub index_path: String,
    pub featured: bool,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CasaStoreAppDetail {
    pub id: String,
    pub source_id: String,
    pub source_name: String,
    pub app_id: String,
    pub title: String,
    pub tagline: String,
    pub description: String,
    pub category: String,
    pub developer: String,
    pub author: String,
    pub icon_url: String,
    pub thumbnail_url: String,
    pub screenshots: Vec<String>,
    pub architectures: Vec<String>,
    pub main_service: String,
    pub port_map: String,
    pub scheme: String,
    pub index_path: String,
    pub tips: Value,
    pub compose_yaml: String,
    pub raw_metadata: Value,
    pub featured: bool,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppQuery {
    pub q: Option<String>,
    pub category: Option<String>,
    pub source_id: Option<String>,
    pub featured: Option<bool>,
    pub page: Option<i64>,
    pub per_page: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppListPage {
    pub items: Vec<CasaStoreAppSummary>,
    pub total: i64,
    pub page: i64,
    pub per_page: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncSourceResult {
    pub source_id: String,
    pub name: String,
    pub status: String,
    pub app_count: usize,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ParsedStoreApp {
    pub app_id: String,
    pub title: String,
    pub tagline: String,
    pub description: String,
    pub category: String,
    pub developer: String,
    pub author: String,
    pub icon_url: String,
    pub thumbnail_url: String,
    pub screenshots: Vec<String>,
    pub architectures: Vec<String>,
    pub main_service: String,
    pub port_map: String,
    pub scheme: String,
    pub index_path: String,
    pub tips: Value,
    pub compose_yaml: String,
    pub raw_metadata: Value,
    pub featured: bool,
}

#[derive(Debug, Clone)]
pub struct ParsedCategory {
    pub name: String,
    pub font: String,
    pub description: String,
}

#[derive(Debug, Clone)]
pub struct ParsedStoreCatalog {
    pub categories: Vec<ParsedCategory>,
    pub apps: Vec<ParsedStoreApp>,
    pub skipped: usize,
}

/// Validate a store feed URL: only `https://` or `http://`, rejecting
/// loopback, link-local / cloud metadata (`169.254.0.0/16`), and invalid URLs.
pub fn validate_store_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 1024 {
        return Err("store URL must be 1..1024 characters".into());
    }
    let rest = if let Some(r) = trimmed.strip_prefix("https://") {
        r
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        r
    } else {
        return Err("store URL must start with https:// or http://".into());
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err("invalid store URL host".into());
    }
    let host = if authority.starts_with('[') {
        authority
            .split(']')
            .next()
            .unwrap_or("")
            .trim_start_matches('[')
    } else {
        authority.split(':').next().unwrap_or("")
    };
    if host.is_empty() {
        return Err("missing host in store URL".into());
    }
    let lower = host.to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".localhost") || lower.ends_with(".local") {
        return Err("loopback or local mDNS hosts are not allowed".into());
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_blocked_ip(ip) {
            return Err("loopback or link-local IP addresses are not allowed".into());
        }
    }
    Ok(trimmed.to_string())
}

fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_link_local()
                || v4.is_private()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.octets()[0] == 0
                || v4.octets()[0] >= 224
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_blocked_ip(IpAddr::V4(mapped));
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || (v6.segments()[0] & 0xffc0) == 0xfe80
                || (v6.segments()[0] & 0xfe00) == 0xfc00
        }
    }
}

fn resolve_public_addresses(host_port: &str) -> Result<Vec<SocketAddr>, String> {
    let addresses: Vec<_> = host_port
        .to_socket_addrs()
        .map_err(|error| format!("cannot resolve store host: {error}"))?
        .collect();
    if addresses.is_empty() {
        return Err("store host resolved to no addresses".into());
    }
    if let Some(blocked) = addresses.iter().find(|addr| is_blocked_ip(addr.ip())) {
        return Err(format!(
            "store host resolves to blocked IP {}",
            blocked.ip()
        ));
    }
    Ok(addresses)
}

fn verify_resolved_host(url: &str) -> Result<Vec<SocketAddr>, String> {
    validate_store_url(url)?;
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or("");
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let port: u16 = if url.starts_with("https://") { 443 } else { 80 };
    let host_port = if authority.contains(':') {
        authority.to_string()
    } else {
        format!("{authority}:{port}")
    };
    resolve_public_addresses(&host_port)
}

/// Download a `.zip` store archive with redirect checks and size bounds.
/// Returns `Ok(None)` when `304 Not Modified` matches `etag`.
pub fn download_store_zip(
    url: &str,
    etag: Option<&str>,
) -> Result<Option<(Vec<u8>, String, String)>, String> {
    verify_resolved_host(url)?;
    let agent = ureq::Agent::with_parts(
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(60)))
            .max_redirects(0)
            .http_status_as_error(false)
            .build(),
        ureq::unversioned::transport::DefaultConnector::new(),
        StoreResolver,
    );

    let mut current = url.to_string();
    for hop in 0..=MAX_REDIRECTS {
        verify_resolved_host(&current)?;
        let mut req = agent.get(&current).header("User-Agent", USER_AGENT);
        if hop == 0 {
            if let Some(tag) = etag.filter(|s| !s.is_empty()) {
                req = req.header("If-None-Match", tag);
            }
        }
        let resp = req.call().map_err(|e| format!("download failed: {e}"))?;
        let status = resp.status().as_u16();
        if status == 304 {
            return Ok(None);
        }
        if (300..400).contains(&status) {
            if hop == MAX_REDIRECTS {
                return Err("too many HTTP redirects".into());
            }
            let loc = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| format!("redirect ({status}) without Location header"))?;
            current = resolve_redirect_url(&current, loc)?;
            continue;
        }
        if !(200..300).contains(&status) {
            return Err(format!("store URL returned HTTP {status}"));
        }

        let new_etag = resp
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let mut reader = resp
            .into_body()
            .into_reader()
            .take((MAX_ZIP_BYTES + 1) as u64);
        let mut bytes = Vec::new();
        reader
            .read_to_end(&mut bytes)
            .map_err(|e| format!("cannot read archive response: {e}"))?;
        if bytes.len() > MAX_ZIP_BYTES {
            return Err(format!("store archive exceeds {MAX_ZIP_BYTES} bytes"));
        }
        let sha256 = hex::encode(Sha256::digest(&bytes));
        return Ok(Some((bytes, sha256, new_etag)));
    }
    Err("too many HTTP redirects".into())
}

#[derive(Debug)]
struct StoreResolver;

impl ureq::unversioned::resolver::Resolver for StoreResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        _config: &ureq::config::Config,
        _timeout: ureq::unversioned::transport::NextTimeout,
    ) -> Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let scheme = uri.scheme().ok_or(ureq::Error::HostNotFound)?;
        let authority = uri.authority().ok_or(ureq::Error::HostNotFound)?;
        let host_port =
            ureq::unversioned::resolver::DefaultResolver::host_and_port(scheme, authority)
                .ok_or(ureq::Error::HostNotFound)?;
        let addresses =
            resolve_public_addresses(&host_port).map_err(|_| ureq::Error::HostNotFound)?;
        let mut resolved =
            ureq::unversioned::resolver::ArrayVec::from_fn(|_| SocketAddr::from(([0, 0, 0, 0], 0)));
        for address in addresses.into_iter().take(16) {
            resolved.push(address);
        }
        if resolved.is_empty() {
            return Err(ureq::Error::HostNotFound);
        }
        Ok(resolved)
    }
}

fn resolve_redirect_url(base: &str, location: &str) -> Result<String, String> {
    if location.starts_with("https://") || location.starts_with("http://") {
        return validate_store_url(location);
    }
    if location.starts_with('/') {
        let scheme_end = base
            .find("://")
            .ok_or_else(|| "invalid base URL".to_string())?;
        let after_scheme = &base[scheme_end + 3..];
        let host_end = after_scheme
            .find(['/', '?', '#'])
            .map(|i| scheme_end + 3 + i)
            .unwrap_or(base.len());
        return validate_store_url(&format!("{}{}", &base[..host_end], location));
    }
    Err(format!("unsupported redirect target: {location}"))
}

/// Parse a CasaOS `.zip` catalog archive in memory.
pub fn parse_store_zip_bytes(zip_bytes: &[u8]) -> Result<ParsedStoreCatalog, String> {
    if zip_bytes.len() > MAX_ZIP_BYTES {
        return Err("zip archive exceeds size limit".into());
    }
    let cursor = Cursor::new(zip_bytes);
    let mut archive = ZipArchive::new(cursor).map_err(|e| format!("invalid zip archive: {e}"))?;
    if archive.len() > MAX_ZIP_ENTRIES {
        return Err(format!("zip archive exceeds {MAX_ZIP_ENTRIES} entries"));
    }

    // Collect sanitized paths and detect the store root prefix containing `Apps/`.
    let mut entries: Vec<(usize, String)> = Vec::new();
    let mut apps_prefixes: BTreeSet<String> = BTreeSet::new();

    for i in 0..archive.len() {
        let file = archive
            .by_index(i)
            .map_err(|e| format!("corrupt zip entry: {e}"))?;
        if file.is_dir() || is_zip_symlink(&file) {
            continue;
        }
        let name = file
            .name()
            .map_err(|e| format!("invalid zip entry name: {e}"))?
            .replace('\\', "/");
        if name.starts_with('/') || name.split('/').any(|seg| seg == ".." || seg == ".") {
            continue;
        }
        if let Some(pos) = name.find("/Apps/") {
            apps_prefixes.insert(format!("{}/", &name[..pos]));
        } else if name.starts_with("Apps/") {
            apps_prefixes.insert(String::new());
        }
        entries.push((i, name));
    }

    // Pick shortest prefix (the store root, e.g. `""` or `"big-bear-casaos-master/"`).
    let root_prefix = apps_prefixes
        .into_iter()
        .min_by_key(|p| p.len())
        .ok_or_else(|| "archive does not contain an Apps/ directory".to_string())?;

    let mut categories_raw: Option<String> = None;
    let mut recommend_raw: Option<String> = None;
    let mut compose_files: BTreeMap<String, String> = BTreeMap::new();

    for (idx, path) in entries {
        let Some(rel) = path.strip_prefix(&root_prefix) else {
            continue;
        };
        if rel == "category-list.json" {
            let mut file = archive.by_index(idx).map_err(|e| e.to_string())?;
            categories_raw = read_bounded_utf8(&mut file).ok();
            continue;
        }
        if rel == "recommend-list.json" {
            let mut file = archive.by_index(idx).map_err(|e| e.to_string())?;
            recommend_raw = read_bounded_utf8(&mut file).ok();
            continue;
        }
        if let Some(after_apps) = rel.strip_prefix("Apps/") {
            let mut parts = after_apps.split('/');
            let Some(app_dir) = parts.next() else {
                continue;
            };
            let Some(filename) = parts.next() else {
                continue;
            };
            if parts.next().is_some() || app_dir.is_empty() {
                continue;
            }
            if filename == "docker-compose.yml" || filename == "docker-compose.yaml" {
                let mut file = archive.by_index(idx).map_err(|e| e.to_string())?;
                if let Ok(text) = read_bounded_utf8(&mut file) {
                    // Prefer `.yml` if both exist.
                    if filename == "docker-compose.yml" || !compose_files.contains_key(app_dir) {
                        compose_files.insert(app_dir.to_string(), text);
                    }
                }
            }
        }
    }

    let categories = categories_raw
        .as_deref()
        .map(parse_category_list)
        .unwrap_or_default();
    let recommended: BTreeSet<String> = recommend_raw
        .as_deref()
        .map(parse_recommend_list)
        .unwrap_or_default();

    let mut apps = Vec::with_capacity(compose_files.len());
    let mut skipped = 0usize;
    for (folder, compose_yaml) in compose_files {
        match parse_casa_app_compose(&folder, &compose_yaml, &recommended) {
            Some(app) => apps.push(app),
            None => skipped += 1,
        }
    }

    Ok(ParsedStoreCatalog {
        categories,
        apps,
        skipped,
    })
}

fn is_zip_symlink<R: Read>(file: &zip::read::ZipFile<'_, R>) -> bool {
    file.unix_mode()
        .map(|mode| (mode & 0o170000) == 0o120000)
        .unwrap_or(false)
}

fn read_bounded_utf8<R: Read>(reader: &mut R) -> Result<String, String> {
    let mut buf = Vec::new();
    reader
        .take((MAX_ENTRY_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    if buf.len() > MAX_ENTRY_BYTES {
        return Err("entry exceeds maximum allowed bytes".into());
    }
    String::from_utf8(buf).map_err(|e| e.to_string())
}

fn parse_category_list(raw: &str) -> Vec<ParsedCategory> {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    items
        .into_iter()
        .filter_map(|item| {
            let name = item.get("name")?.as_str()?.trim().to_string();
            if name.is_empty() {
                return None;
            }
            Some(ParsedCategory {
                name,
                font: item
                    .get("font")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                description: item
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string(),
            })
        })
        .collect()
}

fn parse_recommend_list(raw: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(raw) else {
        return out;
    };
    for item in items {
        if let Some(s) = item.as_str() {
            let k = normalize_key(s);
            if !k.is_empty() {
                out.insert(k);
            }
        } else if let Some(s) = item.get("appid").and_then(Value::as_str) {
            let k = normalize_key(s);
            if !k.is_empty() {
                out.insert(k);
            }
        }
    }
    out
}

fn normalize_key(s: &str) -> String {
    s.trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

fn localized_text(val: Option<&Value>) -> String {
    let Some(v) = val else {
        return String::new();
    };
    if let Some(s) = v.as_str() {
        return s.trim().to_string();
    }
    if let Some(map) = v.as_object() {
        for key in ["en_us", "en_US", "en", "default"] {
            if let Some(s) = map.get(key).and_then(Value::as_str) {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
        }
        for v in map.values() {
            if let Some(s) = v.as_str() {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
        }
    }
    String::new()
}

fn string_array(val: Option<&Value>) -> Vec<String> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Parse one CasaOS app's `docker-compose.yml` into catalog metadata.
pub fn parse_casa_app_compose(
    folder_name: &str,
    compose_yaml: &str,
    recommended: &BTreeSet<String>,
) -> Option<ParsedStoreApp> {
    let doc = yaml::parse_yaml(compose_yaml).ok()?;
    let services = doc.get("services").and_then(Value::as_object)?;
    if services.is_empty() {
        return None;
    }

    let app_id = doc
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(folder_name)
        .to_string();

    let meta = doc.get("x-casaos").unwrap_or(&Value::Null);
    let title = {
        let t = localized_text(meta.get("title"));
        if t.is_empty() {
            folder_name.to_string()
        } else {
            t
        }
    };
    let tagline = localized_text(meta.get("tagline"));
    let description = localized_text(meta.get("description"));
    let category = {
        let c = meta
            .get("category")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if c.is_empty() {
            "Other".to_string()
        } else {
            c.to_string()
        }
    };
    let developer = meta
        .get("developer")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let author = meta
        .get("author")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let icon_url = meta
        .get("icon")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let thumbnail_url = meta
        .get("thumbnail")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let screenshots = string_array(meta.get("screenshot_link"));
    let architectures = string_array(meta.get("architectures"));
    let main_service = meta
        .get("main")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| services.keys().next().cloned().unwrap_or_default());
    let port_map = match meta.get("port_map") {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    let scheme = meta
        .get("scheme")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s == "http" || s == "https")
        .unwrap_or_else(|| "http".to_string());
    let index_path = meta
        .get("index")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("/")
        .to_string();
    let tips = meta.get("tips").cloned().unwrap_or_else(|| json!({}));

    let featured = recommended.contains(&normalize_key(folder_name))
        || recommended.contains(&normalize_key(&app_id))
        || recommended.contains(&normalize_key(&title));

    Some(ParsedStoreApp {
        app_id,
        title,
        tagline,
        description,
        category,
        developer,
        author,
        icon_url,
        thumbnail_url,
        screenshots,
        architectures,
        main_service,
        port_map,
        scheme,
        index_path,
        tips,
        compose_yaml: compose_yaml.to_string(),
        raw_metadata: meta.clone(),
        featured,
    })
}

// ---------------------------------------------------------------------------
// Database operations
// ---------------------------------------------------------------------------

pub async fn list_sources(pool: &SqlitePool) -> AppResult<Vec<CasaStoreSource>> {
    let rows = sqlx::query(
        "SELECT id, name, url, kind, enabled, last_synced_at, last_error, app_count, sha256, created_at, updated_at \
         FROM casa_store_sources ORDER BY CASE kind WHEN 'official' THEN 0 WHEN 'community' THEN 1 ELSE 2 END, name ASC",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| AppError::internal(format!("cannot list store sources: {e}")))?;

    Ok(rows.iter().map(source_from_row).collect())
}

fn source_from_row(row: &sqlx::sqlite::SqliteRow) -> CasaStoreSource {
    CasaStoreSource {
        id: row.get("id"),
        name: row.get("name"),
        url: row.get("url"),
        kind: row.get("kind"),
        enabled: row.get::<i64, _>("enabled") != 0,
        last_synced_at: row.get("last_synced_at"),
        last_error: row.get("last_error"),
        app_count: row.get("app_count"),
        sha256: row.get("sha256"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    }
}

pub async fn add_source(pool: &SqlitePool, name: &str, url: &str) -> AppResult<CasaStoreSource> {
    let name = name.trim();
    if name.is_empty() || name.len() > 80 {
        return Err(AppError::bad_request(
            "source name must be 1..80 characters",
        ));
    }
    let clean_url = validate_store_url(url).map_err(AppError::bad_request)?;
    let id = source_slug(name);
    let now = now_secs();

    let exists: Option<(String,)> =
        sqlx::query_as("SELECT id FROM casa_store_sources WHERE url = ? OR id = ?")
            .bind(&clean_url)
            .bind(&id)
            .fetch_optional(pool)
            .await
            .map_err(|e| AppError::internal(format!("cannot check store source: {e}")))?;
    if exists.is_some() {
        return Err(AppError::Conflict(
            "a store source with that name or URL already exists".to_string(),
        ));
    }

    sqlx::query(
        "INSERT INTO casa_store_sources (id, name, url, kind, enabled, created_at, updated_at) \
         VALUES (?, ?, ?, 'custom', 1, ?, ?)",
    )
    .bind(&id)
    .bind(name)
    .bind(&clean_url)
    .bind(now)
    .bind(now)
    .execute(pool)
    .await
    .map_err(|e| AppError::internal(format!("cannot add store source: {e}")))?;

    get_source(pool, &id)
        .await?
        .ok_or_else(|| AppError::internal("created source disappeared"))
}

fn source_slug(name: &str) -> String {
    let base: String = name
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let trimmed = base.trim_matches('-').to_string();
    let prefix = if trimmed.is_empty() {
        "custom".to_string()
    } else {
        trimmed.chars().take(24).collect()
    };
    let suffix = &uuid::Uuid::new_v4().to_string()[..8];
    format!("{prefix}-{suffix}")
}

pub async fn get_source(pool: &SqlitePool, id: &str) -> AppResult<Option<CasaStoreSource>> {
    let row = sqlx::query(
        "SELECT id, name, url, kind, enabled, last_synced_at, last_error, app_count, sha256, created_at, updated_at \
         FROM casa_store_sources WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(|e| AppError::internal(format!("cannot load store source: {e}")))?;
    Ok(row.as_ref().map(source_from_row))
}

pub async fn set_source_enabled(
    pool: &SqlitePool,
    id: &str,
    enabled: bool,
) -> AppResult<CasaStoreSource> {
    let now = now_secs();
    let done =
        sqlx::query("UPDATE casa_store_sources SET enabled = ?, updated_at = ? WHERE id = ?")
            .bind(if enabled { 1 } else { 0 })
            .bind(now)
            .bind(id)
            .execute(pool)
            .await
            .map_err(|e| AppError::internal(format!("cannot update store source: {e}")))?;
    if done.rows_affected() == 0 {
        return Err(AppError::NotFound("store source not found"));
    }
    if !enabled {
        sqlx::query("DELETE FROM casa_store_apps WHERE source_id = ?")
            .bind(id)
            .execute(pool)
            .await
            .map_err(|e| AppError::internal(format!("cannot clear disabled source apps: {e}")))?;
        sqlx::query("UPDATE casa_store_sources SET app_count = 0 WHERE id = ?")
            .bind(id)
            .execute(pool)
            .await
            .map_err(|e| AppError::internal(format!("cannot reset app count: {e}")))?;
        recompute_categories(pool).await?;
    }
    get_source(pool, id)
        .await?
        .ok_or(AppError::NotFound("store source not found"))
}

pub async fn delete_source(pool: &SqlitePool, id: &str) -> AppResult<()> {
    let Some(src) = get_source(pool, id).await? else {
        return Err(AppError::NotFound("store source not found"));
    };
    if src.kind == "official" {
        return Err(AppError::bad_request(
            "cannot delete the official source (disable it instead)",
        ));
    }
    sqlx::query("DELETE FROM casa_store_sources WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await
        .map_err(|e| AppError::internal(format!("cannot delete store source: {e}")))?;
    recompute_categories(pool).await?;
    Ok(())
}

/// Sync all enabled store sources (or a single `source_id`).
pub async fn sync_sources(
    pool: &SqlitePool,
    source_id: Option<&str>,
) -> AppResult<Vec<SyncSourceResult>> {
    let sources = if let Some(id) = source_id {
        let Some(src) = get_source(pool, id).await? else {
            return Err(AppError::NotFound("store source not found"));
        };
        vec![src]
    } else {
        list_sources(pool)
            .await?
            .into_iter()
            .filter(|s| s.enabled)
            .collect()
    };

    let mut results = Vec::with_capacity(sources.len());
    for src in sources {
        let url = src.url.clone();
        let etag = src.sha256.clone();
        let prev_etag =
            sqlx::query_scalar::<_, String>("SELECT etag FROM casa_store_sources WHERE id = ?")
                .bind(&src.id)
                .fetch_optional(pool)
                .await
                .ok()
                .flatten()
                .unwrap_or_default();

        let dl = tokio::task::spawn_blocking(move || {
            download_store_zip(
                &url,
                if prev_etag.is_empty() {
                    None
                } else {
                    Some(&prev_etag)
                },
            )
        })
        .await
        .map_err(|e| AppError::internal(format!("sync task panicked: {e}")))?;

        let now = now_secs();
        match dl {
            Ok(None) => {
                sqlx::query(
                    "UPDATE casa_store_sources SET last_synced_at = ?, last_error = '', updated_at = ? WHERE id = ?",
                )
                .bind(now)
                .bind(now)
                .bind(&src.id)
                .execute(pool)
                .await
                .map_err(|e| AppError::internal(format!("cannot update source timestamp: {e}")))?;
                results.push(SyncSourceResult {
                    source_id: src.id,
                    name: src.name,
                    status: "unchanged".into(),
                    app_count: src.app_count as usize,
                    error: None,
                });
            }
            Ok(Some((bytes, sha256, new_etag))) => {
                if sha256 == etag && src.app_count > 0 {
                    sqlx::query(
                        "UPDATE casa_store_sources SET last_synced_at = ?, last_error = '', etag = ?, updated_at = ? WHERE id = ?",
                    )
                    .bind(now)
                    .bind(&new_etag)
                    .bind(now)
                    .bind(&src.id)
                    .execute(pool)
                    .await
                    .map_err(|e| AppError::internal(format!("cannot update source: {e}")))?;
                    results.push(SyncSourceResult {
                        source_id: src.id,
                        name: src.name,
                        status: "unchanged".into(),
                        app_count: src.app_count as usize,
                        error: None,
                    });
                    continue;
                }

                let parsed = tokio::task::spawn_blocking(move || parse_store_zip_bytes(&bytes))
                    .await
                    .map_err(|e| AppError::internal(format!("parse task panicked: {e}")))?;

                match parsed {
                    Ok(catalog) => {
                        let count =
                            store_parsed_catalog(pool, &src.id, &catalog, &sha256, &new_etag)
                                .await?;
                        results.push(SyncSourceResult {
                            source_id: src.id,
                            name: src.name,
                            status: "synced".into(),
                            app_count: count,
                            error: None,
                        });
                    }
                    Err(err) => {
                        sqlx::query(
                            "UPDATE casa_store_sources SET last_error = ?, updated_at = ? WHERE id = ?",
                        )
                        .bind(&err)
                        .bind(now)
                        .bind(&src.id)
                        .execute(pool)
                        .await
                        .ok();
                        results.push(SyncSourceResult {
                            source_id: src.id,
                            name: src.name,
                            status: "failed".into(),
                            app_count: src.app_count as usize,
                            error: Some(err),
                        });
                    }
                }
            }
            Err(err) => {
                sqlx::query(
                    "UPDATE casa_store_sources SET last_error = ?, updated_at = ? WHERE id = ?",
                )
                .bind(&err)
                .bind(now)
                .bind(&src.id)
                .execute(pool)
                .await
                .ok();
                results.push(SyncSourceResult {
                    source_id: src.id,
                    name: src.name,
                    status: "failed".into(),
                    app_count: src.app_count as usize,
                    error: Some(err),
                });
            }
        }
    }

    recompute_categories(pool).await?;
    Ok(results)
}

/// Persist a parsed store catalog into SQLite for `source_id`.
pub async fn store_parsed_catalog(
    pool: &SqlitePool,
    source_id: &str,
    catalog: &ParsedStoreCatalog,
    sha256: &str,
    etag: &str,
) -> AppResult<usize> {
    let now = now_secs();
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| AppError::internal(format!("cannot start store sync tx: {e}")))?;

    for cat in &catalog.categories {
        sqlx::query(
            "INSERT INTO casa_store_categories (name, font, description, app_count) \
             VALUES (?, ?, ?, 0) \
             ON CONFLICT(name) DO UPDATE SET font = COALESCE(NULLIF(excluded.font, ''), casa_store_categories.font), \
             description = COALESCE(NULLIF(excluded.description, ''), casa_store_categories.description)",
        )
        .bind(&cat.name)
        .bind(&cat.font)
        .bind(&cat.description)
        .execute(&mut *tx)
        .await
        .map_err(|e| AppError::internal(format!("cannot upsert category: {e}")))?;
    }

    sqlx::query("DELETE FROM casa_store_apps WHERE source_id = ?")
        .bind(source_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| AppError::internal(format!("cannot clear old store apps: {e}")))?;

    let mut inserted = 0usize;
    let mut seen_app_ids = BTreeSet::new();
    for app in &catalog.apps {
        if !seen_app_ids.insert(app.app_id.clone()) {
            continue;
        }
        let row_id = format!("{source_id}:{}", app.app_id);
        let screenshots_json =
            serde_json::to_string(&app.screenshots).unwrap_or_else(|_| "[]".into());
        let architectures_json =
            serde_json::to_string(&app.architectures).unwrap_or_else(|_| "[]".into());
        let tips_json = serde_json::to_string(&app.tips).unwrap_or_else(|_| "{}".into());
        let raw_metadata_json =
            serde_json::to_string(&app.raw_metadata).unwrap_or_else(|_| "{}".into());

        sqlx::query(
            "INSERT INTO casa_store_apps \
             (id, source_id, app_id, title, tagline, description, category, developer, author, \
              icon_url, thumbnail_url, screenshots_json, architectures_json, main_service, port_map, \
              scheme, index_path, tips_json, compose_yaml, raw_metadata_json, featured, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&row_id)
        .bind(source_id)
        .bind(&app.app_id)
        .bind(&app.title)
        .bind(&app.tagline)
        .bind(&app.description)
        .bind(&app.category)
        .bind(&app.developer)
        .bind(&app.author)
        .bind(&app.icon_url)
        .bind(&app.thumbnail_url)
        .bind(&screenshots_json)
        .bind(&architectures_json)
        .bind(&app.main_service)
        .bind(&app.port_map)
        .bind(&app.scheme)
        .bind(&app.index_path)
        .bind(&tips_json)
        .bind(&app.compose_yaml)
        .bind(&raw_metadata_json)
        .bind(if app.featured { 1 } else { 0 })
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(|e| AppError::internal(format!("cannot insert store app {}: {e}", app.app_id)))?;
        inserted += 1;
    }

    sqlx::query(
        "UPDATE casa_store_sources \
         SET last_synced_at = ?, last_error = '', app_count = ?, sha256 = ?, etag = ?, updated_at = ? \
         WHERE id = ?",
    )
    .bind(now)
    .bind(inserted as i64)
    .bind(sha256)
    .bind(etag)
    .bind(now)
    .bind(source_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| AppError::internal(format!("cannot update source metadata: {e}")))?;

    tx.commit()
        .await
        .map_err(|e| AppError::internal(format!("cannot commit store sync: {e}")))?;
    Ok(inserted)
}

pub async fn recompute_categories(pool: &SqlitePool) -> AppResult<()> {
    sqlx::query("UPDATE casa_store_categories SET app_count = 0")
        .execute(pool)
        .await
        .map_err(|e| AppError::internal(format!("cannot reset category counts: {e}")))?;

    let rows =
        sqlx::query("SELECT category, COUNT(*) AS cnt FROM casa_store_apps GROUP BY category")
            .fetch_all(pool)
            .await
            .map_err(|e| AppError::internal(format!("cannot aggregate categories: {e}")))?;

    for row in rows {
        let name: String = row.get("category");
        let cnt: i64 = row.get("cnt");
        sqlx::query(
            "INSERT INTO casa_store_categories (name, font, description, app_count) \
             VALUES (?, '', '', ?) \
             ON CONFLICT(name) DO UPDATE SET app_count = excluded.app_count",
        )
        .bind(&name)
        .bind(cnt)
        .execute(pool)
        .await
        .map_err(|e| AppError::internal(format!("cannot update category count: {e}")))?;
    }
    Ok(())
}

pub async fn list_categories(pool: &SqlitePool) -> AppResult<Vec<CasaStoreCategory>> {
    let rows = sqlx::query(
        "SELECT name, font, description, app_count FROM casa_store_categories \
         WHERE app_count > 0 ORDER BY name ASC",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| AppError::internal(format!("cannot list categories: {e}")))?;
    Ok(rows
        .iter()
        .map(|row| CasaStoreCategory {
            name: row.get("name"),
            font: row.get("font"),
            description: row.get("description"),
            app_count: row.get("app_count"),
        })
        .collect())
}

pub async fn query_apps(pool: &SqlitePool, q: &AppQuery) -> AppResult<AppListPage> {
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(48).clamp(1, 200);
    let offset = (page - 1) * per_page;

    let search =
        q.q.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{}%", s.to_ascii_lowercase()));
    let category = q
        .category
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"));
    let source_id = q
        .source_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"));
    let featured_flag: i64 = if q.featured.unwrap_or(false) { 1 } else { 0 };

    let total = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM casa_store_apps a \
         WHERE (? IS NULL OR LOWER(a.title) LIKE ? OR LOWER(a.tagline) LIKE ? OR LOWER(a.app_id) LIKE ? OR LOWER(a.category) LIKE ?) \
         AND (? IS NULL OR LOWER(a.category) = LOWER(?)) \
         AND (? IS NULL OR a.source_id = ?) \
         AND (? = 0 OR a.featured = 1)",
    )
    .bind(search.as_deref())
    .bind(search.as_deref())
    .bind(search.as_deref())
    .bind(search.as_deref())
    .bind(search.as_deref())
    .bind(category)
    .bind(category)
    .bind(source_id)
    .bind(source_id)
    .bind(featured_flag)
    .fetch_one(pool)
    .await
    .map_err(|e| AppError::internal(format!("cannot count store apps: {e}")))?;

    let rows = sqlx::query(
        "SELECT a.id, a.source_id, s.name AS source_name, a.app_id, a.title, a.tagline, \
         a.category, a.developer, a.icon_url, a.thumbnail_url, a.architectures_json, \
         a.port_map, a.scheme, a.index_path, a.featured, a.updated_at \
         FROM casa_store_apps a \
         JOIN casa_store_sources s ON s.id = a.source_id \
         WHERE (? IS NULL OR LOWER(a.title) LIKE ? OR LOWER(a.tagline) LIKE ? OR LOWER(a.app_id) LIKE ? OR LOWER(a.category) LIKE ?) \
         AND (? IS NULL OR LOWER(a.category) = LOWER(?)) \
         AND (? IS NULL OR a.source_id = ?) \
         AND (? = 0 OR a.featured = 1) \
         ORDER BY a.featured DESC, LOWER(a.title) ASC \
         LIMIT ? OFFSET ?",
    )
    .bind(search.as_deref())
    .bind(search.as_deref())
    .bind(search.as_deref())
    .bind(search.as_deref())
    .bind(search.as_deref())
    .bind(category)
    .bind(category)
    .bind(source_id)
    .bind(source_id)
    .bind(featured_flag)
    .bind(per_page)
    .bind(offset)
    .fetch_all(pool)
    .await
    .map_err(|e| AppError::internal(format!("cannot list store apps: {e}")))?;

    let items = rows
        .iter()
        .map(|row| {
            let arch: Vec<String> =
                serde_json::from_str(&row.get::<String, _>("architectures_json"))
                    .unwrap_or_default();
            CasaStoreAppSummary {
                id: row.get("id"),
                source_id: row.get("source_id"),
                source_name: row.get("source_name"),
                app_id: row.get("app_id"),
                title: row.get("title"),
                tagline: row.get("tagline"),
                category: row.get("category"),
                developer: row.get("developer"),
                icon_url: row.get("icon_url"),
                thumbnail_url: row.get("thumbnail_url"),
                architectures: arch,
                port_map: row.get("port_map"),
                scheme: row.get("scheme"),
                index_path: row.get("index_path"),
                featured: row.get::<i64, _>("featured") != 0,
                updated_at: row.get("updated_at"),
            }
        })
        .collect();

    Ok(AppListPage {
        items,
        total,
        page,
        per_page,
    })
}

pub async fn get_app_detail(pool: &SqlitePool, id: &str) -> AppResult<Option<CasaStoreAppDetail>> {
    let row = sqlx::query(
        "SELECT a.id, a.source_id, s.name AS source_name, a.app_id, a.title, a.tagline, \
         a.description, a.category, a.developer, a.author, a.icon_url, a.thumbnail_url, \
         a.screenshots_json, a.architectures_json, a.main_service, a.port_map, a.scheme, \
         a.index_path, a.tips_json, a.compose_yaml, a.raw_metadata_json, a.featured, a.updated_at \
         FROM casa_store_apps a \
         JOIN casa_store_sources s ON s.id = a.source_id \
         WHERE a.id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(|e| AppError::internal(format!("cannot load store app: {e}")))?;

    Ok(row.map(|row| {
        let screenshots: Vec<String> =
            serde_json::from_str(&row.get::<String, _>("screenshots_json")).unwrap_or_default();
        let architectures: Vec<String> =
            serde_json::from_str(&row.get::<String, _>("architectures_json")).unwrap_or_default();
        let tips: Value =
            serde_json::from_str(&row.get::<String, _>("tips_json")).unwrap_or(json!({}));
        let raw_metadata: Value =
            serde_json::from_str(&row.get::<String, _>("raw_metadata_json")).unwrap_or(json!({}));
        CasaStoreAppDetail {
            id: row.get("id"),
            source_id: row.get("source_id"),
            source_name: row.get("source_name"),
            app_id: row.get("app_id"),
            title: row.get("title"),
            tagline: row.get("tagline"),
            description: row.get("description"),
            category: row.get("category"),
            developer: row.get("developer"),
            author: row.get("author"),
            icon_url: row.get("icon_url"),
            thumbnail_url: row.get("thumbnail_url"),
            screenshots,
            architectures,
            main_service: row.get("main_service"),
            port_map: row.get("port_map"),
            scheme: row.get("scheme"),
            index_path: row.get("index_path"),
            tips,
            compose_yaml: row.get("compose_yaml"),
            raw_metadata,
            featured: row.get::<i64, _>("featured") != 0,
            updated_at: row.get("updated_at"),
        }
    }))
}

/// Find the best matching catalog entry in `casa_store_apps` for an installed
/// CasaOS app using candidate identifiers (folder name, Compose project name,
/// normalized app_id).
pub async fn find_catalog_match(
    pool: &SqlitePool,
    candidates: &[String],
) -> AppResult<Option<CasaStoreAppDetail>> {
    let mut keys = Vec::new();
    for cand in candidates {
        let trimmed = cand.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !keys
            .iter()
            .any(|k: &String| k.eq_ignore_ascii_case(trimmed))
        {
            keys.push(trimmed.to_string());
        }
        let norm = template::normalize_app_id(trimmed);
        if !keys.iter().any(|k| k.eq_ignore_ascii_case(&norm)) {
            keys.push(norm);
        }
    }

    for key in keys {
        let matched_id: Option<String> = sqlx::query_scalar(
            "SELECT a.id FROM casa_store_apps a
             JOIN casa_store_sources s ON s.id = a.source_id
             WHERE s.enabled = 1 AND LOWER(a.app_id) = LOWER(?)
             ORDER BY CASE WHEN a.source_id = 'official' THEN 0 ELSE 1 END,
                      a.featured DESC, a.id ASC
             LIMIT 1",
        )
        .bind(&key)
        .fetch_optional(pool)
        .await
        .map_err(|e| AppError::internal(format!("cannot match CasaOS store catalog: {e}")))?;

        if let Some(id) = matched_id {
            if let Some(detail) = get_app_detail(pool, &id).await? {
                return Ok(Some(detail));
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    fn build_test_store_zip() -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut zw = ZipWriter::new(Cursor::new(&mut buf));
            let opts = SimpleFileOptions::default();

            zw.start_file("big-bear-casaos-master/category-list.json", opts)
                .unwrap();
            zw.write_all(br#"[{"name":"Cloud","font":"cloud","description":"Cloud Apps"}]"#)
                .unwrap();

            zw.start_file("big-bear-casaos-master/recommend-list.json", opts)
                .unwrap();
            zw.write_all(br#"[{"appid":"Alist"}]"#).unwrap();

            zw.start_file("big-bear-casaos-master/Apps/Alist/docker-compose.yml", opts)
                .unwrap();
            zw.write_all(
                br#"name: alist
services:
  alist:
    image: xhofe/alist:v3.28.0
    ports:
      - target: 5244
        published: "5244"
        protocol: tcp
    volumes:
      - type: bind
        source: /DATA/AppData/$AppID/data
        target: /opt/alist/data
x-casaos:
  architectures: [amd64, arm64]
  category: Cloud
  developer: Xhofe
  icon: https://example.com/icon.png
  port_map: "5244"
  scheme: http
  tagline:
    en_us: Multi-storage file list
  title:
    en_us: Alist
"#,
            )
            .unwrap();

            zw.start_file("big-bear-casaos-master/../evil/docker-compose.yml", opts)
                .unwrap();
            zw.write_all(b"services:\n  bad:\n    image: alpine\n")
                .unwrap();

            zw.finish().unwrap();
        }
        buf
    }

    use zip::ZipWriter;

    #[test]
    fn parses_wrapped_store_zip_and_skips_traversal() {
        let bytes = build_test_store_zip();
        let catalog = parse_store_zip_bytes(&bytes).expect("parse zip");
        assert_eq!(catalog.categories.len(), 1);
        assert_eq!(catalog.categories[0].name, "Cloud");
        assert_eq!(catalog.apps.len(), 1);
        let app = &catalog.apps[0];
        assert_eq!(app.app_id, "Alist".to_ascii_lowercase());
        assert_eq!(app.title, "Alist");
        assert!(app.featured);
        assert_eq!(app.port_map, "5244");
    }

    #[test]
    fn transport_resolver_rejects_private_destinations() {
        let uri: ureq::http::Uri = "http://192.168.1.10/catalog.zip".parse().unwrap();
        let err = <StoreResolver as ureq::unversioned::resolver::Resolver>::resolve(
            &StoreResolver,
            &uri,
            &ureq::Agent::config_builder().build(),
            ureq::unversioned::transport::NextTimeout::default(),
        );
        assert!(err.is_err());
    }

    #[test]
    fn url_validation_blocks_loopback_and_file() {
        assert!(validate_store_url("https://casaos.app/store/main.zip").is_ok());
        assert!(validate_store_url("file:///etc/passwd").is_err());
        assert!(validate_store_url("http://127.0.0.1:8080/store.zip").is_err());
        assert!(validate_store_url("http://169.254.169.254/latest").is_err());
        assert!(validate_store_url("http://localhost/store.zip").is_err());
    }

    #[tokio::test]
    async fn db_sync_and_query_roundtrip() {
        let pool = SqlitePool::connect(":memory:").await.unwrap();
        sqlx::query(include_str!("../../migrations/0039_casaos_store.sql"))
            .execute(&pool)
            .await
            .unwrap();

        let catalog = parse_store_zip_bytes(&build_test_store_zip()).unwrap();
        let count = store_parsed_catalog(&pool, "bigbear", &catalog, "abc", "etag1")
            .await
            .unwrap();
        assert_eq!(count, 1);
        recompute_categories(&pool).await.unwrap();

        let page = query_apps(
            &pool,
            &AppQuery {
                q: Some("alist".into()),
                category: Some("Cloud".into()),
                source_id: Some("bigbear".into()),
                featured: Some(true),
                page: Some(1),
                per_page: Some(20),
            },
        )
        .await
        .unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.items[0].id, "bigbear:alist");

        let detail = get_app_detail(&pool, "bigbear:alist")
            .await
            .unwrap()
            .expect("detail");
        assert!(detail.compose_yaml.contains("xhofe/alist"));
    }
}
