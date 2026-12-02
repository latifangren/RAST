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
/// Longest a mount or unmount may take before the client gives up.
pub const RESPONSE_TIMEOUT_SECS: u64 = 60;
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

/// One response line. `ok: false` carries a stable `code` from the API
/// contract (`identity_conflict`, `filesystem_unsupported`,
/// `mountpoint_conflict`, `device_busy`, `mount_in_use`, `not_mounted`,
/// `helper_error`) plus a safe human-readable message; never raw helper
/// output or host internals beyond what an administrator already sees.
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
}

impl Response {
    pub fn ok() -> Self {
        Self {
            ok: true,
            code: None,
            message: None,
            version: None,
            mounted: None,
        }
    }

    pub fn failed(code: &str, message: String) -> Self {
        Self {
            ok: false,
            code: Some(code.to_string()),
            message: Some(message),
            version: None,
            mounted: None,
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
}
