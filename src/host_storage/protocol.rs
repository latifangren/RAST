//! Wire protocol between the web server and the privileged storage helper.
//!
//! Mirrors the terminal helper: one JSON request line, one JSON response
//! line, typed operations only. The helper never receives a shell command,
//! an executable path or an arbitrary mount option — only a filesystem UUID,
//! a policy-checked mountpoint and an allowlisted option set, all of which
//! it re-validates before touching the kernel.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Where the helper listens unless `RAST_STORAGE_HELPER_SOCKET` says
/// otherwise (tests and development).
pub const DEFAULT_SOCKET: &str = "/run/rast-storage/helper.sock";
/// The account allowed to connect unless `RAST_STORAGE_HELPER_PEER_USER`
/// says otherwise (the account `rast.service` runs as).
pub const DEFAULT_PEER_USER: &str = "rast";
/// Largest request or response line.
pub const MAX_LINE: usize = 64 * 1024;
/// Native source can contain two bounded files with JSON escaping (up to 6x).
pub(crate) const MAX_CASAOS_SOURCE_RESPONSE: usize =
    12 * crate::docker::compose::MAX_COMPOSE_BYTES + 4096;
pub(crate) const CASAOS_INSTALL_ROOT: &str = "/var/lib/casaos/apps";
pub(crate) const CASAOS_NATIVE_COMPOSE_FILENAME: &str = "docker-compose.yml";

pub(crate) fn valid_casaos_app_name(app: &str) -> bool {
    !app.is_empty()
        && app.len() <= 128
        && !app.starts_with('.')
        && app
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}
/// Longest a mount, unmount, format or partition change may take before
/// the client gives up. `mkfs` on a large disk can take minutes; mount and
/// unmount normally finish in milliseconds, so the bound only bites on
/// the destructive operations.
pub const RESPONSE_TIMEOUT_SECS: u64 = 300;
/// Longest a connect may take.
pub const CONNECT_TIMEOUT_SECS: u64 = 3;

/// The helper's socket (`RAST_STORAGE_HELPER_SOCKET`, for tests and
/// development).
pub fn socket_path() -> PathBuf {
    std::env::var_os("RAST_STORAGE_HELPER_SOCKET")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_SOCKET))
}

/// A request from the web server (or `rast storage status`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Request {
    /// Is the helper running? Answers `{ok, version}`.
    Status,
    /// Mount an existing filesystem by UUID at a policy mountpoint.
    MountExisting {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "filesystemUuid")]
        filesystem_uuid: String,
        #[serde(rename = "mountPoint")]
        mount_point: String,
        filesystem: String,
        #[serde(rename = "readOnly")]
        read_only: bool,
        options: Vec<String>,
    },
    /// Unmount a managed mountpoint.
    Unmount {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "filesystemUuid")]
        filesystem_uuid: String,
        #[serde(rename = "mountPoint")]
        mount_point: String,
    },
    /// Format a partition, destroying its contents. The helper re-verifies
    /// every identity field from the disk itself before running `mkfs`.
    Format {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "expected")]
        expected: PartitionIdentity,
        filesystem: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    /// Create one Linux-filesystem partition in the largest free gap of a
    /// partitioned disk. The helper re-verifies the disk identity and the
    /// free space before running `sfdisk`.
    PartitionCreate {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "expected")]
        expected: DeviceIdentity,
        #[serde(rename = "sizeBytes")]
        size_bytes: u64,
    },
    /// Delete a partition, destroying its contents. The helper re-verifies
    /// every identity field before running `sfdisk --delete`.
    PartitionDelete {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "expected")]
        expected: PartitionIdentity,
    },
    /// Inspect Samba status (`smbd`, `testparm`, `smb.conf` include mode).
    SmbStatus,
    /// Validate with `testparm -s` and atomically write `/etc/samba/smb.rast.conf`.
    SmbApplyConfig {
        #[serde(rename = "operationId")]
        operation_id: String,
        shares: Vec<SmbShareSpec>,
    },
    /// Set or create a Samba password for a non-root local user (`uid >= 1000`).
    SmbSetPassword {
        #[serde(rename = "operationId")]
        operation_id: String,
        username: String,
        password: String,
    },
    /// Disable a Samba account (`smbpasswd -d`).
    SmbDisableUser {
        #[serde(rename = "operationId")]
        operation_id: String,
        username: String,
    },
    /// Read SMART health and key attributes for a verified whole-disk block device.
    DiskSmart {
        #[serde(rename = "expected")]
        expected: DeviceIdentity,
    },
    /// Read the native Compose source of one installed CasaOS app.
    CasaosAdoptionSource { app: String },
    /// Read-only verification of root-configured recovery artifacts. No caller path.
    RecoveryEvidence,
    /// Create a streamed archive of `/DATA` under the configured RAST backup
    /// directory. The helper only accepts the exact configured directory.
    BackupData {
        #[serde(rename = "backupDir")]
        backup_dir: String,
        #[serde(rename = "archiveName")]
        archive_name: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        excludes: Vec<String>,
    },
}

/// Maximum number of `/DATA` backup exclusion patterns accepted by the helper
/// and RAST config.
pub const MAX_DATA_EXCLUDES: usize = 64;

/// Validate and normalize one `/DATA` backup exclusion rule.
///
/// Rules are relative to `/DATA` (for example `Media`, `Downloads/ISO`, or
/// `*.iso`). Leading/trailing slashes are stripped; absolute paths (`/` at the
/// start after normalization would point outside `/DATA`, so we reject leading
/// `/`), `.` / `..` traversal, backslashes, and control characters are refused.
pub fn validate_data_exclude_rule(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty /DATA backup exclusion rule".into());
    }
    if trimmed.len() > 256 {
        return Err("/DATA backup exclusion rule exceeds 256 characters".into());
    }
    if trimmed.chars().any(|c| c.is_control() || c == '\\') {
        return Err("invalid characters in /DATA backup exclusion rule".into());
    }
    if trimmed.starts_with('/') {
        return Err("/DATA backup exclusion rule must be relative (no leading '/')".into());
    }
    let normalized = trimmed.trim_end_matches('/');
    if normalized.is_empty() {
        return Err("empty /DATA backup exclusion rule".into());
    }
    for segment in normalized.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(format!(
                "invalid path segment in /DATA backup exclusion rule: {normalized}"
            ));
        }
    }
    Ok(normalized.to_string())
}

/// Validate, normalize, and deduplicate `/DATA` backup exclusion rules while
/// preserving order.
pub fn normalize_data_excludes(rules: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for raw in rules {
        let rule = validate_data_exclude_rule(raw)?;
        if !out.contains(&rule) {
            if out.len() >= MAX_DATA_EXCLUDES {
                return Err(format!(
                    "too many /DATA backup exclusion rules (max {MAX_DATA_EXCLUDES})"
                ));
            }
            out.push(rule);
        }
    }
    Ok(out)
}

/// The identity of a partition as the server observed it in the live
/// inventory. The helper re-checks every supplied field from `/sys` and
/// `blkid` at apply time; a mismatch is `identity_conflict` and nothing
/// is written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartitionIdentity {
    #[serde(rename = "devicePath")]
    pub device_path: String,
    #[serde(rename = "partitionNumber")]
    pub partition_number: u32,
    #[serde(rename = "sizeBytes")]
    pub size_bytes: u64,
    #[serde(rename = "partUuid", default, skip_serializing_if = "Option::is_none")]
    pub part_uuid: Option<String>,
    #[serde(
        rename = "filesystemUuid",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub filesystem_uuid: Option<String>,
    #[serde(
        rename = "deviceSerial",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub device_serial: Option<String>,
}

/// The identity of a whole disk, as the server observed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceIdentity {
    #[serde(rename = "devicePath")]
    pub device_path: String,
    #[serde(rename = "sizeBytes")]
    pub size_bytes: u64,
    #[serde(
        rename = "deviceSerial",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub device_serial: Option<String>,
}

/// What the helper mounted, after it verified the mount table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountedInfo {
    pub source: String,
    #[serde(rename = "mountPoint")]
    pub mount_point: String,
    pub filesystem: String,
    pub options: Vec<String>,
    #[serde(rename = "readOnly")]
    pub read_only: bool,
}

/// What the helper formatted, after it verified the new filesystem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormattedInfo {
    pub filesystem: String,
    #[serde(rename = "filesystemUuid")]
    pub filesystem_uuid: String,
    #[serde(rename = "partUuid", default, skip_serializing_if = "Option::is_none")]
    pub part_uuid: Option<String>,
}

/// What the helper created or deleted, after it re-read the partition
/// table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartitionInfo {
    #[serde(rename = "devicePath")]
    pub device_path: String,
    #[serde(rename = "partitionNumber")]
    pub partition_number: u32,
    #[serde(rename = "partUuid", default, skip_serializing_if = "Option::is_none")]
    pub part_uuid: Option<String>,
    #[serde(rename = "sizeBytes")]
    pub size_bytes: u64,
}

/// A single RAST-managed Samba share passed to the storage helper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SmbShareSpec {
    pub share_name: String,
    pub path: String,
    #[serde(default)]
    pub comment: String,
    pub read_only: bool,
    pub guest_ok: bool,
    pub browseable: bool,
    #[serde(default)]
    pub valid_users: Vec<String>,
}

/// Samba daemon and include status as observed by the privileged helper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmbStatusInfo {
    pub available: bool,
    pub service_active: bool,
    pub include_mode: String,
    pub rast_conf_exists: bool,
    pub casa_conf_exists: bool,
    pub testparm_ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub testparm_error: Option<String>,
}

/// SMART health and key counters for one whole-disk block device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmartHealthInfo {
    pub device_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    pub smart_supported: bool,
    pub smart_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub healthy: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature_c: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power_on_hours: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reallocated_sectors: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_sectors: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncorrectable_sectors: Option<u64>,
    pub raw_summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DataBackupInfo {
    pub path: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub entries: u64,
}

/// One response line. `ok: false` carries a stable `code` from the API
/// contract (`identity_conflict`, `filesystem_unsupported`,
/// `mountpoint_conflict`, `device_busy`, `mount_in_use`, `not_mounted`,
/// `target_mounted`, `target_in_use`, `tool_missing`,
/// `no_partition_table`, `no_free_space`, `format_failed`,
/// `partition_failed`, `helper_error`) plus a safe human-readable message;
/// never raw helper output or host internals beyond what an administrator
/// already sees.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct CasaosSource {
    pub compose: String,
    pub dotenv: String,
}

impl std::fmt::Debug for CasaosSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CasaosSource([redacted])")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mounted: Option<MountedInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formatted: Option<FormattedInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partition: Option<PartitionInfo>,
    #[serde(rename = "smbStatus", default, skip_serializing_if = "Option::is_none")]
    pub smb_status: Option<SmbStatusInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smart: Option<SmartHealthInfo>,
    #[serde(
        rename = "dataBackup",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub data_backup: Option<DataBackupInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_evidence: Option<super::recovery_evidence::RecoveryEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) casaos_source: Option<CasaosSource>,
}

impl Response {
    pub fn ok() -> Self {
        Self {
            ok: true,
            code: None,
            message: None,
            version: None,
            mounted: None,
            formatted: None,
            partition: None,
            smb_status: None,
            smart: None,
            data_backup: None,
            recovery_evidence: None,
            casaos_source: None,
        }
    }

    pub fn failed(code: &str, message: String) -> Self {
        Self {
            ok: false,
            code: Some(code.to_string()),
            message: Some(message),
            version: None,
            mounted: None,
            formatted: None,
            partition: None,
            smb_status: None,
            smart: None,
            data_backup: None,
            recovery_evidence: None,
            casaos_source: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip_as_one_json_line() {
        let request = Request::MountExisting {
            operation_id: "op-1".into(),
            filesystem_uuid: "a1b2c3d4-e5f6-4789-abcd-ef0123456789".into(),
            mount_point: "/mnt/data".into(),
            filesystem: "ext4".into(),
            read_only: true,
            options: vec!["noatime".into()],
        };
        let line = serde_json::to_string(&request).unwrap();
        assert!(!line.contains('\n'));
        assert_eq!(serde_json::from_str::<Request>(&line).unwrap(), request);
        assert!(serde_json::from_str::<Request>(
            r#"{"op":"mount-existing","operationId":"x","filesystemUuid":"u","mountPoint":"/mnt/a","filesystem":"ext4","readOnly":false,"options":[],"shell":"id"}"#
        )
        .is_err());
    }

    #[test]
    fn destructive_requests_round_trip_as_one_json_line() {
        let format = Request::Format {
            operation_id: "op-2".into(),
            expected: PartitionIdentity {
                device_path: "/dev/sdb".into(),
                partition_number: 1,
                size_bytes: 1_073_741_824,
                part_uuid: Some("11111111-2222-3333-4444-555555555555".into()),
                filesystem_uuid: None,
                device_serial: Some("WD-1234".into()),
            },
            filesystem: "ext4".into(),
            label: Some("data".into()),
        };
        let line = serde_json::to_string(&format).unwrap();
        assert!(!line.contains('\n'));
        assert_eq!(serde_json::from_str::<Request>(&line).unwrap(), format);
        let create = Request::PartitionCreate {
            operation_id: "op-3".into(),
            expected: DeviceIdentity {
                device_path: "/dev/sdb".into(),
                size_bytes: 500_107_862_016,
                device_serial: None,
            },
            size_bytes: 10_737_418_240,
        };
        let line = serde_json::to_string(&create).unwrap();
        assert_eq!(serde_json::from_str::<Request>(&line).unwrap(), create);
        // An unknown op is refused, so the helper can never be steered into
        // running an arbitrary command.
        assert!(serde_json::from_str::<Request>(
            r#"{"op":"shell","operationId":"x","command":"id"}"#
        )
        .is_err());
    }

    #[test]
    fn smb_and_smart_requests_round_trip_and_reject_unknown_fields() {
        let apply = Request::SmbApplyConfig {
            operation_id: "smb-1".into(),
            shares: vec![SmbShareSpec {
                share_name: "Media".into(),
                path: "/DATA/Media".into(),
                comment: "Movies".into(),
                read_only: true,
                guest_ok: false,
                browseable: true,
                valid_users: vec!["ubuntu".into()],
            }],
        };
        let line = serde_json::to_string(&apply).unwrap();
        assert_eq!(serde_json::from_str::<Request>(&line).unwrap(), apply);

        let smart = Request::DiskSmart {
            expected: DeviceIdentity {
                device_path: "/dev/sda".into(),
                size_bytes: 1_000_000,
                device_serial: None,
            },
        };
        let smart_line = serde_json::to_string(&smart).unwrap();
        assert_eq!(serde_json::from_str::<Request>(&smart_line).unwrap(), smart);

        assert!(serde_json::from_str::<Request>(
            r#"{"op":"smb-apply-config","operationId":"x","shares":[],"extra":true}"#
        )
        .is_err());
        assert!(serde_json::from_str::<Request>(
            r#"{"op":"smb-apply-config","operationId":"x","shares":[{"shareName":"a","path":"/DATA/a","readOnly":true,"guestOk":false,"browseable":true,"extra":1}]}"#
        )
        .is_err());
    }
}
