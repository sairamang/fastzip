use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::File;
use std::io::Read;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use zip::ZipArchive;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    Symlink,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub kind: Kind,
    /// Index in the zip archive for regular files.
    pub index: Option<usize>,
    pub mode: Option<u32>,
    pub mtime: Option<i64>,
    pub size: u64,
    pub crc32: u32,
    pub link_target: Option<PathBuf>,
}

/// Read the archive index into a desired filesystem tree.
///
/// All paths are normalized to relative paths. Unsafe entries (absolute paths,
/// `..` components, NUL bytes) are rejected. Parent directories are added
/// implicitly so every non-directory entry always has a directory in the map.
pub fn read_archive(path: &Path) -> Result<BTreeMap<PathBuf, Entry>> {
    let file = File::open(path).with_context(|| format!("opening archive {}", path.display()))?;
    let mut archive = ZipArchive::new(file).context("reading zip archive")?;
    let mut entries = BTreeMap::new();

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .with_context(|| format!("reading zip entry #{i}"))?;
        let raw_name = entry.name().to_string();
        let Some(rel) = normalize_entry_path(&raw_name)? else {
            continue;
        };

        let kind = if entry.is_dir() {
            Kind::Dir
        } else if entry.is_symlink() {
            Kind::Symlink
        } else {
            Kind::File
        };

        let mode = entry.unix_mode().map(|m| m & 0o7777).filter(|m| *m != 0);
        let mtime = entry.last_modified().and_then(zip_datetime_to_unix);

        let mut link_target = None;
        if kind == Kind::Symlink {
            let mut target = Vec::new();
            entry
                .read_to_end(&mut target)
                .with_context(|| format!("reading symlink target for {rel:?}"))?;
            link_target = Some(PathBuf::from(OsString::from_vec(target)));
        }

        let parsed = Entry {
            kind,
            index: if kind == Kind::File { Some(i) } else { None },
            mode,
            mtime,
            size: entry.size(),
            crc32: entry.crc32(),
            link_target,
        };

        if entries.insert(rel.clone(), parsed).is_some() {
            eprintln!(
                "warning: duplicate archive entry {:?}; using the last one",
                rel
            );
        }
    }

    // Add implicit parent directories and reject file/directory conflicts.
    let paths: Vec<PathBuf> = entries.keys().cloned().collect();
    let mut missing_dirs = Vec::new();
    for path in &paths {
        let mut current = path.parent();
        while let Some(ancestor) = current {
            if ancestor.as_os_str().is_empty() {
                break;
            }
            match entries.get(ancestor) {
                Some(entry) if entry.kind != Kind::Dir => {
                    bail!(
                        "archive path conflict: {:?} is not a directory but contains {:?}",
                        ancestor,
                        path
                    );
                }
                Some(_) => {}
                None => missing_dirs.push(ancestor.to_path_buf()),
            }
            current = ancestor.parent();
        }
    }
    for dir in missing_dirs {
        entries.entry(dir).or_insert_with(|| Entry {
            kind: Kind::Dir,
            index: None,
            mode: None,
            mtime: None,
            size: 0,
            crc32: 0,
            link_target: None,
        });
    }

    Ok(entries)
}

/// Convert a zip entry name to a safe relative path.
pub fn normalize_entry_path(raw: &str) -> Result<Option<PathBuf>> {
    if raw.contains('\0') {
        bail!("archive entry contains a NUL byte: {raw:?}");
    }
    let trimmed = raw.trim_start_matches("./");
    if trimmed.starts_with('/') {
        bail!("absolute path in archive: {raw:?}");
    }

    let mut out = PathBuf::new();
    for part in raw.split('/') {
        match part {
            "" | "." => {}
            ".." => bail!("path traversal in archive: {raw:?}"),
            part => out.push(part),
        }
    }

    if out.as_os_str().is_empty() {
        Ok(None)
    } else {
        Ok(Some(out))
    }
}

fn zip_datetime_to_unix(dt: zip::DateTime) -> Option<i64> {
    let year = dt.year() as i32;
    let month = dt.month() as i32;
    let day = dt.day() as i32;
    let hour = dt.hour() as i32;
    let minute = dt.minute() as i32;
    let second = dt.second() as i32;

    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }

    // SAFETY: zeroed tm is valid, and mktime only reads/writes the provided tm.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = year - 1900;
    tm.tm_mon = month - 1;
    tm.tm_mday = day;
    tm.tm_hour = hour;
    tm.tm_min = minute;
    tm.tm_sec = second;
    tm.tm_isdst = -1;

    let timestamp = unsafe { libc::mktime(&mut tm) };
    if timestamp == -1 {
        None
    } else {
        Some(timestamp as i64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_safe_paths() {
        assert_eq!(
            normalize_entry_path("a/./b//c.txt").unwrap(),
            Some(PathBuf::from("a/b/c.txt"))
        );
        assert_eq!(
            normalize_entry_path("./a").unwrap(),
            Some(PathBuf::from("a"))
        );
        assert_eq!(normalize_entry_path("./").unwrap(), None);
    }

    #[test]
    fn rejects_unsafe_paths() {
        assert!(normalize_entry_path("../escape").is_err());
        assert!(normalize_entry_path("a/../../escape").is_err());
        assert!(normalize_entry_path("/etc/passwd").is_err());
        assert!(normalize_entry_path("a\0b").is_err());
    }
}
