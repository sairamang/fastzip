# fastzip benchmark

Benchmark of `fastzip` (release build) against Info-ZIP `unzip 6.00` using files
already present on this machine. Every source file is <= 30 MiB.

## Environment and method

- Linux `6.17.0` aarch64, filesystem `f2fs` (this sandbox was ~92% full)
- Warm page cache; each measurement is wall-clock time of the whole command
- 3 measured runs after 1 warmup run; medians shown below
- Archives created with Python `zipfile`, deflate level 6 unless marked stored
- `fastzip`: `/root/fastzip/target/release/fastzip`
- `unzip`: `/data/data/com.termux/files/usr/bin/unzip` (UnZip 6.00)
- Raw samples and archive metadata: [`results.json`](results.json)

### Datasets

| Dataset | Source | Files | Raw size | Zip size |
|---|---|---:|---:|---:|
| `small_many` | 300 files from `node_modules/three/src` | 300 | 1.9 MiB | 0.55 MiB deflate / 1.97 MiB stored |
| `large` | `libvk_swiftshader.so` (23.1 MiB), `rustup` (19.2 MiB), `typescript.js` (8.7 MiB) | 3 | 51.0 MiB | 17.0 MiB deflate |
| `mixed` | `calculator-pwa` sources + `rustup` + `typescript.js` | 36 | 28.1 MiB | 9.5 MiB deflate |

Max single file size used: **23.1 MiB** (limit: 30 MiB).

The `small_v1 -> small_v2` update deletes 30 files, changes 14, adds 34, and
leaves 256 unchanged.

## Results (median seconds)

### Fresh extraction (empty template, clean output directory)

| Dataset / archive | fastzip | unzip | fastzip speedup |
|---|---:|---:|---:|
| `small_many` / deflate | 1.456 | 2.547 | 1.75x |
| `small_many` / stored | 0.741 | 0.895 | 1.21x |
| `large` / deflate | 0.456 | 1.019 | 2.23x |
| `mixed` / deflate | 0.263 | 0.471 | 1.79x |

### Re-extracting the same archive over an existing output

| Dataset | Tool / mode | Median (s) | Comparison |
|---|---|---:|---|
| `small_many` | `fastzip` default overwrite | 1.619 | 1.24x faster than unzip |
| `small_many` | `fastzip --skip-identical` | 1.661 | slightly slower than default |
| `small_many` | `unzip -o` | 2.015 | baseline |
| `large` | `fastzip` default overwrite | 0.432 | 1.91x faster than unzip |
| `large` | `fastzip --skip-identical` | **0.046** | **17.9x faster than unzip** (9.4x faster than fastzip default) |
| `large` | `unzip -o` | 0.824 | baseline |

### Incremental update `small_v1 -> small_v2` into existing output

| Tool / mode | Median (s) | Notes |
|---|---:|---|
| `fastzip` default sync | 1.381 | overwrites matching, adds 34, deletes 30 |
| `fastzip --skip-identical` sync | 1.869 | hashing tiny files costs more than rewriting them here |
| `unzip` clean re-extract (`rm -rf` + unzip) | 2.338 | standard unzip cannot delete stale files |

### First run using a populated template copy

`fastzip` copies the populated template into the working folder before syncing
when `--out` does not exist. This sandbox's `f2fs` does not support reflink
(`cp --reflink=always` fails with `Operation not supported`), so the copy falls
back to a full byte copy.

| Tool / mode | Median (s) | Notes |
|---|---:|---|
| `fastzip` template copy + default sync | 5.112 | copy overhead dominates |
| `fastzip` template copy + `--skip-identical` sync | 5.628 | copy overhead + CRC checks |
| `unzip` clean re-extract | 2.452 | baseline |

## Takeaways

- **Fresh extraction:** `fastzip` was consistently faster than `unzip` here,
  especially for many small files and deflated data. With stored archives the
  gap narrows because data writes dominate and there is no decompression to save.
- **`--skip-identical`:** a big win for large unchanged files (0.046 s vs
  0.824 s), but not useful for very small files: CRC verification and metadata
  updates cost more than simply overwriting 1.9 MiB of tiny files.
- **Incremental update:** `fastzip` sync gives mirror semantics (including
  deletes) in 1.381 s vs 2.338 s for a clean `unzip` re-extract; default
  overwrite beat `--skip-identical` on this small-file workload.
- **Template copy cost matters:** creating a fresh `--out` from a populated
  template is slower on non-CoW filesystems. Reuse the same `--out` between runs
  to avoid paying the copy cost every time. On CoW filesystems the reflink path
  should avoid this penalty, but that was not testable on this filesystem.

These numbers are specific to this sandbox's slow per-file `f2fs` workload and
warm-cache setup; treat them as relative guidance rather than universal
throughput figures.
