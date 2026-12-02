//! Mount policy for Tahap 3: what the server and the privileged helper both
//! enforce before any mount or unmount happens.
//!
//! The rules are deliberately narrow. A managed mountpoint is always
//! `/mnt/<name>` with a single safe component, and only an allowlisted set of
//! filesystems and mount options is accepted. Both the server preflight and
//! the helper re-check these rules, so a bug or a forged request on one side
//! cannot widen them on the other.

use std::path::{Component, Path, PathBuf};

/// Filesystems the helper will mount (proposal §14.2: ext4 first, plus the
/// filesystems the target distro actually ships). Anything else is refused
/// with `filesystem_unsupported`, never probed.
pub const SUPPORTED_FILESYSTEMS: &[&str] = &["ext4", "xfs", "btrfs", "vfat", "exfat"];

/// Extra mount options a request may ask for. `ro`/`rw` is a separate
/// boolean, and `noexec`/`nosuid`/`nodev` are always applied by the helper.
/// Anything else (suid, exec, dev, arbitrary `data=...`) is refused.
pub const ALLOWED_MOUNT_OPTIONS: &[&str] = &["noatime", "relatime"];

/// The parent every managed mountpoint must live under.
pub const MOUNT_ROOT: &str = "/mnt";

/// A filesystem UUID: 8-4-4-4-12 lowercase hex, as `blkid` prints it.
pub fn validate_filesystem_uuid(uuid: &str) -> Result<String, String> {
    let uuid = uuid.trim().to_ascii_lowercase();
    let parts: Vec<&str> = uuid.split('-').collect();
    let lens = [8, 4, 4, 4, 12];
    if parts.len() != 5
        || parts
            .iter()
            .zip(lens)
            .any(|(part, len)| part.len() != len || !part.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(format!("invalid filesystem UUID: {uuid}"));
    }
    Ok(uuid)
}

/// One safe path component: no separators, no `.`/`..`, no leading dot, no
/// control characters. Used for mountpoint names and for nothing else.
pub fn valid_name_component(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

/// Validate a managed mountpoint: exactly `/mnt/<name>`, no symlinks in the
/// spelling, no trailing slash, no `..`. The caller still has to check the
/// directory itself (exists, empty, not already a mountpoint) — this only
/// validates the spelling.
pub fn validate_mount_point(mount_point: &str) -> Result<PathBuf, String> {
    if mount_point.is_empty() || mount_point.bytes().any(|b| b == 0 || b.is_ascii_control()) {
        return Err("mount point must not be empty or contain control bytes".into());
    }
    let path = Path::new(mount_point);
    if !path.is_absolute() {
        return Err(format!("mount point must be absolute: {mount_point}"));
    }
    let mut components = path.components();
    if components.next() != Some(Component::RootDir)
        || components.next() != Some(Component::Normal(std::ffi::OsStr::new("mnt")))
    {
        return Err(format!("mount point must live under /mnt: {mount_point}"));
    }
    let Some(Component::Normal(name)) = components.next() else {
        return Err(format!(
            "mount point must name one directory under /mnt: {mount_point}"
        ));
    };
    if components.next().is_some() {
        return Err(format!(
            "mount point must be exactly /mnt/<name>: {mount_point}"
        ));
    }
    let name = name.to_string_lossy();
    if !valid_name_component(&name) {
        return Err(format!("unsafe mount point name: {mount_point}"));
    }
    Ok(PathBuf::from(mount_point))
}

/// Validate the extra mount options of a request against the allowlist.
pub fn validate_mount_options(options: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::with_capacity(options.len());
    for option in options {
        let option = option.trim();
        if !ALLOWED_MOUNT_OPTIONS.contains(&option) {
            return Err(format!("mount option not allowed: {option}"));
        }
        if !out.contains(&option.to_string()) {
            out.push(option.to_string());
        }
    }
    Ok(out)
}

/// `mount(2)` flags for a request. `noexec`, `nosuid` and `nodev` are always
/// set; `read_only` adds `MS_RDONLY`; validated options add `MS_NOATIME` /
/// `MS_RELATIME`.
pub fn mount_flags(read_only: bool, options: &[String]) -> libc::c_ulong {
    let mut flags: libc::c_ulong =
        (libc::MS_NOEXEC | libc::MS_NOSUID | libc::MS_NODEV) as libc::c_ulong;
    if read_only {
        flags |= libc::MS_RDONLY as libc::c_ulong;
    }
    for option in options {
        match option.as_str() {
            "noatime" => flags |= libc::MS_NOATIME as libc::c_ulong,
            "relatime" => flags |= libc::MS_RELATIME as libc::c_ulong,
            _ => {}
        }
    }
    flags
}

/// Human-readable flags for the API preview and the audit trail. Mirrors
/// [`mount_flags`] without calling the kernel.
pub fn describe_flags(read_only: bool, options: &[String]) -> Vec<String> {
    let mut out = vec![
        "noexec".to_string(),
        "nosuid".to_string(),
        "nodev".to_string(),
    ];
    if read_only {
        out.insert(0, "ro".to_string());
    } else {
        out.insert(0, "rw".to_string());
    }
    out.extend(options.iter().cloned());
    out
}

/// Is `path` itself a mountpoint in `mounts` (kernel mount table rows)?
pub fn is_mountpoint(mounts: &[crate::host_storage::MountEntry], path: &Path) -> bool {
    let path = path.to_string_lossy();
    mounts.iter().any(|m| m.mount_point == path)
}

/// Child mounts below `path` (deeper mountpoints), for the unmount consumer
/// check. The mountpoint itself is not a child.
pub fn child_mounts<'a>(
    mounts: &'a [crate::host_storage::MountEntry],
    path: &Path,
) -> Vec<&'a crate::host_storage::MountEntry> {
    let prefix = format!("{}/", path.to_string_lossy());
    mounts
        .iter()
        .filter(|m| m.mount_point.starts_with(&prefix))
        .collect()
}

/// Is any of RAST's own directories at or below `path`? Mounting over or
/// unmounting under a directory that holds RAST data is refused.
pub fn covers_rast_dir(path: &Path, data_dir: &Path, storage_dir: &Path) -> bool {
    path == data_dir
        || path == storage_dir
        || data_dir.starts_with(path)
        || storage_dir.starts_with(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid_validation_accepts_blkid_shape() {
        assert_eq!(
            validate_filesystem_uuid("A1B2C3D4-E5F6-4789-ABCD-EF0123456789").unwrap(),
            "a1b2c3d4-e5f6-4789-abcd-ef0123456789"
        );
        assert!(validate_filesystem_uuid("not-a-uuid").is_err());
        assert!(validate_filesystem_uuid("a1b2c3d4e5f64789abcdef0123456789").is_err());
        assert!(validate_filesystem_uuid("zzzzzzzz-e5f6-4789-abcd-ef0123456789").is_err());
    }

    #[test]
    fn mount_point_must_be_one_level_under_mnt() {
        assert_eq!(
            validate_mount_point("/mnt/hdd2_HDD-1").unwrap(),
            PathBuf::from("/mnt/hdd2_HDD-1")
        );
        for bad in [
            "",
            "mnt/data",
            "/mnt",
            "/mnt/",
            "/mnt/a/b",
            "/mnt/../etc",
            "/mnt/.hidden",
            "/etc/rast",
            "/srv/rast",
            "/mnt/data\x01",
            "/mnt/data with space",
        ] {
            assert!(validate_mount_point(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn mount_options_allowlist() {
        assert_eq!(
            validate_mount_options(&["noatime".to_string(), "noatime".to_string()]).unwrap(),
            vec!["noatime".to_string()]
        );
        for bad in ["suid", "exec", "dev", "data=ordered", "bind", ""] {
            assert!(validate_mount_options(&[bad.to_string()]).is_err(), "{bad}");
        }
    }

    #[test]
    fn flags_are_data_safe_by_default() {
        let flags = mount_flags(true, &[]);
        assert_ne!(flags & libc::MS_RDONLY as libc::c_ulong, 0);
        assert_ne!(flags & libc::MS_NOEXEC as libc::c_ulong, 0);
        assert_ne!(flags & libc::MS_NOSUID as libc::c_ulong, 0);
        assert_ne!(flags & libc::MS_NODEV as libc::c_ulong, 0);
        let flags = mount_flags(false, &["noatime".to_string()]);
        assert_eq!(flags & libc::MS_RDONLY as libc::c_ulong, 0);
        assert_ne!(flags & libc::MS_NOATIME as libc::c_ulong, 0);
    }
}
