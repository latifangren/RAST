//! `rast storage enable | disable | status`: the server owner turns the
//! storage helper on (or off) by installing `rast-storage-helper.service`,
//! the root helper that mounts and unmounts filesystems. Needs root, on
//! purpose: the web interface can never give itself mount privileges.
//!
//! Mirrors [`crate::terminal::unit`]: the unit file is generated here, the
//! helper runs the same `rast` binary (`rast storage helper`), and the
//! socket lives in a `RuntimeDirectory` owned by root and the RAST service
//! account's group.

use std::{
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use super::{client::StorageHelperClient, protocol};
use crate::{config::Config, terminal::helper::passwd_by_uid};

pub const UNIT: &str = "rast-storage-helper.service";
pub const UNIT_DIR: &str = "/etc/systemd/system";
const MARKER: &str = "# Managed by RAST";

fn systemd_escape_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "\\\\")
        .replace(' ', "\\x20")
        .replace('\t', "\\x09")
        .replace('\n', "\\x0a")
        .replace('"', "\\x22")
        .replace('\'', "\\x27")
}
/// The unit file text. `peer_user` is the account `rast.service` runs as.
pub fn unit_text(binary: &Path, peer_user: &str, backup_dir: &Path) -> String {
    let backup_dir = systemd_escape_path(backup_dir);
    format!(
        "{MARKER} (`sudo rast storage enable`); `sudo rast storage disable` removes it.\n\
         [Unit]\n\
         Description=RAST storage helper (mount/unmount managed filesystems)\n\
         Documentation=https://github.com/Enricko/rast/blob/main/docs/HOST_STORAGE.md\n\
         After=local-fs.target\n\
         RequiresMountsFor={backup_dir}\n\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart={binary} storage helper\n\
         Environment=RAST_STORAGE_HELPER_PEER_USER={peer_user}\n\
         Environment=RAST_BACKUP_DIR={backup_dir}\n\
         RuntimeDirectory=rast-storage\n\
         RuntimeDirectoryMode=0750\n\
         Restart=on-failure\n\
         RestartSec=2\n\
         # The helper runs as root because mount(2) needs CAP_SYS_ADMIN.\n\
         # It only mounts allowlisted filesystems at /mnt/<name> and only\n\
         # unmounts managed mountpoints; it runs no shell and takes no\n\
         # executable path. Stopping it ends no mount — mounts persist —\n\
         # but new mount/unmount operations fail until it is back.\n\
         NoNewPrivileges=true\n\
         PrivateTmp=true\n\
         ProtectSystem=full\n\
         ReadWritePaths=/etc/samba /var/lib/samba {backup_dir}\n\
         ReadOnlyPaths=/DATA\n\
         ProtectHome=true\n\
         ProtectHostname=true\n\
         ProtectKernelTunables=true\n\
         ProtectControlGroups=true\n\
         RestrictAddressFamilies=AF_UNIX\n\
         LockPersonality=true\n\
         KillMode=control-group\n\
         TimeoutStopSec=10\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n",
        binary = binary.display(),
        backup_dir = backup_dir,
    )
}

/// The account that owns the data directory (`rast.service`'s account).
fn service_account(cfg: &Config) -> String {
    std::fs::metadata(&cfg.data_dir)
        .ok()
        .map(|meta| meta.uid())
        .filter(|uid| *uid != 0)
        .and_then(passwd_by_uid)
        .map(|account| account.name)
        .unwrap_or_else(|| protocol::DEFAULT_PEER_USER.into())
}

fn binary() -> PathBuf {
    let stable = Path::new(crate::update::BIN_PATH);
    if stable.exists() {
        return stable.to_path_buf();
    }
    std::env::current_exe().unwrap_or_else(|_| stable.to_path_buf())
}

fn systemctl(args: &[&str]) -> Result<(), String> {
    let output = Command::new("systemctl")
        .args(args)
        .output()
        .map_err(|e| format!("cannot run systemctl: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "systemctl {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

fn require_root(action: &str) -> Result<(), String> {
    // SAFETY: geteuid never fails.
    if unsafe { libc::geteuid() } != 0 {
        return Err(format!(
            "{action} needs root: run `sudo rast storage {action}`"
        ));
    }
    Ok(())
}

/// Install (or refresh) and start the helper.
pub async fn enable(cfg: &Config) -> Result<Vec<String>, String> {
    require_root("enable")?;
    let path = Path::new(UNIT_DIR).join(UNIT);
    let text = unit_text(&binary(), &service_account(cfg), &cfg.backup_dir());
    let existing = std::fs::read_to_string(&path).ok();
    if existing.as_deref().is_some_and(|t| !t.starts_with(MARKER)) {
        return Err(format!(
            "{} exists and was not written by RAST; move it away first",
            path.display()
        ));
    }
    let mut done = Vec::new();
    let changed = existing.as_deref() != Some(text.as_str());
    if changed {
        std::fs::write(&path, &text)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        done.push(format!("wrote {}", path.display()));
        systemctl(&["daemon-reload"])?;
    }
    systemctl(&["enable", UNIT])?;
    systemctl(&[if changed { "restart" } else { "start" }, UNIT])?;
    done.push(format!("started {UNIT}"));
    let client = StorageHelperClient::default();
    for _ in 0..30 {
        if client.status().await.is_ok() {
            return Ok(done);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(format!(
        "{UNIT} started but its socket ({}) does not answer; see `journalctl -u {UNIT}`",
        protocol::socket_path().display()
    ))
}

/// Stop and remove the helper (mounted filesystems stay mounted).
pub fn disable() -> Result<Vec<String>, String> {
    require_root("disable")?;
    let path = Path::new(UNIT_DIR).join(UNIT);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(vec![format!("{UNIT} is not installed")]);
    };
    if !text.starts_with(MARKER) {
        return Err(format!(
            "{} was not written by RAST; leaving it alone",
            path.display()
        ));
    }
    let _ = systemctl(&["disable", "--now", UNIT]);
    std::fs::remove_file(&path).map_err(|e| format!("cannot remove {}: {e}", path.display()))?;
    systemctl(&["daemon-reload"])?;
    Ok(vec![format!("stopped and removed {UNIT}")])
}

/// One line for `rast storage status` and `rast doctor`; `Ok` when on.
pub async fn describe() -> Result<String, String> {
    match StorageHelperClient::default().status().await {
        Ok(status) => Ok(format!(
            "on ({UNIT}, version {})",
            status["version"].as_str().unwrap_or("?")
        )),
        Err(error) => {
            if error
                .message()
                .starts_with("cannot connect to the storage helper")
            {
                Err("off (turn on with `sudo rast storage enable`)".into())
            } else {
                Err(format!("not answering: {error}"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unit_runs_the_helper_for_the_service_account() {
        let escaped = unit_text(
            Path::new("/usr/local/bin/rast"),
            "rast",
            Path::new("/srv/RAST Backups/it's\tOK"),
        );
        assert!(
            escaped.contains("Environment=RAST_BACKUP_DIR=/srv/RAST\\x20Backups/it\\x27s\\x09OK\n")
        );
        assert!(escaped.contains(
            "ReadWritePaths=/etc/samba /var/lib/samba /srv/RAST\\x20Backups/it\\x27s\\x09OK\n"
        ));

        let text = unit_text(
            Path::new("/usr/local/bin/rast"),
            "rast",
            Path::new("/tmp/rast-backups"),
        );
        assert!(text.starts_with(MARKER));
        assert!(text.contains("ExecStart=/usr/local/bin/rast storage helper\n"));
        assert!(text.contains("Environment=RAST_STORAGE_HELPER_PEER_USER=rast\n"));
        assert!(text.contains("RuntimeDirectory=rast-storage\n"));
        assert!(text.contains("Environment=RAST_BACKUP_DIR=/tmp/rast-backups\n"));
        assert!(text.contains("RequiresMountsFor=/tmp/rast-backups\n"));
        assert!(text.contains("ReadWritePaths=/etc/samba /var/lib/samba /tmp/rast-backups\n"));
        assert!(!text.contains("User="), "the helper runs as root");
        assert!(
            text.contains("NoNewPrivileges=true"),
            "the helper keeps its hardening"
        );
    }
}
