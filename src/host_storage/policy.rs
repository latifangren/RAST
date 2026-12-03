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
#[cfg(target_os = "linux")]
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
/// the Linux kernel flags without calling the kernel.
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

// ---------------------------------------------------------------------------
// Tahap 4 — format / partition policy
// ---------------------------------------------------------------------------

/// Smallest partition a create request may ask for (1 MiB). Sizes must be
/// a whole number of MiB: sector math stays exact and the UI can offer a
/// plain MiB field.
pub const MIN_PARTITION_BYTES: u64 = 1_048_576;

/// Maximum filesystem label length, per `mkfs` man page. `btrfs` allows
/// 255; the others are short, and `vfat` truncates at 11.
pub fn max_label_len(filesystem: &str) -> Option<usize> {
    match filesystem {
        "ext4" => Some(16),
        "xfs" => Some(12),
        "btrfs" => Some(255),
        "vfat" => Some(11),
        "exfat" => Some(15),
        _ => None,
    }
}

/// Validate a `mkfs` label for `filesystem`. Empty means "no label". A
/// label is printable ASCII without `/`, without control characters and
/// without leading/trailing whitespace; the filesystem's length limit
/// applies. The label is passed as one argv element (no shell), so spaces
/// inside it are safe.
pub fn validate_format_label(filesystem: &str, label: &str) -> Result<Option<String>, String> {
    let Some(max) = max_label_len(filesystem) else {
        return Err(format!(
            "filesystem not supported for formatting: {filesystem}"
        ));
    };
    if label.is_empty() {
        return Ok(None);
    }
    if label.len() > max {
        return Err(format!(
            "label for {filesystem} is at most {max} characters, got {}",
            label.chars().count()
        ));
    }
    if label != label.trim()
        || label.bytes().any(|b| b < 0x20 || b == 0x7f || b == b'/')
        || !label.is_ascii()
    {
        return Err(
            "label must be printable ASCII without '/' and without leading or trailing whitespace"
                .into(),
        );
    }
    Ok(Some(label.to_string()))
}

/// Validate a partition-create size against the free space the helper
/// found. Must be at least [`MIN_PARTITION_BYTES`], at most `free_bytes`,
/// and a whole number of MiB.
pub fn validate_partition_size(size_bytes: u64, free_bytes: u64) -> Result<u64, String> {
    if size_bytes < MIN_PARTITION_BYTES {
        return Err(format!(
            "partition size must be at least {} MiB",
            MIN_PARTITION_BYTES / 1_048_576
        ));
    }
    if !size_bytes.is_multiple_of(MIN_PARTITION_BYTES) {
        return Err("partition size must be a whole number of MiB".into());
    }
    if size_bytes > free_bytes {
        return Err(format!(
            "partition size {size_bytes} exceeds the free space {free_bytes}"
        ));
    }
    Ok(size_bytes)
}

/// Validate a partition number as `sfdisk` prints it (1-based).
pub fn validate_partition_number(number: u32) -> Result<u32, String> {
    if (1..=128).contains(&number) {
        Ok(number)
    } else {
        Err(format!("invalid partition number: {number}"))
    }
}

/// Validate a whole-disk device path spelling: exactly `/dev/<name>`, one
/// component, no `..`, no slash inside the name. The caller still has to
/// confirm the path is a block device — this only validates the spelling,
/// so a forged string cannot smuggle `/dev/../` or a sysfs path in.
pub fn validate_device_path(path: &str) -> Result<PathBuf, String> {
    if path.is_empty() || path.bytes().any(|b| b == 0 || b.is_ascii_control()) {
        return Err("device path must not be empty or contain control bytes".into());
    }
    let parsed = Path::new(path);
    if !parsed.is_absolute() {
        return Err(format!("device path must be absolute: {path}"));
    }
    let mut components = parsed.components();
    if components.next() != Some(Component::RootDir)
        || components.next() != Some(Component::Normal(std::ffi::OsStr::new("dev")))
    {
        return Err(format!("device path must live under /dev: {path}"));
    }
    let Some(Component::Normal(name)) = components.next() else {
        return Err(format!(
            "device path must name one device under /dev: {path}"
        ));
    };
    if components.next().is_some() {
        return Err(format!("device path must be exactly /dev/<name>: {path}"));
    }
    let name = name.to_string_lossy();
    if name.is_empty()
        || name.starts_with('.')
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
    {
        return Err(format!("unsafe device name: {path}"));
    }
    Ok(PathBuf::from(path))
}

/// Free sector intervals in `[first_lba, last_lba]` not covered by any
/// partition. `partitions` is `(start_sector, size_sectors)` per
/// partition, in any order. Pure function, unit-tested — the helper uses
/// it to pick the largest gap for a create, and the server uses it to
/// preview free space.
pub fn free_gaps(partitions: &[(u64, u64)], first_lba: u64, last_lba: u64) -> Vec<(u64, u64)> {
    let mut spans: Vec<(u64, u64)> = partitions
        .iter()
        .map(|&(start, size)| (start, start.saturating_add(size)))
        .filter(|&(start, end)| end > first_lba && start <= last_lba)
        .map(|(start, end)| (start.max(first_lba), end.min(last_lba + 1)))
        .collect();
    spans.sort_unstable();
    let mut gaps = Vec::new();
    let mut cursor = first_lba;
    for (start, end) in spans {
        if start > cursor {
            gaps.push((cursor, start - cursor));
        }
        cursor = cursor.max(end);
    }
    if cursor <= last_lba {
        gaps.push((cursor, last_lba + 1 - cursor));
    }
    gaps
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

    #[cfg(target_os = "linux")]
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

    #[test]
    fn format_label_limits_follow_the_filesystem() {
        assert_eq!(validate_format_label("ext4", "").unwrap(), None);
        assert_eq!(
            validate_format_label("ext4", "data").unwrap(),
            Some("data".to_string())
        );
        assert!(validate_format_label("ext4", "12345678901234567").is_err());
        assert!(validate_format_label("xfs", "1234567890123").is_err());
        assert!(validate_format_label("vfat", "123456789012").is_err());
        assert!(validate_format_label("vfat", "DATA-01").is_ok());
        assert!(validate_format_label("ext4", "a/b").is_err());
        assert!(validate_format_label("ext4", " lead").is_err());
        assert!(validate_format_label("ntfs", "data").is_err());
    }

    #[test]
    fn partition_size_must_be_mib_aligned_and_fit() {
        assert_eq!(
            validate_partition_size(1_048_576, 2_097_152).unwrap(),
            1_048_576
        );
        assert!(validate_partition_size(0, 2_097_152).is_err());
        assert!(validate_partition_size(1_048_577, 2_097_152).is_err());
        assert!(validate_partition_size(3_145_728, 2_097_152).is_err());
    }

    #[test]
    fn device_path_must_be_one_component_under_dev() {
        assert_eq!(
            validate_device_path("/dev/sdb").unwrap(),
            PathBuf::from("/dev/sdb")
        );
        assert!(validate_device_path("/dev/sdb1").is_ok());
        for bad in [
            "",
            "sdb",
            "/dev",
            "/dev/",
            "/dev/disk/by-uuid/x",
            "/dev/../etc/passwd",
            "/sys/block/sda",
        ] {
            assert!(validate_device_path(bad).is_err(), "{bad}");
        }
        assert!(validate_partition_number(1).is_ok());
        assert!(validate_partition_number(0).is_err());
        assert!(validate_partition_number(129).is_err());
    }

    #[test]
    fn free_gaps_cover_the_complement() {
        assert_eq!(free_gaps(&[], 34, 100), vec![(34, 67)]);
        assert_eq!(
            free_gaps(&[(34, 10), (60, 10)], 34, 100),
            vec![(44, 16), (70, 31)]
        );
        // Overlapping and out-of-range spans collapse; a full disk has no gap.
        assert_eq!(free_gaps(&[(30, 80)], 34, 100), vec![]);
        assert_eq!(free_gaps(&[(34, 67)], 34, 100), vec![]);
    }
}
