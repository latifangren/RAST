//! Fail-closed verification of the root-owned Phase 6 recovery evidence.
//!
//! This module deliberately performs read-only checks. It never extracts an
//! archive, reports evidence paths, or includes evidence/log contents in errors.

use flate2::read::MultiGzDecoder;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::env;
use std::ffi::CString;
use std::fs::{self, File, Metadata, OpenOptions};
#[cfg(test)]
use std::io;
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
#[cfg(test)]
use tar::Builder;
use tar::{Archive, Entry, EntryType};

const EVIDENCE_DIR_ENV: &str = "RAST_RECOVERY_EVIDENCE_DIR";
const DATA_MANIFEST: &str = "data-pre-manifest.json";
const DATA_MANIFEST_SHA: &str = "data-pre-manifest.sha256";
const DATA_ARCHIVE: &str = "data-full-20261206.tar.gz";
const DATA_ARCHIVE_SHA: &str = "data-full-20261206.tar.gz.sha256";
const DATA_ARCHIVE_REPORT: &str = "data-archive-result.json";
const DATA_RESTORE_REPORT: &str = "data-verify-restore.json";
const CASAOS_MANIFEST: &str = "casaos-pre-manifest.json";
const CASAOS_ARCHIVE: &str = "casaos-rollback-20261206.tar.gz";
const CASAOS_ARCHIVE_SHA: &str = "casaos-rollback-20261206.tar.gz.sha256";
const CASAOS_ROLLBACK_REPORT: &str = "casaos-rollback-verify.json";
const MAX_JSON_BYTES: u64 = 8 * 1024 * 1024;
const MAX_SIDECAR_BYTES: u64 = 512;
const MAX_MANIFEST_ENTRIES: usize = 100_000;
const MAX_TAR_ENTRIES: usize = 100_000;
const MAX_TAR_PADDING_BYTES: usize = 1024 * 1024;
const HASH_BUFFER_BYTES: usize = 128 * 1024;
const MAX_SPARSE_EXTENTS: u64 = 100_000;

/// Public result returned by the fixed, no-argument storage-helper RPC.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecoveryEvidence {
    pub backup_verified: bool,
    pub rollback_available: bool,
    pub detail: String,
}

impl Default for RecoveryEvidence {
    fn default() -> Self {
        Self {
            backup_verified: false,
            rollback_available: false,
            detail: "Recovery evidence is not configured.".to_owned(),
        }
    }
}

/// Verify the configured evidence directory without exposing paths or details.
/// Missing configuration, untrusted filesystem metadata, malformed evidence,
/// and any mismatch all leave the associated gate closed.
pub fn verify_configured() -> RecoveryEvidence {
    let Some(raw_dir) = env::var_os(EVIDENCE_DIR_ENV) else {
        return RecoveryEvidence::default();
    };
    let configured_dir = PathBuf::from(raw_dir);
    // Pin the root-owned evidence leaf itself. Ancestors such as the mount
    // point may be writable; opening each component with openat/O_NOFOLLOW
    // prevents a symlink traversal, and all later reads are anchored at this
    // pinned directory fd rather than resolving the configured path again.
    let Ok((dir_handle, dir_meta)) = open_evidence_directory(&configured_dir) else {
        return failed_evidence();
    };
    let dir = PathBuf::from(format!("/proc/self/fd/{}", dir_handle.as_raw_fd()));
    let Ok(data_meta) = trusted_directory(Path::new("/DATA")) else {
        return failed_evidence();
    };
    if dir_meta.dev() == data_meta.dev() {
        return failed_evidence();
    }

    let backup_verified = verify_data_bundle(&dir, &configured_dir, true).is_ok();
    let rollback_available = verify_casaos_bundle(
        &dir,
        &configured_dir,
        Path::new("/usr/bin/casaos.v0.4.15-orig"),
        Path::new("/usr/bin/casaos"),
        true,
    )
    .is_ok();

    let detail = match (backup_verified, rollback_available) {
        (true, true) => "Backup and rollback evidence verified.",
        (true, false) => "Backup evidence verified; rollback evidence could not be verified.",
        (false, true) => "Rollback evidence verified; backup evidence could not be verified.",
        (false, false) => "Recovery evidence could not be verified.",
    };
    RecoveryEvidence {
        backup_verified,
        rollback_available,
        detail: detail.to_owned(),
    }
}

fn failed_evidence() -> RecoveryEvidence {
    RecoveryEvidence {
        detail: "Recovery evidence could not be verified.".to_owned(),
        ..RecoveryEvidence::default()
    }
}

#[derive(Debug)]
struct EvidenceError;

type CheckResult<T = ()> = Result<T, EvidenceError>;

fn require(condition: bool) -> CheckResult {
    if condition {
        Ok(())
    } else {
        Err(EvidenceError)
    }
}

fn trusted_directory(path: &Path) -> CheckResult<Metadata> {
    let (_handle, metadata) = open_directory_chain(path, false)?;
    check_trusted_directory_meta(&metadata)?;
    Ok(metadata)
}

fn open_evidence_directory(path: &Path) -> CheckResult<(File, Metadata)> {
    let (handle, metadata) = open_directory_chain(path, false)?;
    // The leaf is always root-owned and not group/world writable. Writable
    // ancestors are allowed because the open descriptor pins the verified
    // leaf; trusted files are subsequently opened relative to that descriptor.
    require(metadata.uid() == 0 && metadata.mode() & 0o022 == 0)?;
    Ok((handle, metadata))
}

fn open_directory_chain(path: &Path, require_trusted_chain: bool) -> CheckResult<(File, Metadata)> {
    require(path.is_absolute())?;
    let root = CString::new("/").map_err(|_| EvidenceError)?;
    let root_fd = unsafe {
        libc::open(
            root.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if root_fd < 0 {
        return Err(EvidenceError);
    }
    let mut current = unsafe { File::from_raw_fd(root_fd) };
    let root_meta = current.metadata().map_err(|_| EvidenceError)?;
    require(root_meta.is_dir())?;
    if require_trusted_chain {
        check_trusted_directory_meta(&root_meta)?;
    }

    let mut saw_component = false;
    for component in path.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(part) => {
                saw_component = true;
                let name = CString::new(part.as_bytes()).map_err(|_| EvidenceError)?;
                let child_fd = unsafe {
                    libc::openat(
                        current.as_raw_fd(),
                        name.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    )
                };
                if child_fd < 0 {
                    return Err(EvidenceError);
                }
                let child = unsafe { File::from_raw_fd(child_fd) };
                let metadata = child.metadata().map_err(|_| EvidenceError)?;
                require(metadata.is_dir())?;
                if require_trusted_chain {
                    check_trusted_directory_meta(&metadata)?;
                }
                current = child;
            }
            Component::CurDir | Component::ParentDir | Component::Prefix(_) => {
                return Err(EvidenceError)
            }
        }
    }
    require(saw_component || path == Path::new("/"))?;
    let metadata = current.metadata().map_err(|_| EvidenceError)?;
    Ok((current, metadata))
}

fn check_trusted_directory_meta(meta: &Metadata) -> CheckResult {
    require(meta.is_dir() && meta.uid() == 0 && meta.mode() & 0o022 == 0)
}

fn trusted_file(path: &Path, required_device: Option<u64>) -> CheckResult {
    let before = fs::symlink_metadata(path).map_err(|_| EvidenceError)?;
    require(before.is_file() && !before.file_type().is_symlink())?;
    require(before.uid() == 0 && before.mode() & 0o022 == 0 && before.nlink() == 1)?;
    if let Some(device) = required_device {
        require(before.dev() == device)?;
    }
    let opened = open_regular_file(path)?;
    let after = opened.metadata().map_err(|_| EvidenceError)?;
    require(same_inode(&before, &after))?;
    require(after.uid() == 0 && after.mode() & 0o022 == 0 && after.nlink() == 1)
}

fn trusted_path_file(path: &Path) -> CheckResult {
    let parent = path.parent().ok_or(EvidenceError)?;
    trusted_directory(parent)?;
    trusted_file(path, None)
}

fn same_inode(left: &Metadata, right: &Metadata) -> bool {
    left.dev() == right.dev() && left.ino() == right.ino()
}

fn open_regular_file(path: &Path) -> CheckResult<File> {
    let before = fs::symlink_metadata(path).map_err(|_| EvidenceError)?;
    require(before.is_file() && !before.file_type().is_symlink())?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|_| EvidenceError)?;
    let after = file.metadata().map_err(|_| EvidenceError)?;
    require(after.is_file() && same_inode(&before, &after))?;
    Ok(file)
}

fn trusted_inputs(dir: &Path, names: &[&str]) -> CheckResult {
    let dir_meta = fs::metadata(dir).map_err(|_| EvidenceError)?;
    for name in names {
        let path = dir.join(name);
        trusted_file(&path, Some(dir_meta.dev()))?;
    }
    Ok(())
}

fn read_bounded(path: &Path, maximum: u64) -> CheckResult<Vec<u8>> {
    let file = open_regular_file(path)?;
    let metadata = file.metadata().map_err(|_| EvidenceError)?;
    require(metadata.len() <= maximum)?;
    let cap = usize::try_from(maximum).map_err(|_| EvidenceError)?;
    let mut bytes = Vec::with_capacity(usize::try_from(metadata.len()).map_err(|_| EvidenceError)?);
    file.take(maximum.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| EvidenceError)?;
    require(bytes.len() <= cap && bytes.len() as u64 == metadata.len())?;
    Ok(bytes)
}

fn read_json<T: DeserializeOwned>(dir: &Path, name: &str) -> CheckResult<T> {
    let bytes = read_bounded(&dir.join(name), MAX_JSON_BYTES)?;
    serde_json::from_slice(&bytes).map_err(|_| EvidenceError)
}

fn read_json_bytes<T: DeserializeOwned>(dir: &Path, name: &str) -> CheckResult<(Vec<u8>, T)> {
    let bytes = read_bounded(&dir.join(name), MAX_JSON_BYTES)?;
    let parsed = serde_json::from_slice(&bytes).map_err(|_| EvidenceError)?;
    Ok((bytes, parsed))
}

fn sha256_bytes(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn sha256_file(path: &Path) -> CheckResult<(u64, String)> {
    let mut file = open_regular_file(path)?;
    file.seek(SeekFrom::Start(0)).map_err(|_| EvidenceError)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; HASH_BUFFER_BYTES];
    let mut length = 0_u64;
    loop {
        let count = file.read(&mut buffer).map_err(|_| EvidenceError)?;
        if count == 0 {
            break;
        }
        length = length.checked_add(count as u64).ok_or(EvidenceError)?;
        hasher.update(&buffer[..count]);
    }
    Ok((length, hex::encode(hasher.finalize())))
}

fn parse_digest(value: &str) -> CheckResult<&str> {
    require(value.len() == 64)?;
    require(value.bytes().all(|byte| byte.is_ascii_hexdigit()))?;
    require(value.bytes().all(|byte| !byte.is_ascii_uppercase()))?;
    Ok(value)
}

fn read_sidecar(dir: &Path, name: &str, expected_filename: &str) -> CheckResult<String> {
    let bytes = read_bounded(&dir.join(name), MAX_SIDECAR_BYTES)?;
    let text = std::str::from_utf8(&bytes).map_err(|_| EvidenceError)?;
    let mut fields = text.split_whitespace();
    let digest = fields.next().ok_or(EvidenceError)?;
    let filename = fields.next().ok_or(EvidenceError)?;
    require(fields.next().is_none() && filename == expected_filename)?;
    Ok(parse_digest(digest)?.to_owned())
}

fn expected_archive_path(dir: &Path, name: &str) -> CheckResult<String> {
    dir.join(name)
        .to_str()
        .map(str::to_owned)
        .ok_or(EvidenceError)
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DataManifest {
    captured_at: String,
    source_root: String,
    consistency: String,
    dirs: Vec<DataDirectory>,
    files: Vec<DataFile>,
    symlinks: Vec<DataSymlink>,
    excluded_sockets: Vec<DataSocket>,
    unexpected_specials: Vec<serde_json::Value>,
    errors: Vec<serde_json::Value>,
    summary: DataSummary,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DataDirectory {
    rel: String,
    mode: u32,
    uid: u64,
    gid: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DataFile {
    rel: String,
    size: u64,
    mode: u32,
    uid: u64,
    gid: u64,
    mtime_ns: i128,
    sha256: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DataSymlink {
    rel: String,
    target: String,
    uid: u64,
    gid: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DataSocket {
    rel: String,
    uid: u64,
    gid: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct DataSummary {
    dir_count: u64,
    file_count: u64,
    total_regular_bytes: u64,
    symlink_count: u64,
    excluded_socket_count: u64,
    unexpected_special_count: u64,
    error_count: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DataArchiveReport {
    started_at: String,
    elapsed_s: f64,
    archive: String,
    size_bytes: u64,
    sha256: String,
    exit_code: i32,
    stderr: String,
    archived_entries: u64,
    excluded_sockets: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DataRestoreReport {
    verified_at: String,
    archive: String,
    archive_sha256_matched: bool,
    extract_elapsed_s: f64,
    extract_exit_code: i32,
    extract_stderr: String,
    staging_dir_cleaned: bool,
    pre_summary: DataSummary,
    restored_summary: DataSummary,
    missing_dirs: Vec<serde_json::Value>,
    extra_dirs: Vec<serde_json::Value>,
    dir_meta_mismatches: Vec<serde_json::Value>,
    missing_files: Vec<serde_json::Value>,
    extra_files: Vec<serde_json::Value>,
    file_mismatches: Vec<serde_json::Value>,
    missing_symlinks: Vec<serde_json::Value>,
    extra_symlinks: Vec<serde_json::Value>,
    symlink_mismatches: Vec<serde_json::Value>,
    live_drift_files: Vec<serde_json::Value>,
    live_new_paths: Vec<serde_json::Value>,
    live_removed_paths: Vec<serde_json::Value>,
    restore_verified: bool,
}

fn verify_data_bundle(dir: &Path, evidence_root: &Path, require_trust: bool) -> CheckResult {
    if require_trust {
        trusted_inputs(
            dir,
            &[
                DATA_MANIFEST,
                DATA_MANIFEST_SHA,
                DATA_ARCHIVE,
                DATA_ARCHIVE_SHA,
                DATA_ARCHIVE_REPORT,
                DATA_RESTORE_REPORT,
            ],
        )?;
    }

    let (manifest_bytes, manifest): (Vec<u8>, DataManifest) = read_json_bytes(dir, DATA_MANIFEST)?;
    require(sha256_bytes(&manifest_bytes) == read_sidecar(dir, DATA_MANIFEST_SHA, DATA_MANIFEST)?)?;
    require(manifest.source_root == "/DATA")?;
    require(!manifest.captured_at.is_empty() && !manifest.consistency.is_empty())?;
    require(manifest.dirs.len() <= MAX_MANIFEST_ENTRIES)?;
    require(manifest.files.len() <= MAX_MANIFEST_ENTRIES)?;
    require(manifest.symlinks.len() <= MAX_MANIFEST_ENTRIES)?;
    require(manifest.excluded_sockets.len() <= MAX_MANIFEST_ENTRIES)?;
    require(manifest.unexpected_specials.is_empty() && manifest.errors.is_empty())?;

    let expected_summary = data_manifest_summary(&manifest)?;
    require(expected_summary == manifest.summary)?;
    require(expected_summary.error_count == 0 && expected_summary.unexpected_special_count == 0)?;
    let expected_entries = manifest
        .dirs
        .len()
        .checked_add(manifest.files.len())
        .and_then(|count| count.checked_add(manifest.symlinks.len()))
        .ok_or(EvidenceError)?;
    require(expected_entries <= MAX_TAR_ENTRIES)?;

    let mut expected = HashMap::with_capacity(expected_entries);
    for entry in &manifest.dirs {
        insert_expected(
            &mut expected,
            &entry.rel,
            ExpectedEntry {
                kind: ExpectedKind::Directory,
                size: 0,
                mode: Some(entry.mode),
                uid: entry.uid,
                gid: entry.gid,
                sha256: None,
                link_target: None,
            },
        )?;
    }
    for entry in &manifest.files {
        parse_digest(&entry.sha256)?;
        insert_expected(
            &mut expected,
            &entry.rel,
            ExpectedEntry {
                kind: ExpectedKind::File,
                size: entry.size,
                mode: Some(entry.mode),
                uid: entry.uid,
                gid: entry.gid,
                sha256: Some(entry.sha256.as_str()),
                link_target: None,
            },
        )?;
    }
    for entry in &manifest.symlinks {
        validate_rel_path(&entry.rel)?;
        require(safe_symlink_target(&entry.rel, &entry.target))?;
        insert_expected(
            &mut expected,
            &entry.rel,
            ExpectedEntry {
                kind: ExpectedKind::Symlink,
                size: 0,
                mode: None,
                uid: entry.uid,
                gid: entry.gid,
                sha256: None,
                link_target: Some(entry.target.as_str()),
            },
        )?;
    }
    let mut socket_paths = HashSet::with_capacity(manifest.excluded_sockets.len());
    for socket in &manifest.excluded_sockets {
        validate_rel_path(&socket.rel)?;
        require(socket_paths.insert(socket.rel.as_str()))?;
        require(!expected.contains_key(&socket.rel))?;
    }

    let archive_path = dir.join(DATA_ARCHIVE);
    let (archive_size, archive_hash) = sha256_file(&archive_path)?;
    require(archive_hash == read_sidecar(dir, DATA_ARCHIVE_SHA, DATA_ARCHIVE)?)?;

    let archive_report: DataArchiveReport = read_json(dir, DATA_ARCHIVE_REPORT)?;
    require(archive_report.archive == expected_archive_path(evidence_root, DATA_ARCHIVE)?)?;
    require(archive_report.exit_code == 0 && archive_report.stderr.is_empty())?;
    require(
        !archive_report.started_at.is_empty()
            && archive_report.elapsed_s.is_finite()
            && archive_report.elapsed_s >= 0.0,
    )?;
    require(archive_report.size_bytes == archive_size)?;
    require(parse_digest(&archive_report.sha256)? == archive_hash)?;
    require(archive_report.archived_entries as usize == expected_entries)?;
    let report_sockets: HashSet<&str> = archive_report
        .excluded_sockets
        .iter()
        .map(String::as_str)
        .collect();
    require(report_sockets.len() == archive_report.excluded_sockets.len())?;
    require(report_sockets == socket_paths)?;

    verify_snapshot_archive(&archive_path, &expected)?;

    let restore: DataRestoreReport = read_json(dir, DATA_RESTORE_REPORT)?;
    require(restore.archive == expected_archive_path(evidence_root, DATA_ARCHIVE)?)?;
    require(restore.archive_sha256_matched && restore.extract_exit_code == 0)?;
    require(restore.staging_dir_cleaned && restore.restore_verified)?;
    let _ = (
        &restore.verified_at,
        &restore.extract_elapsed_s,
        &restore.extract_stderr,
    );
    require(restore.pre_summary == manifest.summary)?;
    let mut restored_summary = manifest.summary.clone();
    restored_summary.excluded_socket_count = 0;
    require(restore.restored_summary == restored_summary)?;
    require(restore.missing_dirs.is_empty())?;
    require(restore.extra_dirs.is_empty())?;
    require(restore.dir_meta_mismatches.is_empty())?;
    require(restore.missing_files.is_empty())?;
    require(restore.extra_files.is_empty())?;
    require(restore.file_mismatches.is_empty())?;
    require(restore.missing_symlinks.is_empty())?;
    require(restore.extra_symlinks.is_empty())?;
    require(restore.symlink_mismatches.is_empty())?;
    require(restore.live_drift_files.is_empty())?;
    require(restore.live_new_paths.is_empty())?;
    require(restore.live_removed_paths.is_empty())?;
    Ok(())
}

fn data_manifest_summary(manifest: &DataManifest) -> CheckResult<DataSummary> {
    let total_regular_bytes = manifest.files.iter().try_fold(0_u64, |sum, file| {
        sum.checked_add(file.size).ok_or(EvidenceError)
    })?;
    Ok(DataSummary {
        dir_count: u64::try_from(manifest.dirs.len()).map_err(|_| EvidenceError)?,
        file_count: u64::try_from(manifest.files.len()).map_err(|_| EvidenceError)?,
        total_regular_bytes,
        symlink_count: u64::try_from(manifest.symlinks.len()).map_err(|_| EvidenceError)?,
        excluded_socket_count: u64::try_from(manifest.excluded_sockets.len())
            .map_err(|_| EvidenceError)?,
        unexpected_special_count: u64::try_from(manifest.unexpected_specials.len())
            .map_err(|_| EvidenceError)?,
        error_count: u64::try_from(manifest.errors.len()).map_err(|_| EvidenceError)?,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExpectedKind {
    Directory,
    File,
    Symlink,
}

#[derive(Debug)]
struct ExpectedEntry<'a> {
    kind: ExpectedKind,
    size: u64,
    mode: Option<u32>,
    uid: u64,
    gid: u64,
    sha256: Option<&'a str>,
    link_target: Option<&'a str>,
}

fn insert_expected<'a>(
    expected: &mut HashMap<String, ExpectedEntry<'a>>,
    path: &str,
    entry: ExpectedEntry<'a>,
) -> CheckResult {
    validate_rel_path(path)?;
    require(expected.insert(path.to_owned(), entry).is_none())
}

fn validate_rel_path(path: &str) -> CheckResult {
    require(!path.is_empty() && !path.starts_with('/') && !path.contains('\\'))?;
    require(!path.contains('\0'))?;
    for component in path.split('/') {
        require(!component.is_empty() && component != "." && component != "..")?;
    }
    Ok(())
}

fn normalize_tar_path(path: &str, is_directory: bool) -> CheckResult<String> {
    let mut normalized = path.strip_prefix("./").unwrap_or(path);
    if is_directory && normalized.ends_with('/') {
        normalized = normalized.strip_suffix('/').ok_or(EvidenceError)?;
    }
    validate_rel_path(normalized)?;
    Ok(normalized.to_owned())
}

fn safe_symlink_target(link_path: &str, target: &str) -> bool {
    if validate_rel_path(link_path).is_err()
        || target.is_empty()
        || target.contains('\\')
        || target.contains('\0')
    {
        return false;
    }
    if let Some(absolute) = target.strip_prefix('/') {
        // Absolute targets are recorded as metadata only and are never opened
        // or extracted. Accept only normalized absolute paths so no `..`
        // segment could escape a later extraction root.
        return !absolute.is_empty()
            && absolute
                .split('/')
                .all(|component| !component.is_empty() && component != "." && component != "..");
    }
    let mut depth = link_path.split('/').count().saturating_sub(1);
    for component in target.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
            }
            _ => depth += 1,
        }
    }
    true
}

fn verify_snapshot_archive(
    path: &Path,
    expected: &HashMap<String, ExpectedEntry<'_>>,
) -> CheckResult {
    require(expected.len() <= MAX_TAR_ENTRIES)?;
    let file = open_regular_file(path)?;
    let decoder = MultiGzDecoder::new(file);
    let mut archive = Archive::new(decoder);
    let mut seen = HashSet::with_capacity(expected.len());
    {
        let entries = archive.entries().map_err(|_| EvidenceError)?;
        for entry_result in entries {
            let mut entry = entry_result.map_err(|_| EvidenceError)?;
            require(seen.len() < MAX_TAR_ENTRIES)?;
            let entry_type = entry.header().entry_type();
            let kind = if entry_type == EntryType::Directory {
                ExpectedKind::Directory
            } else if entry_type == EntryType::Symlink {
                ExpectedKind::Symlink
            } else if entry_type == EntryType::Regular || entry_type == EntryType::Continuous {
                ExpectedKind::File
            } else {
                return Err(EvidenceError);
            };
            let sparse = sparse_metadata(&mut entry)?;
            require(sparse.is_none() || kind == ExpectedKind::File)?;
            let raw_path = entry.path().map_err(|_| EvidenceError)?;
            let raw_path = raw_path.to_str().ok_or(EvidenceError)?;
            // GNU PAX 1.0 uses a placeholder header path; GNU.sparse.name is
            // the actual member path. Neither path is ever extracted.
            let name = normalize_tar_path(
                sparse
                    .as_ref()
                    .map_or(raw_path, |metadata| metadata.name.as_str()),
                kind == ExpectedKind::Directory,
            )?;
            let record = expected.get(&name).ok_or(EvidenceError)?;
            require(record.kind == kind && seen.insert(name.clone()))?;
            require(
                sparse
                    .as_ref()
                    .map_or(entry.size(), |metadata| metadata.size)
                    == record.size,
            )?;
            require(entry.header().uid().map_err(|_| EvidenceError)? == record.uid)?;
            require(entry.header().gid().map_err(|_| EvidenceError)? == record.gid)?;
            if let Some(mode) = record.mode {
                require(entry.header().mode().map_err(|_| EvidenceError)? == mode)?;
            }

            match kind {
                ExpectedKind::Directory => require(record.size == 0)?,
                ExpectedKind::File => {
                    let expected_hash = record.sha256.ok_or(EvidenceError)?;
                    let actual_hash = if let Some(metadata) = sparse {
                        let stored_size = entry.size();
                        sha256_sparse_reader(&mut entry, metadata.size, stored_size)?
                    } else {
                        sha256_reader(&mut entry)?
                    };
                    require(actual_hash == expected_hash)?;
                }
                ExpectedKind::Symlink => {
                    require(record.size == 0)?;
                    let link = entry
                        .link_name()
                        .map_err(|_| EvidenceError)?
                        .ok_or(EvidenceError)?;
                    let target = link.to_str().ok_or(EvidenceError)?;
                    require(safe_symlink_target(&name, target))?;
                    require(record.link_target == Some(target))?;
                }
            }
        }
    }
    require(seen.len() == expected.len())?;
    verify_tar_padding(archive.into_inner())
}

fn sha256_reader(reader: &mut impl Read) -> CheckResult<String> {
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; HASH_BUFFER_BYTES];
    loop {
        let count = reader.read(&mut buffer).map_err(|_| EvidenceError)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(hex::encode(hasher.finalize()))
}

struct SparseMetadata {
    name: String,
    size: u64,
}

fn sparse_metadata<R: Read>(entry: &mut Entry<'_, R>) -> CheckResult<Option<SparseMetadata>> {
    let mut fields = HashMap::new();
    if let Some(extensions) = entry.pax_extensions().map_err(|_| EvidenceError)? {
        for extension in extensions {
            let extension = extension.map_err(|_| EvidenceError)?;
            let key = extension.key().map_err(|_| EvidenceError)?;
            if key.starts_with("GNU.sparse.") {
                require(matches!(
                    key,
                    "GNU.sparse.major"
                        | "GNU.sparse.minor"
                        | "GNU.sparse.name"
                        | "GNU.sparse.realsize"
                ))?;
                require(
                    fields
                        .insert(
                            key.to_owned(),
                            extension.value().map_err(|_| EvidenceError)?.to_owned(),
                        )
                        .is_none(),
                )?;
            }
        }
    }
    if fields.is_empty() {
        return Ok(None);
    }
    // Older sparse formats are rejected rather than hashed as packed bytes.
    // The real Phase 6 evidence uses GNU PAX version 1.0.
    require(fields.len() == 4)?;
    require(fields.get("GNU.sparse.major").map(String::as_str) == Some("1"))?;
    require(fields.get("GNU.sparse.minor").map(String::as_str) == Some("0"))?;
    let name = fields.remove("GNU.sparse.name").ok_or(EvidenceError)?;
    validate_rel_path(&name)?;
    let size = parse_decimal(
        fields
            .get("GNU.sparse.realsize")
            .ok_or(EvidenceError)?
            .as_bytes(),
    )?;
    Ok(Some(SparseMetadata { name, size }))
}

fn parse_decimal(bytes: &[u8]) -> CheckResult<u64> {
    require(!bytes.is_empty() && bytes.len() <= 20 && bytes.iter().all(u8::is_ascii_digit))?;
    bytes.iter().try_fold(0_u64, |value, byte| {
        value
            .checked_mul(10)
            .and_then(|value| value.checked_add(u64::from(byte - b'0')))
            .ok_or(EvidenceError)
    })
}

fn sparse_number<R: Read>(reader: &mut R, consumed: &mut u64) -> CheckResult<u64> {
    let mut bytes = Vec::with_capacity(20);
    loop {
        let mut byte = [0];
        reader.read_exact(&mut byte).map_err(|_| EvidenceError)?;
        *consumed = consumed.checked_add(1).ok_or(EvidenceError)?;
        if byte[0] == b'\n' {
            return parse_decimal(&bytes);
        }
        require(bytes.len() < 20 && byte[0].is_ascii_digit())?;
        bytes.push(byte[0]);
    }
}

fn hash_zeroes(hasher: &mut Sha256, mut remaining: u64) {
    let zeroes = [0_u8; HASH_BUFFER_BYTES];
    while remaining > 0 {
        let count = remaining.min(zeroes.len() as u64) as usize;
        hasher.update(&zeroes[..count]);
        remaining -= count as u64;
    }
}

fn sha256_sparse_reader<R: Read>(
    reader: &mut R,
    logical_size: u64,
    stored_size: u64,
) -> CheckResult<String> {
    let mut consumed = 0;
    let count = sparse_number(reader, &mut consumed)?;
    require(count <= MAX_SPARSE_EXTENTS)?;
    let mut extents = Vec::with_capacity(count as usize);
    let mut logical_end = 0;
    let mut packed_size = 0_u64;
    for _ in 0..count {
        let offset = sparse_number(reader, &mut consumed)?;
        let length = sparse_number(reader, &mut consumed)?;
        require(offset >= logical_end)?;
        logical_end = offset.checked_add(length).ok_or(EvidenceError)?;
        require(logical_end <= logical_size)?;
        packed_size = packed_size.checked_add(length).ok_or(EvidenceError)?;
        extents.push((offset, length));
    }
    let padding = (512 - consumed % 512) % 512;
    for _ in 0..padding {
        let mut byte = [0];
        reader.read_exact(&mut byte).map_err(|_| EvidenceError)?;
        require(byte[0] == 0)?;
    }
    require(
        consumed
            .checked_add(padding)
            .and_then(|size| size.checked_add(packed_size))
            == Some(stored_size),
    )?;
    let mut hasher = Sha256::new();
    let mut position = 0;
    let mut buffer = [0_u8; HASH_BUFFER_BYTES];
    for (offset, length) in extents {
        hash_zeroes(&mut hasher, offset - position);
        let mut remaining = length;
        while remaining > 0 {
            let count = remaining.min(buffer.len() as u64) as usize;
            reader
                .read_exact(&mut buffer[..count])
                .map_err(|_| EvidenceError)?;
            hasher.update(&buffer[..count]);
            remaining -= count as u64;
        }
        position = offset + length;
    }
    hash_zeroes(&mut hasher, logical_size - position);
    let mut extra = [0];
    require(reader.read(&mut extra).map_err(|_| EvidenceError)? == 0)?;
    Ok(format!("{:x}", hasher.finalize()))
}

fn verify_tar_padding(mut decoder: MultiGzDecoder<File>) -> CheckResult {
    let mut total = 0_usize;
    let mut buffer = [0_u8; 8192];
    loop {
        let count = decoder.read(&mut buffer).map_err(|_| EvidenceError)?;
        if count == 0 {
            return Ok(());
        }
        total = total.checked_add(count).ok_or(EvidenceError)?;
        require(total <= MAX_TAR_PADDING_BYTES)?;
        require(buffer[..count].iter().all(|byte| *byte == 0))?;
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CasaosManifest {
    captured_at: String,
    entry_count: u64,
    file_count: u64,
    entries: Vec<CasaosManifestEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CasaosManifestEntry {
    path: String,
    rel: String,
    kind: String,
    mode: u32,
    uid: u64,
    gid: u64,
    size: u64,
    #[serde(default)]
    sha256: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CasaosRollbackReport {
    verified_at: String,
    archive: String,
    archive_size_bytes: u64,
    archive_sha256: String,
    entries_verified: u64,
    mismatches: Vec<serde_json::Value>,
    live_casaos_patched_sha256: String,
    deploy_record_proc_1331_exe_sha256: String,
    live_patched_matches_deploy_record: bool,
    live_casaos_orig_sha256: String,
    expected_orig_sha256: String,
    live_orig_matches_expected: bool,
    rehearsal_copy_sha256: String,
    rehearsal_copy_matches_orig: bool,
    rehearsal_version_output: String,
    staging_dir_cleaned: bool,
    rollback_ready: bool,
}

fn verify_casaos_bundle(
    dir: &Path,
    evidence_root: &Path,
    original_binary: &Path,
    patched_binary: &Path,
    require_trust: bool,
) -> CheckResult {
    if require_trust {
        trusted_inputs(
            dir,
            &[
                CASAOS_MANIFEST,
                CASAOS_ARCHIVE,
                CASAOS_ARCHIVE_SHA,
                CASAOS_ROLLBACK_REPORT,
            ],
        )?;
        trusted_path_file(original_binary)?;
        trusted_path_file(patched_binary)?;
    }

    let manifest: CasaosManifest = read_json(dir, CASAOS_MANIFEST)?;
    require(!manifest.captured_at.is_empty())?;
    require(manifest.entries.len() <= MAX_MANIFEST_ENTRIES)?;
    require(manifest.entry_count == manifest.entries.len() as u64)?;
    let mut file_count = 0_u64;
    let mut expected = HashMap::with_capacity(manifest.entries.len());
    for entry in &manifest.entries {
        validate_rel_path(&entry.rel)?;
        require(entry.path == format!("/{}", entry.rel))?;
        let (kind, mode, hash, size) = match entry.kind.as_str() {
            "dir" => {
                // Manifests record the filesystem directory inode st_size (e.g.
                // 4096 on ext4) and omit `sha256`, whereas tar directory headers carry 0 bytes.
                require(entry.sha256.is_none())?;
                (ExpectedKind::Directory, Some(entry.mode), None, 0)
            }
            "file" => {
                let sha256 = entry.sha256.as_deref().ok_or(EvidenceError)?;
                parse_digest(sha256)?;
                file_count = file_count.checked_add(1).ok_or(EvidenceError)?;
                (
                    ExpectedKind::File,
                    Some(entry.mode),
                    Some(sha256),
                    entry.size,
                )
            }
            _ => return Err(EvidenceError),
        };
        insert_expected(
            &mut expected,
            &entry.rel,
            ExpectedEntry {
                kind,
                size,
                mode,
                uid: entry.uid,
                gid: entry.gid,
                sha256: hash,
                link_target: None,
            },
        )?;
    }
    require(file_count == manifest.file_count)?;
    require(!expected.is_empty())?;
    require_casaos_required_paths(&expected)?;

    let archive_path = dir.join(CASAOS_ARCHIVE);
    let (archive_size, archive_hash) = sha256_file(&archive_path)?;
    require(archive_hash == read_sidecar(dir, CASAOS_ARCHIVE_SHA, CASAOS_ARCHIVE)?)?;
    verify_snapshot_archive(&archive_path, &expected)?;

    let report: CasaosRollbackReport = read_json(dir, CASAOS_ROLLBACK_REPORT)?;
    require(report.archive == expected_archive_path(evidence_root, CASAOS_ARCHIVE)?)?;
    require(report.archive_size_bytes == archive_size)?;
    require(parse_digest(&report.archive_sha256)? == archive_hash)?;
    require(report.entries_verified == manifest.entry_count)?;
    require(report.mismatches.is_empty())?;
    require(report.staging_dir_cleaned && report.rollback_ready)?;
    require(report.live_patched_matches_deploy_record)?;
    require(report.live_orig_matches_expected && report.rehearsal_copy_matches_orig)?;
    let _ = &report.verified_at;
    require(report.rehearsal_version_output.contains("v0.4.15"))?;

    let (_, original_hash) = sha256_file(original_binary)?;
    require(parse_digest(&report.expected_orig_sha256)? == original_hash)?;
    require(parse_digest(&report.live_casaos_orig_sha256)? == original_hash)?;
    require(parse_digest(&report.rehearsal_copy_sha256)? == original_hash)?;
    require(
        expected
            .get("usr/bin/casaos.v0.4.15-orig")
            .and_then(|entry| entry.sha256)
            == Some(original_hash.as_str()),
    )?;

    let (_, patched_hash) = sha256_file(patched_binary)?;
    require(parse_digest(&report.live_casaos_patched_sha256)? == patched_hash)?;
    require(parse_digest(&report.deploy_record_proc_1331_exe_sha256)? == patched_hash)?;
    require(
        expected
            .get("usr/bin/casaos")
            .and_then(|entry| entry.sha256)
            == Some(patched_hash.as_str()),
    )?;
    Ok(())
}

fn require_casaos_required_paths(expected: &HashMap<String, ExpectedEntry<'_>>) -> CheckResult {
    for (path, kind) in [
        ("usr/bin/casaos", ExpectedKind::File),
        ("usr/bin/casaos.v0.4.15-orig", ExpectedKind::File),
        ("etc/casaos", ExpectedKind::Directory),
        ("var/lib/casaos", ExpectedKind::Directory),
        ("etc/samba/smb.casa.conf", ExpectedKind::File),
        ("etc/samba/smb.conf", ExpectedKind::File),
    ] {
        require(expected.get(path).is_some_and(|entry| entry.kind == kind))?;
    }
    for unit in [
        "casaos.service",
        "casaos-app-management.service",
        "casaos-local-storage.service",
        "casaos-gateway.service",
        "casaos-message-bus.service",
        "casaos-user-service.service",
    ] {
        let path = format!("usr/lib/systemd/system/{unit}");
        require(
            expected
                .get(&path)
                .is_some_and(|entry| entry.kind == ExpectedKind::File),
        )?;
    }
    require(
        expected
            .keys()
            .any(|path| path.starts_with("usr/bin/casaos")),
    )?;
    require(expected.keys().any(|path| path.starts_with("etc/casaos/")))?;
    require(
        expected
            .keys()
            .any(|path| path.starts_with("var/lib/casaos/")),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::io::Cursor;

    #[test]
    fn symlink_targets_must_resolve_inside_archive_root() {
        assert!(safe_symlink_target("AppData/log/current", "../../target"));
        assert!(!safe_symlink_target(
            "AppData/log/current",
            "../../../outside"
        ));
        assert!(safe_symlink_target(
            "DATA/AppData/current",
            "/usr/lib/cups/daemon"
        ));
        assert!(!safe_symlink_target(
            "AppData/log/current",
            "/usr/lib/../etc/passwd"
        ));
        assert!(!safe_symlink_target("AppData/log/current", "..\\outside"));
    }

    #[test]
    fn snapshot_archive_checks_members_hashes_and_safe_links() {
        let dir = tempfile::tempdir().unwrap();
        let archive_path = dir.path().join("fixture.tar.gz");
        let file_bytes = b"fixture contents";
        let mut builder = Builder::new(GzEncoder::new(
            File::create(&archive_path).unwrap(),
            Compression::default(),
        ));
        append_fixture_directory(&mut builder, "AppData");
        append_fixture_file(&mut builder, "AppData/data.bin", file_bytes);
        append_fixture_symlink(&mut builder, "AppData/current", "data.bin");
        builder.finish().unwrap();
        builder.into_inner().unwrap().finish().unwrap();

        let mut expected = HashMap::new();
        expected.insert(
            "AppData".to_owned(),
            ExpectedEntry {
                kind: ExpectedKind::Directory,
                size: 0,
                mode: Some(0o755),
                uid: 0,
                gid: 0,
                sha256: None,
                link_target: None,
            },
        );
        expected.insert(
            "AppData/data.bin".to_owned(),
            ExpectedEntry {
                kind: ExpectedKind::File,
                size: file_bytes.len() as u64,
                mode: Some(0o644),
                uid: 0,
                gid: 0,
                sha256: Some(Box::leak(sha256_bytes(file_bytes).into_boxed_str())),
                link_target: None,
            },
        );
        expected.insert(
            "AppData/current".to_owned(),
            ExpectedEntry {
                kind: ExpectedKind::Symlink,
                size: 0,
                mode: None,
                uid: 0,
                gid: 0,
                sha256: None,
                link_target: Some("data.bin"),
            },
        );
        assert!(verify_snapshot_archive(&archive_path, &expected).is_ok());

        let bad_hash = "0".repeat(64);
        expected.get_mut("AppData/data.bin").unwrap().sha256 =
            Some(Box::leak(bad_hash.into_boxed_str()));
        assert!(verify_snapshot_archive(&archive_path, &expected).is_err());
    }

    #[test]
    fn pax_sparse_archive_hashes_logical_content_and_original_path() {
        let dir = tempfile::tempdir().unwrap();
        let archive_path = dir.path().join("sparse.tar.gz");
        let mut builder = Builder::new(GzEncoder::new(
            File::create(&archive_path).unwrap(),
            Compression::default(),
        ));
        builder
            .append_pax_extensions([
                ("GNU.sparse.major", b"1".as_slice()),
                ("GNU.sparse.minor", b"0".as_slice()),
                ("GNU.sparse.name", b"DATA/sparse.bin".as_slice()),
                ("GNU.sparse.realsize", b"16".as_slice()),
            ])
            .unwrap();
        let packed = sparse_fixture(b"3\n4\n3\n12\n3\n16\n0\n", b"abcxyz");
        append_fixture_file(&mut builder, "DATA/GNUSparseFile.1/sparse.bin", &packed);
        builder.finish().unwrap();
        builder.into_inner().unwrap().finish().unwrap();
        let mut logical = [0; 16];
        logical[4..7].copy_from_slice(b"abc");
        logical[12..15].copy_from_slice(b"xyz");
        let digest = sha256_bytes(&logical);
        let expected = HashMap::from([(
            "DATA/sparse.bin".to_owned(),
            ExpectedEntry {
                kind: ExpectedKind::File,
                size: 16,
                mode: Some(0o644),
                uid: 0,
                gid: 0,
                sha256: Some(digest.as_str()),
                link_target: None,
            },
        )]);
        assert!(verify_snapshot_archive(&archive_path, &expected).is_ok());
    }

    #[test]
    fn sparse_maps_reject_overlap_overflow_truncation_and_wrong_size() {
        for map in [
            b"2\n4\n3\n6\n3\n".as_slice(),
            b"1\n15\n2\n".as_slice(),
            b"1\n18446744073709551615\n2\n".as_slice(),
            b"100001\n".as_slice(),
            b"1\n-1\n1\n".as_slice(),
        ] {
            let packed = sparse_fixture(map, b"abcxyz");
            assert!(
                sha256_sparse_reader(&mut Cursor::new(&packed), 16, packed.len() as u64).is_err()
            );
        }
        let packed = sparse_fixture(b"1\n4\n3\n", b"ab");
        assert!(sha256_sparse_reader(&mut Cursor::new(&packed), 16, 515).is_err());
        let packed = sparse_fixture(b"1\n4\n3\n", b"abc");
        assert!(sha256_sparse_reader(&mut Cursor::new(&packed), 16, 514).is_err());
    }

    #[test]
    fn casaos_manifest_accepts_non_zero_dir_inode_size_and_rejects_dir_digest() {
        let dir = tempfile::tempdir().unwrap();
        let evidence = dir.path().join("evidence");
        fs::create_dir_all(&evidence).unwrap();
        let orig_bin = dir.path().join("casaos.v0.4.15-orig");
        let patched_bin = dir.path().join("casaos");
        let orig_bytes = b"orig-casaos-v0.4.15";
        let patched_bytes = b"patched-casaos";
        fs::write(&orig_bin, orig_bytes).unwrap();
        fs::write(&patched_bin, patched_bytes).unwrap();
        let orig_sha = sha256_bytes(orig_bytes);
        let patched_sha = sha256_bytes(patched_bytes);

        let required_files: Vec<(&str, &[u8])> = vec![
            ("usr/bin/casaos", patched_bytes),
            ("usr/bin/casaos.v0.4.15-orig", orig_bytes),
            ("etc/casaos/casaos.conf", b"[app]\n"),
            ("var/lib/casaos/db.sqlite", b"sqlite"),
            ("etc/samba/smb.casa.conf", b"[global]\n"),
            ("etc/samba/smb.conf", b"[global]\n"),
            ("usr/lib/systemd/system/casaos.service", b"[Unit]\n"),
            (
                "usr/lib/systemd/system/casaos-app-management.service",
                b"[Unit]\n",
            ),
            (
                "usr/lib/systemd/system/casaos-local-storage.service",
                b"[Unit]\n",
            ),
            ("usr/lib/systemd/system/casaos-gateway.service", b"[Unit]\n"),
            (
                "usr/lib/systemd/system/casaos-message-bus.service",
                b"[Unit]\n",
            ),
            (
                "usr/lib/systemd/system/casaos-user-service.service",
                b"[Unit]\n",
            ),
        ];
        let required_dirs = ["etc/casaos", "var/lib/casaos", "usr/lib/systemd/system"];

        let archive_path = evidence.join(CASAOS_ARCHIVE);
        let mut builder = Builder::new(GzEncoder::new(
            File::create(&archive_path).unwrap(),
            Compression::default(),
        ));
        let mut manifest_entries = Vec::new();
        for d in required_dirs {
            append_fixture_directory(&mut builder, d);
            manifest_entries.push(serde_json::json!({
                "path": format!("/{d}"),
                "rel": d,
                "kind": "dir",
                "mode": 0o755,
                "uid": 0,
                "gid": 0,
                "size": 4096
            }));
        }
        for (rel, payload) in &required_files {
            append_fixture_file(&mut builder, rel, payload);
            manifest_entries.push(serde_json::json!({
                "path": format!("/{rel}"),
                "rel": rel,
                "kind": "file",
                "mode": 0o644,
                "uid": 0,
                "gid": 0,
                "size": payload.len(),
                "sha256": sha256_bytes(payload)
            }));
        }
        builder.finish().unwrap();
        builder.into_inner().unwrap().finish().unwrap();

        let (archive_size, archive_sha) = sha256_file(&archive_path).unwrap();
        fs::write(
            evidence.join(CASAOS_ARCHIVE_SHA),
            format!("{archive_sha}  {CASAOS_ARCHIVE}\n"),
        )
        .unwrap();
        let entry_count = manifest_entries.len() as u64;
        let file_count = required_files.len() as u64;
        fs::write(
            evidence.join(CASAOS_MANIFEST),
            serde_json::to_vec(&serde_json::json!({
                "captured_at": "2026-12-06T02:18:00+07:00",
                "entry_count": entry_count,
                "file_count": file_count,
                "entries": manifest_entries,
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            evidence.join(CASAOS_ROLLBACK_REPORT),
            serde_json::to_vec(&serde_json::json!({
                "verified_at": "2026-12-06T02:18:56+07:00",
                "archive": evidence.join(CASAOS_ARCHIVE).display().to_string(),
                "archive_size_bytes": archive_size,
                "archive_sha256": archive_sha,
                "entries_verified": entry_count,
                "mismatches": [],
                "live_casaos_patched_sha256": patched_sha,
                "deploy_record_proc_1331_exe_sha256": patched_sha,
                "live_patched_matches_deploy_record": true,
                "live_casaos_orig_sha256": orig_sha,
                "expected_orig_sha256": orig_sha,
                "live_orig_matches_expected": true,
                "rehearsal_copy_sha256": orig_sha,
                "rehearsal_copy_matches_orig": true,
                "rehearsal_version_output": "v0.4.15",
                "staging_dir_cleaned": true,
                "rollback_ready": true
            }))
            .unwrap(),
        )
        .unwrap();

        assert!(verify_casaos_bundle(&evidence, &evidence, &orig_bin, &patched_bin, false).is_ok());

        // A directory entry claiming a file digest must fail.
        let mut manifest_json: serde_json::Value =
            serde_json::from_slice(&fs::read(evidence.join(CASAOS_MANIFEST)).unwrap()).unwrap();
        manifest_json["entries"][0]["sha256"] = serde_json::json!(orig_sha);
        fs::write(
            evidence.join(CASAOS_MANIFEST),
            serde_json::to_vec(&manifest_json).unwrap(),
        )
        .unwrap();
        assert!(
            verify_casaos_bundle(&evidence, &evidence, &orig_bin, &patched_bin, false).is_err()
        );
        let _ = required_files.len();
    }

    fn sparse_fixture(map: &[u8], data: &[u8]) -> Vec<u8> {
        let mut packed = map.to_vec();
        packed.resize(packed.len().div_ceil(512) * 512, 0);
        packed.extend_from_slice(data);
        packed
    }

    fn append_fixture_directory<W: io::Write>(builder: &mut Builder<W>, path: &str) {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(EntryType::Directory);
        header.set_mode(0o755);
        header.set_uid(0);
        header.set_gid(0);
        header.set_size(0);
        header.set_mtime(0);
        header.set_cksum();
        builder.append_data(&mut header, path, io::empty()).unwrap();
    }

    fn append_fixture_file<W: io::Write>(builder: &mut Builder<W>, path: &str, bytes: &[u8]) {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(EntryType::Regular);
        header.set_mode(0o644);
        header.set_uid(0);
        header.set_gid(0);
        header.set_size(bytes.len() as u64);
        header.set_mtime(0);
        header.set_cksum();
        builder
            .append_data(&mut header, path, Cursor::new(bytes))
            .unwrap();
    }

    fn append_fixture_symlink<W: io::Write>(builder: &mut Builder<W>, path: &str, target: &str) {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(EntryType::Symlink);
        header.set_mode(0o777);
        header.set_uid(0);
        header.set_gid(0);
        header.set_size(0);
        header.set_mtime(0);
        header.set_link_name(target).unwrap();
        header.set_cksum();
        builder.append_data(&mut header, path, io::empty()).unwrap();
    }
}
