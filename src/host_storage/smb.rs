//! Safe Samba (SMB) share validation and `/etc/samba/smb.rast.conf` renderer.
//!
//! Security model:
//! * Shares are bound to RAST-approved host roots (`host_roots`) and validated
//!   against forbidden system paths (`/`, `/etc`, `/boot`, `/usr`, `/mnt` bare,
//!   etc.).
//! * `force user = root` is NEVER emitted.
//! * `guest ok = no` is the default and explicit non-empty `valid users` is
//!   required whenever guest access is disabled.
//! * The privileged storage helper validates every share again, runs
//!   `testparm -s` on a staged config, and writes `/etc/samba/smb.rast.conf`
//!   atomically without touching CasaOS's `/etc/samba/smb.casa.conf`.

use std::path::{Component, Path, PathBuf};

use super::protocol::SmbShareSpec;

pub const RAST_SMB_CONF_PATH: &str = "/etc/samba/smb.rast.conf";
pub const MAIN_SMB_CONF_PATH: &str = "/etc/samba/smb.conf";
pub const CASA_SMB_CONF_PATH: &str = "/etc/samba/smb.casa.conf";

const RESERVED_SHARE_NAMES: &[&str] = &["global", "homes", "printers", "print$", "ipc$"];

const FORBIDDEN_EXACT_PATHS: &[&str] = &[
    "/", "/bin", "/boot", "/dev", "/etc", "/home", "/lib", "/lib64", "/mnt", "/opt", "/proc",
    "/root", "/run", "/sbin", "/srv", "/sys", "/tmp", "/usr", "/var",
];

const FORBIDDEN_PREFIXES: &[&str] = &[
    "/bin/", "/boot/", "/dev/", "/etc/", "/lib/", "/lib64/", "/proc/", "/root/", "/run/", "/sbin/",
    "/sys/", "/usr/",
];

pub fn validate_share_name(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err("SMB share name must be 1..64 characters".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    if RESERVED_SHARE_NAMES.contains(&lower.as_str()) {
        return Err(format!("SMB share name '{trimmed}' is reserved"));
    }
    let first = trimmed.chars().next().unwrap_or(' ');
    if !first.is_ascii_alphanumeric() {
        return Err("SMB share name must start with an ASCII letter or digit".into());
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err("SMB share name may only contain letters, digits, '.', '_' or '-'".into());
    }
    Ok(trimmed.to_string())
}

pub fn validate_smb_username(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 32 {
        return Err("SMB username must be 1..32 characters".into());
    }
    if trimmed == "root" {
        return Err("root cannot be added as an SMB account".into());
    }
    let mut chars = trimmed.chars();
    let first = chars.next().unwrap_or(' ');
    if !(first.is_ascii_lowercase() || first == '_') {
        return Err("SMB username must start with a lowercase letter or '_'".into());
    }
    if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-') {
        return Err("SMB username contains invalid characters".into());
    }
    Ok(trimmed.to_string())
}

pub fn validate_smb_share_path(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains('\n')
        || trimmed.contains('\r')
        || trimmed.contains('\0')
    {
        return Err("SMB share path is invalid".into());
    }
    let p = Path::new(trimmed);
    if !p.is_absolute() || p.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("SMB share path must be an absolute normalized path".into());
    }
    let normalized = trimmed.trim_end_matches('/');
    let normalized = if normalized.is_empty() {
        "/"
    } else {
        normalized
    };
    if FORBIDDEN_EXACT_PATHS.contains(&normalized)
        || FORBIDDEN_PREFIXES
            .iter()
            .any(|prefix| normalized.starts_with(prefix))
    {
        return Err(format!("refusing unsafe SMB export path '{normalized}'"));
    }
    Ok(normalized.to_string())
}

pub fn sanitize_comment(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control() && !matches!(c, '[' | ']' | ';' | '#'))
        .take(120)
        .collect::<String>()
        .trim()
        .to_string()
}

pub fn validate_share_spec(spec: &SmbShareSpec) -> Result<SmbShareSpec, String> {
    let share_name = validate_share_name(&spec.share_name)?;
    let path = validate_smb_share_path(&spec.path)?;
    let comment = sanitize_comment(&spec.comment);
    let mut valid_users = Vec::new();
    for user in &spec.valid_users {
        let u = validate_smb_username(user)?;
        if !valid_users.contains(&u) {
            valid_users.push(u);
        }
    }
    if !spec.guest_ok && valid_users.is_empty() {
        return Err(format!(
            "SMB share '{share_name}' requires at least one valid user when guest access is off"
        ));
    }
    Ok(SmbShareSpec {
        share_name,
        path,
        comment,
        read_only: spec.read_only,
        guest_ok: spec.guest_ok,
        browseable: spec.browseable,
        valid_users,
    })
}

pub fn render_smb_rast_conf(shares: &[SmbShareSpec]) -> Result<String, String> {
    let mut out = String::from(
        "# Managed by RAST — do not edit manually.\n\
         # Least-privilege SMB share definitions.\n\n",
    );
    let mut seen_names = std::collections::BTreeSet::new();
    for raw in shares {
        let share = validate_share_spec(raw)?;
        if !seen_names.insert(share.share_name.to_ascii_lowercase()) {
            return Err(format!("duplicate SMB share '{}'", share.share_name));
        }
        out.push_str(&format!("[{}]\n", share.share_name));
        if !share.comment.is_empty() {
            out.push_str(&format!("   comment = {}\n", share.comment));
        }
        out.push_str(&format!("   path = {}\n", share.path));
        out.push_str(&format!(
            "   browseable = {}\n",
            if share.browseable { "yes" } else { "no" }
        ));
        out.push_str(&format!(
            "   read only = {}\n",
            if share.read_only { "yes" } else { "no" }
        ));
        out.push_str(&format!(
            "   guest ok = {}\n",
            if share.guest_ok { "yes" } else { "no" }
        ));
        if !share.valid_users.is_empty() {
            out.push_str(&format!(
                "   valid users = {}\n",
                share.valid_users.join(" ")
            ));
        }
        out.push_str("   create mask = 0640\n");
        out.push_str("   directory mask = 0750\n");
        out.push_str("   follow symlinks = no\n");
        out.push_str("   wide links = no\n\n");
    }
    Ok(out)
}

pub fn detect_include_mode(smb_conf_text: &str) -> &'static str {
    let mut has_casa = false;
    let mut has_rast = false;
    for line in smb_conf_text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("include") && lower.contains("smb.casa.conf") {
            has_casa = true;
        }
        if lower.starts_with("include") && lower.contains("smb.rast.conf") {
            has_rast = true;
        }
    }
    match (has_casa, has_rast) {
        (true, true) => "both",
        (true, false) => "casaos",
        (false, true) => "rast",
        (false, false) => "none",
    }
}

/// Read-only parser for CasaOS `/etc/samba/smb.casa.conf` used by Migration
/// Preview (Phase 5) to surface existing shares and highlight unsafe exports.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CasaSmbSharePreview {
    pub share_name: String,
    pub path: String,
    pub read_only: bool,
    pub guest_ok: bool,
    pub force_user: Option<String>,
    pub safe_path: bool,
    pub warnings: Vec<String>,
}

pub fn parse_casa_smb_conf(text: &str) -> Vec<CasaSmbSharePreview> {
    let mut shares = Vec::new();
    let mut current: Option<CasaSmbSharePreview> = None;

    let finish = |mut item: CasaSmbSharePreview, out: &mut Vec<CasaSmbSharePreview>| {
        if item.share_name.is_empty() || item.path.is_empty() {
            return;
        }
        if item.guest_ok {
            item.warnings
                .push("allows anonymous guest access (guest ok = yes)".into());
        }
        if matches!(item.force_user.as_deref(), Some("root")) {
            item.warnings.push("runs as force user = root".into());
        }
        if validate_smb_share_path(&item.path).is_err() {
            item.safe_path = false;
            item.warnings
                .push("exports a broad or protected root path; pick a narrower subfolder".into());
        }
        out.push(item);
    };

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if let Some(prev) = current.take() {
                finish(prev, &mut shares);
            }
            let name = line[1..line.len() - 1].trim().to_string();
            if name.eq_ignore_ascii_case("global") {
                continue;
            }
            current = Some(CasaSmbSharePreview {
                share_name: name,
                path: String::new(),
                read_only: false,
                guest_ok: false,
                force_user: None,
                safe_path: true,
                warnings: Vec::new(),
            });
            continue;
        }
        let Some(ref mut cur) = current else { continue };
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match key.as_str() {
                "path" => cur.path = val.to_string(),
                "read only" => {
                    cur.read_only =
                        matches!(val.to_ascii_lowercase().as_str(), "yes" | "true" | "1")
                }
                "guest ok" | "public" => {
                    if matches!(val.to_ascii_lowercase().as_str(), "yes" | "true" | "1") {
                        cur.guest_ok = true;
                    }
                }
                "force user" => cur.force_user = Some(val.to_string()),
                _ => {}
            }
        }
    }
    if let Some(last) = current.take() {
        finish(last, &mut shares);
    }
    shares
}

/// Map a parsed CasaOS Samba share into an approved RAST `host_roots` base
/// directory, validating that the share path is safe, is a real directory
/// (no symlinks anywhere below `root_base`), and resides inside `root_base`.
///
/// Returns `(relative_path, resolved_path)` ready for `smb_shares` insertion.
pub fn map_casa_share_into_root(
    casa: &CasaSmbSharePreview,
    root_base: &Path,
) -> Result<(String, PathBuf), String> {
    if !casa.safe_path {
        return Err(format!(
            "CasaOS share '{}' exports an unsafe or protected path ({})",
            casa.share_name, casa.path
        ));
    }
    let share_path_str = validate_smb_share_path(&casa.path)?;
    let share_path = Path::new(&share_path_str);
    if share_path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err("CasaOS share path contains '..'".into());
    }
    let root_meta = std::fs::symlink_metadata(root_base)
        .map_err(|e| format!("cannot inspect host root: {e}"))?;
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return Err("host root is not a real directory".into());
    }
    let share_meta = std::fs::symlink_metadata(share_path)
        .map_err(|e| format!("CasaOS share folder '{}' does not exist: {e}", casa.path))?;
    if share_meta.file_type().is_symlink() || !share_meta.is_dir() {
        return Err("CasaOS share path must be a real directory (not a symlink)".into());
    }

    let canon_root =
        std::fs::canonicalize(root_base).map_err(|e| format!("cannot resolve host root: {e}"))?;
    let canon_share = std::fs::canonicalize(share_path)
        .map_err(|e| format!("cannot resolve CasaOS share path: {e}"))?;
    let rel = canon_share.strip_prefix(&canon_root).map_err(|_| {
        format!(
            "CasaOS share path '{}' is outside selected host root",
            casa.path
        )
    })?;

    // Ensure no intermediate component beneath `root_base` is a symlink.
    let mut cursor = root_base.to_path_buf();
    for component in rel.components() {
        let Component::Normal(seg) = component else {
            return Err("unexpected component in CasaOS share path".into());
        };
        cursor.push(seg);
        let meta = std::fs::symlink_metadata(&cursor)
            .map_err(|e| format!("cannot inspect share path component: {e}"))?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err("CasaOS share path traverses a symlink".into());
        }
    }

    let rel_str = if rel.as_os_str().is_empty() {
        "/".to_string()
    } else {
        format!("/{}", rel.to_string_lossy().replace('\\', "/"))
    };
    Ok((rel_str, canon_share))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_unsafe_smb_paths_and_missing_valid_users() {
        assert!(validate_smb_share_path("/").is_err());
        assert!(validate_smb_share_path("/mnt").is_err());
        assert!(validate_smb_share_path("/etc/samba").is_err());
        assert!(validate_smb_share_path("/DATA/Media").is_ok());
        assert!(validate_smb_share_path("/mnt/hdd2_HDD-1/Share").is_ok());

        let no_users = SmbShareSpec {
            share_name: "media".into(),
            path: "/DATA/Media".into(),
            comment: "Media".into(),
            read_only: true,
            guest_ok: false,
            browseable: true,
            valid_users: vec![],
        };
        assert!(render_smb_rast_conf(&[no_users]).is_err());
    }

    #[test]
    fn renders_safe_smb_conf_without_force_root() {
        let share = SmbShareSpec {
            share_name: "Media".into(),
            path: "/DATA/Media".into(),
            comment: "Home Media".into(),
            read_only: true,
            guest_ok: false,
            browseable: true,
            valid_users: vec!["ubuntu".into()],
        };
        let conf = render_smb_rast_conf(&[share]).unwrap();
        assert!(conf.contains("[Media]"));
        assert!(conf.contains("read only = yes"));
        assert!(conf.contains("guest ok = no"));
        assert!(conf.contains("valid users = ubuntu"));
        assert!(!conf.contains("force user = root"));
    }

    #[test]
    fn detects_unsafe_casaos_smb_exports() {
        let sample = "\
[mnt]
path = /mnt
guest ok = Yes
force user = root
read only = No
";
        let parsed = parse_casa_smb_conf(sample);
        assert_eq!(parsed.len(), 1);
        assert!(!parsed[0].safe_path);
        assert!(parsed[0].guest_ok);
        assert_eq!(parsed[0].force_user.as_deref(), Some("root"));
        assert!(parsed[0].warnings.len() >= 3);
    }

    #[test]
    fn maps_safe_casaos_share_into_registered_host_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("DATA");
        let media = root.join("Media/Movies");
        let outside = dir.path().join("Outside");
        let linked = root.join("Linked");
        std::fs::create_dir_all(&media).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, &linked).unwrap();

        let good_conf = format!(
            "[Movies]\npath = {}\nread only = yes\nguest ok = no\n",
            media.display()
        );
        let good = &parse_casa_smb_conf(&good_conf)[0];
        let (rel, resolved) = map_casa_share_into_root(good, &root).unwrap();
        assert_eq!(rel, "/Media/Movies");
        assert_eq!(resolved, std::fs::canonicalize(&media).unwrap());

        let outside_conf = format!("[Out]\npath = {}\n", outside.display());
        assert!(map_casa_share_into_root(&parse_casa_smb_conf(&outside_conf)[0], &root).is_err());

        let linked_conf = format!("[Link]\npath = {}\n", linked.display());
        assert!(map_casa_share_into_root(&parse_casa_smb_conf(&linked_conf)[0], &root).is_err());
    }
}
