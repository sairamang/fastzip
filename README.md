# fastzip

Template-based zip extraction/sync for Linux, written in Rust.

`fastzip` extracts a zip archive into a working folder that starts as a copy of
a previously extracted **template** folder. Instead of wiping and recreating the
whole tree, it reconciles the working folder against the archive:

- path in both archive and working folder → overwrite
- path only in archive → add
- path only in working folder → delete

The template folder itself is **never modified**. It stays as a backup/reference,
while changes are applied to the working copy.

## Build

```bash
cargo build --release
# binary: target/release/fastzip
```

## Usage

```bash
fastzip <ARCHIVE> --templ <TEMPLATE_DIR> [--out <WORK_DIR>]
```

If `--out` is omitted it defaults to `<TEMPLATE_DIR>.work`.

Example:

```bash
# Template is a previously extracted folder
fastzip release-v2.zip --templ ./extracted-v1 --out ./work

# Later runs update the same working folder
fastzip release-v3.zip --templ ./extracted-v1 --out ./work
```

### Options

| Flag | Description |
|---|---|
| `--templ <DIR>` | Read-only template folder. Never modified. |
| `--out <DIR>` | Working output folder. Created from the template on first run. |
| `--backup <DIR>` | Snapshot the current working folder before changing it. |
| `--dry-run` | Print planned actions without writing anything. |
| `--skip-identical` | Skip rewriting files whose size and CRC32 already match the archive. |

## Behaviour

- Matching relative paths are synced to the archive contents.
- Type changes are handled (file ↔ directory ↔ symlink).
- Stale files, symlinks and directories not present in the archive are removed.
- Unsafe archive paths (absolute paths, `..`, NUL bytes) are rejected.
- Regular files are extracted to a temporary file in the same directory and
  atomically renamed into place.
- Permissions, modification times and symlinks are restored from the archive
  where available.
- On first use, the working copy is created with a copy-on-write reflink
  (`FICLONE`) when the filesystem supports it, falling back to a normal copy.

## Development

```bash
cargo test
cargo fmt
cargo clippy

# Benchmark against Info-ZIP unzip using local files (all <= 30 MiB)
python3 bench/benchmark.py --trials 3
```

Benchmark results are in [`bench/RESULTS.md`](bench/RESULTS.md).

## Current scope

- Linux only (uses Unix permissions, symlinks and `ioctl(FICLONE)`).
- Supports zip deflate; encrypted archives and special filesystem metadata
  (ownership, xattrs, ACLs) are not handled yet.
