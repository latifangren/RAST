//! Bounded, read-only access to native CasaOS files for adoption.

use std::{
    ffi::CString,
    fs::File,
    io::{self, Read},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::MetadataExt,
    },
};

use super::protocol::{
    valid_casaos_app_name, CasaosSource, CASAOS_INSTALL_ROOT, CASAOS_NATIVE_COMPOSE_FILENAME,
};
use crate::docker::compose::MAX_COMPOSE_BYTES;

pub(super) fn read(app: &str) -> io::Result<Option<CasaosSource>> {
    if !valid_casaos_app_name(app) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut dir = File::open("/")?;
    for component in CASAOS_INSTALL_ROOT.trim_start_matches('/').split('/') {
        let Some(child) = lookup_child(&dir, component, libc::O_DIRECTORY)? else {
            return Ok(None);
        };
        let meta = child.metadata()?;
        if meta.uid() != 0 || meta.mode() & 0o022 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        dir = child;
    }
    let Some(dir) = lookup_child(&dir, app, libc::O_DIRECTORY)? else {
        return Ok(None);
    };
    if dir.metadata()?.uid() != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    // CasaOS may make the app directory writable by everyone. Trust the
    // checked file descriptors, not that directory's entries or permissions.
    let Some(compose) = read_file_owned_by(&dir, CASAOS_NATIVE_COMPOSE_FILENAME, 0)? else {
        return Ok(None);
    };
    let dotenv = read_file_owned_by(&dir, ".env", 0)?.unwrap_or_default();
    Ok(Some(CasaosSource { compose, dotenv }))
}

// Absence only means a directory entry was missing. Errors after acquiring a
// descriptor (including an unavailable procfs reopen) must not look like absence.
fn lookup_child(dir: &File, name: &str, flags: libc::c_int) -> io::Result<Option<File>> {
    match open_child(dir, name, flags) {
        Ok(entry) => Ok(Some(entry)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) if matches!(err.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) => {
            Err(io::ErrorKind::InvalidInput.into())
        }
        Err(err) => Err(err),
    }
}

fn open_child(dir: &File, name: &str, flags: libc::c_int) -> io::Result<File> {
    // Never accept a path here, even if a caller already checked its input.
    if name.is_empty() || name == "." || name == ".." || name.contains('/') {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let name = CString::new(name)?;
    // SAFETY: the directory and name remain valid across the call, and these
    // flags do not create a file. A successful call returns an owned descriptor.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn read_file_owned_by(dir: &File, name: &str, uid: u32) -> io::Result<Option<String>> {
    // Inspect the inode without opening it for I/O. The procfs descriptor link
    // below reopens that same inode even if an app replaces its directory entry.
    let Some(handle) = lookup_child(dir, name, libc::O_PATH)? else {
        return Ok(None);
    };
    let meta = handle.metadata()?;
    if !meta.is_file()
        || meta.uid() != uid
        || meta.nlink() != 1
        || meta.mode() & 0o022 != 0
        || meta.len() > MAX_COMPOSE_BYTES as u64
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let file = File::open(format!("/proc/self/fd/{}", handle.as_raw_fd()))?;
    let mut text = String::new();
    (&file)
        .take(MAX_COMPOSE_BYTES as u64 + 1)
        .read_to_string(&mut text)?;
    if text.len() > MAX_COMPOSE_BYTES || file.metadata()?.nlink() != 1 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Some(text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{symlink, PermissionsExt},
    };

    #[test]
    fn native_reader_only_accepts_bounded_regular_files_owned_by_the_expected_user() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = File::open(tmp.path()).unwrap();
        let source = tmp.path().join("docker-compose.yml");
        fs::write(&source, "name: demo\n").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o600)).unwrap();
        let uid = source.metadata().unwrap().uid();
        let read = || read_file_owned_by(&dir, "docker-compose.yml", uid);
        assert_eq!(read().unwrap().as_deref(), Some("name: demo\n"));
        assert!(read_file_owned_by(&dir, ".env", uid).unwrap().is_none());
        assert!(read_file_owned_by(&dir, "docker-compose.yml", uid ^ 1).is_err());
        symlink(&source, tmp.path().join(".env")).unwrap();
        assert!(read_file_owned_by(&dir, ".env", uid).is_err());
        let other = tmp.path().join("other.yml");
        fs::hard_link(&source, &other).unwrap();
        assert!(read().is_err());
        fs::remove_file(&other).unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(read().is_err());
        fs::set_permissions(&source, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&source, vec![b'x'; MAX_COMPOSE_BYTES + 1]).unwrap();
        assert!(read().is_err());
    }
}
