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

/// One response line. `ok: false` carries a stable `code` from the API
/// contract (`identity_conflict`, `filesystem_unsupported`,
/// `mountpoint_conflict`, `device_busy`, `mount_in_use`, `not_mounted`,
/// `target_mounted`, `target_in_use`, `tool_missing`,
/// `no_partition_table`, `no_free_space`, `format_failed`,
/// `partition_failed`, `helper_error`) plus a safe human-readable message;
/// never raw helper output or host internals beyond what an administrator
/// already sees.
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
}
