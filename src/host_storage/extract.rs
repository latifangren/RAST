//! Archive extraction for Host Files (proposal §7).
//!
//! Reuses the hardened extractor in [`crate::packages::archive`] (zip-slip
//! refusal, nothing ever written through a link, total-size cap), with a
//! host-side prescan that enforces the stricter host rules: at most
//! [`MAX_EXTRACT_ENTRIES`] entries, and no symbolic or hard links at all —
//! package installs may recreate in-root links, host files never contain
//! links. The prescan runs before the shared extractor, so no link entry
//! ever reaches the code that would recreate it.
//!
//! Blocking I/O: call [`extract_host_archive`] from `spawn_blocking`. On
//! any error the destination directory is removed, so a failed extraction
//! never leaves a partial tree behind.

use std::{fs, io::Read, path::Path};

use flate2::read::GzDecoder;

use crate::error::{AppError, AppResult};

/// Most entries one host archive may contain.
pub const MAX_EXTRACT_ENTRIES: usize = 10_000;
/// Most bytes one host archive may expand to (zip-bomb ceiling).
pub const MAX_EXTRACT_BYTES: u64 = 1024 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveFormat {
    Zip,
    Tar,
    TarGz,
}

impl ArchiveFormat {
    fn as_str(&self) -> &'static str {
        match self {
            ArchiveFormat::Zip => "zip",
            ArchiveFormat::Tar => "tar",
            ArchiveFormat::TarGz => "tar.gz",
        }
    }
}

/// What one extraction produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtractOutcome {
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
}

/// Detect the archive format from the file name (case-insensitive).
pub fn detect_archive_format(file_name: &str) -> AppResult<ArchiveFormat> {
    let lower = file_name.to_ascii_lowercase();
    if lower.ends_with(".zip") {
        Ok(ArchiveFormat::Zip)
    } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        Ok(ArchiveFormat::TarGz)
    } else if lower.ends_with(".tar") {
        Ok(ArchiveFormat::Tar)
    } else {
        Err(AppError::bad_request(
            "unsupported archive format (zip, tar, tar.gz)",
        ))
    }
}

/// Default destination directory name for an archive: the file name without
/// its archive extension (`.tar.gz` / `.tgz` strip two suffixes).
pub fn default_extract_dir_name(file_name: &str) -> AppResult<String> {
    let lower = file_name.to_ascii_lowercase();
    let stem = if lower.ends_with(".tar.gz") {
        &file_name[..file_name.len() - ".tar.gz".len()]
    } else if lower.ends_with(".tgz") {
        &file_name[..file_name.len() - ".tgz".len()]
    } else if lower.ends_with(".zip") {
        &file_name[..file_name.len() - ".zip".len()]
    } else if lower.ends_with(".tar") {
        &file_name[..file_name.len() - ".tar".len()]
    } else {
        file_name
    };
    if stem.is_empty() {
        return Err(AppError::bad_request(
            "archive name has no destination directory name",
        ));
    }
    Ok(stem.to_string())
}

fn limit_message(max_bytes: u64) -> String {
    if max_bytes >= 1024 * 1024 * 1024 {
        format!(
            "archive expands beyond the {} GiB extraction limit",
            max_bytes / (1024 * 1024 * 1024)
        )
    } else {
        format!("archive expands beyond the {max_bytes} byte extraction limit")
    }
}

/// Host prescan for a zip archive: entry cap + no symbolic links + only
/// regular files and directories.
fn prescan_zip(archive: &Path, max_entries: usize) -> AppResult<()> {
    let file = fs::File::open(archive)
        .map_err(|e| AppError::internal(format!("cannot open archive: {e}")))?;
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|e| AppError::bad_request(format!("cannot read zip archive: {e}")))?;
    if zip.len() > max_entries {
        return Err(AppError::bad_request(format!(
            "archive has more than {max_entries} entries"
        )));
    }
    for index in 0..zip.len() {
        let entry = zip
            .by_index(index)
            .map_err(|e| AppError::bad_request(format!("archive is corrupt: {e}")))?;
        if entry.is_dir() {
            continue;
        }
        if entry.is_symlink() {
            return Err(AppError::bad_request(format!(
                "archive contains a symbolic link: {}",
                entry
                    .name()
                    .unwrap_or(std::borrow::Cow::Borrowed("<unreadable>"))
            )));
        }
        let file_type = entry.unix_mode().map(|mode| mode & 0o170000);
        // No type bits (mode 0, e.g. Python's zipfile storing bare 0o600
        // permissions) means a regular file, not a special file.
        if !matches!(file_type, None | Some(0) | Some(0o100000)) {
            return Err(AppError::bad_request(format!(
                "archive entry has an unsupported type: {}",
                entry
                    .name()
                    .unwrap_or(std::borrow::Cow::Borrowed("<unreadable>"))
            )));
        }
    }
    Ok(())
}

/// Host prescan for a tar (plain or gzip-compressed) archive: entry cap +
/// no symbolic or hard links + only regular files and directories (plus the
/// extension records the reader consumes).
fn prescan_tar<R: Read>(reader: R, max_entries: usize) -> AppResult<()> {
    let mut tar = tar::Archive::new(reader);
    let mut count = 0usize;
    let entries = tar
        .entries()
        .map_err(|e| AppError::bad_request(format!("cannot read archive: {e}")))?;
    for entry in entries {
        let entry = entry.map_err(|e| AppError::bad_request(format!("archive is corrupt: {e}")))?;
        count += 1;
        if count > max_entries {
            return Err(AppError::bad_request(format!(
                "archive has more than {max_entries} entries"
            )));
        }
        let kind = entry.header().entry_type();
        if matches!(
            kind,
            tar::EntryType::XGlobalHeader
                | tar::EntryType::XHeader
                | tar::EntryType::GNULongName
                | tar::EntryType::GNULongLink
        ) {
            continue;
        }
        match kind {
            tar::EntryType::Regular | tar::EntryType::Continuous | tar::EntryType::Directory => {}
            tar::EntryType::Symlink => {
                return Err(AppError::bad_request("archive contains a symbolic link"));
            }
            tar::EntryType::Link => {
                return Err(AppError::bad_request("archive contains a hard link"));
            }
            other => {
                return Err(AppError::bad_request(format!(
                    "archive entry has an unsupported type ({other:?})"
                )));
            }
        }
    }
    Ok(())
}

/// Extract `archive` (already resolved, a regular file) into the empty
/// directory `dest`, with the host limits ([`MAX_EXTRACT_ENTRIES`] entries,
/// [`MAX_EXTRACT_BYTES`] total). On any error `dest` is removed.
pub fn extract_host_archive(
    archive: &Path,
    dest: &Path,
    format: ArchiveFormat,
) -> AppResult<ExtractOutcome> {
    extract_host_archive_with_limits(
        archive,
        dest,
        format,
        MAX_EXTRACT_ENTRIES,
        MAX_EXTRACT_BYTES,
    )
}

fn extract_host_archive_with_limits(
    archive: &Path,
    dest: &Path,
    format: ArchiveFormat,
    max_entries: usize,
    max_bytes: u64,
) -> AppResult<ExtractOutcome> {
    let result = extract_host_archive_inner(archive, dest, format, max_entries, max_bytes);
    if result.is_err() {
        let _ = fs::remove_dir_all(dest);
    }
    result
}

fn extract_host_archive_inner(
    archive: &Path,
    dest: &Path,
    format: ArchiveFormat,
    max_entries: usize,
    max_bytes: u64,
) -> AppResult<ExtractOutcome> {
    match format {
        ArchiveFormat::Zip => prescan_zip(archive, max_entries)?,
        ArchiveFormat::Tar => {
            let file = fs::File::open(archive)
                .map_err(|e| AppError::internal(format!("cannot open archive: {e}")))?;
            prescan_tar(std::io::BufReader::new(file), max_entries)?;
        }
        ArchiveFormat::TarGz => {
            let file = fs::File::open(archive)
                .map_err(|e| AppError::internal(format!("cannot open archive: {e}")))?;
            prescan_tar(GzDecoder::new(std::io::BufReader::new(file)), max_entries)?;
        }
    }
    let stats = crate::packages::archive::extract_archive(
        archive,
        dest,
        format.as_str(),
        0,
        max_bytes,
        &mut |_| {},
        &|| false,
    )
    .map_err(|e| {
        // The shared extractor reports a hit on the `room` cap as a disk
        // space error; for host files it is the policy limit.
        if e.contains("not enough free disk space") {
            AppError::bad_request(limit_message(max_bytes))
        } else {
            AppError::bad_request(e)
        }
    })?;
    Ok(ExtractOutcome {
        files: stats.files,
        dirs: stats.dirs,
        bytes: stats.bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn build_zip(path: &Path, items: &[(&str, &[u8])]) {
        use zip::write::{SimpleFileOptions, ZipWriter};
        let file = fs::File::create(path).unwrap();
        let mut writer = ZipWriter::new(file);
        for (name, data) in items {
            writer
                .start_file(*name, SimpleFileOptions::default().unix_permissions(0o644))
                .unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }

    fn build_zip_symlink(path: &Path) {
        use zip::write::{SimpleFileOptions, ZipWriter};
        let file = fs::File::create(path).unwrap();
        let mut writer = ZipWriter::new(file);
        writer
            .add_symlink("link", "/etc/passwd", SimpleFileOptions::default())
            .unwrap();
        writer.finish().unwrap();
    }

    fn build_tar(path: &Path, items: &[(&str, &[u8])]) {
        let file = fs::File::create(path).unwrap();
        let mut builder = tar::Builder::new(file);
        for (name, data) in items {
            let mut header = tar::Header::new_gnu();
            header.set_path(name).unwrap();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append(&header, &data[..]).unwrap();
        }
        builder.finish().unwrap();
    }

    fn build_tar_symlink(path: &Path) {
        let file = fs::File::create(path).unwrap();
        let mut builder = tar::Builder::new(file);
        let mut header = tar::Header::new_gnu();
        header.set_path("link").unwrap();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_link_name("/etc/passwd").unwrap();
        header.set_size(0);
        header.set_cksum();
        builder.append(&header, std::io::empty()).unwrap();
        builder.finish().unwrap();
    }

    fn build_tar_slip(path: &Path) {
        // The tar crate refuses `..` in set_path, so the slip entry is
        // written as raw header bytes, the way a hostile archive would
        // carry it.
        let mut out = fs::File::create(path).unwrap();
        write_raw_tar_entry(&mut out, "../evil.txt", b"evil");
        out.write_all(&[0u8; 1024]).unwrap();
    }

    /// One raw tar entry: 512-byte header (ustar) + data padded to 512.
    fn write_raw_tar_entry(out: &mut fs::File, name: &str, data: &[u8]) {
        let mut header = [0u8; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        header[124..136].copy_from_slice(format!("{:011o}\0", data.len()).as_bytes());
        header[136..148].copy_from_slice(b"00000000000\0");
        header[148..156].copy_from_slice(b"        ");
        header[156] = b'0';
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        let sum: u32 = header.iter().map(|b| *b as u32).sum();
        header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        out.write_all(&header).unwrap();
        out.write_all(data).unwrap();
        let pad = (512 - data.len() % 512) % 512;
        out.write_all(&vec![0u8; pad]).unwrap();
    }

    fn run(
        archive: &Path,
        format: ArchiveFormat,
    ) -> (tempfile::TempDir, AppResult<ExtractOutcome>) {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out");
        fs::create_dir(&dest).unwrap();
        let result = extract_host_archive(archive, &dest, format);
        (dir, result)
    }

    #[test]
    fn detect_archive_format_by_extension() {
        assert_eq!(
            detect_archive_format("backup.ZIP").unwrap(),
            ArchiveFormat::Zip
        );
        assert_eq!(
            detect_archive_format("data.tar.gz").unwrap(),
            ArchiveFormat::TarGz
        );
        assert_eq!(
            detect_archive_format("data.tgz").unwrap(),
            ArchiveFormat::TarGz
        );
        assert_eq!(
            detect_archive_format("data.tar").unwrap(),
            ArchiveFormat::Tar
        );
        assert!(detect_archive_format("data.rar").is_err());
        assert!(detect_archive_format("data").is_err());
    }

    #[test]
    fn default_extract_dir_name_strips_archive_suffix() {
        assert_eq!(default_extract_dir_name("backup.zip").unwrap(), "backup");
        assert_eq!(default_extract_dir_name("data.tar.gz").unwrap(), "data");
        assert_eq!(default_extract_dir_name("data.tgz").unwrap(), "data");
        assert_eq!(default_extract_dir_name("data.tar").unwrap(), "data");
        assert!(default_extract_dir_name(".zip").is_err());
    }

    #[test]
    fn extracts_zip_entry_without_file_type_bits() {
        // Python's zipfile stores bare 0o600 permissions with no S_IFREG
        // bits; such entries are regular files, not special files.
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("bare.zip");
        {
            use zip::write::{SimpleFileOptions, ZipWriter};
            let file = fs::File::create(&zip_path).unwrap();
            let mut writer = ZipWriter::new(file);
            writer
                .start_file(
                    "bare.txt",
                    SimpleFileOptions::default().external_attributes(0o600 << 16),
                )
                .unwrap();
            writer.write_all(b"bare").unwrap();
            writer.finish().unwrap();
        }
        let (out, result) = run(&zip_path, ArchiveFormat::Zip);
        let outcome = result.expect("bare-permission entry extracts");
        assert_eq!(outcome.files, 1);
        assert_eq!(
            fs::read(out.path().join("out").join("bare.txt")).unwrap(),
            b"bare"
        );
        // No execute bits in the source mode, so the file lands 0644.
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(out.path().join("out").join("bare.txt"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o644
        );
    }

    #[test]
    fn extracts_zip_and_tar_gz_and_tar() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("a.zip");
        build_zip(
            &zip_path,
            &[("sub/hello.txt", b"hello"), ("top.txt", b"top")],
        );
        let (out, result) = run(&zip_path, ArchiveFormat::Zip);
        let outcome = result.expect("zip extracts");
        assert_eq!(outcome.files, 2);
        assert_eq!(outcome.bytes, 8);
        assert_eq!(
            fs::read(out.path().join("out").join("sub").join("hello.txt")).unwrap(),
            b"hello"
        );
        assert_eq!(
            fs::read(out.path().join("out").join("top.txt")).unwrap(),
            b"top"
        );

        let tar_path = dir.path().join("b.tar");
        build_tar(&tar_path, &[("x.txt", b"tar!")]);
        let (out, result) = run(&tar_path, ArchiveFormat::Tar);
        result.expect("tar extracts");
        assert_eq!(
            fs::read(out.path().join("out").join("x.txt")).unwrap(),
            b"tar!"
        );

        let gz_path = dir.path().join("c.tar.gz");
        {
            let file = fs::File::create(&gz_path).unwrap();
            let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
            let mut builder = tar::Builder::new(encoder);
            let mut header = tar::Header::new_gnu();
            header.set_path("y.txt").unwrap();
            header.set_size(3);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append(&header, &b"gz!"[..]).unwrap();
            builder.finish().unwrap();
            let encoder = builder.into_inner().unwrap();
            encoder.finish().unwrap();
        }
        let (out, result) = run(&gz_path, ArchiveFormat::TarGz);
        result.expect("tar.gz extracts");
        assert_eq!(
            fs::read(out.path().join("out").join("y.txt")).unwrap(),
            b"gz!"
        );
    }

    #[test]
    fn refuses_zip_slip_and_links() {
        let dir = tempfile::tempdir().unwrap();
        // Zip-slip: a zip entry that escapes the destination.
        let slip_zip = dir.path().join("slip.zip");
        build_zip(&slip_zip, &[("../evil.txt", b"evil")]);
        let (out, result) = run(&slip_zip, ArchiveFormat::Zip);
        assert!(result.is_err());
        assert!(!out.path().join("evil.txt").exists());
        assert!(!out.path().join("out").exists());

        // A tar entry with `..` is refused before anything is written.
        let slip_tar = dir.path().join("slip.tar");
        build_tar_slip(&slip_tar);
        let (out, result) = run(&slip_tar, ArchiveFormat::Tar);
        assert!(result.is_err());
        assert!(!out.path().join("evil.txt").exists());

        // Symlinks are refused in both formats, even when the target
        // would stay inside the destination.
        let link_zip = dir.path().join("link.zip");
        build_zip_symlink(&link_zip);
        let (_, result) = run(&link_zip, ArchiveFormat::Zip);
        assert!(result.is_err());

        let link_tar = dir.path().join("link.tar");
        build_tar_symlink(&link_tar);
        let (_, result) = run(&link_tar, ArchiveFormat::Tar);
        assert!(result.is_err());
    }

    #[test]
    fn caps_entries_and_total_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("a.zip");
        build_zip(
            &zip_path,
            &[("one.txt", b"0123456789"), ("two.txt", b"0123456789")],
        );
        // Entry cap: 2 entries do not fit in a limit of 1.
        let dest = dir.path().join("out1");
        fs::create_dir(&dest).unwrap();
        let result =
            extract_host_archive_with_limits(&zip_path, &dest, ArchiveFormat::Zip, 1, u64::MAX);
        assert!(result.is_err());
        assert!(!dest.exists());
        // Byte cap: 20 bytes do not fit in a limit of 10.
        let dest = dir.path().join("out2");
        fs::create_dir(&dest).unwrap();
        let result =
            extract_host_archive_with_limits(&zip_path, &dest, ArchiveFormat::Zip, usize::MAX, 10);
        let err = result.expect_err("byte cap refuses");
        assert!(err.to_string().contains("10 byte extraction limit"));
        assert!(!dest.exists());
    }
}
