//! Client for the privileged storage helper: one JSON request line over the
//! helper's Unix socket, one JSON response line back.
//!
//! The client validates nothing the server has not already checked — it is
//! the transport, not the policy — but it does map transport failures to
//! safe errors (`helper_unavailable` / `helper_timeout`) so a down helper
//! reads as a 503, never as a hung request or a mount that never happened.

use std::{path::PathBuf, time::Duration};

use serde_json::json;
use tokio::{
    io::{AsyncWriteExt, BufReader},
    net::UnixStream,
};

use super::protocol::{self, MountedInfo, Request, Response};
use crate::docker::exec::read_line_capped;

/// What went wrong talking to the helper.
#[derive(Debug)]
pub enum HelperError {
    /// No helper is listening (or the socket path is missing).
    Unavailable(String),
    /// The helper did not answer in time.
    Timeout,
    /// The helper answered, but not in the protocol.
    Protocol(String),
    /// The helper refused the operation; `code` is the stable contract code.
    Failed { code: String, message: String },
}

impl HelperError {
    /// Safe message for the API and the operation journal.
    pub fn message(&self) -> String {
        match self {
            Self::Unavailable(message) => message.clone(),
            Self::Timeout => "storage helper did not answer in time".into(),
            Self::Protocol(message) => {
                format!("storage helper gave an invalid response: {message}")
            }
            Self::Failed { message, .. } => message.clone(),
        }
    }

    /// Stable code for the API and the operation journal.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unavailable(_) => "helper_unavailable",
            Self::Timeout => "helper_timeout",
            Self::Protocol(_) => "helper_error",
            Self::Failed { code, .. } => match code.as_str() {
                "identity_conflict" => "identity_conflict",
                "filesystem_unsupported" => "filesystem_unsupported",
                "mountpoint_conflict" => "mountpoint_conflict",
                "device_busy" => "device_busy",
                "mount_in_use" => "mount_in_use",
                "not_mounted" => "not_mounted",
                _ => "helper_error",
            },
        }
    }
}

impl std::fmt::Display for HelperError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for HelperError {}

/// One-shot client; cheap to build per operation.
#[derive(Debug, Clone)]
pub struct StorageHelperClient {
    socket: PathBuf,
}

impl Default for StorageHelperClient {
    fn default() -> Self {
        Self::new(protocol::socket_path())
    }
}

impl StorageHelperClient {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
        }
    }

    pub fn socket(&self) -> &PathBuf {
        &self.socket
    }

    /// `true` when the helper answers `Status`; `false` for any transport
    /// failure. The API uses this for the helper indicator, never for
    /// authorization.
    pub async fn available(&self) -> bool {
        self.status().await.is_ok()
    }

    pub async fn status(&self) -> Result<serde_json::Value, HelperError> {
        let response = self.roundtrip(Request::Status).await?;
        Ok(json!({
            "available": response.ok,
            "version": response.version,
        }))
    }

    pub async fn mount_existing(
        &self,
        operation_id: &str,
        filesystem_uuid: &str,
        mount_point: &str,
        filesystem: &str,
        read_only: bool,
        options: &[String],
    ) -> Result<MountedInfo, HelperError> {
        let response = self
            .roundtrip(Request::MountExisting {
                operation_id: operation_id.to_string(),
                filesystem_uuid: filesystem_uuid.to_string(),
                mount_point: mount_point.to_string(),
                filesystem: filesystem.to_string(),
                read_only,
                options: options.to_vec(),
            })
            .await?;
        response.mounted.ok_or_else(|| {
            HelperError::Protocol("helper accepted the mount but reported nothing mounted".into())
        })
    }

    pub async fn unmount(
        &self,
        operation_id: &str,
        filesystem_uuid: &str,
        mount_point: &str,
    ) -> Result<(), HelperError> {
        self.roundtrip(Request::Unmount {
            operation_id: operation_id.to_string(),
            filesystem_uuid: filesystem_uuid.to_string(),
            mount_point: mount_point.to_string(),
        })
        .await?;
        Ok(())
    }

    pub async fn format(
        &self,
        operation_id: &str,
        expected: protocol::PartitionIdentity,
        filesystem: &str,
        label: Option<String>,
    ) -> Result<protocol::FormattedInfo, HelperError> {
        let response = self
            .roundtrip(Request::Format {
                operation_id: operation_id.to_string(),
                expected,
                filesystem: filesystem.to_string(),
                label,
            })
            .await?;
        response.formatted.ok_or_else(|| {
            HelperError::Protocol(
                "helper accepted the format but reported nothing formatted".into(),
            )
        })
    }

    pub async fn partition_create(
        &self,
        operation_id: &str,
        expected: protocol::DeviceIdentity,
        size_bytes: u64,
    ) -> Result<protocol::PartitionInfo, HelperError> {
        let response = self
            .roundtrip(Request::PartitionCreate {
                operation_id: operation_id.to_string(),
                expected,
                size_bytes,
            })
            .await?;
        response.partition.ok_or_else(|| {
            HelperError::Protocol(
                "helper accepted the partition create but reported no partition".into(),
            )
        })
    }

    pub async fn partition_delete(
        &self,
        operation_id: &str,
        expected: protocol::PartitionIdentity,
    ) -> Result<protocol::PartitionInfo, HelperError> {
        let response = self
            .roundtrip(Request::PartitionDelete {
                operation_id: operation_id.to_string(),
                expected,
            })
            .await?;
        response.partition.ok_or_else(|| {
            HelperError::Protocol(
                "helper accepted the partition delete but reported no partition".into(),
            )
        })
    }

    pub async fn smb_status(&self) -> Result<protocol::SmbStatusInfo, HelperError> {
        let response = self.roundtrip(Request::SmbStatus).await?;
        response.smb_status.ok_or_else(|| {
            HelperError::Protocol("helper answered smb-status without status payload".into())
        })
    }

    pub async fn smb_apply_config(
        &self,
        operation_id: &str,
        shares: Vec<protocol::SmbShareSpec>,
    ) -> Result<protocol::SmbStatusInfo, HelperError> {
        let response = self
            .roundtrip(Request::SmbApplyConfig {
                operation_id: operation_id.to_string(),
                shares,
            })
            .await?;
        response.smb_status.ok_or_else(|| {
            HelperError::Protocol("helper applied SMB config without status payload".into())
        })
    }

    pub async fn smb_set_password(
        &self,
        operation_id: &str,
        username: &str,
        password: &str,
    ) -> Result<(), HelperError> {
        self.roundtrip(Request::SmbSetPassword {
            operation_id: operation_id.to_string(),
            username: username.to_string(),
            password: password.to_string(),
        })
        .await?;
        Ok(())
    }

    pub async fn smb_disable_user(
        &self,
        operation_id: &str,
        username: &str,
    ) -> Result<(), HelperError> {
        self.roundtrip(Request::SmbDisableUser {
            operation_id: operation_id.to_string(),
            username: username.to_string(),
        })
        .await?;
        Ok(())
    }

    pub async fn disk_smart(
        &self,
        expected: protocol::DeviceIdentity,
    ) -> Result<protocol::SmartHealthInfo, HelperError> {
        let response = self.roundtrip(Request::DiskSmart { expected }).await?;
        response.smart.ok_or_else(|| {
            HelperError::Protocol("helper answered disk-smart without SMART payload".into())
        })
    }

    pub async fn recovery_evidence(
        &self,
    ) -> Result<super::recovery_evidence::RecoveryEvidence, HelperError> {
        let response = self.roundtrip(Request::RecoveryEvidence).await?;
        response.recovery_evidence.ok_or_else(|| {
            HelperError::Protocol("helper answered without recovery evidence".into())
        })
    }

    pub async fn backup_data(
        &self,
        backup_dir: &str,
        archive_name: &str,
    ) -> Result<protocol::DataBackupInfo, HelperError> {
        self.backup_data_with_excludes(backup_dir, archive_name, &[])
            .await
    }

    pub async fn backup_data_with_excludes(
        &self,
        backup_dir: &str,
        archive_name: &str,
        excludes: &[String],
    ) -> Result<protocol::DataBackupInfo, HelperError> {
        let excludes =
            protocol::normalize_data_excludes(excludes).map_err(|message| HelperError::Failed {
                code: "invalid".into(),
                message,
            })?;
        let response = self
            .roundtrip(Request::BackupData {
                backup_dir: backup_dir.to_string(),
                archive_name: archive_name.to_string(),
                excludes,
            })
            .await?;
        response.data_backup.ok_or_else(|| {
            HelperError::Protocol("helper answered data-backup without backup payload".into())
        })
    }

    pub(crate) async fn casaos_adoption_source(
        &self,
        app: &str,
    ) -> Result<Option<protocol::CasaosSource>, HelperError> {
        let response = self
            .roundtrip(Request::CasaosAdoptionSource {
                app: app.to_string(),
            })
            .await?;
        Ok(response.casaos_source)
    }

    async fn roundtrip(&self, request: Request) -> Result<Response, HelperError> {
        let native_source = matches!(request, Request::CasaosAdoptionSource { .. });
        #[cfg(target_os = "linux")]
        let privileged_read = native_source || matches!(request, Request::RecoveryEvidence);
        let max_line = if native_source {
            protocol::MAX_CASAOS_SOURCE_RESPONSE
        } else {
            protocol::MAX_LINE
        };
        let mut stream = tokio::time::timeout(
            Duration::from_secs(protocol::CONNECT_TIMEOUT_SECS),
            UnixStream::connect(&self.socket),
        )
        .await
        .map_err(|_| HelperError::Timeout)?
        .map_err(|e| {
            HelperError::Unavailable(format!(
                "cannot connect to the storage helper at {}: {e}",
                self.socket.display()
            ))
        })?;
        #[cfg(target_os = "linux")]
        if privileged_read {
            let cred = stream.peer_cred().map_err(|_| {
                HelperError::Protocol("cannot authenticate the storage helper".into())
            })?;
            if cred.uid() != 0 {
                return Err(HelperError::Protocol(
                    "the storage helper peer is not root".into(),
                ));
            }
        }
        let line = serde_json::to_vec(&request)
            .map_err(|e| HelperError::Protocol(format!("cannot encode request: {e}")))?;
        stream.write_all(&line).await.map_err(|e| {
            HelperError::Unavailable(format!("cannot write to the storage helper: {e}"))
        })?;
        stream.write_all(b"\n").await.map_err(|e| {
            HelperError::Unavailable(format!("cannot write to the storage helper: {e}"))
        })?;
        stream.flush().await.map_err(|e| {
            HelperError::Unavailable(format!("cannot write to the storage helper: {e}"))
        })?;
        let (read, _) = stream.into_split();
        let mut reader = BufReader::new(read);
        let bytes = tokio::time::timeout(
            Duration::from_secs(protocol::RESPONSE_TIMEOUT_SECS),
            read_line_capped(&mut reader, max_line),
        )
        .await
        .map_err(|_| HelperError::Timeout)?
        .map_err(|e| HelperError::Protocol(format!("cannot read the helper response: {e}")))?
        .ok_or_else(|| HelperError::Protocol("helper closed the connection".into()))?;
        let response: Response = serde_json::from_slice(&bytes)
            .map_err(|e| HelperError::Protocol(format!("malformed helper response: {e}")))?;
        if response.ok {
            Ok(response)
        } else {
            Err(HelperError::Failed {
                code: response.code.unwrap_or_else(|| "helper_error".to_string()),
                message: response
                    .message
                    .unwrap_or_else(|| "storage helper refused the operation".to_string()),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::UnixListener;

    /// A fake helper on a temp socket: parse the request line, answer with
    /// `respond`, then close. Mirrors the Docker worker tests.
    async fn fake_helper(
        socket: PathBuf,
        respond: impl Fn(Request) -> Response + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).unwrap();
        let respond = std::sync::Arc::new(respond);
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let respond = respond.clone();
                tokio::spawn(async move {
                    let (read, mut write) = stream.into_split();
                    let mut reader = BufReader::new(read);
                    let Ok(Some(line)) = read_line_capped(&mut reader, protocol::MAX_LINE).await
                    else {
                        return;
                    };
                    let Ok(request) = serde_json::from_slice::<Request>(&line) else {
                        return;
                    };
                    let answer = respond(request);
                    let mut bytes = serde_json::to_vec(&answer).unwrap();
                    bytes.push(b'\n');
                    let _ = write.write_all(&bytes).await;
                    let _ = write.flush().await;
                });
            }
        })
    }

    #[tokio::test]
    async fn status_roundtrip_and_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("helper.sock");
        let _helper = fake_helper(socket.clone(), |request| match request {
            Request::Status => Response {
                version: Some("0.11.0".into()),
                ..Response::ok()
            },
            _ => Response::failed("unexpected", "unexpected".into()),
        })
        .await;
        let client = StorageHelperClient::new(socket);
        assert!(client.available().await);
        let missing = StorageHelperClient::new(dir.path().join("nope.sock"));
        assert!(!missing.available().await);
        assert!(matches!(
            missing.status().await,
            Err(HelperError::Unavailable(_))
        ));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn recovery_verdict_requires_root_peer_and_payload() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("helper.sock");
        let _helper = fake_helper(socket.clone(), |request| {
            assert!(matches!(request, Request::RecoveryEvidence));
            Response::ok()
        })
        .await;
        let client = StorageHelperClient::new(socket);
        assert!(matches!(
            client.recovery_evidence().await,
            Err(HelperError::Protocol(_))
        ));
    }

    #[tokio::test]
    async fn helper_refusal_keeps_its_code() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("helper.sock");
        let _helper = fake_helper(socket.clone(), |_| {
            Response::failed("mountpoint_conflict", "already a mountpoint".into())
        })
        .await;
        let client = StorageHelperClient::new(socket);
        let error = client
            .mount_existing(
                "op-1",
                "a1b2c3d4-e5f6-4789-abcd-ef0123456789",
                "/mnt/data",
                "ext4",
                true,
                &[],
            )
            .await
            .unwrap_err();
        assert_eq!(error.code(), "mountpoint_conflict");
    }
}
