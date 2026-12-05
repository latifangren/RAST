//! Tahap 5 — CasaOS coexistence and migration, step 1: a read-only report
//! plus a Compose importer that maps without executing.
//!
//! The user's fork exists to eventually replace CasaOS entirely, but the
//! proposal (§12) is explicit about the order: observe first, map second,
//! move ownership only after the report and the importer are stable, and
//! never delete CasaOS or move `/DATA` until backup and rollback are
//! verified separately. This module implements the first two steps only:
//!
//! * **Detection** — is CasaOS present (its `/DATA/AppData` directory)? The
//!   report reads the mount table for real instead of assuming a directory
//!   named `DATA` is a separate disk: on the user's server `/DATA` is a
//!   directory on the root filesystem, not a mountpoint.
//! * **AppData inventory** — one entry per installed CasaOS app, with its
//!   Compose file (if any). No file is read beyond the Compose file itself,
//!   and directory entries are counted, never recursed into.
//! * **Compose mapping** — the privileged Docker worker runs
//!   `docker compose config --format json` (read-only, nothing is started)
//!   and the normalized document is mapped into services, images, published
//!   ports, volumes and environment variable **names**. Environment values
//!   are never kept: the normalized document may carry secrets interpolated
//!   from the app's `.env`, and the mapping drops them at extraction time.
//!   The mapping also notes what a RAST-managed import would have to change
//!   (bind mounts outside the app directory, host networking, privileged
//!   services, external volumes).
//! * **Port conflicts** — published host ports that collide across CasaOS
//!   apps or with RAST's own bind port.
//!
//! When the Docker worker is disabled or down, the report still returns:
//! detection, AppData listing and mount ownership never need Docker, and
//! each app records `mappingSkipped` instead of failing the whole report.

use std::{collections::BTreeMap, path::Path};

use serde::Serialize;
use serde_json::Value;
use sqlx::{Row, SqlitePool};

use crate::{
    config::Config,
    docker::{DockerError, DockerManager},
    error::{AppError, AppResult},
    host_storage::{collect_inventory, MountDto},
};

/// CasaOS application data root: one directory per installed app.
pub const APPDATA_DIR: &str = crate::docker::protocol::CASAOS_APPDATA_ROOT;

/// The directory CasaOS presents as its data root. On the user's server
/// this is a directory on the root filesystem, not a mountpoint of its own.
pub const DATA_DIR: &str = "/DATA";

/// Most CasaOS applications a report will map in one pass. Beyond this,
/// further apps are listed but their Compose mapping is skipped.
pub const MAX_MAPPING_APPS: usize = 64;

/// Most applications listed in one report.
pub const MAX_APPS: usize = 256;

/// Filenames a CasaOS application Compose file may have, in lookup order.
pub const COMPOSE_FILENAMES: &[&str] = crate::docker::protocol::CASAOS_COMPOSE_FILENAMES;

// ---------------------------------------------------------------------------
// DTOs (camelCase on the wire, like the rest of the admin API)
// ---------------------------------------------------------------------------

/// One filesystem marker the detection looked for.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CasaOsMarker {
    pub path: String,
    pub exists: bool,
    pub is_dir: bool,
}

/// A Compose file found inside one CasaOS application directory.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposeFileRef {
    pub filename: String,
    pub bytes: u64,
}

/// One installed CasaOS application, as listed from `/DATA/AppData`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CasaAppDir {
    pub name: String,
    pub path: String,
    /// Direct children of the app directory (bounded count, never recursed).
    pub entries: usize,
    pub compose: Option<ComposeFileRef>,
}

/// One published host port of a service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostPort {
    pub host: u16,
    pub container: u16,
    pub protocol: String,
}

/// One volume mount of a service, as the normalized config reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeMapping {
    /// Bind source path, named volume, or empty for tmpfs.
    pub source: String,
    pub target: String,
    pub read_only: bool,
    /// `bind`, `named` or `tmpfs`.
    pub kind: String,
}

/// One service of a CasaOS Compose file, mapped for review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceMapping {
    pub name: String,
    pub image: Option<String>,
    pub container_name: Option<String>,
    pub restart: Option<String>,
    pub network_mode: Option<String>,
    pub privileged: bool,
    pub ports: Vec<HostPort>,
    pub volumes: Vec<VolumeMapping>,
    /// Environment variable names only — values are never kept.
    pub environment: Vec<String>,
    pub depends_on: Vec<String>,
}

/// The import preview for one CasaOS application: what an import would
/// bring in, and what would have to change for a RAST-managed app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposeMapping {
    pub app: String,
    pub compose_path: String,
    pub services: Vec<ServiceMapping>,
    pub top_volumes: Vec<String>,
    pub top_networks: Vec<String>,
    /// Human-readable notes for the operator reviewing the import.
    pub notes: Vec<String>,
}

/// A UI hint only. A private directory may contain a source the helper can read.
pub(crate) fn native_adoption_source(app: &str) -> bool {
    use super::protocol::{
        valid_casaos_app_name, CASAOS_INSTALL_ROOT, CASAOS_NATIVE_COMPOSE_FILENAME,
    };
    if !valid_casaos_app_name(app) {
        return false;
    }
    let dir = Path::new(CASAOS_INSTALL_ROOT).join(app);
    match std::fs::symlink_metadata(&dir) {
        Ok(meta) if meta.is_dir() => {
            match std::fs::symlink_metadata(dir.join(CASAOS_NATIVE_COMPOSE_FILENAME)) {
                Ok(meta) => meta.is_file(),
                Err(err) => err.kind() == std::io::ErrorKind::PermissionDenied,
            }
        }
        Err(err) => err.kind() == std::io::ErrorKind::PermissionDenied,
        _ => false,
    }
}

/// One CasaOS application in the report, with its mapping (when available).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CasaAppReport {
    #[serde(flatten)]
    pub app: CasaAppDir,
    pub native_adoption_source: bool,
    pub mapping: Option<ComposeMapping>,
    pub mapping_error: Option<String>,
    pub mapping_skipped: bool,
}

/// One observed mount with its inferred owner.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MountOwnership {
    pub mount_point: String,
    pub source: String,
    pub filesystem: String,
    /// `casaos`, `rast`, `system` or `unknown`.
    pub owner: String,
}

/// One host port claimed by more than one consumer, or by RAST itself.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortConflict {
    pub host_port: u16,
    pub protocol: String,
    /// e.g. `nextcloud/web`, or `RAST (bind)`.
    pub users: Vec<String>,
}

/// The whole Tahap 5 step-1 report.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CasaOsReport {
    pub detected: bool,
    pub markers: Vec<CasaOsMarker>,
    pub appdata_path: String,
    pub appdata_readable: bool,
    pub appdata_error: Option<String>,
    pub apps: Vec<CasaAppReport>,
    pub mounts: Vec<MountOwnership>,
    /// True when some mount's mountpoint is exactly `/DATA`.
    pub data_is_mount: bool,
    pub docker_available: bool,
    pub docker_reason: Option<String>,
    pub port_conflicts: Vec<PortConflict>,
    pub generated_at_ms: i64,
    /// Imported CasaOS apps (metadata records, step 2). Filled in by the
    /// report handler; `build_report` leaves it empty.
    #[serde(default)]
    pub imports: Vec<CasaAppImport>,
    /// Mountpoints adopted as RAST managed mounts (step 2). Filled in by
    /// the report handler; `build_report` leaves it empty.
    #[serde(default)]
    pub adopted_mounts: Vec<String>,
}

// ---------------------------------------------------------------------------
// Detection + AppData inventory (read-only, server process)
// ---------------------------------------------------------------------------

/// Filesystem markers that say CasaOS is (or was) installed here.
pub fn detect_casaos() -> (bool, Vec<CasaOsMarker>) {
    let mut markers = Vec::with_capacity(2);
    for path in [APPDATA_DIR, DATA_DIR] {
        let meta = std::fs::symlink_metadata(path);
        let (exists, is_dir) = match &meta {
            Ok(meta) => (true, meta.file_type().is_dir()),
            Err(_) => (false, false),
        };
        markers.push(CasaOsMarker {
            path: path.to_string(),
            exists,
            is_dir,
        });
    }
    let detected = markers
        .first()
        .map(|marker| marker.exists && marker.is_dir)
        .unwrap_or(false);
    (detected, markers)
}

/// One directory entry of the AppData scan: the app name and its Compose
/// file, if it has one.
pub struct AppDataScan {
    pub readable: bool,
    pub error: Option<String>,
    pub apps: Vec<CasaAppDir>,
}

/// List the installed CasaOS applications. Symlinks are skipped (an app
/// directory must be a real directory), hidden entries are skipped, and the
/// listing stops at [`MAX_APPS`].
pub fn scan_appdata() -> AppDataScan {
    scan_appdata_at(Path::new(APPDATA_DIR))
}

/// The same scan against an explicit root (used by tests).
pub fn scan_appdata_at(root: &Path) -> AppDataScan {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) => {
            return AppDataScan {
                readable: false,
                error: Some(if error.kind() == std::io::ErrorKind::NotFound {
                    format!("CasaOS AppData directory {} is not present", root.display())
                } else {
                    format!("cannot list {}: {error}", root.display())
                }),
                apps: Vec::new(),
            };
        }
    };
    let mut apps: Vec<CasaAppDir> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        // `DirEntry::metadata` follows symlinks; a symlinked app directory
        // must not smuggle an arbitrary host path into the report.
        if let Ok(ft) = entry.file_type() {
            if ft.is_symlink() {
                continue;
            }
        }
        if !meta.is_dir() {
            continue;
        }
        names.push(name);
    }
    names.sort();
    for name in names.into_iter().take(MAX_APPS) {
        let path = root.join(&name);
        let mut entries_count = 0usize;
        if let Ok(children) = std::fs::read_dir(&path) {
            entries_count = children.count();
        }
        let mut compose = None;
        for filename in COMPOSE_FILENAMES {
            let candidate = path.join(filename);
            if let Ok(meta) = std::fs::symlink_metadata(&candidate) {
                if meta.file_type().is_file() {
                    compose = Some(ComposeFileRef {
                        filename: filename.to_string(),
                        bytes: meta.len(),
                    });
                    break;
                }
            }
        }
        apps.push(CasaAppDir {
            name,
            path: path.display().to_string(),
            entries: entries_count,
            compose,
        });
    }
    AppDataScan {
        readable: true,
        error: None,
        apps,
    }
}

// ---------------------------------------------------------------------------
// Compose mapping (pure: normalized `docker compose config` JSON in)
// ---------------------------------------------------------------------------

/// Map a normalized Compose document into the import preview.
///
/// Only names and structure are kept. Environment **values** are dropped at
/// extraction time: `docker compose config` interpolates the app's `.env`,
/// so values may be secrets. Volume sources and port numbers are facts the
/// operator needs to review, so those are kept.
pub fn map_compose(normalized: &Value, app_dir: &Path) -> ComposeMapping {
    let app = app_dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .to_string();
    let mut mapping = ComposeMapping {
        app,
        compose_path: app_dir.display().to_string(),
        services: Vec::new(),
        top_volumes: Vec::new(),
        top_networks: Vec::new(),
        notes: Vec::new(),
    };
    let Some(root) = normalized.as_object() else {
        mapping
            .notes
            .push("normalized config is not a mapping".into());
        return mapping;
    };
    if let Some(volumes) = root.get("volumes").and_then(Value::as_object) {
        for (name, spec) in volumes {
            mapping.top_volumes.push(name.clone());
            if spec
                .get("external")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                mapping.notes.push(format!(
                    "named volume '{name}' is external — a RAST-managed app must own its volumes"
                ));
            }
        }
    }
    if let Some(networks) = root.get("networks").and_then(Value::as_object) {
        for name in networks.keys() {
            mapping.top_networks.push(name.clone());
        }
    }
    let Some(services) = root.get("services").and_then(Value::as_object) else {
        mapping
            .notes
            .push("normalized config defines no services".into());
        return mapping;
    };
    for (name, spec) in services {
        let Some(service) = spec.as_object() else {
            continue;
        };
        let mut mapped = ServiceMapping {
            name: name.clone(),
            image: service
                .get("image")
                .and_then(Value::as_str)
                .map(str::to_string),
            container_name: service
                .get("container_name")
                .and_then(Value::as_str)
                .map(str::to_string),
            restart: service
                .get("restart")
                .and_then(Value::as_str)
                .map(str::to_string),
            network_mode: service
                .get("network_mode")
                .and_then(Value::as_str)
                .map(str::to_string),
            privileged: service
                .get("privileged")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            ports: Vec::new(),
            volumes: Vec::new(),
            environment: Vec::new(),
            depends_on: Vec::new(),
        };
        if mapped.image.is_none() && service.contains_key("build") {
            mapping.notes.push(format!(
                "service '{name}' builds from a local Dockerfile — there is no image to pull"
            ));
        }
        if mapped.privileged {
            mapping.notes.push(format!(
                "service '{name}' runs privileged — a RAST-managed app refuses privileged services"
            ));
        }
        if mapped.network_mode.as_deref() == Some("host") {
            mapping.notes.push(format!(
                "service '{name}' uses host networking — its ports are the host's ports"
            ));
        }
        if let Some(ports) = service.get("ports").and_then(Value::as_array) {
            for port in ports {
                if let Some(mapped_port) = parse_port(port) {
                    mapped.ports.push(mapped_port);
                }
            }
        }
        if let Some(volumes) = service.get("volumes").and_then(Value::as_array) {
            for volume in volumes {
                if let Some(mapped_volume) = parse_volume(volume) {
                    if mapped_volume.kind == "bind"
                        && !bind_source_inside_app(&mapped_volume.source, app_dir)
                    {
                        mapping.notes.push(format!(
                            "service '{name}' bind-mounts '{}' from outside the app directory — it must be remapped for a RAST-managed app",
                            mapped_volume.source
                        ));
                    }
                    mapped.volumes.push(mapped_volume);
                }
            }
        }
        // Names only: values may be secrets interpolated from `.env`.
        match service.get("environment") {
            Some(Value::Object(env)) => {
                for key in env.keys() {
                    mapped.environment.push(key.clone());
                }
            }
            Some(Value::Array(env)) => {
                for entry in env {
                    if let Some(text) = entry.as_str() {
                        let key = text.split('=').next().unwrap_or(text);
                        if !key.is_empty() {
                            mapped.environment.push(key.to_string());
                        }
                    }
                }
            }
            _ => {}
        }
        match service.get("depends_on") {
            Some(Value::Object(deps)) => {
                for key in deps.keys() {
                    mapped.depends_on.push(key.clone());
                }
            }
            Some(Value::Array(deps)) => {
                for entry in deps {
                    if let Some(text) = entry.as_str() {
                        mapped.depends_on.push(text.to_string());
                    }
                }
            }
            _ => {}
        }
        mapping.services.push(mapped);
    }
    mapping.services.sort_by(|a, b| a.name.cmp(&b.name));
    mapping
}

/// One published port from the normalized config: object form
/// (`{target, published, protocol}`) or short string form (`"8080:80"`).
fn parse_port(value: &Value) -> Option<HostPort> {
    if let Some(port) = value.as_object() {
        let port_number = |value: &Value| match value {
            Value::String(text) => text.parse::<u16>().ok(),
            _ => u16::try_from(value.as_u64()?).ok(),
        };
        let container = port.get("target").and_then(port_number)?;
        let host = port.get("published").and_then(port_number)?;
        let protocol = port
            .get("protocol")
            .and_then(Value::as_str)
            .unwrap_or("tcp")
            .to_string();
        return Some(HostPort {
            host,
            container,
            protocol,
        });
    }
    let text = value.as_str()?;
    parse_port_string(text)
}

/// Short port syntax: `[host:]container[/protocol]`, with an optional
/// bind IP (`127.0.0.1:8080:80`, `[::]:8080:80`) that is ignored for conflict purposes.
fn parse_port_string(text: &str) -> Option<HostPort> {
    let (mapping, protocol) = match text.split_once('/') {
        Some((mapping, protocol)) => (mapping, protocol.to_string()),
        None => (text, "tcp".to_string()),
    };
    let (host, container) = if mapping.starts_with('[') {
        let bracket_end = mapping.find(']')?;
        let rest = mapping.get(bracket_end + 1..)?.strip_prefix(':')?;
        match rest.split_once(':') {
            Some((host_str, container_str)) => (
                Some(host_str.parse::<u16>().ok()?),
                container_str.parse::<u16>().ok()?,
            ),
            None => (None, rest.parse::<u16>().ok()?),
        }
    } else {
        let parts: Vec<&str> = mapping.split(':').collect();
        match parts.as_slice() {
            [container] => (None, container.parse::<u16>().ok()?),
            [host, container] => (
                Some(host.parse::<u16>().ok()?),
                container.parse::<u16>().ok()?,
            ),
            [_, host, container] => (
                Some(host.parse::<u16>().ok()?),
                container.parse::<u16>().ok()?,
            ),
            _ => return None,
        }
    };
    // A container-only port publishes nothing on the host.
    let host = host?;
    Some(HostPort {
        host,
        container,
        protocol,
    })
}

/// One volume from the normalized config: object form
/// (`{type, source, target, read_only}`) or short string form
/// (`source:target[:ro]`).
fn parse_volume(value: &Value) -> Option<VolumeMapping> {
    if let Some(volume) = value.as_object() {
        let kind = volume
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("volume")
            .to_string();
        return Some(VolumeMapping {
            source: volume
                .get("source")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            target: volume
                .get("target")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            read_only: volume
                .get("read_only")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            kind: match kind.as_str() {
                "bind" | "volume" | "tmpfs" => kind,
                _ => "volume".to_string(),
            },
        });
    }
    let text = value.as_str()?;
    let parts: Vec<&str> = text.split(':').collect();
    match parts.as_slice() {
        [source, target] => Some(VolumeMapping {
            source: source.to_string(),
            target: target.to_string(),
            read_only: false,
            kind: if source.starts_with('/') || source.starts_with('.') {
                "bind".to_string()
            } else {
                "named".to_string()
            },
        }),
        [source, target, options] => Some(VolumeMapping {
            source: source.to_string(),
            target: target.to_string(),
            read_only: options.split(',').any(|flag| flag == "ro"),
            kind: if source.starts_with('/') || source.starts_with('.') {
                "bind".to_string()
            } else {
                "named".to_string()
            },
        }),
        _ => None,
    }
}

/// True when a bind source stays inside the app directory (relative
/// sources are resolved against it). Anything else must be remapped.
fn bind_source_inside_app(source: &str, app_dir: &Path) -> bool {
    let candidate = Path::new(source);
    if candidate.is_absolute() {
        return candidate.starts_with(app_dir);
    }
    // A relative bind source resolves against the Compose file's directory,
    // so it always stays inside the app directory — unless it climbs out.
    let mut depth: i32 = 0;
    for component in candidate.components() {
        match component {
            std::path::Component::ParentDir => depth -= 1,
            std::path::Component::Normal(_) => depth += 1,
            _ => {}
        }
        if depth < 0 {
            return false;
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Mount ownership + port conflicts (pure)
// ---------------------------------------------------------------------------

/// Infer who owns a mount, for the coexistence report. CasaOS owns mounts
/// under `/DATA` unless explicitly adopted in `managed_mounts`; `/DATA`
/// itself and the system boot mounts stay reserved. RAST also owns mounts
/// under its own data/storage dirs outside `/DATA`. Everything else is
/// unknown — the report never guesses.
pub fn mount_owner(
    mount_point: &str,
    data_dir: &Path,
    storage_dir: &Path,
    managed_mount_points: &[String],
) -> &'static str {
    match mount_point {
        "/" | "/boot" | "/boot/efi" => return "system",
        _ => {}
    }
    let point = Path::new(mount_point);
    if point == Path::new(DATA_DIR) {
        return "casaos";
    }
    // Explicit adoption takes precedence over CasaOS's default ownership,
    // but only for the exact managed mount, never its children or /DATA itself.
    if managed_mount_points.iter().any(|m| m == mount_point) {
        return "rast";
    }
    if point.starts_with(Path::new(DATA_DIR)) {
        return "casaos";
    }
    if point == data_dir
        || point.starts_with(data_dir)
        || point == storage_dir
        || point.starts_with(storage_dir)
    {
        return "rast";
    }
    "unknown"
}

/// Host ports claimed by more than one consumer, or by RAST itself.
/// `claims` is `(user, host_port, protocol)`; the RAST bind port is passed
/// separately and reported as `RAST (bind)`.
pub fn find_port_conflicts(claims: &[(String, u16, String)], rast_port: u16) -> Vec<PortConflict> {
    let mut by_port: BTreeMap<(u16, String), Vec<String>> = BTreeMap::new();
    for (user, host, protocol) in claims {
        by_port
            .entry((*host, protocol.clone()))
            .or_default()
            .push(user.clone());
    }
    let mut conflicts = Vec::new();
    for ((host, protocol), mut users) in by_port {
        if host == rast_port {
            users.push("RAST (bind)".to_string());
        }
        users.sort();
        users.dedup();
        if users.len() > 1 {
            conflicts.push(PortConflict {
                host_port: host,
                protocol,
                users,
            });
        }
    }
    conflicts.sort_by_key(|conflict| conflict.host_port);
    conflicts
}

// ---------------------------------------------------------------------------
// Report assembly
// ---------------------------------------------------------------------------

/// Build the Tahap 5 step-1 report. Detection, AppData listing and mount
/// ownership never need Docker; Compose mapping goes through the privileged
/// worker and degrades per app when the worker is down or a file is bad.
pub async fn build_report(
    config: &Config,
    docker: &DockerManager,
    managed_mount_points: &[String],
) -> CasaOsReport {
    let (detected, markers) = detect_casaos();
    let scan = scan_appdata();
    let inventory = collect_inventory(config);
    let data_is_mount = inventory
        .mounts
        .iter()
        .any(|mount| mount.mount_point == DATA_DIR);
    let mounts: Vec<MountOwnership> = inventory
        .mounts
        .iter()
        .map(|mount: &MountDto| MountOwnership {
            mount_point: mount.mount_point.clone(),
            source: mount.source.clone(),
            filesystem: mount.filesystem.clone(),
            owner: mount_owner(
                &mount.mount_point,
                &config.data_dir,
                &config.storage_dir,
                managed_mount_points,
            )
            .to_string(),
        })
        .collect();

    // Docker availability is probed once, from the manager's cached status.
    let docker_status = docker.refresh_status().await;
    let docker_available = docker_status
        .get("available")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let docker_reason = docker_status
        .get("reason")
        .and_then(Value::as_str)
        .map(str::to_string);

    let AppDataScan {
        readable: appdata_readable,
        error: appdata_error,
        apps: scanned,
    } = scan;

    let mut apps: Vec<CasaAppReport> = Vec::with_capacity(scanned.len());
    let mut claims: Vec<(String, u16, String)> = Vec::new();
    let mut mapped = 0usize;
    for (index, app) in scanned.iter().enumerate() {
        let mut report = CasaAppReport {
            app: app.clone(),
            native_adoption_source: native_adoption_source(&app.name),
            mapping: None,
            mapping_error: None,
            mapping_skipped: false,
        };
        let Some(compose) = &app.compose else {
            if report.native_adoption_source {
                if mapped >= MAX_MAPPING_APPS {
                    report.mapping_skipped = true;
                } else {
                    mapped += 1;
                    match super::casaos_mapping::native_mapping(
                        &super::client::StorageHelperClient::default(),
                        &app.name,
                    )
                    .await
                    {
                        Ok(Some(mapping)) => {
                            for service in &mapping.services {
                                for port in &service.ports {
                                    claims.push((
                                        format!("{}/{}", app.name, service.name),
                                        port.host,
                                        port.protocol.clone(),
                                    ));
                                }
                            }
                            report.mapping = Some(mapping);
                        }
                        Ok(None) => {
                            report.mapping_error =
                                Some("native CasaOS source is unavailable".into());
                        }
                        Err(error) => report.mapping_error = Some(error.to_string()),
                    }
                }
            }
            apps.push(report);
            continue;
        };
        if !docker_available {
            report.mapping_skipped = true;
            apps.push(report);
            continue;
        }
        if mapped >= MAX_MAPPING_APPS {
            report.mapping_skipped = true;
            apps.push(report);
            continue;
        }
        mapped += 1;
        let compose_path = Path::new(&app.path).join(&compose.filename);
        match docker
            .compose_inspect(&compose_path.display().to_string())
            .await
        {
            Ok(normalized) => {
                let mapping = map_compose(&normalized, Path::new(&app.path));
                for service in &mapping.services {
                    for port in &service.ports {
                        claims.push((
                            format!("{}/{}", app.name, service.name),
                            port.host,
                            port.protocol.clone(),
                        ));
                    }
                }
                report.mapping = Some(mapping);
            }
            Err(DockerError::BadRequest(message)) => {
                // A bad Compose file is a per-app problem, not a report
                // failure: record it and keep going.
                report.mapping_error = Some(message);
            }
            Err(error) => {
                // The worker went away mid-report: stop mapping further
                // apps, keep the ones already mapped.
                report.mapping_skipped = true;
                report.mapping_error = Some(error.to_string());
                apps.push(report);
                // Mark the rest as skipped without further calls.
                for rest in scanned.iter().skip(index + 1) {
                    apps.push(CasaAppReport {
                        app: rest.clone(),
                        native_adoption_source: native_adoption_source(&rest.name),
                        mapping: None,
                        mapping_error: Some("docker worker unavailable".to_string()),
                        mapping_skipped: true,
                    });
                }
                let port_conflicts = find_port_conflicts(&claims, config.bind.port());
                return CasaOsReport {
                    detected,
                    markers,
                    appdata_path: APPDATA_DIR.to_string(),
                    appdata_readable,
                    appdata_error,
                    apps,
                    mounts,
                    data_is_mount,
                    docker_available: false,
                    docker_reason: Some(error.to_string()),
                    port_conflicts,
                    generated_at_ms: now_ms(),
                    imports: Vec::new(),
                    adopted_mounts: Vec::new(),
                };
            }
        }
        apps.push(report);
    }

    let port_conflicts = find_port_conflicts(&claims, config.bind.port());
    CasaOsReport {
        detected,
        markers,
        appdata_path: APPDATA_DIR.to_string(),
        appdata_readable,
        appdata_error,
        apps,
        mounts,
        data_is_mount,
        docker_available,
        docker_reason,
        port_conflicts,
        generated_at_ms: now_ms(),
        imports: Vec::new(),
        adopted_mounts: Vec::new(),
    }
}

/// Milliseconds since the Unix epoch, without a time dependency beyond
/// `std::time`.
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Step 2 — ownership transition, staged and gated (proposal §12, §14.5)
// ---------------------------------------------------------------------------
//
// The proposal is explicit about what step 2 is NOT: RAST must observe
// CasaOS-owned mounts but must never take over `fstab`, systemd units or
// Docker binds automatically, and CasaOS must not be removed (nor `/DATA`
// moved) until backup and rollback are verified separately. So step 2
// implements the transitions that are safe to make explicit, and gates the
// destructive one:
//
// * **Mount adoption** — an observed CasaOS-owned mount becomes a RAST
//   managed mount (desired state `mounted`, via the Tahap 3 machinery).
//   Adoption performs no mount syscall: the mount is already there. The
//   `/DATA` mountpoint itself is never adoptable — that is the core data
//   dir, and moving it waits for verified backup + rollback.
// * **App import** — a CasaOS app's Compose mapping becomes a metadata
//   record (`casaos_app_imports`, migration 0038). Nothing is started:
//   the record holds the mapping only (environment values were already
//   dropped by the mapper).
// * **Autostart handover** — a per-app, explicitly confirmed record that
//   the autostart decision for that app moved from CasaOS to RAST. RAST
//   has no autostart engine: no container is started or stopped by this
//   action, and the handover is the operator's attestation that CasaOS
//   autostart for the app is off. It is reversible.
// * **CasaOS removal** — NOT implemented. The readiness report lists
//   every gate and its state, and the removal endpoint refuses until all
//   gates pass. Two gates cannot pass yet (no verified /DATA backup, no
//   rollback path), so removal stays refused; the endpoint exists so the
//   refusal — and what is missing — is inspectable instead of implicit.

/// One imported CasaOS application: metadata only, never a running app.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CasaAppImport {
    pub id: String,
    pub app: String,
    pub slug: String,
    pub compose_path: String,
    /// The Compose mapping: services, volumes, ports, environment names.
    pub mapping: Value,
    /// `casaos` until an explicit, confirmed handover; then `handed_over`.
    pub autostart_state: String,
    pub created_by: String,
    pub created_at: i64,
    pub updated_at: i64,
}

fn import_from_row(row: &sqlx::sqlite::SqliteRow) -> CasaAppImport {
    let mapping: Value =
        serde_json::from_str(&row.get::<String, _>("mapping_json")).unwrap_or(Value::Null);
    CasaAppImport {
        id: row.get("id"),
        app: row.get("app"),
        slug: row.get("slug"),
        compose_path: row.get("compose_path"),
        mapping,
        autostart_state: row.get("autostart_state"),
        created_by: row.get("created_by"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    }
}

/// Record a CasaOS app import. Refuses when the app (or its slug) is
/// already imported, or when the slug collides with a RAST-managed app —
/// never overwrites, never auto-renames: the operator decides.
pub async fn import_casa_app(
    pool: &SqlitePool,
    app: &str,
    slug: &str,
    compose_path: &str,
    mapping: &Value,
    created_by: &str,
) -> AppResult<CasaAppImport> {
    let taken: Option<String> =
        sqlx::query_scalar("SELECT id FROM casaos_app_imports WHERE app = ? OR slug = ?")
            .bind(app)
            .bind(slug)
            .fetch_optional(pool)
            .await
            .map_err(|e| AppError::internal(format!("cannot check existing imports: {e}")))?;
    if taken.is_some() {
        return Err(AppError::bad_request(
            "CasaOS application is already imported",
        ));
    }
    let rast_app: Option<String> = sqlx::query_scalar("SELECT id FROM apps WHERE slug = ?")
        .bind(slug)
        .fetch_optional(pool)
        .await
        .map_err(|e| AppError::internal(format!("cannot check RAST apps: {e}")))?;
    if rast_app.is_some() {
        return Err(AppError::bad_request(
            "slug collides with a RAST-managed app; rename the CasaOS app first",
        ));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let now = now_ms();
    sqlx::query(
        "INSERT INTO casaos_app_imports \
         (id, app, slug, compose_path, mapping_json, autostart_state, created_by, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, 'casaos', ?, ?, ?)",
    )
    .bind(&id)
    .bind(app)
    .bind(slug)
    .bind(compose_path)
    .bind(mapping.to_string())
    .bind(created_by)
    .bind(now)
    .bind(now)
    .execute(pool)
    .await
    .map_err(|e| AppError::internal(format!("cannot record CasaOS import: {e}")))?;
    get_import(pool, &id)
        .await?
        .ok_or(AppError::internal("CasaOS import vanished"))
}

/// All imports, oldest first.
pub async fn list_imports(pool: &SqlitePool) -> AppResult<Vec<CasaAppImport>> {
    let rows = sqlx::query(
        "SELECT id, app, slug, compose_path, mapping_json, autostart_state, \
         created_by, created_at, updated_at FROM casaos_app_imports ORDER BY created_at",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| AppError::internal(format!("cannot list CasaOS imports: {e}")))?;
    Ok(rows.iter().map(import_from_row).collect())
}

/// One import by id, if any.
pub async fn get_import(pool: &SqlitePool, id: &str) -> AppResult<Option<CasaAppImport>> {
    let row = sqlx::query(
        "SELECT id, app, slug, compose_path, mapping_json, autostart_state, \
         created_by, created_at, updated_at FROM casaos_app_imports WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(|e| AppError::internal(format!("cannot load CasaOS import: {e}")))?;
    Ok(row.as_ref().map(import_from_row))
}

/// Delete an import record (metadata only — nothing running is touched).
pub async fn delete_import(pool: &SqlitePool, id: &str) -> AppResult<bool> {
    let done = sqlx::query("DELETE FROM casaos_app_imports WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await
        .map_err(|e| AppError::internal(format!("cannot delete CasaOS import: {e}")))?;
    Ok(done.rows_affected() > 0)
}

/// Move an import's autostart state. Only the two recorded states exist;
/// anything else is a caller bug.
pub async fn set_autostart_state(
    pool: &SqlitePool,
    id: &str,
    state: &str,
) -> AppResult<Option<CasaAppImport>> {
    if state != "casaos" && state != "handed_over" {
        return Err(AppError::bad_request("unknown autostart state"));
    }
    sqlx::query("UPDATE casaos_app_imports SET autostart_state = ?, updated_at = ? WHERE id = ?")
        .bind(state)
        .bind(now_ms())
        .bind(id)
        .execute(pool)
        .await
        .map_err(|e| AppError::internal(format!("cannot update autostart state: {e}")))?;
    get_import(pool, id).await
}

// ---------------------------------------------------------------------------
// Removal readiness (pure gate evaluation + async input gathering)
// ---------------------------------------------------------------------------

/// One gate in the CasaOS removal readiness report.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemovalGate {
    pub id: String,
    pub label: String,
    pub satisfied: bool,
    pub detail: String,
}

/// The readiness verdict: CasaOS may only be removed when every gate is
/// satisfied. Recovery gates require independently verified on-disk evidence;
/// they never imply that the remaining adoption/cutover gates have passed.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemovalReadiness {
    pub ready: bool,
    pub gates: Vec<RemovalGate>,
}

/// Pure evaluation of the removal gates, so the verdict is unit-testable
/// without a host, Docker or a database.
///
/// * `report` — the step-1 report (mounts, apps, /DATA markers).
/// * `imports` — the recorded app imports.
/// * `adopted_mounts` — mountpoints already adopted as managed mounts.
/// * `backup_verified` — a verified backup snapshot covering /DATA exists.
/// * `rollback_available` — the rollback bundle and rehearsal are verified.
pub fn evaluate_removal_gates(
    report: &CasaOsReport,
    imports: &[CasaAppImport],
    adopted_mounts: &[String],
    backup_verified: bool,
    rollback_available: bool,
) -> Vec<RemovalGate> {
    let mut gates = Vec::new();
    gates.push(RemovalGate {
        id: "backup-verified".into(),
        label: "Verified backup of /DATA".into(),
        satisfied: backup_verified,
        detail: if backup_verified {
            "A verified backup snapshot covering /DATA exists.".into()
        } else {
            "No independently verified backup archive, manifest and staging restore proof covers /DATA. \
             CasaOS must not be removed before a complete data archive is tested."
                .into()
        },
    });
    gates.push(RemovalGate {
        id: "rollback-available".into(),
        label: "Rollback path".into(),
        satisfied: rollback_available,
        detail: if rollback_available {
            "CasaOS rollback archive, manifest, original binary and staging rehearsal verified; restoration remains an operator maintenance procedure.".into()
        } else {
            "No independently verified CasaOS rollback archive and staging rehearsal is available.".into()
        },
    });
    let unadopted: Vec<&str> = report
        .mounts
        .iter()
        .filter(|m| m.owner == "casaos" && m.mount_point != DATA_DIR)
        .map(|m| m.mount_point.as_str())
        .filter(|point| !adopted_mounts.iter().any(|a| a == point))
        .collect();
    gates.push(RemovalGate {
        id: "mounts-adopted".into(),
        label: "CasaOS mounts adopted".into(),
        satisfied: unadopted.is_empty(),
        detail: if unadopted.is_empty() {
            "Every CasaOS-owned mount besides /DATA itself is adopted as a \
             RAST managed mount (or there are none)."
                .into()
        } else {
            format!(
                "CasaOS-owned mounts not yet adopted: {}.",
                unadopted.join(", ")
            )
        },
    });
    let imported_apps: Vec<&str> = imports.iter().map(|i| i.app.as_str()).collect();
    let unimported: Vec<&str> = report
        .apps
        .iter()
        .map(|a| a.app.name.as_str())
        .filter(|name| !imported_apps.contains(name))
        .collect();
    let not_handed_over: Vec<&str> = imports
        .iter()
        .filter(|i| i.autostart_state != "handed_over")
        .map(|i| i.app.as_str())
        .collect();
    gates.push(RemovalGate {
        id: "apps-handed-over".into(),
        label: "CasaOS apps imported and handed over".into(),
        satisfied: unimported.is_empty() && not_handed_over.is_empty(),
        detail: match (unimported.is_empty(), not_handed_over.is_empty()) {
            (true, true) => "Every CasaOS app is imported and its autostart \
                is handed over (or there are no CasaOS apps)."
                .into(),
            (false, true) => format!("CasaOS apps not yet imported: {}.", unimported.join(", ")),
            (true, false) => format!(
                "Imported apps whose autostart is still CasaOS-owned: {}.",
                not_handed_over.join(", ")
            ),
            (false, false) => format!(
                "CasaOS apps not yet imported: {}; imported apps whose \
                 autostart is still CasaOS-owned: {}.",
                unimported.join(", "),
                not_handed_over.join(", ")
            ),
        },
    });
    let data_present = report
        .markers
        .iter()
        .any(|m| m.path == DATA_DIR && m.exists);
    gates.push(RemovalGate {
        id: "data-preserved".into(),
        label: "/DATA untouched".into(),
        satisfied: data_present,
        detail: if data_present {
            "/DATA is still present and untouched; nothing has moved it.".into()
        } else {
            "/DATA is not present on this host; there is nothing to preserve \
             (and nothing CasaOS-shaped to remove)."
                .into()
        },
    });
    gates.push(RemovalGate {
        id: "explicit-confirmation".into(),
        label: "Explicit confirmation".into(),
        satisfied: false,
        detail: "Removal needs confirm:true plus the typed word 'casaos' in \
            the removal request itself; readiness alone never authorises it."
            .into(),
    });
    gates
}

/// Gather inputs and verify recovery artifacts through the privileged helper.
/// Missing evidence, a failed checksum, or an unavailable helper fails closed.
pub async fn removal_readiness(
    pool: &SqlitePool,
    config: &Config,
    docker: &DockerManager,
    adopted_mounts: &[String],
) -> AppResult<RemovalReadiness> {
    let managed: Vec<String> = sqlx::query("SELECT mount_point FROM managed_mounts")
        .fetch_all(pool)
        .await
        .map_err(|e| AppError::internal(format!("cannot list managed mounts: {e}")))?
        .iter()
        .map(|row| row.get::<String, _>("mount_point"))
        .collect();
    let report = build_report(config, docker, &managed).await;
    let imports = list_imports(pool).await?;
    // Root-owned artifacts are not readable by the web account. The fixed,
    // read-only helper RPC recomputes integrity; DB labels never prove recovery.
    let evidence = super::client::StorageHelperClient::new(super::protocol::socket_path())
        .recovery_evidence()
        .await;
    let (backup_verified, rollback_available) = evidence
        .as_ref()
        .map(|proof| (proof.backup_verified, proof.rollback_available))
        .unwrap_or((false, false));
    let mut gates = evaluate_removal_gates(
        &report,
        &imports,
        adopted_mounts,
        backup_verified,
        rollback_available,
    );
    if let Ok(proof) = evidence {
        for gate in gates.iter_mut().take(2) {
            gate.detail.push(' ');
            gate.detail.push_str(&proof.detail);
        }
    }
    Ok(RemovalReadiness {
        ready: gates.iter().all(|g| g.satisfied),
        gates,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn app_dir() -> std::path::PathBuf {
        std::path::PathBuf::from("/DATA/AppData/nextcloud")
    }

    #[test]
    fn mapping_keeps_names_and_drops_environment_values() {
        let normalized = json!({
            "services": {
                "web": {
                    "image": "nextcloud:29",
                    "ports": [{"target": 80, "published": 8080, "protocol": "tcp"}],
                    "volumes": [
                        {"type": "bind", "source": "/DATA/AppData/nextcloud/data", "target": "/var/www/html", "read_only": false},
                        {"type": "volume", "source": "db", "target": "/var/lib/mysql", "read_only": false}
                    ],
                    "environment": {"MYSQL_PASSWORD": "hunter2", "TZ": "Asia/Jakarta"},
                    "depends_on": {"db": {"condition": "service_healthy"}}
                },
                "db": {
                    "image": "mariadb:11",
                    "environment": ["MARIADB_ROOT_PASSWORD=hunter2"],
                    "volumes": [{"type": "bind", "source": "/etc/passwd", "target": "/x", "read_only": true}]
                }
            },
            "volumes": {"db": {}}
        });
        let mapping = map_compose(&normalized, &app_dir());
        assert_eq!(mapping.services.len(), 2);
        // Services are sorted by name: db first, web second.
        let db = &mapping.services[0];
        assert_eq!(db.name, "db");
        let web = &mapping.services[1];
        assert_eq!(web.image.as_deref(), Some("nextcloud:29"));
        assert_eq!(web.ports.len(), 1);
        assert_eq!(web.ports[0].host, 8080);
        assert_eq!(web.ports[0].container, 80);
        // Names only — the secret value never survives extraction.
        assert_eq!(web.environment, vec!["MYSQL_PASSWORD", "TZ"]);
        assert!(!format!("{mapping:?}").contains("hunter2"));
        assert_eq!(web.depends_on, vec!["db"]);
        // The /etc/passwd bind is outside the app directory: flagged.
        assert!(mapping
            .notes
            .iter()
            .any(|note| note.contains("/etc/passwd")));
        // The bind inside /DATA/AppData/nextcloud is fine: not flagged.
        assert!(!mapping
            .notes
            .iter()
            .any(|note| note.contains("nextcloud/data")));
    }

    #[test]
    fn mapping_flags_privileged_host_network_and_build() {
        let normalized = json!({
            "services": {
                "agent": {
                    "image": "agent:1",
                    "privileged": true,
                    "network_mode": "host",
                    "ports": ["9090:9090"]
                },
                "builder": {"build": {"context": "."}}
            }
        });
        let mapping = map_compose(&normalized, &app_dir());
        assert_eq!(mapping.services.len(), 2);
        assert!(mapping.notes.iter().any(|note| note.contains("privileged")));
        assert!(mapping
            .notes
            .iter()
            .any(|note| note.contains("host networking")));
        assert!(mapping.notes.iter().any(|note| note.contains("Dockerfile")));
        let agent = mapping
            .services
            .iter()
            .find(|service| service.name == "agent")
            .unwrap();
        assert_eq!(agent.ports.len(), 1);
        assert_eq!(agent.ports[0].host, 9090);
    }

    #[test]
    fn mapping_normalized_ports_accept_numbers_and_strings() {
        let normalized = json!({
            "services": {
                "web": {
                    "image": "nginx:latest",
                    "ports": [
                        {"target": 80, "published": 8080},
                        {"mode": "ingress", "target": 80, "published": "18730", "protocol": "tcp"},
                        {"target": "53", "published": 1053, "protocol": "udp"},
                        "127.0.0.1:8443:443"
                    ]
                }
            }
        });
        let mapping = map_compose(&normalized, &app_dir());
        assert_eq!(mapping.services.len(), 1);
        let ports = &mapping.services[0].ports;
        assert_eq!(
            ports,
            &vec![
                HostPort {
                    host: 8080,
                    container: 80,
                    protocol: "tcp".into(),
                },
                HostPort {
                    host: 18730,
                    container: 80,
                    protocol: "tcp".into(),
                },
                HostPort {
                    host: 1053,
                    container: 53,
                    protocol: "udp".into(),
                },
                HostPort {
                    host: 8443,
                    container: 443,
                    protocol: "tcp".into(),
                },
            ]
        );
        let claims: Vec<_> = ports
            .iter()
            .map(|port| ("web".to_string(), port.host, port.protocol.clone()))
            .collect();
        let conflicts = find_port_conflicts(&claims, 18730);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].host_port, 18730);
        assert_eq!(conflicts[0].protocol, "tcp");
        assert_eq!(conflicts[0].users, vec!["RAST (bind)", "web"]);
    }

    #[test]
    fn normalized_port_numbers_are_checked() {
        // Preserve the existing u16 domain, including zero, without wrapping.
        let boundaries = [
            (json!(0), 0),
            (json!("0"), 0),
            (json!(65535), 65535),
            (json!("65535"), 65535),
        ];
        for (target, expected_container) in &boundaries {
            for (published, expected_host) in &boundaries {
                let port = parse_port(&json!({"target": target, "published": published}))
                    .expect("u16 boundary ports should parse");
                assert_eq!(port.container, *expected_container);
                assert_eq!(port.host, *expected_host);
                assert_eq!(port.protocol, "tcp");
            }
        }
        let invalid = [
            json!(-1),
            json!(65536),
            json!(u64::MAX),
            json!(80.5),
            json!(null),
            json!(true),
            json!([]),
            json!({}),
            json!(""),
            json!("-1"),
            json!("65536"),
            json!("18446744073709551615"),
            json!("18730-18731"),
            json!("not-a-port"),
        ];
        for value in invalid {
            assert!(
                parse_port(&json!({"target": value, "published": 18730})).is_none(),
                "invalid target accepted: {value}"
            );
            assert!(
                parse_port(&json!({"target": 80, "published": value})).is_none(),
                "invalid published port accepted: {value}"
            );
        }
        assert!(parse_port(&json!({"target": 80})).is_none());
        assert!(parse_port(&json!({"published": "18730"})).is_none());
    }

    #[test]
    fn port_string_forms_parse() {
        assert_eq!(
            parse_port_string("8080:80"),
            Some(HostPort {
                host: 8080,
                container: 80,
                protocol: "tcp".into()
            })
        );
        assert_eq!(
            parse_port_string("127.0.0.1:8080:80/udp"),
            Some(HostPort {
                host: 8080,
                container: 80,
                protocol: "udp".into()
            })
        );
        assert_eq!(
            parse_port_string("[::]:8080:80"),
            Some(HostPort {
                host: 8080,
                container: 80,
                protocol: "tcp".into()
            })
        );
        assert_eq!(
            parse_port_string("[::]:8080:80/udp"),
            Some(HostPort {
                host: 8080,
                container: 80,
                protocol: "udp".into()
            })
        );
        assert_eq!(
            parse_port_string("[::1]:9090:90"),
            Some(HostPort {
                host: 9090,
                container: 90,
                protocol: "tcp".into()
            })
        );
        assert_eq!(
            parse_port_string("[2001:db8::1]:7000:70"),
            Some(HostPort {
                host: 7000,
                container: 70,
                protocol: "tcp".into()
            })
        );
        // Container-only: nothing is published on the host.
        assert_eq!(parse_port_string("80"), None);
        assert_eq!(parse_port_string("[::]:80"), None);
        assert_eq!(parse_port_string("not-a-port"), None);
        assert_eq!(parse_port_string("[::]:not-a-port:80"), None);
        assert_eq!(parse_port_string("[::]:8080:not-a-port"), None);
        assert_eq!(parse_port_string("[::]:8080:80:extra"), None);
    }

    #[test]
    fn mapping_ipv6_bracketed_ports_detect_conflicts() {
        let compose = json!({
            "services": {
                "web": {
                    "image": "nginx:alpine",
                    "ports": [
                        "[::]:18730:80",
                        "[::1]:5353:53/udp"
                    ]
                }
            }
        });
        let dir = Path::new("/var/lib/casaos/apps/native-app");
        let mapping = map_compose(&compose, dir);
        assert_eq!(mapping.services.len(), 1);
        let ports = &mapping.services[0].ports;
        assert_eq!(
            ports,
            &vec![
                HostPort {
                    host: 18730,
                    container: 80,
                    protocol: "tcp".into(),
                },
                HostPort {
                    host: 5353,
                    container: 53,
                    protocol: "udp".into(),
                },
            ]
        );
        let claims: Vec<_> = ports
            .iter()
            .map(|port| {
                (
                    "native-app/web".to_string(),
                    port.host,
                    port.protocol.clone(),
                )
            })
            .collect();
        let conflicts = find_port_conflicts(&claims, 18730);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].host_port, 18730);
        assert_eq!(conflicts[0].protocol, "tcp");
        assert_eq!(conflicts[0].users, vec!["RAST (bind)", "native-app/web"]);
    }

    #[test]
    fn port_conflicts_group_users_and_flag_rast() {
        let claims = vec![
            ("a/web".to_string(), 8080, "tcp".to_string()),
            ("b/web".to_string(), 8080, "tcp".to_string()),
            ("c/web".to_string(), 9090, "tcp".to_string()),
        ];
        let conflicts = find_port_conflicts(&claims, 8720);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].host_port, 8080);
        assert_eq!(conflicts[0].users, vec!["a/web", "b/web"]);

        let claims = vec![("a/web".to_string(), 8720, "tcp".to_string())];
        let conflicts = find_port_conflicts(&claims, 8720);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].users, vec!["RAST (bind)", "a/web"]);
    }

    #[test]
    fn mount_owner_prefers_casaos_data_and_system() {
        let data = Path::new("/var/lib/rast");
        let storage = Path::new("/srv/rast");
        assert_eq!(mount_owner("/", data, storage, &[]), "system");
        assert_eq!(mount_owner("/boot/efi", data, storage, &[]), "system");
        assert_eq!(mount_owner("/DATA/AppData", data, storage, &[]), "casaos");
        assert_eq!(mount_owner("/srv/rast/shared", data, storage, &[]), "rast");
        assert_eq!(
            mount_owner(
                "/mnt/hdd2_HDD-1",
                data,
                storage,
                &["/mnt/hdd2_HDD-1".into()]
            ),
            "rast"
        );
        assert_eq!(
            mount_owner("/mnt/hdd2_HDD-1", data, storage, &[]),
            "unknown"
        );
    }

    #[test]
    fn mount_owner_transitions_only_explicitly_adopted_data_mount() {
        let data = Path::new("/var/lib/rast");
        let storage = Path::new("/srv/rast");
        let mount = "/DATA/phase5-mount-proof";
        assert_eq!(mount_owner(mount, data, storage, &[]), "casaos");

        let managed = vec![mount.to_string()];
        assert_eq!(mount_owner(mount, data, storage, &managed), "rast");
        for other in [
            "/DATA/phase5-mount-proof/child",
            "/DATA/phase5-mount-proof-other",
            "/DATA/other",
        ] {
            assert_eq!(mount_owner(other, data, storage, &managed), "casaos");
        }
        assert_eq!(mount_owner(mount, data, storage, &[]), "casaos");
        assert_eq!(
            mount_owner("/mnt/phase5-mount-proof", data, storage, &managed),
            "unknown"
        );
    }

    #[test]
    fn mount_owner_keeps_system_and_data_root_reserved_even_if_managed() {
        let data = Path::new("/DATA");
        let storage = Path::new("/DATA/AppData");
        let managed = vec![
            "/".into(),
            "/boot".into(),
            "/boot/efi".into(),
            "/DATA".into(),
        ];
        for mount in ["/", "/boot", "/boot/efi"] {
            assert_eq!(mount_owner(mount, data, storage, &managed), "system");
        }
        assert_eq!(mount_owner("/DATA", data, storage, &managed), "casaos");
        assert_eq!(
            mount_owner("/DATA/AppData", data, storage, &managed),
            "casaos"
        );
        assert_eq!(
            mount_owner("/DATA-other", data, storage, &managed),
            "unknown"
        );
    }

    #[test]
    fn appdata_scan_skips_symlinks_and_hidden_entries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("AppData");
        std::fs::create_dir(&root).expect("mkdir");
        let real = root.join("realapp");
        std::fs::create_dir(&real).expect("mkdir app");
        std::fs::write(real.join("docker-compose.yml"), "services: {}").expect("write");
        std::fs::create_dir(root.join(".hidden")).expect("mkdir hidden");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, root.join("linkapp")).expect("symlink");
        let scan = scan_appdata_at(&root);
        assert!(scan.readable);
        assert_eq!(scan.apps.len(), 1);
        assert_eq!(scan.apps[0].name, "realapp");
        assert_eq!(
            scan.apps[0].compose.as_ref().map(|c| c.filename.as_str()),
            Some("docker-compose.yml")
        );
        assert_eq!(scan.apps[0].entries, 1);

        let missing = scan_appdata_at(&dir.path().join("NoSuchDir"));
        assert!(!missing.readable);
        assert!(missing.apps.is_empty());
    }

    async fn import_pool() -> SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .connect("sqlite::memory:")
            .await
            .expect("in-memory pool");
        sqlx::query(
            "CREATE TABLE apps (id TEXT PRIMARY KEY, name TEXT NOT NULL, \
             slug TEXT NOT NULL UNIQUE, compose TEXT NOT NULL)",
        )
        .execute(&pool)
        .await
        .expect("apps table");
        sqlx::query(include_str!("../../migrations/0038_casaos_app_imports.sql"))
            .execute(&pool)
            .await
            .expect("casaos imports migration");
        pool
    }

    fn sample_mapping() -> Value {
        json!({
            "app": "nextcloud",
            "composePath": "/DATA/AppData/nextcloud/docker-compose.yml",
            "services": [{"name": "web", "image": "nextcloud:29", "ports": [{"host": 8080, "container": 80, "protocol": "tcp"}], "volumes": [], "environment": [], "dependsOn": []}],
            "topVolumes": [],
            "topNetworks": [],
            "notes": []
        })
    }

    #[tokio::test]
    async fn casaos_import_roundtrip_and_autostart_states() {
        let pool = import_pool().await;
        let mapping = sample_mapping();
        let imported = import_casa_app(
            &pool,
            "nextcloud",
            "nextcloud",
            "/DATA/AppData/nextcloud/docker-compose.yml",
            &mapping,
            "admin",
        )
        .await
        .expect("import");
        assert_eq!(imported.app, "nextcloud");
        assert_eq!(imported.autostart_state, "casaos");
        assert_eq!(imported.mapping["services"][0]["image"], "nextcloud:29");

        // Same app or slug twice is refused, never overwritten.
        assert!(import_casa_app(
            &pool,
            "nextcloud",
            "nextcloud",
            "/DATA/AppData/nextcloud/docker-compose.yml",
            &mapping,
            "admin",
        )
        .await
        .is_err());
        assert!(import_casa_app(
            &pool,
            "other",
            "nextcloud",
            "/DATA/AppData/other/docker-compose.yml",
            &mapping,
            "admin",
        )
        .await
        .is_err());

        // A slug collision with a RAST-managed app is refused too.
        sqlx::query("INSERT INTO apps (id, name, slug, compose) VALUES (?, ?, ?, ?)")
            .bind("rast-1")
            .bind("Shop")
            .bind("shop")
            .bind("services: {}")
            .execute(&pool)
            .await
            .expect("insert rast app");
        assert!(import_casa_app(
            &pool,
            "shop",
            "shop",
            "/DATA/AppData/shop/docker-compose.yml",
            &mapping,
            "admin",
        )
        .await
        .is_err());

        // Autostart handover and revert are recorded state moves.
        let handed = set_autostart_state(&pool, &imported.id, "handed_over")
            .await
            .expect("handover")
            .expect("row");
        assert_eq!(handed.autostart_state, "handed_over");
        assert!(set_autostart_state(&pool, &imported.id, "bogus")
            .await
            .is_err());
        let back = set_autostart_state(&pool, &imported.id, "casaos")
            .await
            .expect("revert")
            .expect("row");
        assert_eq!(back.autostart_state, "casaos");

        assert_eq!(list_imports(&pool).await.expect("list").len(), 1);
        assert!(delete_import(&pool, &imported.id).await.expect("delete"));
        assert!(!delete_import(&pool, &imported.id)
            .await
            .expect("delete again"));
        assert!(get_import(&pool, &imported.id)
            .await
            .expect("get")
            .is_none());
    }

    fn empty_report() -> CasaOsReport {
        CasaOsReport {
            detected: false,
            markers: vec![
                CasaOsMarker {
                    path: "/DATA".into(),
                    exists: true,
                    is_dir: true,
                },
                CasaOsMarker {
                    path: "/DATA/AppData".into(),
                    exists: false,
                    is_dir: false,
                },
            ],
            appdata_path: "/DATA/AppData".into(),
            appdata_readable: false,
            appdata_error: None,
            apps: vec![],
            mounts: vec![],
            data_is_mount: false,
            docker_available: false,
            docker_reason: None,
            port_conflicts: vec![],
            generated_at_ms: 0,
            imports: vec![],
            adopted_mounts: vec![],
        }
    }

    #[test]
    fn recovery_gates_are_independent_and_do_not_bypass_adoption() {
        let mut report = empty_report();
        report.mounts.push(MountOwnership {
            mount_point: "/mnt/pending".into(),
            owner: "casaos".into(),
            source: "/dev/fixture".into(),
            filesystem: "ext4".into(),
        });
        for (backup, rollback) in [(false, false), (true, false), (false, true), (true, true)] {
            let gates = evaluate_removal_gates(&report, &[], &[], backup, rollback);
            assert_eq!(
                gates
                    .iter()
                    .find(|g| g.id == "backup-verified")
                    .unwrap()
                    .satisfied,
                backup
            );
            assert_eq!(
                gates
                    .iter()
                    .find(|g| g.id == "rollback-available")
                    .unwrap()
                    .satisfied,
                rollback
            );
            assert!(!gates.iter().all(|gate| gate.satisfied));
        }
    }

    #[test]
    fn removal_gates_refuse_without_backup_and_rollback() {
        let report = empty_report();
        let gates = evaluate_removal_gates(&report, &[], &[], false, false);
        assert_eq!(gates.len(), 6);
        assert!(!gates.iter().all(|g| g.satisfied));
        let backup = gates.iter().find(|g| g.id == "backup-verified").unwrap();
        assert!(!backup.satisfied);
        let rollback = gates.iter().find(|g| g.id == "rollback-available").unwrap();
        assert!(!rollback.satisfied);
        // With nothing CasaOS-shaped around, the mount/app/data gates pass.
        assert!(
            gates
                .iter()
                .find(|g| g.id == "mounts-adopted")
                .unwrap()
                .satisfied
        );
        assert!(
            gates
                .iter()
                .find(|g| g.id == "apps-handed-over")
                .unwrap()
                .satisfied
        );
        assert!(
            gates
                .iter()
                .find(|g| g.id == "data-preserved")
                .unwrap()
                .satisfied
        );
    }

    #[test]
    fn removal_gates_list_unadopted_mounts_and_unimported_apps() {
        let mut report = empty_report();
        report.detected = true;
        report.mounts = vec![
            MountOwnership {
                mount_point: "/DATA".into(),
                source: "/dev/sda2".into(),
                filesystem: "ext4".into(),
                owner: "casaos".into(),
            },
            MountOwnership {
                mount_point: "/DATA/media".into(),
                source: "/dev/sdb1".into(),
                filesystem: "ext4".into(),
                owner: "casaos".into(),
            },
        ];
        report.apps = vec![CasaAppReport {
            app: CasaAppDir {
                name: "nextcloud".into(),
                path: "/DATA/AppData/nextcloud".into(),
                entries: 3,
                compose: None,
            },
            native_adoption_source: false,
            mapping: None,
            mapping_error: None,
            mapping_skipped: true,
        }];
        let gates = evaluate_removal_gates(&report, &[], &[], true, false);
        let mounts = gates.iter().find(|g| g.id == "mounts-adopted").unwrap();
        assert!(!mounts.satisfied);
        // /DATA itself is never in the adoption list — only /DATA/media.
        assert_eq!(
            mounts.detail,
            "CasaOS-owned mounts not yet adopted: /DATA/media."
        );
        let apps = gates.iter().find(|g| g.id == "apps-handed-over").unwrap();
        assert!(!apps.satisfied);
        assert!(apps.detail.contains("nextcloud"));

        // Adopt the mount and import + hand over the app: those gates pass.
        let adopted = vec!["/DATA/media".to_string()];
        let imports = vec![CasaAppImport {
            id: "i1".into(),
            app: "nextcloud".into(),
            slug: "nextcloud".into(),
            compose_path: "/DATA/AppData/nextcloud/docker-compose.yml".into(),
            mapping: json!({}),
            autostart_state: "handed_over".into(),
            created_by: "admin".into(),
            created_at: 0,
            updated_at: 0,
        }];
        let gates = evaluate_removal_gates(&report, &imports, &adopted, true, false);
        assert!(
            gates
                .iter()
                .find(|g| g.id == "mounts-adopted")
                .unwrap()
                .satisfied
        );
        assert!(
            gates
                .iter()
                .find(|g| g.id == "apps-handed-over")
                .unwrap()
                .satisfied
        );
        // Backup + rollback still block removal.
        assert!(!gates.iter().all(|g| g.satisfied));
    }
}
