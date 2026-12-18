use crate::archive::{Entry, Kind};
use crate::plan::Plan;
use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::fs::{self, File, FileTimes, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use zip::ZipArchive;

const FICLONE: libc::c_ulong = 0x4004_9409;

/// Recursively copy `src` to `dst`, preserving symlinks, permissions and
/// timestamps. Regular files use a copy-on-write reflink when the filesystem
/// supports it, with a byte-for-byte fallback.
pub fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(src)
        .with_context(|| format!("reading template metadata {}", src.display()))?;
    if !meta.file_type().is_dir() {
        bail!("template is not a directory: {}", src.display());
    }
    fs::create_dir_all(dst)
        .with_context(|| format!("creating working directory {}", dst.display()))?;
    copy_dir_contents(src, dst)?;
    apply_fs_meta(dst, &meta)?;
    Ok(())
}

fn copy_dir_contents(src: &Path, dst: &Path) -> Result<()> {
    for item in fs::read_dir(src).with_context(|| format!("reading {}", src.display()))? {
        let item = item?;
        let from = item.path();
        let to = dst.join(item.file_name());
        let meta = fs::symlink_metadata(&from)
            .with_context(|| format!("reading metadata {}", from.display()))?;
        let ft = meta.file_type();

        if ft.is_dir() {
            fs::create_dir(&to).with_context(|| format!("creating {}", to.display()))?;
            copy_dir_contents(&from, &to)?;
            apply_fs_meta(&to, &meta)?;
        } else if ft.is_symlink() {
            let target = fs::read_link(&from)?;
            symlink(&target, &to).with_context(|| format!("creating symlink {}", to.display()))?;
        } else if ft.is_file() {
            copy_regular_file(&from, &to, &meta)?;
        } else {
            bail!("unsupported file type in template: {}", from.display());
        }
    }
    Ok(())
}

fn copy_regular_file(src: &Path, dst: &Path, meta: &fs::Metadata) -> Result<()> {
    match try_reflink(src, dst) {
        Ok(()) => {}
        Err(_) => {
            let _ = fs::remove_file(dst);
            fs::copy(src, dst)
                .with_context(|| format!("copying {} to {}", src.display(), dst.display()))?;
        }
    }
    apply_fs_meta(dst, meta)?;
    Ok(())
}

fn try_reflink(src: &Path, dst: &Path) -> io::Result<()> {
    let source = File::open(src)?;
    let dest = OpenOptions::new().write(true).create_new(true).open(dst)?;
    // SAFETY: both fds are open file descriptors; FICLONE takes the source fd as arg.
    let result = unsafe { libc::ioctl(dest.as_raw_fd(), FICLONE, source.as_raw_fd()) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn apply_fs_meta(path: &Path, meta: &fs::Metadata) -> Result<()> {
    fs::set_permissions(path, meta.permissions())
        .with_context(|| format!("setting permissions on {}", path.display()))?;
    let times = FileTimes::new()
        .set_accessed(meta.accessed()?)
        .set_modified(meta.modified()?);
    fs::set_times(path, times)
        .with_context(|| format!("setting timestamps on {}", path.display()))?;
    Ok(())
}

fn apply_entry_meta(path: &Path, entry: &Entry, default_mode: Option<u32>) -> Result<()> {
    let mode = entry.mode.or(default_mode);
    if let Some(mode) = mode {
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .with_context(|| format!("setting permissions on {}", path.display()))?;
    }
    if let Some(seconds) = entry.mtime {
        let mtime = UNIX_EPOCH + Duration::from_secs(seconds.max(0) as u64);
        let times = FileTimes::new().set_modified(mtime);
        fs::set_times(path, times)
            .with_context(|| format!("setting mtime on {}", path.display()))?;
    }
    Ok(())
}

/// Create a timestamped copy of the working directory before mutating it.
pub fn create_backup(out: &Path, backup_dir: &Path) -> Result<PathBuf> {
    fs::create_dir_all(backup_dir)
        .with_context(|| format!("creating backup directory {}", backup_dir.display()))?;
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("system clock is before Unix epoch")?
        .as_secs();

    let mut dest = backup_dir.join(format!("fastzip-{seconds}"));
    let mut suffix = 1;
    while dest.exists() {
        dest = backup_dir.join(format!("fastzip-{seconds}-{suffix}"));
        suffix += 1;
    }

    copy_tree(out, &dest)?;
    Ok(dest)
}

/// Execute a plan against the working directory.
pub fn execute_plan(
    plan: &Plan,
    desired: &BTreeMap<PathBuf, Entry>,
    archive_path: &Path,
    out: &Path,
) -> Result<()> {
    let archive_file = File::open(archive_path)
        .with_context(|| format!("opening archive {}", archive_path.display()))?;
    let mut archive = ZipArchive::new(archive_file).context("reading zip archive")?;

    // 1. Remove stale paths and type conflicts, deepest-first.
    for rel in &plan.deletes {
        let path = out.join(rel);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err).with_context(|| format!("stat {}", path.display())),
        };
        if meta.file_type().is_dir() {
            fs::remove_dir(&path)
                .with_context(|| format!("removing directory {}", path.display()))?;
        } else {
            fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        }
    }

    // 2. Create missing directories, shallowest-first.
    for rel in &plan.mkdirs {
        let path = out.join(rel);
        fs::create_dir(&path).with_context(|| format!("creating directory {}", path.display()))?;
    }

    // 3. Extract files and symlinks to temporary names, then rename into place.
    let pid = std::process::id();
    let mut sequence = 0u64;
    for op in &plan.writes {
        let rel = &op.path;
        let dest = out.join(rel);
        let parent = dest
            .parent()
            .with_context(|| format!("path has no parent: {}", dest.display()))?;
        let entry = desired
            .get(rel)
            .with_context(|| format!("missing archive plan entry {rel:?}"))?;

        match entry.kind {
            Kind::File => {
                let index = entry
                    .index
                    .with_context(|| format!("archive entry {rel:?} has no index"))?;
                let mut zip_entry = archive
                    .by_index(index)
                    .with_context(|| format!("reading zip entry #{index} ({rel:?})"))?;
                let tmp = parent.join(format!(".fastzip.tmp.{pid}.{sequence}"));
                sequence += 1;

                let result = (|| -> Result<()> {
                    let mut file = OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&tmp)
                        .with_context(|| format!("creating temp file {}", tmp.display()))?;
                    io::copy(&mut zip_entry, &mut file)
                        .with_context(|| format!("extracting {rel:?}"))?;
                    file.flush()?;
                    drop(file);
                    apply_entry_meta(&tmp, entry, Some(0o644))?;
                    fs::rename(&tmp, &dest)
                        .with_context(|| format!("replacing {}", dest.display()))?;
                    Ok(())
                })();
                if result.is_err() {
                    let _ = fs::remove_file(&tmp);
                }
                result?;
            }
            Kind::Symlink => {
                let target = entry
                    .link_target
                    .as_ref()
                    .with_context(|| format!("symlink {rel:?} has no target"))?;
                let tmp = parent.join(format!(".fastzip.tmp.link.{pid}.{sequence}"));
                sequence += 1;
                let _ = fs::remove_file(&tmp);
                symlink(target, &tmp)
                    .with_context(|| format!("creating symlink {}", tmp.display()))?;
                if let Err(err) = fs::rename(&tmp, &dest) {
                    let _ = fs::remove_file(&tmp);
                    return Err(err).with_context(|| format!("replacing {}", dest.display()));
                }
            }
            Kind::Dir => bail!("internal error: directory included in write plan: {rel:?}"),
        }
    }

    // 4. Refresh metadata on files skipped by `--skip-identical`.
    for rel in &plan.skipped {
        let entry = desired
            .get(rel)
            .with_context(|| format!("missing archive plan entry {rel:?}"))?;
        apply_entry_meta(&out.join(rel), entry, None)?;
    }

    // 5. Apply directory metadata after children exist, deepest-first.
    let mut dirs: Vec<&PathBuf> = desired
        .iter()
        .filter(|(_, entry)| {
            entry.kind == Kind::Dir && (entry.mode.is_some() || entry.mtime.is_some())
        })
        .map(|(path, _)| path)
        .collect();
    dirs.sort_by(|a, b| {
        b.components()
            .count()
            .cmp(&a.components().count())
            .then(a.cmp(b))
    });
    for rel in dirs {
        let entry = &desired[rel];
        apply_entry_meta(&out.join(rel), entry, None)?;
    }

    Ok(())
}
