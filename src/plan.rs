use crate::archive::{Entry, Kind};
use anyhow::{Context, Result};
use crc32fast::Hasher;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExistingKind {
    File,
    Dir,
    Symlink,
    Other,
}

#[derive(Clone, Copy, Debug)]
pub struct Existing {
    pub kind: ExistingKind,
}

#[derive(Clone, Debug)]
pub struct WriteOp {
    pub path: PathBuf,
    pub overwrite: bool,
}

#[derive(Debug, Default)]
pub struct Plan {
    /// Paths to remove, deepest-first.
    pub deletes: Vec<PathBuf>,
    /// Directories to create, shallowest-first.
    pub mkdirs: Vec<PathBuf>,
    /// Files/symlinks to create or replace.
    pub writes: Vec<WriteOp>,
    /// Identical files left untouched (content-wise) by `--skip-identical`.
    pub skipped: Vec<PathBuf>,
}

impl Plan {
    pub fn add_count(&self) -> usize {
        self.writes.iter().filter(|w| !w.overwrite).count()
    }

    pub fn overwrite_count(&self) -> usize {
        self.writes.iter().filter(|w| w.overwrite).count()
    }
}

/// Scan a directory tree without following symlinks.
pub fn scan_tree(root: &Path) -> Result<BTreeMap<PathBuf, Existing>> {
    let mut result = BTreeMap::new();
    if !root.exists() {
        return Ok(result);
    }

    let mut stack = vec![(root.to_path_buf(), PathBuf::new())];
    while let Some((dir, rel)) = stack.pop() {
        let entries =
            fs::read_dir(&dir).with_context(|| format!("scanning directory {}", dir.display()))?;
        for item in entries {
            let item = item?;
            let name = item.file_name();
            let rel_path = rel.join(&name);
            let meta = fs::symlink_metadata(item.path())
                .with_context(|| format!("reading metadata for {}", item.path().display()))?;
            let ft = meta.file_type();
            let kind = if ft.is_symlink() {
                ExistingKind::Symlink
            } else if ft.is_dir() {
                ExistingKind::Dir
            } else if ft.is_file() {
                ExistingKind::File
            } else {
                ExistingKind::Other
            };
            result.insert(rel_path.clone(), Existing { kind });
            if ft.is_dir() {
                stack.push((item.path(), rel_path));
            }
        }
    }

    Ok(result)
}

/// Compare the desired archive tree with the existing tree and produce a plan.
pub fn build_plan(
    desired: &BTreeMap<PathBuf, Entry>,
    existing: &BTreeMap<PathBuf, Existing>,
    existing_root: &Path,
    skip_identical: bool,
) -> Result<Plan> {
    let mut remove: BTreeSet<PathBuf> = BTreeSet::new();

    for (path, ex) in existing {
        match desired.get(path) {
            None => {
                remove.insert(path.clone());
            }
            Some(want) => {
                if ex.kind == ExistingKind::Dir && want.kind != Kind::Dir {
                    // A directory is being replaced by a file/symlink: remove its subtree.
                    for candidate in existing.keys() {
                        if candidate == path || candidate.starts_with(path) {
                            remove.insert(candidate.clone());
                        }
                    }
                } else if !same_kind(ex.kind, want.kind) {
                    remove.insert(path.clone());
                }
            }
        }
    }

    let mut mkdirs = Vec::new();
    let mut writes = Vec::new();
    let mut skipped = Vec::new();

    for (path, want) in desired {
        match want.kind {
            Kind::Dir => {
                let existing_dir = includes_dir(&remove, existing, path);
                if !existing_dir {
                    mkdirs.push(path.clone());
                }
            }
            Kind::File | Kind::Symlink => {
                let existing_entry = existing.get(path);
                let overwrite = existing_entry.is_some();
                let identical = skip_identical
                    && want.kind == Kind::File
                    && existing_entry.is_some_and(|ex| ex.kind == ExistingKind::File)
                    && same_file_content(&existing_root.join(path), want)?;
                if identical {
                    skipped.push(path.clone());
                } else {
                    writes.push(WriteOp {
                        path: path.clone(),
                        overwrite,
                    });
                }
            }
        }
    }

    let mut deletes: Vec<PathBuf> = remove.into_iter().collect();
    deletes.sort_by(|a, b| depth(b).cmp(&depth(a)).then_with(|| a.cmp(b)));
    mkdirs.sort_by(|a, b| depth(a).cmp(&depth(b)).then_with(|| a.cmp(b)));
    writes.sort_by(|a, b| a.path.cmp(&b.path));

    Ok(Plan {
        deletes,
        mkdirs,
        writes,
        skipped,
    })
}

fn includes_dir(
    remove: &BTreeSet<PathBuf>,
    existing: &BTreeMap<PathBuf, Existing>,
    path: &Path,
) -> bool {
    existing
        .get(path)
        .is_some_and(|ex| ex.kind == ExistingKind::Dir)
        && !remove.contains(path)
}

fn same_kind(existing: ExistingKind, desired: Kind) -> bool {
    matches!(
        (existing, desired),
        (ExistingKind::Dir, Kind::Dir)
            | (ExistingKind::File, Kind::File)
            | (ExistingKind::Symlink, Kind::Symlink)
    )
}

fn same_file_content(path: &Path, wanted: &Entry) -> Result<bool> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
    };
    if meta.len() != wanted.size {
        return Ok(false);
    }

    let mut file = fs::File::open(path).with_context(|| format!("hashing {}", path.display()))?;
    let mut hasher = Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize() == wanted.crc32)
}

fn depth(path: &Path) -> usize {
    path.components().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file() -> Entry {
        Entry {
            kind: Kind::File,
            index: Some(0),
            mode: Some(0o644),
            mtime: None,
            size: 1,
            crc32: 0,
            link_target: None,
        }
    }

    fn dir() -> Entry {
        Entry {
            kind: Kind::Dir,
            index: None,
            mode: Some(0o755),
            mtime: None,
            size: 0,
            crc32: 0,
            link_target: None,
        }
    }

    fn existing(paths: &[(&str, ExistingKind)]) -> BTreeMap<PathBuf, Existing> {
        paths
            .iter()
            .map(|(path, kind)| (PathBuf::from(path), Existing { kind: *kind }))
            .collect()
    }

    #[test]
    fn plans_create_overwrite_delete_and_type_changes() {
        let mut desired = BTreeMap::new();
        desired.insert(PathBuf::from("keep.txt"), file());
        desired.insert(PathBuf::from("new/added.txt"), file());
        desired.insert(PathBuf::from("new"), dir());
        desired.insert(PathBuf::from("swap"), file());

        let current = existing(&[
            ("keep.txt", ExistingKind::File),
            ("old/deep/gone.txt", ExistingKind::File),
            ("old/deep", ExistingKind::Dir),
            ("old", ExistingKind::Dir),
            ("swap", ExistingKind::Dir),
            ("swap/child.txt", ExistingKind::File),
            ("new", ExistingKind::Dir),
        ]);

        let plan = build_plan(&desired, &current, Path::new("/nonexistent"), false).unwrap();
        assert_eq!(plan.add_count(), 1);
        assert_eq!(plan.overwrite_count(), 2);
        assert!(plan.mkdirs.is_empty());

        let delete_names: Vec<_> = plan
            .deletes
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            delete_names,
            vec![
                "old/deep/gone.txt",
                "old/deep",
                "swap/child.txt",
                "old",
                "swap"
            ]
        );
    }

    #[test]
    fn creates_missing_directories_shallow_first() {
        let mut desired = BTreeMap::new();
        desired.insert(PathBuf::from("a"), dir());
        desired.insert(PathBuf::from("a/b"), dir());
        desired.insert(PathBuf::from("a/b/file.txt"), file());

        let plan =
            build_plan(&desired, &BTreeMap::new(), Path::new("/nonexistent"), false).unwrap();
        let dirs: Vec<_> = plan
            .mkdirs
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        assert_eq!(dirs, vec!["a", "a/b"]);
        assert_eq!(plan.add_count(), 1);
    }
}
