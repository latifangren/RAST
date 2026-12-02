//! Live protocol test for the real storage helper binary: spawn
//! `rast storage helper` on a temp socket and talk to it with the real
//! client. Covers everything except the `mount(2)` success path, which
//! needs a real block device (no loop devices in this VM; the full mount
//! runs in the smoke script on a host that has one).
//!
//! Skipped when the binary was not built (`cargo test --lib` does not build
//! it) or when the test does not run as root (the helper requires root).

use std::{path::PathBuf, process::Stdio, time::Duration};

use rast::host_storage::client::StorageHelperClient;

fn helper_binary() -> Option<PathBuf> {
    std::env::var_os("CARGO_BIN_EXE_rast").map(PathBuf::from)
}

fn is_root() -> bool {
    // SAFETY: geteuid never fails.
    unsafe { libc::geteuid() == 0 }
}

#[tokio::test]
async fn real_helper_answers_status_and_refuses_safely() {
    let Some(binary) = helper_binary() else {
        eprintln!("skipping: rast binary was not built");
        return;
    };
    if !is_root() {
        eprintln!("skipping: storage helper needs root");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("helper.sock");
    let mut child = tokio::process::Command::new(&binary)
        .arg("storage")
        .arg("helper")
        .env("RAST_STORAGE_HELPER_SOCKET", &socket)
        .env("RAST_STORAGE_HELPER_PEER_USER", "root")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn storage helper");
    let client = StorageHelperClient::new(&socket);
    let mut up = false;
    for _ in 0..50 {
        if client.available().await {
            up = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(up, "storage helper did not come up");
    let status = client.status().await.expect("status");
    assert_eq!(status["available"], true);

    // Unknown UUID: the daemon resolves it itself and refuses.
    let error = client
        .mount_existing(
            "op-test-1",
            "a1b2c3d4-e5f6-4789-abcd-ef0123456789",
            "/mnt/data",
            "ext4",
            true,
            &[],
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), "identity_conflict");

    // Mountpoint outside the policy: refused before any device is touched.
    let error = client
        .mount_existing(
            "op-test-2",
            "a1b2c3d4-e5f6-4789-abcd-ef0123456789",
            "/tmp/escape",
            "ext4",
            true,
            &[],
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), "mountpoint_conflict");

    // Unmount of a mountpoint that is not mounted.
    let error = client
        .unmount(
            "op-test-3",
            "a1b2c3d4-e5f6-4789-abcd-ef0123456789",
            "/mnt/data",
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), "not_mounted");

    // Format of a partition that does not exist: identity is re-checked
    // from the disk, and nothing is written.
    let error = client
        .format(
            "op-test-4",
            rast::host_storage::protocol::PartitionIdentity {
                device_path: "/dev/sdb".into(),
                partition_number: 1,
                size_bytes: 1_073_741_824,
                part_uuid: None,
                filesystem_uuid: None,
                device_serial: None,
            },
            "ext4",
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), "identity_conflict");

    // Format with an unsupported filesystem is refused before any
    // device is touched.
    let error = client
        .format(
            "op-test-5",
            rast::host_storage::protocol::PartitionIdentity {
                device_path: "/dev/sdb".into(),
                partition_number: 1,
                size_bytes: 1_073_741_824,
                part_uuid: None,
                filesystem_uuid: None,
                device_serial: None,
            },
            "ntfs",
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), "filesystem_unsupported");

    // Partition create on a disk that does not exist.
    let error = client
        .partition_create(
            "op-test-6",
            rast::host_storage::protocol::DeviceIdentity {
                device_path: "/dev/sdb".into(),
                size_bytes: 500_107_862_016,
                device_serial: None,
            },
            1_073_741_824,
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), "identity_conflict");

    // Partition delete of a partition that does not exist.
    let error = client
        .partition_delete(
            "op-test-7",
            rast::host_storage::protocol::PartitionIdentity {
                device_path: "/dev/sdb".into(),
                partition_number: 1,
                size_bytes: 1_073_741_824,
                part_uuid: None,
                filesystem_uuid: None,
                device_serial: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), "identity_conflict");

    // A malformed request line gets a typed refusal, not a hangup.
    {
        use tokio::{io::AsyncWriteExt, net::UnixStream};
        let mut stream = UnixStream::connect(&socket).await.unwrap();
        stream.write_all(b"{not json\n").await.unwrap();
        stream.flush().await.unwrap();
        let mut buf = Vec::new();
        use tokio::io::AsyncReadExt;
        let _ = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut buf)).await;
        let text = String::from_utf8_lossy(&buf);
        assert!(text.contains("\"ok\":false"), "got: {text}");
        assert!(text.contains("\"code\":\"invalid\""), "got: {text}");
    }

    let _ = child.kill().await;
    let _ = child.wait().await;
}
