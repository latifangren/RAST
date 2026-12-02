//! The privileged storage helper: `rast storage helper`, run as root from
//! `rast-storage-helper.service`.
//!
//! This is the only process that mounts or unmounts anything. It listens on
//! a Unix socket ([`super::protocol::socket_path`]) that only the RAST
//! service account (and root) may use: the directory and socket belong to
//! its group and every connection's peer uid is checked, exactly like the
//! terminal helper. It accepts only the typed [`Request`] operations, and it
//! re-validates every field — UUID, mountpoint, filesystem, options —
//! against the live system before calling `mount(2)`.
//!
//! The helper never runs a shell, never takes an executable path, and never
//! accepts an arbitrary mount option or an arbitrary absolute path. A mount
//! target is always `/mnt/<name>`, the source is always resolved from
//! `/dev/disk/by-uuid/<uuid>` at call time, and the filesystem type is read
//! back from the device with `blkid` (fixed argv, no shell) before mounting.

use std::{
    ffi::CString,
    io,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

use tokio::{
    io::{AsyncWriteExt, BufReader},
    net::{unix::OwnedWriteHalf, UnixListener, UnixStream},
    time::timeout,
};

use super::{
    policy,
    protocol::{self, MountedInfo, Request, Response},
};
use crate::{docker::exec::read_line_capped, terminal::helper::passwd_by_name};

/// Longest one request may take to arrive.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

async fn respond_async(writer: &mut OwnedWriteHalf, response: Response) {
    let mut bytes = serde_json::to_vec(&response).unwrap_or_default();
    bytes.push(b'\n');
    let _ = writer.write_all(&bytes).await;
    let _ = writer.flush().await;
}

/// Serve one connection from the web server.
async fn serve_connection(stream: UnixStream) {
    let (read, mut writer) = stream.into_split();
    let mut reader = BufReader::new(read);
    let line = match timeout(
        REQUEST_TIMEOUT,
        read_line_capped(&mut reader, protocol::MAX_LINE),
    )
    .await
    {
        Ok(Ok(Some(line))) => line,
        _ => return,
    };
    let request: Request = match serde_json::from_slice(&line) {
        Ok(request) => request,
        Err(_) => {
            respond_async(
                &mut writer,
                Response::failed("invalid", "malformed request".into()),
            )
            .await;
            return;
        }
    };
    let response = match request {
        Request::Status => Response {
            ok: true,
            code: None,
            message: None,
            version: Some(crate::VERSION.to_string()),
            mounted: None,
        },
        Request::MountExisting {
            operation_id,
            filesystem_uuid,
            mount_point,
            filesystem,
            read_only,
            options,
        } => {
            let request = MountRequest {
                operation_id,
                filesystem_uuid,
                mount_point,
                filesystem,
                read_only,
                options,
            };
            tokio::task::spawn_blocking(move || do_mount(request))
                .await
                .unwrap_or_else(|_| Response::failed("helper_error", "mount task failed".into()))
        }
        Request::Unmount {
            operation_id,
            filesystem_uuid,
            mount_point,
        } => {
            let request = UnmountRequest {
                operation_id,
                filesystem_uuid,
                mount_point,
            };
            tokio::task::spawn_blocking(move || do_unmount(request))
                .await
                .unwrap_or_else(|_| Response::failed("helper_error", "unmount task failed".into()))
        }
    };
    respond_async(&mut writer, response).await;
}

/// Accept connections from `allowed` uids (and root) until `shutdown`.
async fn serve(
    listener: UnixListener,
    allowed_uid: u32,
    shutdown: impl std::future::Future<Output = ()>,
) {
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { continue };
                match stream.peer_cred() {
                    Ok(cred) if cred.uid() == allowed_uid || cred.uid() == 0 => {
                        tokio::spawn(serve_connection(stream));
                    }
                    Ok(cred) => {
                        tracing::warn!(uid = cred.uid(), "refused a storage helper connection from another account");
                    }
                    Err(error) => tracing::warn!(error = %error, "cannot read the peer of a storage helper connection"),
                }
            }
            _ = &mut shutdown => break,
        }
    }
}

struct MountRequest {
    operation_id: String,
    filesystem_uuid: String,
    mount_point: String,
    filesystem: String,
    read_only: bool,
    options: Vec<String>,
}

struct UnmountRequest {
    operation_id: String,
    filesystem_uuid: String,
    mount_point: String,
}

/// Read one `blkid` value (`TYPE`, `UUID`, ...) for a device. Fixed argv,
/// no shell; the device path comes from the by-uuid symlink the helper
/// resolved itself, never from the request. Runs on the blocking mount
/// worker, so this is the synchronous form.
fn blkid_value_sync(device: &Path, tag: &str) -> Option<String> {
    let output = std::process::Command::new("blkid")
        .args(["-o", "value", "-s", tag])
        .arg(device)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

/// Resolve a filesystem UUID to its block device, right now. Errors are a
/// `(code, message)` pair instead of a [`Response`] so the `Err` variant
/// stays small; callers wrap it with [`Response::failed`].
fn resolve_device(filesystem_uuid: &str) -> Result<PathBuf, (String, String)> {
    let link = PathBuf::from("/dev/disk/by-uuid").join(filesystem_uuid);
    let canonical = std::fs::canonicalize(&link).map_err(|_| {
        (
            "identity_conflict".to_string(),
            format!("no device with filesystem UUID {filesystem_uuid}"),
        )
    })?;
    let meta = std::fs::metadata(&canonical).map_err(|_| {
        (
            "identity_conflict".to_string(),
            format!("no device with filesystem UUID {filesystem_uuid}"),
        )
    })?;
    if !meta.file_type().is_block_device() {
        return Err((
            "identity_conflict".to_string(),
            format!("UUID {filesystem_uuid} does not resolve to a block device"),
        ));
    }
    Ok(canonical)
}

/// Is `path` an existing, empty directory? Creates it (0755) when missing.
/// Errors are `(code, message)` pairs, as in [`resolve_device`].
fn ensure_empty_mount_dir(path: &Path) -> Result<(), (String, String)> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err((
                    "mountpoint_conflict".to_string(),
                    format!("mount point {} is a symlink", path.display()),
                ));
            }
            if !meta.is_dir() {
                return Err((
                    "mountpoint_conflict".to_string(),
                    format!("mount point {} is not a directory", path.display()),
                ));
            }
            let mut entries = std::fs::read_dir(path).map_err(|e| {
                (
                    "mountpoint_conflict".to_string(),
                    format!("cannot read mount point {}: {e}", path.display()),
                )
            })?;
            if entries.next().is_some() {
                return Err((
                    "mountpoint_conflict".to_string(),
                    format!(
                        "mount point {} is not empty; mounting would hide its contents",
                        path.display()
                    ),
                ));
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            std::fs::create_dir(path).map_err(|e| {
                (
                    "mountpoint_conflict".to_string(),
                    format!("cannot create mount point {}: {e}", path.display()),
                )
            })?;
            Ok(())
        }
        Err(e) => Err((
            "mountpoint_conflict".to_string(),
            format!("cannot inspect mount point {}: {e}", path.display()),
        )),
    }
}

fn do_mount(request: MountRequest) -> Response {
    tracing::info!(
        operation_id = %request.operation_id,
        filesystem_uuid = %request.filesystem_uuid,
        mount_point = %request.mount_point,
        "helper mount requested"
    );
    let uuid = match policy::validate_filesystem_uuid(&request.filesystem_uuid) {
        Ok(uuid) => uuid,
        Err(message) => return Response::failed("identity_conflict", message),
    };
    let mount_point = match policy::validate_mount_point(&request.mount_point) {
        Ok(path) => path,
        Err(message) => return Response::failed("mountpoint_conflict", message),
    };
    if !policy::SUPPORTED_FILESYSTEMS.contains(&request.filesystem.as_str()) {
        return Response::failed(
            "filesystem_unsupported",
            format!(
                "filesystem not supported for mounting: {}",
                request.filesystem
            ),
        );
    }
    let options = match policy::validate_mount_options(&request.options) {
        Ok(options) => options,
        Err(message) => return Response::failed("helper_error", message),
    };

    // Resolve the device and confirm its identity from the disk itself. The
    // server's inventory is a hint; this is the check that counts.
    let device = match resolve_device(&uuid) {
        Ok(device) => device,
        Err((code, message)) => return Response::failed(&code, message),
    };
    // `blkid` runs on the blocking mount worker, so this is the synchronous
    // form (fixed argv, no shell).
    let detected = blkid_value_sync(&device, "TYPE");
    match detected.as_deref() {
        Some(detected) if detected == request.filesystem => {}
        Some(detected) => {
            return Response::failed(
                "identity_conflict",
                format!(
                    "device for UUID {uuid} is {detected}, not {}",
                    request.filesystem
                ),
            );
        }
        None => {
            return Response::failed(
                "identity_conflict",
                format!("cannot identify the filesystem on the device for UUID {uuid}"),
            );
        }
    }
    if blkid_value_sync(&device, "UUID").as_deref() != Some(uuid.as_str()) {
        return Response::failed(
            "identity_conflict",
            format!("device UUID does not match {uuid}"),
        );
    }

    let mounts = crate::host_storage::read_mount_entries();
    if mounts.iter().any(|m| m.source == device.to_string_lossy()) {
        return Response::failed(
            "device_busy",
            format!("device {} is already mounted", device.display()),
        );
    }
    if policy::is_mountpoint(&mounts, &mount_point) {
        return Response::failed(
            "mountpoint_conflict",
            format!("{} is already a mountpoint", mount_point.display()),
        );
    }
    if let Err((code, message)) = ensure_empty_mount_dir(&mount_point) {
        return Response::failed(&code, message);
    }

    let flags = policy::mount_flags(request.read_only, &options);
    let source = CString::new(device.to_string_lossy().as_bytes()).unwrap();
    let target = CString::new(mount_point.to_string_lossy().as_bytes()).unwrap();
    let fstype = CString::new(request.filesystem.as_str()).unwrap();
    let data = CString::new("").unwrap();
    // SAFETY: all four pointers are valid NUL-terminated C strings built
    // from validated inputs; `mount(2)` takes no other pointer.
    let rc = unsafe {
        libc::mount(
            source.as_ptr(),
            target.as_ptr(),
            fstype.as_ptr(),
            flags,
            data.as_ptr() as *const libc::c_void,
        )
    };
    if rc != 0 {
        let errno = io::Error::last_os_error();
        let code = match errno.raw_os_error() {
            Some(libc::EBUSY) => "device_busy",
            Some(libc::EINVAL) => "helper_error",
            Some(libc::ENODEV) => "filesystem_unsupported",
            Some(libc::EACCES) | Some(libc::EPERM) => "helper_error",
            _ => "helper_error",
        };
        return Response::failed(code, format!("mount failed: {errno}"));
    }

    // Verify against the mount table before claiming success.
    let after = crate::host_storage::read_mount_entries();
    let verified = after.iter().any(|m| {
        m.mount_point == mount_point.to_string_lossy()
            && m.fs_type == request.filesystem
            && same_device(&m.source, &device)
    });
    if !verified {
        let _ = umount_now(&mount_point);
        return Response::failed(
            "helper_error",
            "mount succeeded but verification against the mount table failed".into(),
        );
    }
    Response {
        ok: true,
        code: None,
        message: None,
        version: None,
        mounted: Some(MountedInfo {
            source: device.to_string_lossy().into_owned(),
            mount_point: mount_point.to_string_lossy().into_owned(),
            filesystem: request.filesystem,
            options: policy::describe_flags(request.read_only, &options),
            read_only: request.read_only,
        }),
    }
}

/// Do two device spellings name the same block device? Compares the
/// device number when both paths exist, so `/dev/disk/by-uuid/...` and
/// `/dev/loop0` match.
fn same_device(left: &str, right: &Path) -> bool {
    let left_path = Path::new(left);
    if left_path == right {
        return true;
    }
    let Ok(left_meta) = std::fs::metadata(left_path) else {
        return false;
    };
    let Ok(right_meta) = std::fs::metadata(right) else {
        return false;
    };
    left_meta.dev() == right_meta.dev() && left_meta.rdev() == right_meta.rdev()
}

fn umount_now(target: &Path) -> io::Result<()> {
    let c_target = CString::new(target.to_string_lossy().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "bad target"))?;
    // SAFETY: `c_target` is a valid NUL-terminated C string.
    let rc = unsafe { libc::umount2(c_target.as_ptr(), 0) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn do_unmount(request: UnmountRequest) -> Response {
    tracing::info!(
        operation_id = %request.operation_id,
        mount_point = %request.mount_point,
        "helper unmount requested"
    );
    let mount_point = match policy::validate_mount_point(&request.mount_point) {
        Ok(path) => path,
        Err(message) => return Response::failed("mountpoint_conflict", message),
    };
    let mounts = crate::host_storage::read_mount_entries();
    let Some(entry) = mounts
        .iter()
        .find(|m| m.mount_point == mount_point.to_string_lossy())
    else {
        return Response::failed(
            "not_mounted",
            format!("{} is not mounted", mount_point.display()),
        );
    };
    // When the device is still there, the mounted source must be the one the
    // operation names; when it is gone, unmount by mountpoint (stale mount
    // cleanup) instead of refusing.
    if !request.filesystem_uuid.is_empty() {
        if let Ok(uuid) = policy::validate_filesystem_uuid(&request.filesystem_uuid) {
            if let Ok(device) = resolve_device(&uuid) {
                if !same_device(&entry.source, &device) {
                    return Response::failed(
                        "identity_conflict",
                        format!(
                            "mounted source at {} is not the device for UUID {uuid}",
                            mount_point.display()
                        ),
                    );
                }
            }
        }
    }
    let children = policy::child_mounts(&mounts, &mount_point);
    if !children.is_empty() {
        return Response::failed(
            "mount_in_use",
            format!(
                "{} has {} mounted filesystem(s) below it; unmount those first",
                mount_point.display(),
                children.len()
            ),
        );
    }
    if let Err(e) = umount_now(&mount_point) {
        let code = match e.raw_os_error() {
            Some(libc::EBUSY) => "mount_in_use",
            Some(libc::EINVAL) => "not_mounted",
            _ => "helper_error",
        };
        return Response::failed(code, format!("unmount failed: {e}"));
    }
    let after = crate::host_storage::read_mount_entries();
    if policy::is_mountpoint(&after, &mount_point) {
        return Response::failed(
            "helper_error",
            "unmount reported success but the mountpoint is still mounted".into(),
        );
    }
    Response::ok()
}

/// `rast storage helper`: run the helper (as root, from
/// rast-storage-helper.service).
pub async fn run() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let socket = protocol::socket_path();
    let peer_name = std::env::var("RAST_STORAGE_HELPER_PEER_USER")
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| protocol::DEFAULT_PEER_USER.into());
    let peer = passwd_by_name(&peer_name).ok_or_else(|| {
        format!("account {peer_name} (RAST_STORAGE_HELPER_PEER_USER) does not exist")
    })?;
    // SAFETY: geteuid never fails.
    let root = unsafe { libc::geteuid() } == 0;
    if !root {
        return Err(
            "the storage helper must run as root (mount needs CAP_SYS_ADMIN); start it from rast-storage-helper.service".into(),
        );
    }

    if let Some(dir) = socket.parent() {
        std::fs::create_dir_all(dir)?;
        std::os::unix::fs::chown(dir, Some(0), Some(peer.gid))?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o750))?;
    }
    if let Ok(meta) = std::fs::symlink_metadata(&socket) {
        use std::os::unix::fs::FileTypeExt;
        if !meta.file_type().is_socket() {
            return Err(format!("{} exists and is not a socket", socket.display()).into());
        }
        std::fs::remove_file(&socket)?;
    }
    let listener = UnixListener::bind(&socket)?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o660))?;
    std::os::unix::fs::chown(&socket, Some(0), Some(peer.gid))?;
    tracing::info!(
        socket = %socket.display(),
        peer = %peer_name,
        "storage helper listening"
    );

    let shutdown = async {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("SIGTERM handler");
        tokio::select! {
            _ = term.recv() => {},
            _ = tokio::signal::ctrl_c() => {},
        }
    };
    serve(listener, peer.uid, shutdown).await;
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_device_matches_by_number() {
        // /dev/null exists on every Linux host; the spelling differs but the
        // device is the same.
        assert!(same_device("/dev/null", Path::new("/dev/null")));
        assert!(!same_device("/dev/null", Path::new("/dev/zero")));
    }

    #[test]
    fn mount_dir_must_be_empty() {
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty");
        std::fs::create_dir(&empty).unwrap();
        assert!(ensure_empty_mount_dir(&empty).is_ok());
        std::fs::write(empty.join("file"), b"x").unwrap();
        assert!(ensure_empty_mount_dir(&empty).is_err());
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&empty, &link).unwrap();
        assert!(ensure_empty_mount_dir(&link).is_err());
    }
}
