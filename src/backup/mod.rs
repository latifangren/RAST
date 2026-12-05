//! Backup engine.
//!
//! Backups are self-contained `.tar.gz` archives containing:
//!
//! ```text
//! manifest.json      format version, schema version, scope, file checksums
//! db/rast.db         consistent SQLite snapshot (VACUUM INTO, WAL safe)
//! config/rast.toml   configuration (if present)
//! config/rast.env    environment file (if present)
//! config/secret.key  server master key (needed to decrypt app secrets)
//! apps/apps.json     managed deployment metadata (compose + encrypted env)
//! users/...          optional copy of user homes, shared folders and mail
//! ```
//!
//! The live database is never copied directly: `VACUUM INTO` produces a
//! transactionally consistent snapshot including committed WAL data.

use std::{
    collections::HashSet,
    fs::{File, OpenOptions},
    io::{BufReader, BufWriter, Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

use crate::{
    config::Config,
    db,
    error::{AppError, AppResult},
};

pub mod remote;
pub mod schedule;

pub const BACKUP_FORMAT: u32 = 1;
pub const SCOPES: [&str; 6] = ["db", "config", "users", "apps", "system", "data"];
pub const BACKUP_EXTENSION: &str = "tar.gz";
/// Maximum backup retention window (in days) included in the free/standard plan.
/// Longer retention windows (> 7 days) are reserved for subscription plans.
pub const MAX_FREE_RETENTION_DAYS: i64 = 7;
/// Default retention window (in days) if not explicitly configured.
pub const DEFAULT_RETENTION_DAYS: i64 = 7;
/// Maximum number of archives retained on the standard plan (caps hourly/manual bursts).
pub const MAX_FREE_RETENTION_COUNT: i64 = 14;

pub type ProgressFn = Arc<dyn Fn(u64, u64, String) + Send + Sync>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestEntry {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub format: u32,
    pub app: String,
    pub app_version: String,
    pub schema_version: i64,
    pub created_at: i64,
    pub hostname: String,
    pub scopes: Vec<String>,
    pub note: String,
    pub entries: Vec<ManifestEntry>,
}

/// Metadata returned to the API/CLI after a backup completes.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupMeta {
    pub id: String,
    pub file_name: String,
    pub path: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub scopes: Vec<String>,
    pub created_at: i64,
    pub duration_ms: i64,
}

/// Default output directory for backups.
pub fn default_out_dir(cfg: &Config) -> PathBuf {
    cfg.backup_dir()
}

/// Validate and normalise the requested scopes.
pub fn normalize_scopes(scopes: &[String]) -> AppResult<Vec<String>> {
    let known: HashSet<&str> = SCOPES.iter().copied().collect();
    let mut out: Vec<String> = Vec::new();
    for scope in scopes {
        let scope = scope.trim().to_ascii_lowercase();
        if scope.is_empty() {
            continue;
        }
        if !known.contains(scope.as_str()) {
            return Err(AppError::bad_request(format!(
                "unknown backup scope {scope:?}; valid scopes: db, config, users, apps, system, data"
            )));
        }
        if !out.contains(&scope) {
            out.push(scope);
        }
    }
    if out.is_empty() {
        out.push("db".to_string());
        out.push("config".to_string());
    }
    Ok(out)
}

/// Create a backup archive. This touches the filesystem and (for large user
/// trees) can take a while — callers should run it as a background job.
pub async fn create(
    cfg: &Config,
    pool: Option<&SqlitePool>,
    scopes: &[String],
    note: &str,
    out_dir: Option<&Path>,
    progress: Option<ProgressFn>,
) -> AppResult<BackupMeta> {
    let scopes = normalize_scopes(scopes)?;
    let configured = cfg.backup_dir();
    let out_dir = out_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| default_out_dir(cfg));
    std::fs::create_dir_all(&out_dir)?;
    if scopes.iter().any(|scope| scope == "data") {
        let selected = std::fs::canonicalize(&out_dir)?;
        if selected != std::fs::canonicalize(&configured)? {
            return Err(AppError::bad_request(
                "the DATA scope requires the configured RAST backup directory",
            ));
        }
    }

    let now = db::now_ms();
    let stamp = format_stamp(now);
    let suffix = scopes.join("-");
    let file_name = format!("rast-{stamp}-{suffix}.{BACKUP_EXTENSION}");
    let final_path = out_dir.join(&file_name);

    let mut guard = BackupLock::acquire(cfg)?;
    let result = create_inner(cfg, pool, &scopes, note, &final_path, now, &progress).await;
    guard.release();
    let meta = result?;
    let checks = async {
        let verification = verify(Path::new(&meta.path)).await?;
        if !verification
            .get("ok")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Err(AppError::internal(format!(
                "backup archive verification failed: {verification}"
            )));
        }
        if meta.scopes.iter().any(|scope| scope == "data") {
            let restore = test_restore(Path::new(&meta.path)).await?;
            if !restore.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                return Err(AppError::internal(format!(
                    "backup restore drill failed: {restore}"
                )));
            }
        }
        Ok::<(), AppError>(())
    }
    .await;
    if let Err(error) = checks {
        let _ = std::fs::remove_file(&meta.path);
        return Err(error);
    }

    if let Some(pool) = pool {
        sqlx::query(
            "INSERT INTO backups (id, file_name, path, size_bytes, sha256, scope, status, note, created_at, finished_at)
             VALUES (?, ?, ?, ?, ?, ?, 'done', ?, ?, ?)",
        )
        .bind(&meta.id)
        .bind(&meta.file_name)
        .bind(&meta.path)
        .bind(meta.size_bytes as i64)
        .bind(&meta.sha256)
        .bind(serde_json::to_string(&meta.scopes).unwrap_or_else(|_| "[]".into()))
        .bind(note)
        .bind(meta.created_at)
        .bind(db::now_ms())
        .execute(pool)
        .await?;
    }
    Ok(meta)
}

async fn create_inner(
    cfg: &Config,
    pool: Option<&SqlitePool>,
    scopes: &[String],
    note: &str,
    final_path: &Path,
    created_at: i64,
    progress: &Option<ProgressFn>,
) -> AppResult<BackupMeta> {
    let tmp_root = cfg.data_dir.join("tmp");
    std::fs::create_dir_all(&tmp_root)?;
    let id = uuid::Uuid::new_v4().to_string();
    let work_dir = tmp_root.join(format!("backup-{id}"));
    std::fs::create_dir_all(&work_dir)?;
    // Ensure the work dir is removed on every exit path.
    let _guard = TempDirGuard(work_dir.clone());

    emit(progress, 0, 100, "preparing".to_string());

    let mut data_archive: Option<PathBuf> = None;
    let mut helper_archive_guard: Option<TempFileGuard> = None;
    if scopes.iter().any(|scope| scope == "data") {
        let archive_name = format!("rast-data-{id}.tar.gz");
        let backup_dir = cfg.backup_dir();
        let info = crate::host_storage::client::StorageHelperClient::default()
            .backup_data_with_excludes(
                &backup_dir.to_string_lossy(),
                &archive_name,
                &cfg.backup_data_excludes,
            )
            .await
            .map_err(|error| {
                AppError::internal(format!("/DATA backup helper failed: {}", error.message()))
            })?;
        let archive_path = PathBuf::from(&info.path);
        let canonical_backup_dir = std::fs::canonicalize(&backup_dir)?;
        let canonical_archive = std::fs::canonicalize(&archive_path)
            .map_err(|_| AppError::internal("/DATA helper returned an invalid archive path"))?;
        if canonical_archive.parent() != Some(canonical_backup_dir.as_path())
            || canonical_archive.file_name().and_then(|name| name.to_str()) != Some(&archive_name)
            || !canonical_archive.is_file()
        {
            return Err(AppError::internal(
                "/DATA helper returned an invalid archive path",
            ));
        }
        helper_archive_guard = Some(TempFileGuard(canonical_archive.clone()));
        let data_meta = std::fs::metadata("/DATA").map_err(|error| {
            AppError::internal(format!("cannot inspect /DATA filesystem: {error}"))
        })?;
        let backup_meta = std::fs::metadata(&backup_dir)?;
        if data_meta.dev() == backup_meta.dev() {
            return Err(AppError::internal(
                "/DATA backup directory is on the same filesystem as /DATA",
            ));
        }
        let (hash, size) = sha256_and_size(&archive_path)?;
        if hash != info.sha256 || size != info.size_bytes {
            return Err(AppError::internal(
                "/DATA helper archive hash or size verification failed",
            ));
        }
        data_archive = Some(archive_path);
    }
    let _helper_archive_guard = helper_archive_guard;

    // ---- consistent database snapshot -------------------------------------
    let db_snapshot = work_dir.join("rast.db");
    if scopes.iter().any(|s| s == "db") {
        let owned_pool;
        let pool_ref = match pool {
            Some(p) => p,
            None => {
                owned_pool = db::connect(&cfg.db_path(), 2).await?;
                &owned_pool
            }
        };
        // VACUUM INTO creates a consistent snapshot of the live database.
        let target = db_snapshot.to_string_lossy().to_string();
        sqlx::query("VACUUM INTO ?")
            .bind(&target)
            .execute(pool_ref)
            .await
            .map_err(|e| AppError::internal(format!("database snapshot failed: {e}")))?;
        if !db_snapshot.exists() {
            return Err(AppError::internal("database snapshot was not created"));
        }
        emit(progress, 14, 100, "database snapshot".to_string());
    }

    // ---- configuration -----------------------------------------------------
    let mut config_files: Vec<(String, PathBuf)> = Vec::new();
    if scopes.iter().any(|s| s == "config") {
        let candidates = [
            (cfg.loaded_from.clone(), "config/rast.toml"),
            (
                Some(PathBuf::from("/etc/rast/rast.toml")),
                "config/rast.toml",
            ),
            (Some(PathBuf::from("/etc/rast/rast.env")), "config/rast.env"),
            (Some(cfg.secret_path()), "config/secret.key"),
        ];
        let mut seen = HashSet::new();
        for (source, target) in candidates {
            if let Some(source) = source {
                if !source.is_file() || !seen.insert(target.to_string()) {
                    continue;
                }
                if seen.contains(target) && config_files.iter().any(|(t, _)| t == target) {
                    continue;
                }
                config_files.push((target.to_string(), source));
            }
        }
        // secret.key must always be present for restorable encrypted secrets.
        if !config_files.iter().any(|(t, _)| t == "config/secret.key") && cfg.secret_path().exists()
        {
            config_files.push(("config/secret.key".to_string(), cfg.secret_path()));
        }
        emit(progress, 20, 100, "configuration".to_string());
    }

    // ---- deployment metadata ----------------------------------------------
    let mut apps_json: Option<Value> = None;
    if scopes.iter().any(|s| s == "apps") {
        if let Some(pool) = pool {
            let rows = sqlx::query(
                "SELECT name, slug, compose, env_json, status, created_at, updated_at FROM apps ORDER BY slug",
            )
            .fetch_all(pool)
            .await?;
            use sqlx::Row;
            let items: Vec<Value> = rows
                .into_iter()
                .map(|row| {
                    json!({
                        "name": row.get::<String, _>("name"),
                        "slug": row.get::<String, _>("slug"),
                        "compose": row.get::<String, _>("compose"),
                        "env": row.get::<String, _>("env_json"),
                        "status": row.get::<String, _>("status"),
                        "createdAt": row.get::<i64, _>("created_at"),
                        "updatedAt": row.get::<i64, _>("updated_at"),
                    })
                })
                .collect();
            apps_json = Some(json!({"format": 1, "apps": items}));
        }
    }

    // ---- full server snapshot (`system` scope) -----------------------------
    let mut system_entries: Vec<(PathBuf, String)> = Vec::new();
    if scopes.iter().any(|s| s == "system") {
        emit(
            progress,
            24,
            100,
            "capturing full server snapshot (root)".to_string(),
        );
        let sys_dir = work_dir.join("system");
        std::fs::create_dir_all(&sys_dir)?;
        capture_system_snapshot(cfg, &sys_dir).await?;
        for entry in walkdir::WalkDir::new(&sys_dir)
            .follow_links(false)
            .into_iter()
            .filter_map(Result::ok)
        {
            if !entry.file_type().is_file() {
                continue;
            }
            if let Ok(rel) = entry.path().strip_prefix(&sys_dir) {
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                if !rel_str.is_empty() && !rel_str.ends_with(".stderr") {
                    system_entries.push((entry.path().to_path_buf(), format!("system/{rel_str}")));
                }
            }
        }
        system_entries.sort_by(|a, b| a.1.cmp(&b.1));
        emit(
            progress,
            28,
            100,
            "full server snapshot captured".to_string(),
        );
    }

    // ---- user data ---------------------------------------------------------
    let mut user_files: Vec<(PathBuf, String)> = Vec::new();
    if scopes.iter().any(|s| s == "users") {
        for (root, prefix) in [
            (cfg.homes_dir(), "users/homes"),
            (cfg.shared_dir(), "users/shared"),
            // Mail's raw messages (the database lists them).
            (cfg.data_dir.join("mail"), "users/mail"),
        ] {
            if !root.is_dir() {
                continue;
            }
            for entry in walkdir::WalkDir::new(&root)
                .follow_links(false)
                .into_iter()
                .filter_map(Result::ok)
            {
                if !entry.file_type().is_file() {
                    continue;
                }
                let rel = entry
                    .path()
                    .strip_prefix(&root)
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|_| entry.file_name().to_string_lossy().to_string());
                user_files.push((entry.path().to_path_buf(), format!("{prefix}/{rel}")));
            }
        }
    }

    // ---- build the archive -------------------------------------------------
    let total_units = 100u64;
    let tmp_archive = work_dir.join("archive.tar.gz");
    {
        let file = File::create(&tmp_archive)?;
        let writer = BufWriter::with_capacity(256 * 1024, file);
        let compression = if scopes.iter().any(|s| s == "system") {
            Compression::none()
        } else {
            Compression::fast()
        };
        let encoder = GzEncoder::new(writer, compression);
        let mut builder = tar::Builder::new(encoder);
        let mut entries: Vec<ManifestEntry> = Vec::new();

        let add_bytes = |builder: &mut tar::Builder<_>,
                         entries: &mut Vec<ManifestEntry>,
                         path: &str,
                         data: &[u8]|
         -> AppResult<()> {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o600);
            header.set_mtime((created_at / 1000) as u64);
            header.set_cksum();
            builder
                .append_data(&mut header, path, data)
                .map_err(|e| AppError::internal(format!("cannot write archive: {e}")))?;
            entries.push(ManifestEntry {
                path: path.to_string(),
                size: data.len() as u64,
                sha256: sha256_bytes(data),
            });
            Ok(())
        };

        // Database
        if db_snapshot.exists() {
            let data = std::fs::read(&db_snapshot)?;
            add_bytes(&mut builder, &mut entries, "db/rast.db", &data)?;
        }
        emit(progress, 30, total_units, "database added".to_string());

        // Config
        for (target, source) in &config_files {
            let data = std::fs::read(source).map_err(|e| {
                AppError::internal(format!("cannot read {}: {e}", source.display()))
            })?;
            add_bytes(&mut builder, &mut entries, target, &data)?;
        }

        // Apps metadata
        if let Some(value) = &apps_json {
            let data = serde_json::to_vec_pretty(value).unwrap_or_default();
            add_bytes(&mut builder, &mut entries, "apps/apps.json", &data)?;
        }

        // Full server snapshot files (streamed from disk, bounded memory)
        for (source, target) in &system_entries {
            let mut file = File::open(source).map_err(|e| {
                AppError::internal(format!("cannot read {}: {e}", source.display()))
            })?;
            let size = file.metadata().map(|m| m.len()).unwrap_or(0);
            let mut header = tar::Header::new_gnu();
            header.set_size(size);
            header.set_mode(0o600);
            header.set_mtime((created_at / 1000) as u64);
            header.set_cksum();
            builder
                .append_data(&mut header, target, &mut file)
                .map_err(|e| AppError::internal(format!("cannot archive server snapshot: {e}")))?;
            entries.push(ManifestEntry {
                path: target.clone(),
                size,
                sha256: sha256_file(source).unwrap_or_default(),
            });
        }

        if let Some(path) = &data_archive {
            let imported_excludes =
                import_data_archive(&mut builder, &mut entries, path, created_at)?;
            let configured_excludes =
                crate::host_storage::protocol::normalize_data_excludes(&cfg.backup_data_excludes)
                    .map_err(|error| {
                    AppError::internal(format!("configured /DATA exclusions are invalid: {error}"))
                })?;
            if imported_excludes != configured_excludes {
                return Err(AppError::internal(
                    "/DATA helper manifest exclusions do not match configured exclusions",
                ));
            }
        }

        // User files (streamed one by one, bounded memory)
        let user_total = user_files.len() as u64;
        for (index, (source, target)) in user_files.iter().enumerate() {
            let mut file = match File::open(source) {
                Ok(f) => f,
                Err(e) => {
                    tracing::warn!(path = %source.display(), error = %e, "skipping unreadable backup file");
                    continue;
                }
            };
            let size = file.metadata().map(|m| m.len()).unwrap_or(0);
            let mut header = tar::Header::new_gnu();
            header.set_size(size);
            header.set_mode(0o600);
            header.set_mtime((created_at / 1000) as u64);
            header.set_cksum();
            builder
                .append_data(&mut header, target, &mut file)
                .map_err(|e| AppError::internal(format!("cannot archive user file: {e}")))?;
            entries.push(ManifestEntry {
                path: target.clone(),
                size,
                sha256: sha256_file(source).unwrap_or_default(),
            });
            if index % 32 == 0 {
                let done = 30 + ((index as u64 * 55) / user_total.max(1));
                emit(
                    progress,
                    done,
                    total_units,
                    format!("archiving {index}/{user_total}"),
                );
            }
        }

        // Manifest (last, once the entry list is complete)
        let manifest = Manifest {
            format: BACKUP_FORMAT,
            app: crate::NAME.to_string(),
            app_version: crate::VERSION.to_string(),
            schema_version: db::embedded_schema_version(),
            created_at,
            hostname: hostname(),
            scopes: scopes.to_vec(),
            note: note.to_string(),
            entries: entries.clone(),
        };
        let manifest_data = serde_json::to_vec_pretty(&manifest)
            .map_err(|e| AppError::internal(format!("cannot serialise manifest: {e}")))?;
        add_bytes(&mut builder, &mut entries, "manifest.json", &manifest_data)?;

        builder
            .finish()
            .map_err(|e| AppError::internal(format!("cannot finish archive: {e}")))?;
        let encoder = builder
            .into_inner()
            .map_err(|e| AppError::internal(format!("cannot finish archive: {e}")))?;
        let mut writer = encoder
            .finish()
            .map_err(|e| AppError::internal(format!("cannot finish archive: {e}")))?;
        writer.flush()?;
        writer.get_ref().sync_all().ok();
    }
    emit(progress, 90, total_units, "checksum".to_string());

    let (sha256, size_bytes) = sha256_and_size(&tmp_archive)?;
    // Link atomically without replacing any existing backup with a colliding name.
    std::fs::hard_link(&tmp_archive, final_path).map_err(|error| {
        AppError::internal(format!(
            "cannot finalize backup without replacement: {error}"
        ))
    })?;
    if let Err(error) = std::fs::remove_file(&tmp_archive) {
        let _ = std::fs::remove_file(final_path);
        return Err(error.into());
    }
    emit(progress, 100, total_units, "done".to_string());

    Ok(BackupMeta {
        id: uuid::Uuid::new_v4().to_string(),
        file_name: final_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default(),
        path: final_path.to_string_lossy().to_string(),
        size_bytes,
        sha256,
        scopes: scopes.to_vec(),
        created_at,
        duration_ms: db::now_ms() - created_at,
    })
}

fn import_data_archive<W: Write>(
    builder: &mut tar::Builder<W>,
    entries: &mut Vec<ManifestEntry>,
    path: &Path,
    created_at: i64,
) -> AppResult<Vec<String>> {
    let file = File::open(path)?;
    let mut archive = tar::Archive::new(GzDecoder::new(BufReader::new(file)));
    let data_entries = archive
        .entries()
        .map_err(|e| AppError::internal(format!("cannot read helper /DATA archive: {e}")))?;
    let mut data_manifest: Option<Value> = None;
    let mut imported = std::collections::HashMap::new();
    for entry in data_entries {
        let mut entry = entry
            .map_err(|e| AppError::internal(format!("invalid helper /DATA archive entry: {e}")))?;
        if !entry.header().entry_type().is_file() {
            return Err(AppError::internal(
                "helper /DATA archive contains a non-file entry",
            ));
        }
        let path = entry
            .path()
            .map_err(|e| AppError::internal(format!("invalid helper path: {e}")))?
            .into_owned();
        if path.is_absolute()
            || path
                .components()
                .any(|component| matches!(component, std::path::Component::ParentDir))
        {
            return Err(AppError::internal(
                "helper /DATA archive contains an unsafe path",
            ));
        }
        let name = path
            .to_str()
            .ok_or_else(|| AppError::internal("non-UTF-8 helper archive path"))?
            .to_string();
        if name == "manifest-data.json" {
            if data_manifest.is_some() {
                return Err(AppError::internal("duplicate helper /DATA manifest"));
            }
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes)?;
            let value: Value = serde_json::from_slice(&bytes)
                .map_err(|e| AppError::internal(format!("invalid helper /DATA manifest: {e}")))?;
            if value.get("scope").and_then(Value::as_str) != Some("data")
                || value.get("source").and_then(Value::as_str) != Some("/DATA")
            {
                return Err(AppError::internal(
                    "helper /DATA manifest has unexpected scope/source",
                ));
            }
            if !value
                .get("excludes")
                .and_then(Value::as_array)
                .is_some_and(|excludes| excludes.iter().all(Value::is_string))
            {
                return Err(AppError::internal(
                    "helper /DATA manifest has an invalid excludes list",
                ));
            }
            data_manifest = Some(value);
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o600);
            header.set_mtime((created_at / 1000) as u64);
            header.set_cksum();
            builder
                .append_data(&mut header, "manifest-data.json", bytes.as_slice())
                .map_err(|e| AppError::internal(format!("cannot append /DATA manifest: {e}")))?;
            entries.push(ManifestEntry {
                path: "manifest-data.json".to_string(),
                size: bytes.len() as u64,
                sha256: sha256_bytes(&bytes),
            });
            continue;
        }
        if !name.starts_with("DATA/") || imported.contains_key(&name) {
            return Err(AppError::internal(
                "unexpected or duplicate helper /DATA path",
            ));
        }
        let size = entry
            .header()
            .size()
            .map_err(|e| AppError::internal(format!("invalid helper entry size: {e}")))?;
        let mut hasher = Sha256::new();
        let mut reader = BackupHashingReader::new(&mut entry, &mut hasher);
        let target = format!("data/{name}");
        let mut header = tar::Header::new_gnu();
        header.set_size(size);
        header.set_mode(0o600);
        header.set_mtime((created_at / 1000) as u64);
        header.set_cksum();
        builder
            .append_data(&mut header, &target, &mut reader)
            .map_err(|e| AppError::internal(format!("cannot import /DATA entry: {e}")))?;
        if reader.bytes_read != size {
            return Err(AppError::internal("short read while importing /DATA entry"));
        }
        let digest = hex::encode(hasher.finalize());
        imported.insert(name.clone(), (size, digest.clone()));
        entries.push(ManifestEntry {
            path: target,
            size,
            sha256: digest,
        });
    }
    let manifest =
        data_manifest.ok_or_else(|| AppError::internal("helper /DATA manifest is missing"))?;
    let excludes = manifest
        .get("excludes")
        .and_then(Value::as_array)
        .ok_or_else(|| AppError::internal("helper /DATA manifest has an invalid excludes list"))?
        .iter()
        .map(|value| {
            value.as_str().map(str::to_string).ok_or_else(|| {
                AppError::internal("helper /DATA manifest has an invalid excludes list")
            })
        })
        .collect::<AppResult<Vec<_>>>()?;
    let expected = manifest
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(|| AppError::internal("helper /DATA entries are missing"))?;
    let mut expected_paths = HashSet::new();
    for item in expected {
        let rel = item
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| AppError::internal("helper manifest path is missing"))?;
        if !expected_paths.insert(rel.to_string())
            || !rel.starts_with("DATA/")
            || Path::new(rel)
                .components()
                .any(|component| matches!(component, std::path::Component::ParentDir))
        {
            return Err(AppError::internal(
                "unsafe or duplicate helper manifest path",
            ));
        }
        let size = item
            .get("size")
            .and_then(Value::as_u64)
            .ok_or_else(|| AppError::internal("helper manifest size is missing"))?;
        let sha = item
            .get("sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| AppError::internal("helper manifest hash is missing"))?;
        if imported
            .get(rel)
            .is_none_or(|(actual_size, actual_sha)| *actual_size != size || actual_sha != sha)
        {
            return Err(AppError::internal(format!(
                "helper manifest verification failed for {rel}"
            )));
        }
    }
    if imported.keys().cloned().collect::<HashSet<_>>() != expected_paths {
        return Err(AppError::internal(
            "helper /DATA archive has missing or extra files",
        ));
    }
    Ok(excludes)
}

/// Verify an archive: checksums of every entry, manifest sanity and (when
/// present) SQLite integrity of the embedded database.
pub async fn verify(path: &Path) -> AppResult<Value> {
    if !path.is_file() {
        return Err(AppError::NotFound("backup archive not found"));
    }
    let file = File::open(path)?;
    let reader = BufReader::with_capacity(256 * 1024, file);
    let decoder = GzDecoder::new(reader);
    let mut archive = tar::Archive::new(decoder);

    let mut manifest: Option<Manifest> = None;
    let mut data_manifest: Option<Value> = None;
    let mut db_bytes: Option<Vec<u8>> = None;

    let mut actual_digests: std::collections::HashMap<String, (u64, String)> =
        std::collections::HashMap::new();
    let mut duplicate_entries = false;
    let mut buf = vec![0u8; 64 * 1024];

    for entry in archive
        .entries()
        .map_err(|e| AppError::internal(format!("cannot read archive: {e}")))?
    {
        let mut entry = entry.map_err(|e| AppError::internal(format!("corrupt archive: {e}")))?;
        let entry_path = entry
            .path()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        if actual_digests.contains_key(&entry_path) {
            duplicate_entries = true;
        }
        if entry_path == "manifest.json"
            || entry_path == "manifest-data.json"
            || entry_path == "db/rast.db"
        {
            let mut data = Vec::new();
            entry
                .read_to_end(&mut data)
                .map_err(|e| AppError::internal(format!("cannot read archive entry: {e}")))?;
            let size = data.len() as u64;
            let sha = sha256_bytes(&data);
            actual_digests.insert(entry_path.clone(), (size, sha));
            if entry_path == "manifest.json" {
                manifest = serde_json::from_slice(&data).ok();
            } else if entry_path == "manifest-data.json" {
                data_manifest = serde_json::from_slice(&data).ok();
            } else {
                db_bytes = Some(data);
            }
            tracing::debug!(entry = %entry_path, size, "backup entry");
        } else {
            let mut hasher = Sha256::new();
            let mut size = 0u64;
            loop {
                let n = entry
                    .read(&mut buf)
                    .map_err(|e| AppError::internal(format!("cannot read archive entry: {e}")))?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                size += n as u64;
            }
            actual_digests.insert(entry_path.clone(), (size, hex::encode(hasher.finalize())));
            tracing::debug!(entry = %entry_path, size, "backup entry");
        }
    }

    let mut checks = json!({
        "archive": true,
        "manifest": false,
        "checksums": false,
        "database": Value::Null,
        "dataManifest": Value::Null,
        "dataExcludes": Value::Null,
    });
    let Some(manifest) = manifest else {
        return Ok(json!({
            "ok": false,
            "checks": checks,
            "error": "manifest.json is missing or invalid",
        }));
    };
    checks["manifest"] = json!(true);

    // Compare streamed digests against the manifest.
    let mut mismatches = Vec::new();
    let mut data_excludes: Option<Vec<String>> = None;
    let data_manifest_ok = if manifest.scopes.iter().any(|scope| scope == "data") {
        match data_manifest.as_ref() {
            Some(value)
                if value.get("scope").and_then(Value::as_str) == Some("data")
                    && value.get("source").and_then(Value::as_str) == Some("/DATA") =>
            {
                if let Some(data_entries) = value.get("entries").and_then(Value::as_array) {
                    match value
                        .get("excludes")
                        .and_then(Value::as_array)
                        .and_then(|values| {
                            values.iter().map(Value::as_str).collect::<Option<Vec<_>>>()
                        }) {
                        Some(excludes) => {
                            data_excludes =
                                Some(excludes.into_iter().map(str::to_string).collect());
                            let mut data_valid = !data_entries.is_empty();
                            if data_entries.is_empty() {
                                mismatches.push("manifest-data.json has no entries".to_string());
                            }
                            let mut expected_data_paths = HashSet::new();
                            for expected_item in data_entries {
                                let Some(entry_rel) =
                                    expected_item.get("path").and_then(Value::as_str)
                                else {
                                    mismatches.push(
                                        "manifest-data.json has an entry without a path"
                                            .to_string(),
                                    );
                                    data_valid = false;
                                    continue;
                                };
                                let rel_path = Path::new(entry_rel);
                                let full_key = format!("data/{entry_rel}");
                                if rel_path.is_absolute()
                                    || rel_path
                                        .components()
                                        .any(|c| matches!(c, std::path::Component::ParentDir))
                                    || !entry_rel.starts_with("DATA/")
                                    || !expected_data_paths.insert(full_key.clone())
                                {
                                    mismatches.push(format!(
                                        "manifest-data.json invalid path: {entry_rel}"
                                    ));
                                    data_valid = false;
                                    continue;
                                }
                                match actual_digests.get(&full_key) {
                                    Some((size, sha))
                                        if Some(*size)
                                            == expected_item
                                                .get("size")
                                                .and_then(Value::as_u64)
                                            && Some(sha.as_str())
                                                == expected_item
                                                    .get("sha256")
                                                    .and_then(Value::as_str) => {}
                                    _ => {
                                        mismatches.push(format!(
                                            "manifest-data.json digest mismatch: {entry_rel}"
                                        ));
                                        data_valid = false;
                                    }
                                }
                            }
                            let actual_data_paths: HashSet<String> = actual_digests
                                .keys()
                                .filter(|path| path.starts_with("data/DATA/"))
                                .cloned()
                                .collect();
                            if actual_data_paths != expected_data_paths {
                                for extra_or_missing in
                                    actual_data_paths.symmetric_difference(&expected_data_paths)
                                {
                                    mismatches.push(format!(
                                        "manifest-data.json entry mismatch: {extra_or_missing}"
                                    ));
                                }
                                data_valid = false;
                            }
                            data_valid
                        }
                        None => {
                            mismatches.push(
                                "manifest-data.json has an invalid excludes list".to_string(),
                            );
                            false
                        }
                    }
                } else {
                    mismatches
                        .push("manifest-data.json has invalid scope/source/entries".to_string());
                    false
                }
            }
            Some(_) => {
                mismatches.push("manifest-data.json has invalid scope/source/entries".to_string());
                false
            }
            None => {
                mismatches.push("manifest-data.json is missing or invalid".to_string());
                false
            }
        }
    } else {
        true
    };
    if duplicate_entries {
        mismatches.push("duplicate archive entry".to_string());
    }
    let expected: std::collections::HashMap<String, &ManifestEntry> = manifest
        .entries
        .iter()
        .map(|e| (e.path.clone(), e))
        .collect();
    if expected.len() != manifest.entries.len() {
        mismatches.push("duplicate manifest entry".to_string());
    }
    if expected.contains_key("manifest.json") {
        mismatches.push("manifest.json must not list itself as a payload entry".to_string());
    }
    let mut seen = 0usize;
    for (entry_path, expected_entry) in &expected {
        match actual_digests.get(entry_path) {
            Some((size, sha)) if *size == expected_entry.size && *sha == expected_entry.sha256 => {
                seen += 1;
            }
            _ => mismatches.push(entry_path.clone()),
        }
    }
    for extra in actual_digests
        .keys()
        .filter(|path| path.as_str() != "manifest.json" && !expected.contains_key(*path))
    {
        mismatches.push(format!("unexpected archive entry: {extra}"));
    }
    checks["checksums"] = json!(mismatches.is_empty() && seen == expected.len());
    checks["dataManifest"] = if manifest.scopes.iter().any(|scope| scope == "data") {
        json!(data_manifest_ok)
    } else {
        Value::Null
    };
    checks["dataExcludes"] = json!(data_excludes.clone());

    // Database integrity check on the extracted snapshot.
    let mut db_ok = Value::Null;
    if let Some(bytes) = db_bytes {
        let tmp = tempfile_dir()?;
        let db_path = tmp.join("verify.db");
        std::fs::write(&db_path, &bytes)?;
        match check_sqlite_integrity(&db_path).await {
            Ok(ok) => db_ok = json!(ok),
            Err(e) => db_ok = json!({"ok": false, "error": e.to_string()}),
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
    checks["database"] = db_ok.clone();

    let all_ok = mismatches.is_empty()
        && checks["checksums"].as_bool().unwrap_or(false)
        && db_ok.get("ok").and_then(|v| v.as_bool()).unwrap_or(true);

    Ok(json!({
        "ok": all_ok,
        "manifest": {
            "format": manifest.format,
            "appVersion": manifest.app_version,
            "schemaVersion": manifest.schema_version,
            "createdAt": manifest.created_at,
            "hostname": manifest.hostname,
            "scopes": manifest.scopes,
            "note": manifest.note,
            "entries": manifest.entries.len(),
        },
        "checks": checks,
        "mismatches": mismatches,
        "sizeBytes": std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
        "path": path.display().to_string(),
    }))
}

/// Restore the database from an archive. The caller must stop the service
/// first; the previous database is preserved as a pre-restore copy.
pub async fn restore_database(cfg: &Config, archive: &Path) -> AppResult<Value> {
    let verification = verify(archive).await?;
    if !verification
        .get("ok")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Err(AppError::bad_request(format!(
            "backup verification failed; database restore was not started: {verification}"
        )));
    }
    // A running server holds `<data_dir>/rast.lock`; hold it ourselves for the
    // whole replacement so no server can start mid-restore either.
    let _instance = db::InstanceLock::try_acquire(cfg)
        .map_err(|e| AppError::internal(format!("cannot open the instance lock: {e}")))?
        .ok_or_else(|| {
            AppError::conflict(
                "a RAST server is running on this data directory; stop it (sudo systemctl stop rast.service) before restoring the database",
            )
        })?;
    let tmp_dir = cfg
        .data_dir
        .join("tmp")
        .join(format!("restore-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir)?;
    let _guard = TempDirGuard(tmp_dir.clone());

    let file = File::open(archive)?;
    let reader = BufReader::with_capacity(256 * 1024, file);
    let mut tar = tar::Archive::new(GzDecoder::new(reader));
    let mut found = false;
    let extracted = tmp_dir.join("rast.db");
    for entry in tar
        .entries()
        .map_err(|e| AppError::internal(format!("cannot read archive: {e}")))?
    {
        let mut entry = entry.map_err(|e| AppError::internal(format!("corrupt archive: {e}")))?;
        let path = entry
            .path()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        if path == "db/rast.db" {
            let mut out = File::create(&extracted)?;
            std::io::copy(&mut entry, &mut out)?;
            out.sync_all().ok();
            found = true;
            break;
        }
    }
    if !found {
        return Err(AppError::bad_request(
            "archive does not contain db/rast.db (was it created with the db scope?)",
        ));
    }
    let integrity = check_sqlite_integrity(&extracted).await?;
    if !integrity
        .get("ok")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return Err(AppError::bad_request(format!(
            "restored database failed integrity check: {integrity}"
        )));
    }

    let stamp = format_stamp(db::now_ms());
    let pre_restore_dir = cfg.backup_dir().join(format!("pre-restore-{stamp}"));
    std::fs::create_dir_all(&pre_restore_dir)?;
    let live = cfg.db_path();
    if live.exists() {
        std::fs::copy(&live, pre_restore_dir.join("rast.db"))?;
    }
    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{suffix}", live.display()));
        if sidecar.exists() {
            std::fs::copy(
                &sidecar,
                pre_restore_dir.join(sidecar.file_name().unwrap_or_default()),
            )?;
            std::fs::remove_file(&sidecar)?;
        }
    }
    // Atomic replacement: same directory, rename over the old file.
    let staging = cfg.data_dir.join(format!(".rast.db.restore-{stamp}"));
    std::fs::copy(&extracted, &staging)?;
    std::fs::rename(&staging, &live)?;
    if let Ok(meta) = std::fs::metadata(&live) {
        let _ = meta.permissions();
    }
    Ok(json!({
        "restored": true,
        "database": live.display().to_string(),
        "preRestoreBackup": pre_restore_dir.display().to_string(),
        "integrity": integrity,
        "message": "database restored; start rast.service and verify sign-in",
    }))
}

/// Run a full, non-destructive restore drill against `archive` in an isolated
/// temporary directory. Live data, the live database and `rast.lock` are never
/// touched.
pub async fn test_restore(archive: &Path) -> AppResult<Value> {
    if !archive.is_file() {
        return Err(AppError::NotFound("backup archive not found"));
    }
    let started = std::time::Instant::now();
    let sandbox_root = tempfile_dir()?;
    let _guard = TempDirGuard(sandbox_root.clone());
    let extract_dir = sandbox_root.join("extracted");
    let restore_data_dir = sandbox_root.join("restore-data");
    let restore_storage_dir = sandbox_root.join("restore-storage");
    std::fs::create_dir_all(&extract_dir)?;
    std::fs::create_dir_all(&restore_data_dir)?;
    std::fs::create_dir_all(&restore_storage_dir)?;

    let mut steps: Vec<Value> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    // 1. Extract the entire archive into the isolated sandbox while hashing
    //    every entry and guarding against path traversal.
    let mut manifest: Option<Manifest> = None;
    let mut data_manifest: Option<Value> = None;
    let mut actual_entries: std::collections::HashMap<String, (u64, String)> =
        std::collections::HashMap::new();
    let mut user_files = 0u64;
    let mut user_bytes = 0u64;
    let mut config_files: Vec<String> = Vec::new();
    let mut seen_entries = HashSet::new();
    let mut control_entries = HashSet::new();

    let extract_result: Result<(), String> = (|| {
        let file = File::open(archive).map_err(|e| format!("cannot open archive: {e}"))?;
        let reader = BufReader::with_capacity(256 * 1024, file);
        let mut tar = tar::Archive::new(GzDecoder::new(reader));
        let entries = tar
            .entries()
            .map_err(|e| format!("cannot read gzip/tar stream: {e}"))?;
        for entry in entries {
            let mut entry = entry.map_err(|e| format!("corrupt tar entry: {e}"))?;
            let rel = entry
                .path()
                .map_err(|e| format!("invalid entry path: {e}"))?
                .into_owned();
            let entry_path = rel.to_string_lossy().to_string();
            // Reject absolute paths or parent traversal inside archive.
            if rel.is_absolute()
                || rel
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                return Err(format!("unsafe archive path: {entry_path}"));
            }
            if !entry.header().entry_type().is_file() {
                return Err(format!("unsupported non-file archive entry: {entry_path}"));
            }
            if !seen_entries.insert(entry_path.clone()) {
                return Err(format!("duplicate archive entry: {entry_path}"));
            }
            if (entry_path == "manifest.json" || entry_path == "manifest-data.json")
                && !control_entries.insert(entry_path.clone())
            {
                return Err(format!("duplicate archive control entry: {entry_path}"));
            }
            let out_path = extract_dir.join(&rel);
            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("cannot create directory: {e}"))?;
            }
            let mut out =
                File::create(&out_path).map_err(|e| format!("cannot extract {entry_path}: {e}"))?;
            let mut hasher = Sha256::new();
            let mut buf = [0u8; 64 * 1024];
            let mut size = 0u64;
            loop {
                let n = entry
                    .read(&mut buf)
                    .map_err(|e| format!("read error on {entry_path}: {e}"))?;
                if n == 0 {
                    break;
                }
                out.write_all(&buf[..n])
                    .map_err(|e| format!("write error on {entry_path}: {e}"))?;
                hasher.update(&buf[..n]);
                size += n as u64;
            }
            let digest = hex::encode(hasher.finalize());
            if entry_path == "manifest.json" {
                let raw = std::fs::read(&out_path)
                    .map_err(|e| format!("cannot read manifest.json: {e}"))?;
                manifest = serde_json::from_slice(&raw).ok();
            } else if entry_path == "manifest-data.json" {
                let raw = std::fs::read(&out_path)
                    .map_err(|e| format!("cannot read manifest-data.json: {e}"))?;
                data_manifest = serde_json::from_slice(&raw).ok();
                actual_entries.insert(entry_path.clone(), (size, digest));
            } else {
                actual_entries.insert(entry_path.clone(), (size, digest));
                if entry_path.starts_with("users/") {
                    user_files += 1;
                    user_bytes += size;
                } else if entry_path.starts_with("config/") {
                    config_files.push(entry_path);
                }
            }
        }
        Ok(())
    })();

    if let Err(err) = extract_result {
        steps.push(json!({
            "id": "extract",
            "label": "Archive extraction",
            "ok": false,
            "detail": err,
        }));
        return Ok(json!({
            "ok": false,
            "dryRun": true,
            "durationMs": started.elapsed().as_millis() as u64,
            "steps": steps,
            "warnings": warnings,
            "error": err,
        }));
    }
    steps.push(json!({
        "id": "extract",
        "label": "Archive extraction",
        "ok": true,
        "detail": format!("Extracted {} file(s) to isolated sandbox", actual_entries.len()),
    }));

    // 2. Manifest & SHA-256 checksums.
    let Some(manifest) = manifest else {
        let msg = "manifest.json is missing or invalid".to_string();
        steps.push(json!({
            "id": "manifest",
            "label": "Manifest & checksums",
            "ok": false,
            "detail": msg,
        }));
        return Ok(json!({
            "ok": false,
            "dryRun": true,
            "durationMs": started.elapsed().as_millis() as u64,
            "steps": steps,
            "warnings": warnings,
            "error": msg,
        }));
    };

    let mut mismatches = Vec::new();
    let mut expected_paths = HashSet::new();
    for expected in &manifest.entries {
        if !expected_paths.insert(expected.path.clone()) {
            mismatches.push(format!("duplicate manifest entry: {}", expected.path));
            continue;
        }
        match actual_entries.get(&expected.path) {
            Some((size, sha)) if *size == expected.size && *sha == expected.sha256 => {}
            _ => mismatches.push(expected.path.clone()),
        }
    }
    for extra in actual_entries
        .keys()
        .filter(|path| !expected_paths.contains(*path))
    {
        mismatches.push(format!("unexpected archive entry: {extra}"));
    }
    let checksums_ok = mismatches.is_empty();
    steps.push(json!({
        "id": "manifest",
        "label": "Manifest & SHA-256 checksums",
        "ok": checksums_ok,
        "detail": if checksums_ok {
            format!(
                "Verified all {} manifest entries (format v{}, RAST v{})",
                manifest.entries.len(),
                manifest.format,
                manifest.app_version
            )
        } else {
            format!("Checksum mismatch on: {}", mismatches.join(", "))
        },
    }));

    // 3. Database restore simulation using the real `restore_database` routine
    //    pointed at our isolated temporary Config (never touches live data).
    let mut db_summary = Value::Null;
    let mut db_ok = true;
    let has_db_entry = extract_dir.join("db/rast.db").is_file();
    if manifest.scopes.iter().any(|s| s == "db") || has_db_entry {
        if !has_db_entry {
            db_ok = false;
            steps.push(json!({
                "id": "database",
                "label": "Database restore simulation",
                "ok": false,
                "detail": "Archive declares the db scope but db/rast.db is missing",
            }));
        } else {
            let sandbox_cfg = Config::from_parts(
                None,
                crate::config::FileConfig {
                    data_dir: Some(restore_data_dir.clone()),
                    storage_dir: Some(restore_storage_dir.clone()),
                    docker_enabled: Some(false),
                    ..Default::default()
                },
                |_| None,
            )
            .map_err(|e| AppError::internal(format!("cannot create sandbox config: {e}")))?;
            sandbox_cfg.ensure_dirs()?;

            match restore_database(&sandbox_cfg, archive).await {
                Ok(restored_info) => {
                    let restored_db_path = sandbox_cfg.db_path();
                    let inspect = inspect_restored_database(&restored_db_path).await;
                    match inspect {
                        Ok(info) => {
                            let integrity_ok =
                                restored_info["integrity"]["ok"].as_bool().unwrap_or(false);
                            let schema_version = info["schemaVersion"].as_i64().unwrap_or(0);
                            let current_schema = db::MIGRATOR
                                .migrations
                                .iter()
                                .map(|m| m.version)
                                .max()
                                .unwrap_or(0);
                            let schema_compatible = schema_version <= current_schema;
                            if !schema_compatible {
                                warnings.push(format!(
                                    "Backup schema v{schema_version} is newer than this server (v{current_schema}); upgrade RAST before restoring."
                                ));
                            }
                            let tables_ok = info["coreTablesReadable"].as_bool().unwrap_or(false);
                            db_ok = integrity_ok && tables_ok;
                            db_summary = info.clone();
                            let detail = if db_ok {
                                format!(
                                    "Restored to sandbox, PRAGMA integrity_check passed (schema v{}, {} users, {} shares, {} apps)",
                                    schema_version,
                                    info["users"].as_i64().unwrap_or(0),
                                    info["shares"].as_i64().unwrap_or(0),
                                    info["apps"].as_i64().unwrap_or(0),
                                )
                            } else {
                                "Database restored to sandbox but failed integrity or core-table checks".to_string()
                            };
                            steps.push(json!({
                                "id": "database",
                                "label": "Database restore simulation",
                                "ok": db_ok,
                                "detail": detail,
                            }));
                        }
                        Err(err) => {
                            db_ok = false;
                            steps.push(json!({
                                "id": "database",
                                "label": "Database restore simulation",
                                "ok": false,
                                "detail": format!("Restored database could not be queried: {err}"),
                            }));
                        }
                    }
                }
                Err(err) => {
                    db_ok = false;
                    steps.push(json!({
                        "id": "database",
                        "label": "Database restore simulation",
                        "ok": false,
                        "detail": format!("Restore routine failed: {err}"),
                    }));
                }
            }
        }
    }

    // 4. Configuration scope check (if included).
    let mut config_ok = true;
    if manifest.scopes.iter().any(|s| s == "config") || !config_files.is_empty() {
        let mut issues = Vec::new();
        let toml_path = extract_dir.join("config/rast.toml");
        if toml_path.is_file() {
            match std::fs::read_to_string(&toml_path)
                .ok()
                .and_then(|s| toml::from_str::<toml::Value>(&s).ok())
            {
                Some(_) => {}
                None => issues.push("config/rast.toml is not valid TOML"),
            }
        }
        let secret_path = extract_dir.join("config/secret.key");
        if !secret_path.is_file() {
            warnings.push("config/secret.key not present in archive (2FA & app secrets require matching server key).".to_string());
        }
        config_ok = issues.is_empty();
        steps.push(json!({
            "id": "config",
            "label": "Configuration files",
            "ok": config_ok,
            "detail": if config_ok {
                format!("Validated {} configuration file(s)", config_files.len())
            } else {
                issues.join("; ")
            },
        }));
    }

    // 5. Apps scope check (if included).
    let mut apps_ok = true;
    let apps_json = extract_dir.join("apps/apps.json");
    if manifest.scopes.iter().any(|s| s == "apps") || apps_json.is_file() {
        if apps_json.is_file() {
            match std::fs::read_to_string(&apps_json)
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            {
                Some(v) => {
                    let count = v.as_array().map(|a| a.len()).unwrap_or(0);
                    steps.push(json!({
                        "id": "apps",
                        "label": "Container apps metadata",
                        "ok": true,
                        "detail": format!("Parsed apps/apps.json ({count} managed app record(s))"),
                    }));
                }
                None => {
                    apps_ok = false;
                    steps.push(json!({
                        "id": "apps",
                        "label": "Container apps metadata",
                        "ok": false,
                        "detail": "apps/apps.json is corrupt JSON",
                    }));
                }
            }
        } else {
            steps.push(json!({
                "id": "apps",
                "label": "Container apps metadata",
                "ok": true,
                "detail": "No managed container apps recorded in this archive",
            }));
        }
    }

    // 6. User files scope check (if included).
    if manifest.scopes.iter().any(|s| s == "users") || user_files > 0 {
        steps.push(json!({
            "id": "users",
            "label": "User files extraction",
            "ok": true,
            "detail": format!("Extracted {user_files} file(s) ({user_bytes} bytes) cleanly"),
        }));
    }

    // DATA scope is a distinct, helper-produced archive artifact. RAST's
    // unprivileged walker intentionally cannot claim completeness for /DATA.
    let mut data_ok = true;
    let mut reported_data_excludes: Option<Vec<String>> = None;
    if manifest.scopes.iter().any(|s| s == "data") {
        match data_manifest.clone() {
            Some(ref value)
                if value.get("scope").and_then(Value::as_str) == Some("data")
                    && value.get("source").and_then(Value::as_str) == Some("/DATA") =>
            {
                let entries = value
                    .get("entries")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let excludes = value
                    .get("excludes")
                    .and_then(Value::as_array)
                    .and_then(|values| values.iter().map(Value::as_str).collect::<Option<Vec<_>>>())
                    .map(|values| values.into_iter().map(str::to_string).collect::<Vec<_>>());
                let excludes_valid = excludes.is_some();
                let excludes = excludes.unwrap_or_default();
                reported_data_excludes = Some(excludes.clone());
                let excludes_note = if excludes_valid {
                    if excludes.is_empty() {
                        " (excludes: none)".to_string()
                    } else {
                        format!(" (excludes: {})", excludes.join(", "))
                    }
                } else {
                    " (excludes: invalid or missing)".to_string()
                };
                let mut mismatches = Vec::new();
                if !excludes_valid {
                    mismatches.push("(invalid or missing excludes list)".to_string());
                }
                let mut expected_paths = HashSet::new();
                for expected in &entries {
                    let Some(path) = expected.get("path").and_then(Value::as_str) else {
                        mismatches.push("(missing path)".to_string());
                        continue;
                    };
                    let rel = Path::new(path);
                    if rel.is_absolute()
                        || rel
                            .components()
                            .any(|c| matches!(c, std::path::Component::ParentDir))
                        || !path.starts_with("DATA/")
                        || !expected_paths.insert(format!("data/{path}"))
                    {
                        mismatches.push(path.to_string());
                        continue;
                    }
                    match actual_entries.get(&format!("data/{path}")) {
                        Some((size, sha))
                            if Some(*size) == expected.get("size").and_then(Value::as_u64)
                                && Some(sha.as_str())
                                    == expected.get("sha256").and_then(Value::as_str) => {}
                        _ => mismatches.push(path.to_string()),
                    }
                }
                let actual_data_paths: HashSet<String> = actual_entries
                    .keys()
                    .filter(|path| path.starts_with("data/DATA/"))
                    .cloned()
                    .collect();
                if actual_data_paths != expected_paths {
                    mismatches.extend(actual_data_paths.difference(&expected_paths).cloned());
                }
                data_ok = !entries.is_empty() && mismatches.is_empty() && excludes_valid;
                steps.push(json!({
                    "id": "data",
                    "label": "/DATA archive contents and SHA-256",
                    "ok": data_ok,
                    "excludes": excludes,
                    "detail": if data_ok {
                        format!(
                            "Verified {} privileged /DATA file entries{excludes_note}; restore remains a dry run",
                            entries.len()
                        )
                    } else {
                        format!("/DATA entry mismatch: {}{excludes_note}", mismatches.join(", "))
                    },
                }));
            }
            _ => {
                data_ok = false;
                steps.push(json!({
                    "id": "data",
                    "label": "/DATA archive contents and SHA-256",
                    "ok": false,
                    "detail": "Archive declares data scope but lacks a valid privileged /DATA manifest",
                }));
            }
        }
    }

    // 7. Full server snapshot check (`system` scope, if included).
    let mut system_ok = true;
    let mut system_summary = Value::Null;
    let sys_tar = extract_dir.join("system/server.tar.gz");
    if manifest.scopes.iter().any(|s| s == "system") || sys_tar.is_file() {
        if !sys_tar.is_file() {
            system_ok = false;
            steps.push(json!({
                "id": "system",
                "label": "Full server snapshot",
                "ok": false,
                "detail": "Archive declares the system scope but system/server.tar.gz is missing",
            }));
        } else {
            let inspect_res: Result<(u64, u64, CasaosRollbackInspection), String> = (|| {
                let mut report = inspect_server_tar_for_casaos(&sys_tar)?;
                let services_list = extract_dir.join("system/services.list");
                if services_list.is_file() {
                    if let Ok(text) = std::fs::read_to_string(&services_list) {
                        merge_casaos_services_list(&mut report, &text);
                    }
                }
                report.finalize();
                Ok((report.total_entries, report.uncompressed_bytes, report))
            })(
            );
            match inspect_res {
                Ok((entries_count, total_bytes, casaos_rollback)) => {
                    let meta_json = extract_dir.join("system/meta.json");
                    let meta_val: Value = std::fs::read_to_string(&meta_json)
                        .ok()
                        .and_then(|s| serde_json::from_str(&s).ok())
                        .unwrap_or(Value::Null);
                    let mut db_dumps = Vec::new();
                    let db_dir = extract_dir.join("system/databases");
                    if db_dir.is_dir() {
                        if let Ok(rd) = std::fs::read_dir(&db_dir) {
                            for e in rd.flatten() {
                                if e.path().is_file() {
                                    db_dumps.push(e.file_name().to_string_lossy().to_string());
                                }
                            }
                        }
                    }
                    let mut docker_vol_entries: Option<u64> = None;
                    let docker_vol_tar = extract_dir.join("system/docker-volumes.tar.gz");
                    if docker_vol_tar.is_file() {
                        match File::open(&docker_vol_tar).and_then(|f| {
                            let mut t = tar::Archive::new(GzDecoder::new(BufReader::new(f)));
                            let mut n = 0u64;
                            for entry in t.entries()? {
                                let _ = entry?;
                                n += 1;
                            }
                            Ok(n)
                        }) {
                            Ok(n) => docker_vol_entries = Some(n),
                            Err(err) => {
                                system_ok = false;
                                steps.push(json!({
                                    "id": "docker-volumes",
                                    "label": "Docker named volumes snapshot",
                                    "ok": false,
                                    "detail": format!("Corrupt system/docker-volumes.tar.gz: {err}"),
                                }));
                            }
                        }
                    }
                    system_summary = json!({
                        "entries": entries_count,
                        "uncompressedBytes": total_bytes,
                        "databases": db_dumps,
                        "dockerVolumeEntries": docker_vol_entries,
                        "meta": meta_val,
                        "casaosRollback": casaos_rollback,
                    });
                    let mut extra = Vec::new();
                    if !db_dumps.is_empty() {
                        extra.push(format!(
                            "{} DB dump(s): {}",
                            db_dumps.len(),
                            db_dumps.join(", ")
                        ));
                    }
                    if let Some(n) = docker_vol_entries {
                        extra.push(format!("Docker volumes ({n} entries)"));
                    }
                    let extra_note = if extra.is_empty() {
                        String::new()
                    } else {
                        format!(" + {}", extra.join(" + "))
                    };
                    steps.push(json!({
                        "id": "system",
                        "label": "Full server snapshot (rollback image)",
                        "ok": system_ok,
                        "detail": format!(
                            "Verified server.tar.gz ({entries_count} entries, {} uncompressed){extra_note} — ready for full server rollback",
                            format_human_bytes(total_bytes)
                        ),
                    }));
                }
                Err(err) => {
                    system_ok = false;
                    steps.push(json!({
                        "id": "system",
                        "label": "Full server snapshot (rollback image)",
                        "ok": false,
                        "detail": err,
                    }));
                }
            }
        }
    }

    let all_ok = checksums_ok && db_ok && config_ok && apps_ok && system_ok && data_ok;

    Ok(json!({
        "ok": all_ok,
        "dryRun": true,
        "durationMs": started.elapsed().as_millis() as u64,
        "manifest": {
            "format": manifest.format,
            "appVersion": manifest.app_version,
            "schemaVersion": manifest.schema_version,
            "createdAt": manifest.created_at,
            "hostname": manifest.hostname,
            "scopes": manifest.scopes,
            "note": manifest.note,
            "entries": manifest.entries.len(),
        },
        "steps": steps,
        "summary": {
            "database": db_summary,
            "configFiles": config_files.len(),
            "userFiles": user_files,
            "userBytes": user_bytes,
            "system": system_summary,
            "dataExcludes": reported_data_excludes,
        },
        "mismatches": mismatches,
        "warnings": warnings,
        "sizeBytes": std::fs::metadata(archive).map(|m| m.len()).unwrap_or(0),
    }))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CasaosRollbackInspection {
    pub has_system_snapshot: bool,
    pub total_entries: u64,
    pub uncompressed_bytes: u64,
    pub has_etc_casaos: bool,
    pub has_var_lib_casaos: bool,
    pub has_smb_conf: bool,
    pub has_smb_casa_conf: bool,
    pub smb_conf_includes_casa: bool,
    pub casaos_service_units: Vec<String>,
    pub rollback_ready: bool,
    pub restore_steps: Vec<String>,
}

impl CasaosRollbackInspection {
    fn finalize(&mut self) {
        self.casaos_service_units.sort();
        self.casaos_service_units.dedup();
        self.rollback_ready = self.has_system_snapshot
            && (self.has_etc_casaos || self.has_var_lib_casaos || self.has_smb_casa_conf);
        let mut steps = Vec::new();
        if self.has_system_snapshot {
            steps.push(
                "Extract backup into an isolated staging directory (`restore_system_snapshot` with `staging_root`) before modifying live `/etc` or `/var/lib/casaos`.".into(),
            );
        }
        if self.has_etc_casaos || self.has_var_lib_casaos {
            steps.push(
                "Stop RAST services during maintenance window and restore staged `etc/casaos` and `var/lib/casaos` state.".into(),
            );
        }
        if self.has_smb_conf || self.has_smb_casa_conf {
            steps.push(
                "Restore staged `etc/samba/smb.conf` and `etc/samba/smb.casa.conf`, verify with `testparm -s`, and reload `smbd`.".into(),
            );
        }
        if !self.casaos_service_units.is_empty() {
            steps.push(format!(
                "Re-enable and start CasaOS services: {}",
                self.casaos_service_units.join(", ")
            ));
        }
        self.restore_steps = steps;
    }
}

fn normalize_tar_rel_path(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    raw.trim_start_matches("./")
        .trim_start_matches('/')
        .to_string()
}

fn inspect_server_tar_for_casaos(sys_tar: &Path) -> Result<CasaosRollbackInspection, String> {
    let f = File::open(sys_tar).map_err(|e| format!("cannot open system/server.tar.gz: {e}"))?;
    let mut t = tar::Archive::new(GzDecoder::new(BufReader::with_capacity(256 * 1024, f)));
    let mut report = CasaosRollbackInspection {
        has_system_snapshot: true,
        ..Default::default()
    };
    for entry in t
        .entries()
        .map_err(|e| format!("corrupt server.tar.gz: {e}"))?
    {
        let mut entry = entry.map_err(|e| format!("corrupt server.tar.gz entry: {e}"))?;
        let rel = entry.path().map_err(|e| format!("invalid path: {e}"))?;
        if rel
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(format!(
                "unsafe path inside server.tar.gz: {}",
                rel.display()
            ));
        }
        let norm = normalize_tar_rel_path(&rel);
        report.total_entries += 1;
        report.uncompressed_bytes += entry.header().size().unwrap_or(0);

        if norm == "etc/casaos" || norm.starts_with("etc/casaos/") {
            report.has_etc_casaos = true;
        }
        if norm == "var/lib/casaos" || norm.starts_with("var/lib/casaos/") {
            report.has_var_lib_casaos = true;
        }
        if norm == "etc/samba/smb.casa.conf" {
            report.has_smb_casa_conf = true;
        }
        if norm == "etc/samba/smb.conf" {
            report.has_smb_conf = true;
            if entry.header().entry_type().is_file()
                && entry.header().size().unwrap_or(0) <= 1024 * 1024
            {
                let mut text = String::new();
                if entry.read_to_string(&mut text).is_ok() && text.contains("smb.casa.conf") {
                    report.smb_conf_includes_casa = true;
                }
            }
        }
        if let Some(unit_name) = norm.strip_prefix("etc/systemd/system/") {
            if !unit_name.contains('/')
                && unit_name.starts_with("casaos")
                && unit_name.ends_with(".service")
            {
                report.casaos_service_units.push(unit_name.to_string());
            }
        }
    }
    Ok(report)
}

fn merge_casaos_services_list(report: &mut CasaosRollbackInspection, text: &str) {
    for line in text.lines() {
        let trimmed = line.trim();
        let Some(unit) = trimmed.split_whitespace().next() else {
            continue;
        };
        if unit.starts_with("casaos") && unit.ends_with(".service") {
            report.casaos_service_units.push(unit.to_string());
        }
    }
}

/// Inspect a backup archive safely (without extracting to live host paths) to
/// verify whether it contains the CasaOS rollback bundle (`etc/casaos`,
/// `var/lib/casaos`, `etc/samba/smb.conf`, `etc/samba/smb.casa.conf`, and
/// enabled `casaos*.service` units).
pub fn inspect_casaos_rollback_archive(archive: &Path) -> AppResult<CasaosRollbackInspection> {
    if !archive.is_file() {
        return Err(AppError::bad_request("backup archive not found"));
    }
    let work = tempfile_dir()?;
    let _guard = TempDirGuard(work.clone());
    let f = File::open(archive)?;
    let mut t = tar::Archive::new(GzDecoder::new(BufReader::with_capacity(256 * 1024, f)));
    let sys_tar_out = work.join("server.tar.gz");
    let services_out = work.join("services.list");
    let mut has_sys_tar = false;
    let mut has_services = false;

    for entry in t
        .entries()
        .map_err(|e| AppError::bad_request(format!("corrupt archive: {e}")))?
    {
        let mut entry =
            entry.map_err(|e| AppError::bad_request(format!("corrupt archive entry: {e}")))?;
        let rel = entry
            .path()
            .map_err(|e| AppError::bad_request(format!("invalid path: {e}")))?
            .to_path_buf();
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
            || !is_safe_restore_entry(entry.header().entry_type())
        {
            return Err(AppError::bad_request(format!(
                "unsafe backup archive entry: {}",
                rel.display()
            )));
        }
        let norm = normalize_tar_rel_path(&rel);
        if norm == "system/server.tar.gz" {
            let mut out = File::create(&sys_tar_out)?;
            std::io::copy(&mut entry, &mut out)?;
            has_sys_tar = true;
        } else if norm == "system/services.list" {
            let mut out = File::create(&services_out)?;
            std::io::copy(&mut entry, &mut out)?;
            has_services = true;
        }
    }

    if !has_sys_tar {
        return Ok(CasaosRollbackInspection::default());
    }
    let mut report = inspect_server_tar_for_casaos(&sys_tar_out).map_err(AppError::bad_request)?;
    if has_services {
        if let Ok(text) = std::fs::read_to_string(&services_out) {
            merge_casaos_services_list(&mut report, &text);
        }
    }
    report.finalize();
    Ok(report)
}

async fn inspect_restored_database(path: &Path) -> AppResult<Value> {
    let opts = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .busy_timeout(Duration::from_secs(5));
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .map_err(|e| AppError::internal(format!("cannot open restored database: {e}")))?;

    let schema_version = db::schema_version(&pool).await;
    let tables: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
    )
    .fetch_one(&pool)
    .await
    .unwrap_or(0);
    let users = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM users")
        .fetch_one(&pool)
        .await;
    let settings = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM settings")
        .fetch_one(&pool)
        .await;
    let shares = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM shares")
        .fetch_one(&pool)
        .await;
    let apps = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM apps")
        .fetch_one(&pool)
        .await;
    pool.close().await;

    let core_ok = users.is_ok() && settings.is_ok() && shares.is_ok() && apps.is_ok();
    Ok(json!({
        "coreTablesReadable": core_ok,
        "schemaVersion": schema_version,
        "tables": tables,
        "users": users.unwrap_or(0),
        "settings": settings.unwrap_or(0),
        "shares": shares.unwrap_or(0),
        "apps": apps.unwrap_or(0),
    }))
}

/// Delete backups beyond `keep` newest archives (rows and files).
pub async fn prune_retention(cfg: &Config, pool: &SqlitePool, keep: i64) -> AppResult<Vec<String>> {
    let keep = keep.clamp(1, MAX_FREE_RETENTION_COUNT);
    use sqlx::Row;
    let rows = sqlx::query(
        "SELECT id, path FROM backups WHERE status = 'done' ORDER BY created_at DESC LIMIT -1 OFFSET ?",
    )
    .bind(keep)
    .fetch_all(pool)
    .await?;
    let mut removed = Vec::new();
    for row in rows {
        let id: String = row.get("id");
        let path: String = row.get("path");
        let path_ref = PathBuf::from(&path);
        if path_ref.exists() && path_ref.starts_with(cfg.backup_dir()) {
            let _ = std::fs::remove_file(&path_ref);
        }
        sqlx::query("DELETE FROM backups WHERE id = ?")
            .bind(&id)
            .execute(pool)
            .await?;
        removed.push(path);
    }
    Ok(removed)
}

/// Delete backups older than `retention_days` days (always capped at
/// `MAX_FREE_RETENTION_DAYS` on the standard plan), plus any backups beyond
/// `keep_count` newest archives so disk storage cannot grow unbounded.
pub async fn prune_retention_policy(
    cfg: &Config,
    pool: &SqlitePool,
    retention_days: i64,
    keep_count: i64,
) -> AppResult<Vec<String>> {
    let days = retention_days.clamp(1, MAX_FREE_RETENTION_DAYS);
    let cutoff_ms = db::now_ms() - days * 86_400_000;
    use sqlx::Row;
    let expired = sqlx::query(
        "SELECT id, path FROM backups WHERE status = 'done' AND created_at < ? ORDER BY created_at ASC",
    )
    .bind(cutoff_ms)
    .fetch_all(pool)
    .await?;

    let mut removed = Vec::new();
    for row in expired {
        let id: String = row.get("id");
        let path: String = row.get("path");
        let path_ref = PathBuf::from(&path);
        if path_ref.exists() && path_ref.starts_with(cfg.backup_dir()) {
            let _ = std::fs::remove_file(&path_ref);
        }
        sqlx::query("DELETE FROM backups WHERE id = ?")
            .bind(&id)
            .execute(pool)
            .await?;
        removed.push(path);
    }

    let mut by_count = prune_retention(cfg, pool, keep_count).await?;
    removed.append(&mut by_count);
    Ok(removed)
}

/// Read the active retention window (days) from the schedule or settings,
/// clamped to `1..=MAX_FREE_RETENTION_DAYS`.
pub async fn active_retention_days(pool: &SqlitePool) -> i64 {
    if let Ok(Some(days)) = sqlx::query_scalar::<_, i64>(
        "SELECT retention_days FROM backup_schedules ORDER BY id LIMIT 1",
    )
    .fetch_optional(pool)
    .await
    {
        return days.clamp(1, MAX_FREE_RETENTION_DAYS);
    }
    db::get_setting(pool, "backupRetentionDays")
        .await
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(DEFAULT_RETENTION_DAYS)
        .clamp(1, MAX_FREE_RETENTION_DAYS)
}

/// Capture a full-server rollback snapshot into `out_dir` (`server.tar.gz`,
/// `packages.list`, `services.list`, `cron.txt`, `meta.json`).
///
/// If running as root (CLI `sudo rast backup --scope ...,system`), runs `tar`
/// directly. Otherwise delegates to `rast-terminal.service` (root helper) so
/// `/etc`, `/var/www`, `/opt`, `/usr/local`, `/srv`, `/root`, `/home`, and
/// `/var/spool/cron` can be backed up with full permissions.
async fn capture_system_snapshot(cfg: &Config, out_dir: &Path) -> AppResult<()> {
    let backup_dir = cfg.backup_dir();
    let data_dir = &cfg.data_dir;
    let storage_dir = &cfg.storage_dir;

    // Build a deterministic POSIX shell script that archives the host OS
    // state without recursive self-inclusion or noisy cache/build directories.
    let out_escaped = shell_quote(&out_dir.display().to_string());
    let backup_dir_s = backup_dir.display().to_string();
    let backup_exclude = shell_quote(backup_dir_s.trim_start_matches('/'));
    let tmp_dir_s = data_dir.join("tmp").display().to_string();
    let tmp_exclude = shell_quote(tmp_dir_s.trim_start_matches('/'));
    let storage_dir_s = storage_dir.display().to_string();
    let rast_storage_exclude = shell_quote(storage_dir_s.trim_start_matches('/'));

    let script = format!(
        r##"set -eu
OUT={out_escaped}
mkdir -p "$OUT"
chmod 0755 "$OUT"

# Collect installed packages, enabled services & crontabs for audit/recovery.
if command -v dpkg-query >/dev/null 2>&1; then
  dpkg-query -W -f='${{Package}}=${{Version}}\n' > "$OUT/packages.list" 2>/dev/null || true
elif command -v rpm >/dev/null 2>&1; then
  rpm -qa --qf '%{{NAME}}-%{{VERSION}}-%{{RELEASE}}.%{{ARCH}}\n' > "$OUT/packages.list" 2>/dev/null || true
fi
if command -v systemctl >/dev/null 2>&1; then
  systemctl list-unit-files --state=enabled --no-pager --no-legend > "$OUT/services.list" 2>/dev/null || true
fi
{{
  echo "# /etc/crontab"
  cat /etc/crontab 2>/dev/null || true
  for f in /etc/cron.d/* /var/spool/cron/crontabs/*; do
    if [ -f "$f" ]; then
      echo "# $f"
      cat "$f" 2>/dev/null || true
    fi
  done
}} > "$OUT/cron.txt" 2>/dev/null || true

# Paths included in the full-server rollback snapshot.
PATHS=""
for p in etc var/www opt usr/local srv root home var/spool/cron var/lib/casaos; do
  if [ -e "/$p" ]; then
    PATHS="$PATHS $p"
  fi
done

if [ -z "$PATHS" ]; then
  echo "no host paths found to archive" >&2
  exit 1
fi

# tar exits 1 on "file changed as we read it" which is normal on a live server;
# treat exit codes 0 and 1 as success, >= 2 as fatal error.
GZIP_BIN="gzip -1"
if command -v pigz >/dev/null 2>&1; then
  GZIP_BIN="pigz -1"
fi

# --one-file-system avoids swallowing separately-mounted bulk data drives
# (e.g. /srv/drive, NFS/SMB mounts, external USB disks) while preserving the
# full root OS, configs, web roots, apps and home directories.
rc=0
tar --one-file-system --numeric-owner --xattrs --acls -I "$GZIP_BIN" -cf "$OUT/server.tar.gz" -C / \
  --exclude='proc/*' --exclude='sys/*' --exclude='dev/*' --exclude='run/*' \
  --exclude='tmp/*' --exclude='var/tmp/*' --exclude='var/cache/*' \
  --exclude='var/log/*' --exclude='var/lib/docker/*' --exclude='var/lib/containerd/*' \
  --exclude='var/lib/casaos/appstore/*' \
  --exclude={backup_exclude} --exclude={tmp_exclude} --exclude={rast_storage_exclude} \
  --exclude='root/rast-backups' --exclude='root/rast-deploy-backup' --exclude='root/backups' \
  --exclude='root/windows-vm-storage' --exclude='home/*/backups' \
  --exclude='home/*/*-backups' --exclude='home/*/tmp' \
  --exclude='*/node_modules' --exclude='*/.git' --exclude='*/target' --exclude='*/*-target' \
  --exclude='*/.cache' --exclude='*/__pycache__' --exclude='*/.venv' \
  --exclude='*/.cargo/registry' --exclude='*/.rustup' --exclude='*/.npm' --exclude='*/.gradle' \
  --exclude='*.img' --exclude='*.qcow2' --exclude='*.vmdk' --exclude='*.iso' \
  --exclude='*.sock' --exclude='*.pid' \
  $PATHS 2>"$OUT/tar.stderr" || rc=$?
if [ "$rc" -ge 2 ]; then
  cat "$OUT/tar.stderr" >&2 || true
  exit "$rc"
fi
rm -f "$OUT/tar.stderr"

# ---- Auto-detect & dump external host databases (PostgreSQL, MySQL/MariaDB, MongoDB, Redis) ----
mkdir -p "$OUT/databases"
DBS_JSON=""
add_db_tag() {{
  if [ -z "$DBS_JSON" ]; then
    DBS_JSON="\"$1\""
  else
    DBS_JSON="$DBS_JSON,\"$1\""
  fi
}}

if command -v pg_dumpall >/dev/null 2>&1; then
  if su - postgres -c "pg_dumpall" 2>/dev/null | gzip -c > "$OUT/databases/postgresql.sql.gz" && [ -s "$OUT/databases/postgresql.sql.gz" ]; then
    add_db_tag "postgresql"
  else
    rm -f "$OUT/databases/postgresql.sql.gz"
  fi
fi

if command -v mysqldump >/dev/null 2>&1; then
  if mysqldump --all-databases --single-transaction --routines --triggers --events 2>/dev/null | gzip -c > "$OUT/databases/mysql.sql.gz" && [ -s "$OUT/databases/mysql.sql.gz" ]; then
    add_db_tag "mysql"
  else
    rm -f "$OUT/databases/mysql.sql.gz"
  fi
elif command -v mariadb-dump >/dev/null 2>&1; then
  if mariadb-dump --all-databases --single-transaction --routines --triggers --events 2>/dev/null | gzip -c > "$OUT/databases/mysql.sql.gz" && [ -s "$OUT/databases/mysql.sql.gz" ]; then
    add_db_tag "mariadb"
  else
    rm -f "$OUT/databases/mysql.sql.gz"
  fi
fi

if command -v mongodump >/dev/null 2>&1; then
  if mongodump --quiet --archive="$OUT/databases/mongodb.archive.gz" --gzip 2>/dev/null && [ -s "$OUT/databases/mongodb.archive.gz" ]; then
    add_db_tag "mongodb"
  else
    rm -f "$OUT/databases/mongodb.archive.gz"
  fi
fi

if command -v redis-cli >/dev/null 2>&1; then
  redis-cli BGSAVE >/dev/null 2>&1 || true
  for rdb in /var/lib/redis/dump.rdb /var/lib/valkey/dump.rdb; do
    if [ -f "$rdb" ]; then
      cp -p "$rdb" "$OUT/databases/redis-dump.rdb" 2>/dev/null && add_db_tag "redis"
      break
    fi
  done
fi

# ---- Docker named volumes & container inventory ----
DOCKER_VOL_BYTES=0
if command -v docker >/dev/null 2>&1 && docker info >/dev/null 2>&1; then
  docker volume ls --format '{{{{.Name}}}}' > "$OUT/docker-volumes.list" 2>/dev/null || true
  docker ps -a --format '{{{{json .}}}}' > "$OUT/docker-containers.json" 2>/dev/null || true
  if [ -d /var/lib/docker/volumes ] && [ -n "$(ls -A /var/lib/docker/volumes 2>/dev/null)" ]; then
    vrc=0
    tar --numeric-owner -I "$GZIP_BIN" -cf "$OUT/docker-volumes.tar.gz" -C /var/lib/docker/volumes . 2>"$OUT/docker-vol.stderr" || vrc=$?
    if [ "$vrc" -ge 2 ]; then
      rm -f "$OUT/docker-volumes.tar.gz"
    elif [ -f "$OUT/docker-volumes.tar.gz" ]; then
      DOCKER_VOL_BYTES=$(stat -c '%s' "$OUT/docker-volumes.tar.gz" 2>/dev/null || wc -c < "$OUT/docker-volumes.tar.gz")
    fi
    rm -f "$OUT/docker-vol.stderr"
  fi
fi

SIZE=$(stat -c '%s' "$OUT/server.tar.gz" 2>/dev/null || wc -c < "$OUT/server.tar.gz")
HOST=$(hostname 2>/dev/null || echo unknown)
KERNEL=$(uname -sr 2>/dev/null || echo unknown)
cat > "$OUT/meta.json" <<EOF
{{"hostname":"$HOST","kernel":"$KERNEL","archiveBytes":$SIZE,"dockerVolumesBytes":$DOCKER_VOL_BYTES,"databases":[$DBS_JSON],"includedPaths":["/etc","/var/www","/opt","/usr/local","/srv","/root","/home","/var/spool/cron"],"excluded":["node_modules",".git","target",".cache","var/log","var/lib/docker/overlay2","rast-backups"]}}
EOF

# Ensure the RAST service account can read every generated snapshot file.
chmod -R a+rX "$OUT" 2>/dev/null || true
"##
    );

    // If we are already root (e.g. CLI `sudo rast backup --scope ...,system`),
    // run directly; otherwise go through `rast-terminal.service`.
    let is_root = unsafe { libc::geteuid() == 0 };
    if is_root {
        let output = tokio::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(&script)
            .output()
            .await
            .map_err(|e| AppError::internal(format!("failed to run system snapshot: {e}")))?;
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr);
            return Err(AppError::internal(format!(
                "full server snapshot failed: {}",
                err.trim()
            )));
        }
    } else {
        // The rast service runs with PrivateTmp=yes, so pass a staging dir
        // inside cfg.data_dir (which is shared with the root filesystem).
        let client = crate::terminal::TerminalClient::new(crate::terminal::socket_path());
        let run = client
            .run(0, "backup", &script, crate::terminal::MAX_RUN_SECS)
            .await
            .map_err(|e| {
                AppError::internal(format!(
                    "full server backup requires rast-terminal.service (root helper): {e}"
                ))
            })?;
        if run.exit_code != Some(0) {
            let detail = if !run.stderr.trim().is_empty() {
                run.stderr.trim()
            } else {
                run.stdout.trim()
            };
            return Err(AppError::internal(format!(
                "full server snapshot failed (exit {:?}): {detail}",
                run.exit_code
            )));
        }
    }

    if !out_dir.join("server.tar.gz").is_file() {
        return Err(AppError::internal(
            "full server snapshot did not produce server.tar.gz",
        ));
    }
    Ok(())
}

/// Options controlling a full-server disaster recovery restore.
#[derive(Debug, Clone, Default)]
pub struct FullRestoreOptions {
    pub restore_databases: bool,
    pub reinstall_packages: bool,
    /// Extract files beneath this directory for isolated tests. `None` restores
    /// to the host root, as required for an actual full-server rollback.
    pub staging_root: Option<PathBuf>,
    /// Staging directory for imported external database dumps; never applied
    /// unless `restore_databases` is explicitly enabled.
    pub database_staging_dir: Option<PathBuf>,
}

fn is_safe_restore_entry(entry_type: tar::EntryType) -> bool {
    entry_type.is_file() || entry_type.is_dir()
}

fn validate_data_restore_scope(scopes: &[String], staged: bool) -> AppResult<()> {
    if !staged && scopes.iter().any(|scope| scope == "data") {
        return Err(AppError::bad_request(
            "live restore of /DATA is disabled; use an isolated staging root",
        ));
    }
    Ok(())
}

fn validate_nested_restore_archive(archive: &Path) -> AppResult<()> {
    let file = File::open(archive)?;
    let decoder = GzDecoder::new(BufReader::new(file));
    let mut tar = tar::Archive::new(decoder);
    for entry in tar
        .entries()
        .map_err(|e| AppError::bad_request(format!("cannot read nested restore archive: {e}")))?
    {
        let entry = entry
            .map_err(|e| AppError::bad_request(format!("corrupt nested restore archive: {e}")))?;
        let path = entry
            .path()
            .map_err(|e| AppError::bad_request(format!("invalid nested archive path: {e}")))?;
        if path.is_absolute()
            || path
                .components()
                .any(|component| matches!(component, std::path::Component::ParentDir))
        {
            return Err(AppError::bad_request(format!(
                "unsafe path in nested restore archive: {}",
                path.display()
            )));
        }
        if !entry.header().entry_type().is_file() && !entry.header().entry_type().is_dir() {
            return Err(AppError::bad_request(format!(
                "full restore rejects links and special files: {}",
                path.display()
            )));
        }
    }
    Ok(())
}

fn validate_outer_restore_archive(archive: &Path, staging_root: Option<&Path>) -> AppResult<()> {
    let file = File::open(archive)?;
    let reader = BufReader::with_capacity(256 * 1024, file);
    let mut tar = tar::Archive::new(GzDecoder::new(reader));
    for entry in tar
        .entries()
        .map_err(|e| AppError::internal(format!("cannot read archive: {e}")))?
    {
        let entry = entry.map_err(|e| AppError::internal(format!("corrupt archive: {e}")))?;
        let rel = entry
            .path()
            .map(|p| p.to_path_buf())
            .map_err(|e| AppError::internal(format!("invalid archive path: {e}")))?;
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(AppError::bad_request(format!(
                "unsafe path in backup archive: {}",
                rel.display()
            )));
        }
        if !is_safe_restore_entry(entry.header().entry_type()) {
            return Err(AppError::bad_request(format!(
                "full restore rejects links and special files: {}",
                rel.display()
            )));
        }
        if staging_root.is_none() && (rel == Path::new("data/DATA") || rel.starts_with("data/DATA"))
        {
            return Err(AppError::bad_request(
                "live restore of /DATA is disabled; use an isolated staging root",
            ));
        }
        if let Some(restore_root) = staging_root {
            let mut parent = restore_root.to_path_buf();
            if let Some(parent_rel) = rel.parent() {
                for component in parent_rel.components() {
                    if let std::path::Component::Normal(part) = component {
                        parent.push(part);
                        if parent.exists()
                            && std::fs::symlink_metadata(&parent)?.file_type().is_symlink()
                        {
                            return Err(AppError::bad_request(format!(
                                "staged restore refuses symlink parent: {}",
                                parent.display()
                            )));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// Restore the full server from a backup archive (`config/`, `users/`,
/// `system/server.tar.gz`, `system/docker-volumes.tar.gz`, `system/databases/*`,
/// and optionally re-import databases / reinstall OS packages).
/// Must be run offline as root (`sudo rast restore --from ... --system --yes`).
pub async fn restore_system_snapshot(
    cfg: &Config,
    archive: &Path,
    opts: FullRestoreOptions,
) -> AppResult<Value> {
    if opts.staging_root.is_some() && (opts.restore_databases || opts.reinstall_packages) {
        return Err(AppError::bad_request(
            "staged restores cannot import external databases or reinstall host packages",
        ));
    }
    if opts.staging_root.is_none() && unsafe { libc::geteuid() != 0 } {
        return Err(AppError::Forbidden(
            "full server rollback must be run as root (sudo rast restore --from ... --system --yes)",
        ));
    }
    let verification = verify(archive).await?;
    if !verification
        .get("ok")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Err(AppError::bad_request(format!(
            "backup verification failed; full restore was not started: {verification}"
        )));
    }
    let scopes: Vec<String> = verification
        .get("manifest")
        .and_then(|manifest| manifest.get("scopes"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    validate_data_restore_scope(&scopes, opts.staging_root.is_some())?;
    let restore_root = if let Some(staging_root) = opts.staging_root.as_deref() {
        if !staging_root.is_absolute() {
            return Err(AppError::bad_request(
                "full restore staging root must be an absolute directory",
            ));
        }
        std::fs::create_dir_all(staging_root)?;
        let canonical_root = std::fs::canonicalize(staging_root)?;
        if std::fs::read_dir(&canonical_root)?.next().is_some() {
            return Err(AppError::bad_request(
                "full restore staging root must be empty",
            ));
        }
        canonical_root
    } else {
        PathBuf::from("/")
    };
    let tmp_parent = if opts.staging_root.is_some() {
        restore_root.join(".rast-restore-tmp")
    } else {
        cfg.data_dir.join("tmp")
    };
    std::fs::create_dir_all(&tmp_parent)?;
    let tmp_dir = tmp_parent.join(format!("restore-system-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir)?;
    let _guard = TempDirGuard(tmp_dir.clone());
    let db_restore_dir = opts.database_staging_dir.clone().unwrap_or_else(|| {
        if opts.staging_root.is_some() {
            restore_root.join("var/lib/rast/restored-databases")
        } else {
            cfg.data_dir.join("restored-databases")
        }
    });
    if !db_restore_dir.is_absolute() {
        return Err(AppError::bad_request(
            "database restore staging directory must be absolute",
        ));
    }
    if opts.staging_root.is_some()
        && (db_restore_dir != restore_root.join("var/lib/rast/restored-databases")
            || db_restore_dir
                .components()
                .any(|component| matches!(component, std::path::Component::ParentDir)))
    {
        return Err(AppError::bad_request(
            "database restore staging directory must be beneath the full restore staging root",
        ));
    }
    validate_outer_restore_archive(
        archive,
        opts.staging_root.as_deref().map(|_| restore_root.as_path()),
    )?;
    let file = File::open(archive)?;
    let reader = BufReader::with_capacity(256 * 1024, file);
    let mut tar = tar::Archive::new(GzDecoder::new(reader));

    let extracted_sys = tmp_dir.join("server.tar.gz");
    let extracted_docker_vol = tmp_dir.join("docker-volumes.tar.gz");
    let extracted_pkgs = tmp_dir.join("packages.list");
    let mut found_sys = false;
    let mut found_docker_vol = false;
    let mut found_pkgs = false;
    let mut restored_configs: Vec<String> = Vec::new();
    let mut restored_user_files: u64 = 0;
    let mut restored_data_files: u64 = 0;
    let mut extracted_db_files: Vec<String> = Vec::new();

    for entry in tar
        .entries()
        .map_err(|e| AppError::internal(format!("cannot read archive: {e}")))?
    {
        let mut entry = entry.map_err(|e| AppError::internal(format!("corrupt archive: {e}")))?;
        let rel = entry
            .path()
            .map(|p| p.to_path_buf())
            .map_err(|e| AppError::internal(format!("invalid archive path: {e}")))?;
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(AppError::bad_request(format!(
                "unsafe path in backup archive: {}",
                rel.display()
            )));
        }
        if !is_safe_restore_entry(entry.header().entry_type()) {
            return Err(AppError::bad_request(format!(
                "full restore rejects links and special files: {}",
                rel.display()
            )));
        }
        if opts.staging_root.is_some() {
            let mut parent = restore_root.to_path_buf();
            if let Some(parent_rel) = rel.parent() {
                for component in parent_rel.components() {
                    if let std::path::Component::Normal(part) = component {
                        parent.push(part);
                        if parent.exists()
                            && std::fs::symlink_metadata(&parent)?.file_type().is_symlink()
                        {
                            return Err(AppError::bad_request(format!(
                                "staged restore refuses symlink parent: {}",
                                parent.display()
                            )));
                        }
                    }
                }
            }
        }
        let path_str = rel.to_string_lossy().to_string();

        if path_str == "system/server.tar.gz" {
            let mut out = File::create(&extracted_sys)?;
            std::io::copy(&mut entry, &mut out)?;
            out.sync_all().ok();
            found_sys = true;
        } else if path_str == "system/docker-volumes.tar.gz" {
            let mut out = File::create(&extracted_docker_vol)?;
            std::io::copy(&mut entry, &mut out)?;
            out.sync_all().ok();
            found_docker_vol = true;
        } else if path_str == "system/packages.list" {
            let mut out = File::create(&extracted_pkgs)?;
            std::io::copy(&mut entry, &mut out)?;
            out.sync_all().ok();
            found_pkgs = true;
        } else if let Some(db_name) = path_str.strip_prefix("system/databases/") {
            if !db_name.is_empty() && !db_name.contains('/') {
                std::fs::create_dir_all(&db_restore_dir)?;
                let dest = db_restore_dir.join(db_name);
                let mut out = File::create(&dest)?;
                std::io::copy(&mut entry, &mut out)?;
                out.sync_all().ok();
                extracted_db_files.push(dest.display().to_string());
            }
        } else if let Some(cfg_name) = path_str.strip_prefix("config/") {
            let dest = match cfg_name {
                "rast.toml" => Some(restore_root.join("etc/rast/rast.toml")),
                "rast.env" => Some(restore_root.join("etc/rast/rast.env")),
                "secret.key" => Some(restore_root.join("etc/rast/secret.key")),
                _ => None,
            };
            if let Some(dest) = dest {
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let mut out = File::create(&dest)?;
                std::io::copy(&mut entry, &mut out)?;
                out.sync_all().ok();
                restored_configs.push(dest.display().to_string());
            }
        } else if let Some(rest) = path_str.strip_prefix("users/homes/") {
            if !rest.is_empty() {
                let dest = restore_root.join("home").join(rest);
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let mut out = File::create(&dest)?;
                std::io::copy(&mut entry, &mut out)?;
                restored_user_files += 1;
            }
        } else if let Some(rest) = path_str.strip_prefix("users/shared/") {
            if !rest.is_empty() {
                let dest = restore_root.join("srv/rast/shared").join(rest);
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let mut out = File::create(&dest)?;
                std::io::copy(&mut entry, &mut out)?;
                restored_user_files += 1;
            }
        } else if let Some(rest) = path_str.strip_prefix("users/mail/") {
            if !rest.is_empty() {
                let dest = restore_root.join("var/lib/rast/mail").join(rest);
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let mut out = File::create(&dest)?;
                std::io::copy(&mut entry, &mut out)?;
                restored_user_files += 1;
            }
        } else if let Some(rest) = path_str.strip_prefix("data/DATA/") {
            if !rest.is_empty() {
                let dest = restore_root.join("DATA").join(rest);
                if entry.header().entry_type().is_dir() {
                    std::fs::create_dir_all(&dest)?;
                } else {
                    if let Some(parent) = dest.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    let mut out = File::create(&dest)?;
                    std::io::copy(&mut entry, &mut out)?;
                    out.sync_all().ok();
                    restored_data_files += 1;
                }
            }
        }
    }

    if found_sys {
        validate_nested_restore_archive(&extracted_sys)?;
        let output = tokio::process::Command::new("tar")
            .args(["--numeric-owner", "--xattrs", "--acls", "-xzf"])
            .arg(&extracted_sys)
            .args(["-C"])
            .arg(&restore_root)
            .output()
            .await
            .map_err(|e| {
                AppError::internal(format!("failed to invoke tar for system rollback: {e}"))
            })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(AppError::internal(format!(
                "system rollback tar failed: {}",
                stderr.trim()
            )));
        }
    }

    let mut docker_volumes_restored = false;
    if found_docker_vol {
        validate_nested_restore_archive(&extracted_docker_vol)?;
        let docker_volumes_dir = restore_root.join("var/lib/docker/volumes");
        std::fs::create_dir_all(&docker_volumes_dir)?;
        let output = tokio::process::Command::new("tar")
            .args(["--numeric-owner", "-xzf"])
            .arg(&extracted_docker_vol)
            .args(["-C"])
            .arg(&docker_volumes_dir)
            .output()
            .await
            .map_err(|e| {
                AppError::internal(format!("failed to invoke tar for Docker volumes: {e}"))
            })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(AppError::internal(format!(
                "Docker volumes restore failed: {}",
                stderr.trim()
            )));
        }
        docker_volumes_restored = true;
    }

    let mut databases_imported = Vec::new();
    if !extracted_db_files.is_empty() {
        let helper_script = db_restore_dir.join("restore-databases.sh");
        let script_body = format!(
            r##"#!/bin/sh
set -eu
DIR={dir}
if [ -f "$DIR/postgresql.sql.gz" ] && command -v psql >/dev/null 2>&1; then
  gunzip -c "$DIR/postgresql.sql.gz" | su - postgres -c "psql"
fi
if [ -f "$DIR/mysql.sql.gz" ] && command -v mysql >/dev/null 2>&1; then
  gunzip -c "$DIR/mysql.sql.gz" | mysql
fi
if [ -f "$DIR/mongodb.archive.gz" ] && command -v mongorestore >/dev/null 2>&1; then
  mongorestore --archive="$DIR/mongodb.archive.gz" --gzip --drop
fi
if [ -f "$DIR/redis-dump.rdb" ] && [ -d /var/lib/redis ]; then
  systemctl stop redis-server 2>/dev/null || true
  cp -p "$DIR/redis-dump.rdb" /var/lib/redis/dump.rdb
  chown redis:redis /var/lib/redis/dump.rdb 2>/dev/null || true
  systemctl start redis-server 2>/dev/null || true
fi
"##,
            dir = shell_quote(&db_restore_dir.display().to_string())
        );
        std::fs::write(&helper_script, script_body)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ =
                std::fs::set_permissions(&helper_script, std::fs::Permissions::from_mode(0o700));
        }

        if opts.restore_databases {
            let out = tokio::process::Command::new("/bin/sh")
                .arg(&helper_script)
                .output()
                .await
                .map_err(|e| AppError::internal(format!("database import failed: {e}")))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                return Err(AppError::internal(format!(
                    "external database import failed: {}",
                    stderr.trim()
                )));
            }
            databases_imported = extracted_db_files.clone();
        }
    }

    let mut packages_reinstalled = false;
    if opts.reinstall_packages && found_pkgs {
        let script = format!(
            "if command -v apt-get >/dev/null 2>&1; then cut -d= -f1 {} | xargs -r env DEBIAN_FRONTEND=noninteractive apt-get install -y --no-upgrade; fi",
            shell_quote(&extracted_pkgs.display().to_string())
        );
        let out = tokio::process::Command::new("/bin/sh")
            .args(["-c", &script])
            .output()
            .await
            .map_err(|e| AppError::internal(format!("package reinstall failed: {e}")))?;
        packages_reinstalled = out.status.success();
    }

    if !found_sys
        && restored_configs.is_empty()
        && restored_user_files == 0
        && restored_data_files == 0
        && !found_docker_vol
    {
        return Err(AppError::bad_request(
            "archive does not contain system, config, users, /DATA or Docker volume data",
        ));
    }

    Ok(json!({
        "systemRestored": found_sys,
        "configsRestored": restored_configs,
        "userFilesRestored": restored_user_files,
        "dataRestored": restored_data_files > 0,
        "dataFilesRestored": restored_data_files,
        "dockerVolumesRestored": docker_volumes_restored,
        "extractedDatabaseDumps": extracted_db_files,
        "databasesImported": databases_imported,
        "packagesReinstalled": packages_reinstalled,
        "message": "Full disaster recovery restore complete. Run `systemctl daemon-reload` and reboot or restart services cleanly.",
    }))
}

/// If off-site S3/R2 auto-upload is enabled, upload the freshly created archive
/// and record the outcome in settings. Errors are logged & recorded without
/// failing the local backup itself.
pub async fn maybe_upload_to_remote(
    cfg: &Config,
    pool: &SqlitePool,
    meta: &BackupMeta,
) -> Option<Result<remote::UploadResult, String>> {
    let secrets = crate::secrets::Secrets::load_or_create(&cfg.secret_path()).ok()?;
    let remote_cfg = remote::load(pool, &secrets).await?;
    if !remote_cfg.enabled || !remote_cfg.auto_upload {
        return None;
    }
    match remote::upload_file(&remote_cfg, Path::new(&meta.path), &meta.file_name).await {
        Ok(res) => {
            remote::record_status(pool, true, None).await;
            tracing::info!(
                bucket = %res.bucket,
                key = %res.key,
                bytes = res.size_bytes,
                "uploaded backup archive off-site"
            );
            Some(Ok(res))
        }
        Err(err) => {
            let msg = err.public_message();
            remote::record_status(pool, false, Some(msg.clone())).await;
            tracing::warn!(error = %msg, file = %meta.file_name, "off-site backup upload failed");
            Some(Err(msg))
        }
    }
}

/// Delete pruned archive filenames from S3/R2 when `prune_remote` is enabled.
pub async fn prune_remote_files(cfg: &Config, pool: &SqlitePool, removed_paths: &[String]) {
    if removed_paths.is_empty() {
        return;
    }
    let Ok(secrets) = crate::secrets::Secrets::load_or_create(&cfg.secret_path()) else {
        return;
    };
    let Some(remote_cfg) = remote::load(pool, &secrets).await else {
        return;
    };
    if !remote_cfg.enabled || !remote_cfg.prune_remote {
        return;
    }
    for path in removed_paths {
        if let Some(name) = Path::new(path).file_name().and_then(|n| n.to_str()) {
            if let Err(err) = remote::delete_object(&remote_cfg, name).await {
                tracing::warn!(file = %name, error = %err, "failed to prune remote S3/R2 backup object");
            }
        }
    }
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn format_human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut val = bytes as f64;
    let mut idx = 0usize;
    while val >= 1024.0 && idx < UNITS.len() - 1 {
        val /= 1024.0;
        idx += 1;
    }
    if idx == 0 {
        format!("{bytes} B")
    } else {
        format!("{val:.1} {}", UNITS[idx])
    }
}

/// Verify a SQLite database file by running `PRAGMA integrity_check`.
pub async fn check_sqlite_integrity(path: &Path) -> AppResult<Value> {
    let opts = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .busy_timeout(Duration::from_secs(5));
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .map_err(|e| AppError::internal(format!("cannot open database: {e}")))?;
    let result: Vec<String> = sqlx::query_scalar("PRAGMA integrity_check")
        .fetch_all(&pool)
        .await
        .unwrap_or_else(|_| vec!["error".to_string()]);
    let schema = db::schema_version(&pool).await;
    let tables: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
    )
    .fetch_one(&pool)
    .await
    .unwrap_or(0);
    pool.close().await;
    let ok = result.len() == 1 && result.first().map(|s| s == "ok").unwrap_or(false);
    Ok(json!({"ok": ok, "result": result, "schemaVersion": schema, "tables": tables}))
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

fn emit(progress: &Option<ProgressFn>, done: u64, total: u64, message: String) {
    if let Some(cb) = progress {
        cb(done, total, message);
    }
}

fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "unknown".into())
}

fn sha256_bytes(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 256 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn sha256_and_size(path: &Path) -> AppResult<(String, u64)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 256 * 1024];
    let mut size = 0u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        size += read as u64;
        hasher.update(&buffer[..read]);
    }
    Ok((hex::encode(hasher.finalize()), size))
}

fn format_stamp(ts: i64) -> String {
    match chrono::DateTime::from_timestamp_millis(ts) {
        Some(dt) => dt.format("%Y%m%d-%H%M%S").to_string(),
        None => ts.to_string(),
    }
}

/// Temporary directory for verification work (uses the system temp dir so
/// verification works for any caller, including the CLI and tests).
fn tempfile_dir() -> AppResult<PathBuf> {
    let dir = std::env::temp_dir().join(format!("rast-verify-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

struct BackupHashingReader<'a, R> {
    inner: &'a mut R,
    hasher: &'a mut Sha256,
    bytes_read: u64,
}

impl<'a, R> BackupHashingReader<'a, R> {
    fn new(inner: &'a mut R, hasher: &'a mut Sha256) -> Self {
        Self {
            inner,
            hasher,
            bytes_read: 0,
        }
    }
}

impl<R: Read> Read for BackupHashingReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.hasher.update(&buffer[..count]);
        self.bytes_read += count as u64;
        Ok(count)
    }
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Prevents two concurrent backups from writing overlapping archives.
struct BackupLock {
    path: PathBuf,
}

impl BackupLock {
    fn acquire(cfg: &Config) -> AppResult<Self> {
        let dir = cfg.data_dir.join("tmp");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("backup.lock");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| {
                AppError::conflict(format!(
                    "another backup is already running ({e}); wait for it to finish"
                ))
            })?;
        let _ = file.write_all(db::now_ms().to_string().as_bytes());
        Ok(Self { path })
    }

    fn release(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Drop for BackupLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Public helper used by the UI to describe what a backup contains.
pub fn scope_description(scope: &str) -> &'static str {
    match scope {
        "db" => {
            "Accounts, sessions, settings, audit logs, job history (consistent SQLite snapshot)"
        }
        "config" => "Configuration file, environment file and server secret key",
        "users" => "User home directories, shared folders and mail (file data)",
        "apps" => "Managed application definitions and encrypted environment variables",
        "system" => "Full server rollback snapshot (/etc, /var/www, /opt, /usr/local, /srv, /root, /home, crontabs, package & service lists)",
        "data" => "Privileged /DATA snapshot with explicit manifest exclusions (staged restore only)",
        _ => "Unknown scope",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, FileConfig};

    fn test_cfg(dir: &Path) -> Config {
        Config::from_parts(
            None,
            FileConfig {
                data_dir: Some(dir.join("data")),
                storage_dir: Some(dir.join("storage")),
                ..Default::default()
            },
            |_| None,
        )
        .unwrap()
    }

    #[tokio::test]
    async fn backup_verify_and_restore_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_cfg(dir.path());
        cfg.ensure_dirs().unwrap();
        let pool = db::init(&cfg).await.unwrap();
        // Seed data
        sqlx::query("INSERT INTO users (username, password_hash, role, created_at, updated_at) VALUES ('alice','x','admin',1,1)")
            .execute(&pool)
            .await
            .unwrap();
        let user_home = cfg.home_for("alice");
        std::fs::create_dir_all(&user_home).unwrap();
        std::fs::write(user_home.join("hello.txt"), b"hello rast").unwrap();

        let meta = create(
            &cfg,
            Some(&pool),
            &["db".into(), "config".into(), "users".into(), "apps".into()],
            "test backup",
            None,
            None,
        )
        .await
        .unwrap();
        assert!(meta.size_bytes > 0);
        assert_eq!(meta.sha256.len(), 64);
        let archive = PathBuf::from(&meta.path);
        assert!(archive.exists());

        let verification = verify(&archive).await.unwrap();
        assert_eq!(verification["ok"], true, "verify failed: {verification}");
        assert_eq!(verification["checks"]["checksums"], true);
        assert_eq!(verification["checks"]["database"]["ok"], true);

        // Row recorded in the database.
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM backups")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 1);

        // The DB snapshot contains the seeded user.
        let file = File::open(&archive).unwrap();
        let mut tar = tar::Archive::new(GzDecoder::new(BufReader::new(file)));
        let mut restored_db = None;
        for entry in tar.entries().unwrap() {
            let mut entry = entry.unwrap();
            let path = entry.path().unwrap().to_string_lossy().to_string();
            if path == "db/rast.db" {
                let mut data = Vec::new();
                entry.read_to_end(&mut data).unwrap();
                restored_db = Some(data);
            }
        }
        let restored_db = restored_db.expect("db entry present");
        let rc = check_sqlite_integrity_bytes(&restored_db).await;
        assert!(rc);
    }

    async fn check_sqlite_integrity_bytes(bytes: &[u8]) -> bool {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        std::fs::write(&path, bytes).unwrap();
        check_sqlite_integrity(&path)
            .await
            .map(|v| v["ok"].as_bool().unwrap_or(false))
            .unwrap_or(false)
    }

    #[tokio::test]
    async fn test_restore_simulates_full_restore_without_touching_live_data() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_cfg(dir.path());
        cfg.ensure_dirs().unwrap();
        let pool = db::init(&cfg).await.unwrap();
        sqlx::query("INSERT INTO users (username, password_hash, role, created_at, updated_at) VALUES ('alice','x','admin',1,1)")
            .execute(&pool)
            .await
            .unwrap();
        let user_home = cfg.home_for("alice");
        std::fs::create_dir_all(&user_home).unwrap();
        std::fs::write(user_home.join("doc.txt"), b"important data").unwrap();

        let meta = create(
            &cfg,
            Some(&pool),
            &["db".into(), "config".into(), "users".into(), "apps".into()],
            "drill test",
            None,
            None,
        )
        .await
        .unwrap();
        let archive = PathBuf::from(&meta.path);

        // Even while the live server holds rast.lock, test_restore succeeds in its own sandbox.
        let _live_lock = db::InstanceLock::try_acquire(&cfg)
            .unwrap()
            .expect("live lock");
        let report = test_restore(&archive).await.unwrap();
        assert_eq!(report["ok"], true, "test_restore failed: {report}");
        assert_eq!(report["dryRun"], true);
        assert_eq!(report["summary"]["database"]["coreTablesReadable"], true);
        assert_eq!(report["summary"]["database"]["users"], 1);
        assert_eq!(report["summary"]["userFiles"], 1);
    }

    #[tokio::test]
    async fn prune_retention_policy_removes_backups_older_than_configured_days() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_cfg(dir.path());
        cfg.ensure_dirs().unwrap();
        let pool = db::init(&cfg).await.unwrap();
        let bdir = cfg.backup_dir();
        std::fs::create_dir_all(&bdir).unwrap();

        let now = db::now_ms();
        let old_path = bdir.join("old.tar.gz");
        let fresh_path = bdir.join("fresh.tar.gz");
        std::fs::write(&old_path, b"old").unwrap();
        std::fs::write(&fresh_path, b"fresh").unwrap();

        // 5 days old vs 1 day old, retention set to 3 days.
        sqlx::query(
            "INSERT INTO backups (id, file_name, path, size_bytes, sha256, scope, status, note, created_at, finished_at, error)
             VALUES ('old', 'old.tar.gz', ?, 3, '', '[\"db\"]', 'done', '', ?, ?, '')",
        )
        .bind(old_path.display().to_string())
        .bind(now - 5 * 86_400_000)
        .bind(now - 5 * 86_400_000)
        .execute(&pool)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO backups (id, file_name, path, size_bytes, sha256, scope, status, note, created_at, finished_at, error)
             VALUES ('fresh', 'fresh.tar.gz', ?, 5, '', '[\"db\"]', 'done', '', ?, ?, '')",
        )
        .bind(fresh_path.display().to_string())
        .bind(now - 86_400_000)
        .bind(now - 86_400_000)
        .execute(&pool)
        .await
        .unwrap();

        let removed = prune_retention_policy(&cfg, &pool, 3, 7).await.unwrap();
        assert_eq!(removed.len(), 1);
        assert!(!old_path.exists());
        assert!(fresh_path.exists());

        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM backups")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(remaining, 1);
    }

    #[tokio::test]
    async fn verify_rejects_missing_archive() {
        let err = verify(Path::new("/nonexistent/file.tar.gz")).await;
        assert!(err.is_err());
    }

    fn write_restore_fixture(path: &Path, entries: &[(&str, &[u8], tar::EntryType)]) {
        let file = File::create(path).unwrap();
        let encoder = GzEncoder::new(file, Compression::fast());
        let mut archive = tar::Builder::new(encoder);
        for (name, data, entry_type) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(*entry_type);
            header.set_size(data.len() as u64);
            header.set_mode(0o600);
            if name.contains("..") {
                let raw_name = name.as_bytes();
                header.as_mut_bytes()[..raw_name.len()].copy_from_slice(raw_name);
                header.set_cksum();
                archive.append(&header, *data).unwrap();
            } else {
                header.set_cksum();
                archive.append_data(&mut header, *name, *data).unwrap();
            }
        }
        archive.finish().unwrap();
    }

    fn restore_manifest(entries: Vec<ManifestEntry>) -> Vec<u8> {
        serde_json::to_vec(&Manifest {
            format: BACKUP_FORMAT,
            app: crate::NAME.to_string(),
            app_version: crate::VERSION.to_string(),
            schema_version: db::embedded_schema_version(),
            created_at: 1,
            hostname: "fixture".into(),
            scopes: vec!["config".into()],
            note: String::new(),
            entries,
        })
        .unwrap()
    }

    fn fixture_manifest_entry(path: &str, data: &[u8]) -> ManifestEntry {
        ManifestEntry {
            path: path.into(),
            size: data.len() as u64,
            sha256: sha256_bytes(data),
        }
    }

    #[tokio::test]
    async fn restore_drill_rejects_extra_and_missing_archive_entries() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = restore_manifest(vec![fixture_manifest_entry("config/expected", b"ok")]);
        let extra = dir.path().join("extra.tar.gz");
        write_restore_fixture(
            &extra,
            &[
                ("manifest.json", &manifest, tar::EntryType::Regular),
                ("config/expected", b"ok", tar::EntryType::Regular),
                ("config/extra", b"extra", tar::EntryType::Regular),
            ],
        );
        assert_eq!(test_restore(&extra).await.unwrap()["ok"], false);
        assert_eq!(verify(&extra).await.unwrap()["ok"], false);

        let missing_manifest =
            restore_manifest(vec![fixture_manifest_entry("config/missing", b"no")]);
        let missing = dir.path().join("missing.tar.gz");
        write_restore_fixture(
            &missing,
            &[("manifest.json", &missing_manifest, tar::EntryType::Regular)],
        );
        assert_eq!(test_restore(&missing).await.unwrap()["ok"], false);
    }

    #[tokio::test]
    async fn restore_drill_rejects_duplicate_traversal_and_non_file_entries() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = restore_manifest(vec![]);
        let duplicate = dir.path().join("duplicate.tar.gz");
        write_restore_fixture(
            &duplicate,
            &[
                ("manifest.json", &manifest, tar::EntryType::Regular),
                ("config/repeated", b"one", tar::EntryType::Regular),
                ("config/repeated", b"two", tar::EntryType::Regular),
            ],
        );
        assert_eq!(test_restore(&duplicate).await.unwrap()["ok"], false);
        assert_eq!(verify(&duplicate).await.unwrap()["ok"], false);

        let traversal = dir.path().join("traversal.tar.gz");
        write_restore_fixture(
            &traversal,
            &[
                ("manifest.json", &manifest, tar::EntryType::Regular),
                ("../escape", b"bad", tar::EntryType::Regular),
            ],
        );
        assert_eq!(test_restore(&traversal).await.unwrap()["ok"], false);

        let non_file = dir.path().join("non-file.tar.gz");
        write_restore_fixture(
            &non_file,
            &[
                ("manifest.json", &manifest, tar::EntryType::Regular),
                ("config/directory", b"", tar::EntryType::Directory),
            ],
        );
        assert_eq!(test_restore(&non_file).await.unwrap()["ok"], false);
    }

    #[tokio::test]
    async fn normalize_scopes_validates() {
        assert_eq!(
            normalize_scopes(&["db".into(), "DB".into(), " config ".into()]).unwrap(),
            vec!["db".to_string(), "config".to_string()]
        );
        assert_eq!(
            normalize_scopes(&["DATA".into(), "data".into()]).unwrap(),
            vec!["data".to_string()]
        );
        assert!(normalize_scopes(&["nope".into()]).is_err());
        assert_eq!(
            normalize_scopes(&[]).unwrap(),
            vec!["db".to_string(), "config".to_string()]
        );
    }

    #[test]
    fn live_data_restore_requires_staging() {
        assert!(validate_data_restore_scope(&["data".into()], false).is_err());
        assert!(validate_data_restore_scope(&["data".into()], true).is_ok());
        assert!(validate_data_restore_scope(&["system".into()], false).is_ok());
    }

    #[tokio::test]
    async fn concurrent_backups_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_cfg(dir.path());
        cfg.ensure_dirs().unwrap();
        let pool = db::init(&cfg).await.unwrap();
        let _lock = BackupLock::acquire(&cfg).unwrap();
        let err = create(&cfg, Some(&pool), &["db".into()], "", None, None).await;
        assert!(err.is_err());
        assert!(err.unwrap_err().to_string().contains("another backup"));
    }

    #[tokio::test]
    async fn restore_rejects_corrupt_archives() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_cfg(dir.path());
        cfg.ensure_dirs().unwrap();
        let fake = dir.path().join("fake.tar.gz");
        std::fs::write(&fake, b"not a gzip archive").unwrap();
        let result = restore_database(&cfg, &fake).await;
        assert!(result.is_err());
    }

    #[test]
    fn nested_restore_archive_rejects_traversal_and_links_in_staging() {
        let dir = tempfile::tempdir().unwrap();
        let traversal = dir.path().join("nested-traversal.tar.gz");
        write_restore_fixture(
            &traversal,
            &[("../escape", b"bad", tar::EntryType::Regular)],
        );
        assert!(validate_nested_restore_archive(&traversal).is_err());

        let symlink = dir.path().join("nested-symlink.tar.gz");
        write_restore_fixture(&symlink, &[("link", b"target", tar::EntryType::Symlink)]);
        assert!(validate_nested_restore_archive(&symlink).is_err());
    }

    fn build_system_restore_archive(
        dir: &Path,
        system_entries: &[(&str, &[u8], tar::EntryType)],
    ) -> PathBuf {
        let system_tar = dir.join("server-fixture.tar.gz");
        let file = File::create(&system_tar).unwrap();
        let encoder = GzEncoder::new(file, Compression::fast());
        let mut tar = tar::Builder::new(encoder);
        for (path, bytes, kind) in system_entries {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(*kind);
            header.set_size(bytes.len() as u64);
            header.set_mode(0o600);
            header.set_cksum();
            if *kind == tar::EntryType::Symlink {
                header
                    .set_link_name(std::str::from_utf8(bytes).unwrap())
                    .unwrap();
                tar.append(&header, std::io::empty()).unwrap();
            } else {
                tar.append_data(&mut header, *path, *bytes).unwrap();
            }
        }
        let encoder = tar.into_inner().unwrap();
        encoder.finish().unwrap();
        let system_bytes = std::fs::read(&system_tar).unwrap();
        let manifest = serde_json::to_vec(&Manifest {
            scopes: vec!["system".into()],
            ..serde_json::from_slice::<Manifest>(&restore_manifest(vec![fixture_manifest_entry(
                "system/server.tar.gz",
                &system_bytes,
            )]))
            .unwrap()
        })
        .unwrap();
        let archive_path = dir.join("rollback-fixture.tar.gz");
        write_restore_fixture(
            &archive_path,
            &[
                (
                    "system/server.tar.gz",
                    &system_bytes,
                    tar::EntryType::Regular,
                ),
                ("manifest.json", &manifest, tar::EntryType::Regular),
            ],
        );
        archive_path
    }

    #[tokio::test]
    async fn full_restore_rejects_nested_symlink_entries_before_extraction() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_cfg(dir.path());
        cfg.ensure_dirs().unwrap();
        let archive = build_system_restore_archive(
            dir.path(),
            &[("link", b"../../outside", tar::EntryType::Symlink)],
        );
        assert_eq!(verify(&archive).await.unwrap()["ok"], true);
        let staging_root = dir.path().join("restore-root");
        let result = restore_system_snapshot(
            &cfg,
            &archive,
            FullRestoreOptions {
                staging_root: Some(staging_root.clone()),
                ..Default::default()
            },
        )
        .await;
        assert!(result.is_err());
        let staging_entries = std::fs::read_dir(&staging_root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        assert_eq!(
            staging_entries,
            vec![std::ffi::OsString::from(".rast-restore-tmp")]
        );
        assert!(!dir.path().join("outside").exists());
    }

    #[test]
    fn outer_restore_entries_reject_links_and_special_files() {
        assert!(!is_safe_restore_entry(tar::EntryType::Symlink));
        assert!(!is_safe_restore_entry(tar::EntryType::hard_link()));
        assert!(!is_safe_restore_entry(tar::EntryType::Fifo));
        assert!(is_safe_restore_entry(tar::EntryType::Regular));
        assert!(is_safe_restore_entry(tar::EntryType::Directory));
    }

    #[tokio::test]
    async fn full_system_restore_extracts_only_to_explicit_staging_root() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_cfg(dir.path());
        cfg.ensure_dirs().unwrap();

        let source = dir.path().join("source");
        std::fs::create_dir_all(source.join("etc/casaos")).unwrap();
        std::fs::create_dir_all(source.join("etc/samba")).unwrap();
        std::fs::create_dir_all(source.join("var/lib/casaos")).unwrap();
        std::fs::write(source.join("etc/casaos/config.toml"), b"casaos-staged").unwrap();
        std::fs::write(source.join("etc/samba/smb.casa.conf"), b"smb-staged").unwrap();
        std::fs::write(source.join("var/lib/casaos/state.db"), b"state-staged").unwrap();

        let system_tar = dir.path().join("server.tar.gz");
        let tar_file = File::create(&system_tar).unwrap();
        let encoder = GzEncoder::new(tar_file, Compression::fast());
        let mut inner = tar::Builder::new(encoder);
        inner.append_dir_all(".", &source).unwrap();
        let encoder = inner.into_inner().unwrap();
        encoder.finish().unwrap();
        let system_bytes = std::fs::read(&system_tar).unwrap();

        let entries = vec![fixture_manifest_entry(
            "system/server.tar.gz",
            &system_bytes,
        )];
        let manifest_bytes = serde_json::to_vec(&Manifest {
            scopes: vec!["system".into()],
            ..serde_json::from_slice::<Manifest>(&restore_manifest(entries)).unwrap()
        })
        .unwrap();
        let archive_path = dir.path().join("rollback.tar.gz");
        write_restore_fixture(
            &archive_path,
            &[
                (
                    "system/server.tar.gz",
                    &system_bytes,
                    tar::EntryType::Regular,
                ),
                ("manifest.json", &manifest_bytes, tar::EntryType::Regular),
            ],
        );

        let staging_root = dir.path().join("restore-root");
        let database_staging_dir = staging_root.join("var/lib/rast/restored-databases");
        let outcome = restore_system_snapshot(
            &cfg,
            &archive_path,
            FullRestoreOptions {
                staging_root: Some(staging_root.clone()),
                database_staging_dir: Some(database_staging_dir),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        assert_eq!(outcome["systemRestored"], true);
        assert_eq!(
            std::fs::read(staging_root.join("etc/casaos/config.toml")).unwrap(),
            b"casaos-staged"
        );
        assert_eq!(
            std::fs::read(staging_root.join("etc/samba/smb.casa.conf")).unwrap(),
            b"smb-staged"
        );
        assert_eq!(
            std::fs::read(staging_root.join("var/lib/casaos/state.db")).unwrap(),
            b"state-staged"
        );
    }

    #[tokio::test]
    async fn verify_rejects_archive_entries_missing_from_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("extra-entry.tar.gz");
        let manifest = restore_manifest(vec![]);
        write_restore_fixture(
            &path,
            &[
                ("manifest.json", &manifest, tar::EntryType::Regular),
                ("unexpected/file", b"extra", tar::EntryType::Regular),
            ],
        );
        assert_eq!(verify(&path).await.unwrap()["ok"], false);
    }

    #[tokio::test]
    async fn restore_refuses_while_a_server_holds_the_instance_lock() {
        // Regression: the guard used `systemctl is-active rast.service`, which
        // missed servers started any other way and blocked unrelated data
        // directories. A running server holds `<data_dir>/rast.lock`.
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_cfg(dir.path());
        cfg.ensure_dirs().unwrap();
        let pool = db::init(&cfg).await.unwrap();
        let meta = create(&cfg, Some(&pool), &["db".into()], "lock test", None, None)
            .await
            .unwrap();
        let archive = PathBuf::from(&meta.path);

        let server = db::InstanceLock::try_acquire(&cfg).unwrap().expect("lock");
        let err = restore_database(&cfg, &archive).await.unwrap_err();
        assert!(err.to_string().contains("server is running"), "{err}");
        // A second holder is refused while the first is alive.
        assert!(db::InstanceLock::try_acquire(&cfg).unwrap().is_none());

        drop(server);
        let restored = restore_database(&cfg, &archive).await.unwrap();
        assert_eq!(restored["restored"], true);
        // The lock is released after the restore finished.
        assert!(db::InstanceLock::try_acquire(&cfg).unwrap().is_some());
    }

    fn build_outer_restore_archive_with_special_entry(
        archive_path: &Path,
        special_path: &str,
        entry_type: tar::EntryType,
    ) {
        let valid_cfg = b"bind = \"127.0.0.1:8080\"\n";
        let manifest_bytes = serde_json::to_vec(&Manifest {
            format: BACKUP_FORMAT,
            app: crate::NAME.to_string(),
            app_version: crate::VERSION.to_string(),
            schema_version: db::embedded_schema_version(),
            created_at: 1,
            hostname: "fixture".into(),
            scopes: vec!["config".into()],
            note: String::new(),
            entries: vec![
                fixture_manifest_entry("config/rast.toml", valid_cfg),
                fixture_manifest_entry(special_path, b""),
            ],
        })
        .unwrap();

        let file = File::create(archive_path).unwrap();
        let encoder = GzEncoder::new(file, Compression::fast());
        let mut tar = tar::Builder::new(encoder);

        let mut cfg_header = tar::Header::new_gnu();
        cfg_header.set_entry_type(tar::EntryType::Regular);
        cfg_header.set_size(valid_cfg.len() as u64);
        cfg_header.set_mode(0o600);
        cfg_header.set_cksum();
        tar.append_data(&mut cfg_header, "config/rast.toml", &valid_cfg[..])
            .unwrap();

        let mut special_header = tar::Header::new_gnu();
        special_header.set_entry_type(entry_type);
        special_header.set_size(0);
        special_header.set_mode(0o600);
        if entry_type == tar::EntryType::Symlink {
            special_header.set_link_name("../../outside").unwrap();
        }
        special_header.set_cksum();
        tar.append_data(&mut special_header, special_path, std::io::empty())
            .unwrap();

        let mut manifest_header = tar::Header::new_gnu();
        manifest_header.set_entry_type(tar::EntryType::Regular);
        manifest_header.set_size(manifest_bytes.len() as u64);
        manifest_header.set_mode(0o600);
        manifest_header.set_cksum();
        tar.append_data(&mut manifest_header, "manifest.json", &manifest_bytes[..])
            .unwrap();

        let encoder = tar.into_inner().unwrap();
        encoder.finish().unwrap();
    }

    #[tokio::test]
    async fn full_restore_rejects_outer_symlink_and_special_file_before_extraction() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_cfg(dir.path());
        cfg.ensure_dirs().unwrap();

        for (name, special_path, kind) in [
            (
                "outer-symlink.tar.gz",
                "config/evil-link",
                tar::EntryType::Symlink,
            ),
            (
                "outer-fifo.tar.gz",
                "config/evil-fifo",
                tar::EntryType::Fifo,
            ),
        ] {
            let archive = dir.path().join(name);
            build_outer_restore_archive_with_special_entry(&archive, special_path, kind);
            assert_eq!(verify(&archive).await.unwrap()["ok"], true);

            let staging_root = dir.path().join(format!("staging-{name}"));
            let err = restore_system_snapshot(
                &cfg,
                &archive,
                FullRestoreOptions {
                    staging_root: Some(staging_root.clone()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
            assert!(
                err.to_string().contains("rejects links and special files"),
                "unexpected error for {name}: {err}"
            );
            assert!(
                !staging_root.join("etc/rast/rast.toml").exists(),
                "earlier valid entry must not be written when outer archive fails validation"
            );
        }
    }

    // These helper integration fixtures require a separate Linux tmpfs.
    #[cfg(target_os = "linux")]
    fn distinct_fs_tempdir(source: &Path) -> tempfile::TempDir {
        let source_dev = std::fs::metadata(source).unwrap().dev();
        let tmp_dir = tempfile::tempdir().unwrap();
        if std::fs::metadata(tmp_dir.path()).unwrap().dev() != source_dev {
            return tmp_dir;
        }
        drop(tmp_dir);
        tempfile::tempdir_in("/dev/shm").unwrap()
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn synthetic_data_helper_backup_verify_dry_run_and_staged_restore() {
        let source = tempfile::tempdir().unwrap();
        let synthetic_data = source.path().join("DATA");
        std::fs::create_dir_all(synthetic_data.join("AppData/alist")).unwrap();
        std::fs::create_dir_all(synthetic_data.join("AppData/cloudflared")).unwrap();
        std::fs::create_dir_all(synthetic_data.join("Documents")).unwrap();
        std::fs::write(
            synthetic_data.join("AppData/alist/config.json"),
            br#"{"port":5244}"#,
        )
        .unwrap();
        std::fs::write(
            synthetic_data.join("AppData/cloudflared/tunnel.json"),
            br#"{"tunnel":"synthetic-only"}"#,
        )
        .unwrap();
        std::fs::write(
            synthetic_data.join("Documents/notes.txt"),
            b"synthetic staged /DATA fixture",
        )
        .unwrap();

        let helper_out = distinct_fs_tempdir(&synthetic_data);
        let helper_info = crate::host_storage::daemon::create_data_archive(
            &synthetic_data,
            helper_out.path(),
            "rast-data-synthetic.tar.gz",
        )
        .unwrap();
        assert_eq!(helper_info.entries, 3);

        let work = tempfile::tempdir().unwrap();
        let cfg = test_cfg(work.path());
        cfg.ensure_dirs().unwrap();
        let backup_archive = work.path().join("rast-synthetic-data.tar.gz");
        let created_at = 1_700_000_000_000i64;
        {
            let file = File::create(&backup_archive).unwrap();
            let encoder = GzEncoder::new(file, Compression::fast());
            let mut builder = tar::Builder::new(encoder);
            let mut entries = Vec::new();
            import_data_archive(
                &mut builder,
                &mut entries,
                Path::new(&helper_info.path),
                created_at,
            )
            .unwrap();

            let manifest_bytes = serde_json::to_vec_pretty(&Manifest {
                format: BACKUP_FORMAT,
                app: crate::NAME.to_string(),
                app_version: crate::VERSION.to_string(),
                schema_version: db::embedded_schema_version(),
                created_at,
                hostname: "synthetic-staging".into(),
                scopes: vec!["data".into()],
                note: "synthetic /DATA helper drill".into(),
                entries,
            })
            .unwrap();
            let mut header = tar::Header::new_gnu();
            header.set_size(manifest_bytes.len() as u64);
            header.set_mode(0o600);
            header.set_mtime((created_at / 1000) as u64);
            header.set_cksum();
            builder
                .append_data(&mut header, "manifest.json", manifest_bytes.as_slice())
                .unwrap();

            let encoder = builder.into_inner().unwrap();
            encoder.finish().unwrap();
        }

        let verification = verify(&backup_archive).await.unwrap();
        assert_eq!(
            verification["ok"], true,
            "verify failed for synthetic /DATA archive: {verification}"
        );
        assert_eq!(verification["checks"]["checksums"], true);

        let dry_run = test_restore(&backup_archive).await.unwrap();
        assert_eq!(
            dry_run["ok"], true,
            "dry-run restore failed for synthetic /DATA archive: {dry_run}"
        );
        let data_step = dry_run["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|step| step["id"] == "data")
            .expect("data dry-run step");
        assert_eq!(data_step["ok"], true);

        let staging_root = work.path().join("staged-restore");
        let staged = restore_system_snapshot(
            &cfg,
            &backup_archive,
            FullRestoreOptions {
                staging_root: Some(staging_root.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(staged["dataRestored"], true);
        assert_eq!(staged["dataFilesRestored"], 3);
        assert_eq!(
            std::fs::read(staging_root.join("DATA/AppData/alist/config.json")).unwrap(),
            br#"{"port":5244}"#
        );
        assert_eq!(
            std::fs::read(staging_root.join("DATA/AppData/cloudflared/tunnel.json")).unwrap(),
            br#"{"tunnel":"synthetic-only"}"#
        );
        assert_eq!(
            std::fs::read(staging_root.join("DATA/Documents/notes.txt")).unwrap(),
            b"synthetic staged /DATA fixture"
        );
    }

    #[tokio::test]
    async fn synthetic_data_tamper_is_rejected_by_verify_and_dry_run() {
        let dir = tempfile::tempdir().unwrap();
        let bad_payload = b"tampered-data-file";
        let manifest_data = serde_json::to_vec(&json!({
            "format": 1,
            "scope": "data",
            "source": "/DATA",
            "excludes": [],
            "entries": [{
                "path": "DATA/AppData/alist/config.json",
                "size": bad_payload.len(),
                "sha256": sha256_bytes(b"original-data-file"),
            }]
        }))
        .unwrap();
        let manifest_bytes = serde_json::to_vec(&Manifest {
            format: BACKUP_FORMAT,
            app: crate::NAME.to_string(),
            app_version: crate::VERSION.to_string(),
            schema_version: db::embedded_schema_version(),
            created_at: 1,
            hostname: "fixture".into(),
            scopes: vec!["data".into()],
            note: String::new(),
            entries: vec![
                fixture_manifest_entry("manifest-data.json", &manifest_data),
                fixture_manifest_entry("data/DATA/AppData/alist/config.json", bad_payload),
            ],
        })
        .unwrap();
        let tampered = dir.path().join("tampered-data.tar.gz");
        write_restore_fixture(
            &tampered,
            &[
                (
                    "manifest-data.json",
                    &manifest_data,
                    tar::EntryType::Regular,
                ),
                (
                    "data/DATA/AppData/alist/config.json",
                    bad_payload,
                    tar::EntryType::Regular,
                ),
                ("manifest.json", &manifest_bytes, tar::EntryType::Regular),
            ],
        );

        let verify_report = verify(&tampered).await.unwrap();
        assert_eq!(verify_report["ok"], false, "{verify_report}");
        assert_eq!(verify_report["checks"]["dataManifest"], false);
        assert!(
            verify_report["mismatches"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .any(|item| item.contains("DATA/AppData/alist/config.json")),
            "{verify_report}"
        );
        let dry_run = test_restore(&tampered).await.unwrap();
        assert_eq!(dry_run["ok"], false);
        let data_step = dry_run["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|step| step["id"] == "data")
            .unwrap();
        assert_eq!(data_step["ok"], false);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn synthetic_data_excludes_skip_excluded_paths_and_surface_in_dry_run() {
        let dir = tempfile::tempdir().unwrap();
        let output = tempfile::tempdir_in("/dev/shm").unwrap();
        let data_root = dir.path().join("DATA");
        std::fs::create_dir_all(data_root.join("AppData/vault")).unwrap();
        std::fs::create_dir_all(data_root.join("Media/Movies")).unwrap();
        std::fs::write(data_root.join("AppData/vault/db.sqlite"), b"vault-db").unwrap();
        std::fs::write(data_root.join("Media/Movies/big.mkv"), b"bulk-video").unwrap();
        std::fs::write(data_root.join("backup.iso"), b"iso-blob").unwrap();

        let excludes = vec!["Media".to_string(), "*.iso".to_string()];
        let helper_info = crate::host_storage::daemon::create_data_archive_with_excludes(
            &data_root,
            output.path(),
            "helper-excluded.tar.gz",
            &excludes,
        )
        .unwrap();
        assert_eq!(helper_info.entries, 1);

        let work = tempfile::tempdir().unwrap();
        let backup_archive = work.path().join("rast-excluded-data.tar.gz");
        let created_at = 1_700_000_000_000i64;
        {
            let file = File::create(&backup_archive).unwrap();
            let encoder = GzEncoder::new(file, Compression::fast());
            let mut builder = tar::Builder::new(encoder);
            let mut entries = Vec::new();
            import_data_archive(
                &mut builder,
                &mut entries,
                Path::new(&helper_info.path),
                created_at,
            )
            .unwrap();
            let manifest_bytes = serde_json::to_vec_pretty(&Manifest {
                format: BACKUP_FORMAT,
                app: crate::NAME.to_string(),
                app_version: crate::VERSION.to_string(),
                schema_version: db::embedded_schema_version(),
                created_at,
                hostname: "synthetic-staging".into(),
                scopes: vec!["data".into()],
                note: "synthetic /DATA exclude drill".into(),
                entries,
            })
            .unwrap();
            let mut header = tar::Header::new_gnu();
            header.set_size(manifest_bytes.len() as u64);
            header.set_mode(0o600);
            header.set_mtime((created_at / 1000) as u64);
            header.set_cksum();
            builder
                .append_data(&mut header, "manifest.json", manifest_bytes.as_slice())
                .unwrap();
            let encoder = builder.into_inner().unwrap();
            encoder.finish().unwrap();
        }

        let verify_report = verify(&backup_archive).await.unwrap();
        assert_eq!(verify_report["ok"], true, "{verify_report}");
        assert_eq!(verify_report["checks"]["dataManifest"], true);
        assert_eq!(verify_report["checks"]["dataExcludes"], json!(excludes));

        let dry_run = test_restore(&backup_archive).await.unwrap();
        assert_eq!(dry_run["ok"], true, "{dry_run}");
        assert_eq!(dry_run["summary"]["dataExcludes"], json!(excludes));
        let data_step = dry_run["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|step| step["id"] == "data")
            .unwrap();
        assert_eq!(data_step["ok"], true);
        assert_eq!(data_step["excludes"], json!(excludes));
        let detail = data_step["detail"].as_str().unwrap();
        assert!(detail.contains("excludes: Media, *.iso"), "{detail}");
    }

    #[tokio::test]
    async fn data_manifest_requires_explicit_excludes_list() {
        let dir = tempfile::tempdir().unwrap();
        let payload = b"data-payload";
        let missing_excludes_manifest = serde_json::to_vec(&json!({
            "format": 1,
            "scope": "data",
            "source": "/DATA",
            "entries": [{
                "path": "DATA/AppData/alist/config.json",
                "size": payload.len(),
                "sha256": sha256_bytes(payload),
            }]
        }))
        .unwrap();

        let helper_archive = dir.path().join("helper-missing-excludes.tar.gz");
        write_restore_fixture(
            &helper_archive,
            &[
                (
                    "manifest-data.json",
                    &missing_excludes_manifest,
                    tar::EntryType::Regular,
                ),
                (
                    "DATA/AppData/alist/config.json",
                    payload,
                    tar::EntryType::Regular,
                ),
            ],
        );
        let imported_archive = dir.path().join("imported-outer.tar.gz");
        {
            let file = File::create(&imported_archive).unwrap();
            let mut builder = tar::Builder::new(GzEncoder::new(file, Compression::fast()));
            let mut entries = Vec::new();
            let err = import_data_archive(&mut builder, &mut entries, &helper_archive, 1)
                .unwrap_err()
                .to_string();
            assert!(err.contains("excludes"), "{err}");
        }

        let outer_manifest = serde_json::to_vec(&Manifest {
            format: BACKUP_FORMAT,
            app: crate::NAME.to_string(),
            app_version: crate::VERSION.to_string(),
            schema_version: db::embedded_schema_version(),
            created_at: 1,
            hostname: "fixture".into(),
            scopes: vec!["data".into()],
            note: String::new(),
            entries: vec![
                fixture_manifest_entry("manifest-data.json", &missing_excludes_manifest),
                fixture_manifest_entry("data/DATA/AppData/alist/config.json", payload),
            ],
        })
        .unwrap();
        let outer_archive = dir.path().join("outer-missing-excludes.tar.gz");
        write_restore_fixture(
            &outer_archive,
            &[
                (
                    "manifest-data.json",
                    &missing_excludes_manifest,
                    tar::EntryType::Regular,
                ),
                (
                    "data/DATA/AppData/alist/config.json",
                    payload,
                    tar::EntryType::Regular,
                ),
                ("manifest.json", &outer_manifest, tar::EntryType::Regular),
            ],
        );

        let verify_report = verify(&outer_archive).await.unwrap();
        assert_eq!(verify_report["ok"], false, "{verify_report}");
        assert_eq!(verify_report["checks"]["dataManifest"], false);

        let dry_run = test_restore(&outer_archive).await.unwrap();
        assert_eq!(dry_run["ok"], false, "{dry_run}");
        let data_step = dry_run["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|step| step["id"] == "data")
            .unwrap();
        assert_eq!(data_step["ok"], false);
        assert!(
            data_step["detail"].as_str().unwrap().contains("excludes"),
            "{data_step}"
        );
    }

    #[test]
    fn live_data_restore_rejects_outer_data_entries_without_staging() {
        let dir = tempfile::tempdir().unwrap();
        let staging = dir.path().join("staging");
        std::fs::create_dir_all(&staging).unwrap();
        let payload = b"staged-only";
        let manifest_data = serde_json::to_vec(&json!({
            "format": 1,
            "scope": "data",
            "source": "/DATA",
            "excludes": [],
            "entries": [{
                "path": "DATA/AppData/alist/config.json",
                "size": payload.len(),
                "sha256": sha256_bytes(payload),
            }]
        }))
        .unwrap();
        let outer_manifest = serde_json::to_vec(&Manifest {
            format: BACKUP_FORMAT,
            app: crate::NAME.to_string(),
            app_version: crate::VERSION.to_string(),
            schema_version: db::embedded_schema_version(),
            created_at: 1,
            hostname: "fixture".into(),
            scopes: vec!["data".into()],
            note: String::new(),
            entries: vec![
                fixture_manifest_entry("manifest-data.json", &manifest_data),
                fixture_manifest_entry("data/DATA/AppData/alist/config.json", payload),
            ],
        })
        .unwrap();
        let archive = dir.path().join("data-outer.tar.gz");
        write_restore_fixture(
            &archive,
            &[
                (
                    "manifest-data.json",
                    &manifest_data,
                    tar::EntryType::Regular,
                ),
                (
                    "data/DATA/AppData/alist/config.json",
                    payload,
                    tar::EntryType::Regular,
                ),
                ("manifest.json", &outer_manifest, tar::EntryType::Regular),
            ],
        );

        let err = validate_outer_restore_archive(&archive, None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("live restore of /DATA is disabled"), "{err}");
        assert!(validate_outer_restore_archive(&archive, Some(&staging)).is_ok());
        assert_ne!(scope_description("data"), "Unknown scope");
    }

    #[tokio::test]
    async fn casaos_rollback_bundle_inspection_and_staged_rollback_verification() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_cfg(dir.path());
        cfg.ensure_dirs().unwrap();

        let source = dir.path().join("source");
        std::fs::create_dir_all(source.join("etc/casaos")).unwrap();
        std::fs::create_dir_all(source.join("etc/samba")).unwrap();
        std::fs::create_dir_all(source.join("etc/systemd/system")).unwrap();
        std::fs::create_dir_all(source.join("var/lib/casaos/db")).unwrap();
        std::fs::write(source.join("etc/casaos/casaos.conf"), b"port=80\n").unwrap();
        std::fs::write(
            source.join("etc/samba/smb.conf"),
            b"[global]\ninclude = /etc/samba/smb.casa.conf\n",
        )
        .unwrap();
        std::fs::write(source.join("etc/samba/smb.casa.conf"), b"[Media]\n").unwrap();
        std::fs::write(
            source.join("etc/systemd/system/casaos.service"),
            b"[Unit]\nDescription=CasaOS\n",
        )
        .unwrap();
        std::fs::write(source.join("var/lib/casaos/db/user.db"), b"sqlite-bytes").unwrap();

        let system_tar = dir.path().join("server.tar.gz");
        {
            let tar_file = File::create(&system_tar).unwrap();
            let encoder = GzEncoder::new(tar_file, Compression::fast());
            let mut inner = tar::Builder::new(encoder);
            inner.append_dir_all(".", &source).unwrap();
            let encoder = inner.into_inner().unwrap();
            encoder.finish().unwrap();
        }
        let system_bytes = std::fs::read(&system_tar).unwrap();
        let services_bytes =
            b"casaos-gateway.service enabled\ncasaos-app-management.service enabled\n";

        let entries = vec![
            fixture_manifest_entry("system/server.tar.gz", &system_bytes),
            fixture_manifest_entry("system/services.list", services_bytes),
        ];
        let manifest_bytes = serde_json::to_vec(&Manifest {
            scopes: vec!["system".into()],
            ..serde_json::from_slice::<Manifest>(&restore_manifest(entries)).unwrap()
        })
        .unwrap();
        let archive_path = dir.path().join("casaos-rollback.tar.gz");
        write_restore_fixture(
            &archive_path,
            &[
                (
                    "system/server.tar.gz",
                    &system_bytes,
                    tar::EntryType::Regular,
                ),
                (
                    "system/services.list",
                    services_bytes,
                    tar::EntryType::Regular,
                ),
                ("manifest.json", &manifest_bytes, tar::EntryType::Regular),
            ],
        );

        let inspection = inspect_casaos_rollback_archive(&archive_path).unwrap();
        assert!(inspection.has_system_snapshot);
        assert!(inspection.has_etc_casaos);
        assert!(inspection.has_var_lib_casaos);
        assert!(inspection.has_smb_conf);
        assert!(inspection.has_smb_casa_conf);
        assert!(inspection.smb_conf_includes_casa);
        assert!(inspection.rollback_ready);
        assert_eq!(
            inspection.casaos_service_units,
            vec![
                "casaos-app-management.service".to_string(),
                "casaos-gateway.service".to_string(),
                "casaos.service".to_string(),
            ]
        );
        assert!(!inspection.restore_steps.is_empty());

        let dry_run = test_restore(&archive_path).await.unwrap();
        assert_eq!(dry_run["ok"], true, "{dry_run}");
        assert_eq!(
            dry_run["summary"]["system"]["casaosRollback"]["rollbackReady"],
            true
        );

        let staging_root = dir.path().join("staged-rollback");
        let staged = restore_system_snapshot(
            &cfg,
            &archive_path,
            FullRestoreOptions {
                staging_root: Some(staging_root.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(staged["systemRestored"], true);
        assert_eq!(
            std::fs::read(staging_root.join("etc/samba/smb.casa.conf")).unwrap(),
            b"[Media]\n"
        );
        assert_eq!(
            std::fs::read(staging_root.join("var/lib/casaos/db/user.db")).unwrap(),
            b"sqlite-bytes"
        );
    }
}
