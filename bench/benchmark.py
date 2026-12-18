#!/usr/bin/env python3
"""Benchmark fastzip against Info-ZIP unzip using files already on this machine.

Every source file is checked to be <= 30 MiB. Archives are built with Python's
zipfile module (deflate level 6 unless noted). All timings are wall-clock and
run with warm page cache.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import stat
import statistics
import subprocess
import sys
import time
import zipfile
from pathlib import Path

MAX_FILE_SIZE = 30 * 1024 * 1024
FASTZIP = Path("/root/fastzip/target/release/fastzip")
UNZIP = shutil.which("unzip") or "/data/data/com.termux/files/usr/bin/unzip"
WORK_DIR = Path("/tmp/opencode/fastzip-bench")

SMALL_TREE = Path("/root/tirupati-darshan/node_modules/three/src")
SMALL_FILE_LIMIT = 300
MIXED_TREE = Path("/root/calculator-pwa")
LARGE_FILES = [
    (
        "libvk_swiftshader.so",
        Path(
            "/root/.cache/ms-playwright/chromium_headless_shell-1148/"
            "chrome-linux/libvk_swiftshader.so"
        ),
    ),
    ("rustup", Path("/root/.cargo/bin/rustup")),
    (
        "typescript.js",
        Path("/root/tirupati-darshan/node_modules/typescript/lib/typescript.js"),
    ),
]


def scan_tree(root: Path, exclude_dirs: set[str] | None = None):
    exclude_dirs = exclude_dirs or set()
    entries = []

    def walk(directory: Path, rel_prefix: str):
        for item in sorted(os.scandir(directory), key=lambda e: e.name):
            rel = f"{rel_prefix}/{item.name}" if rel_prefix else item.name
            st = os.lstat(item.path)
            mode = st.st_mode
            if stat.S_ISLNK(mode):
                try:
                    target = os.readlink(item.path)
                except OSError as exc:
                    # Some overlay/proot mounts report dangling type bits; fall back to lstat.
                    if stat.S_ISREG(mode):
                        if st.st_size > MAX_FILE_SIZE:
                            raise RuntimeError(
                                f"source file exceeds 30 MiB: {item.path} ({st.st_size})"
                            )
                        entries.append(("file", rel, Path(item.path)))
                        continue
                    raise RuntimeError(f"cannot read symlink {item.path}: {exc}")
                entries.append(("symlink", rel, target))
            elif stat.S_ISDIR(mode):
                if item.name in exclude_dirs:
                    continue
                walk(Path(item.path), rel)
            elif stat.S_ISREG(mode):
                if st.st_size > MAX_FILE_SIZE:
                    raise RuntimeError(f"source file exceeds 30 MiB: {item.path} ({st.st_size})")
                entries.append(("file", rel, Path(item.path)))
            else:
                raise RuntimeError(f"unsupported source entry: {item.path} mode={oct(mode)}")

    walk(root, "")
    return entries


def add_symlink(zf: zipfile.ZipFile, arcname: str, target: str):
    zi = zipfile.ZipInfo(arcname, date_time=(2024, 1, 1, 0, 0, 0))
    zi.create_system = 3
    zi.external_attr = 0o120777 << 16
    zi.compress_type = zf.compression
    zf.writestr(zi, target)


def add_file(zf: zipfile.ZipFile, arcname: str, path: Path):
    size = path.stat().st_size
    if size > MAX_FILE_SIZE:
        raise RuntimeError(f"source file exceeds 30 MiB: {path} ({size})")
    zf.write(path, arcname, compress_type=zf.compression)


def add_bytes(zf: zipfile.ZipFile, arcname: str, data: bytes, mode: int = 0o644):
    zi = zipfile.ZipInfo(arcname, date_time=(2024, 1, 1, 0, 0, 0))
    zi.create_system = 3
    zi.external_attr = ((0o100000 | mode) & 0xFFFF) << 16
    zi.compress_type = zf.compression
    zf.writestr(zi, data)


def build_archive(path: Path, entries, compression):
    if path.exists():
        path.unlink()
    compresslevel = 6 if compression == zipfile.ZIP_DEFLATED else None
    with zipfile.ZipFile(
        path, "w", compression=compression, compresslevel=compresslevel
    ) as zf:
        for kind, arcname, value in entries:
            if kind == "symlink":
                add_symlink(zf, arcname, value)
            else:
                add_file(zf, arcname, value)
    return path


def archive_info(path: Path):
    files = 0
    symlinks = 0
    uncompressed = 0
    with zipfile.ZipFile(path) as zf:
        for info in zf.infolist():
            if info.is_dir():
                continue
            mode = (info.external_attr >> 16) & 0o170000
            if mode == 0o120000:
                symlinks += 1
            else:
                files += 1
            uncompressed += info.file_size
    return {
        "path": path.name,
        "archive_bytes": path.stat().st_size,
        "uncompressed_bytes": uncompressed,
        "files": files,
        "symlinks": symlinks,
    }


def build_v2_archive(small_entries, calc_entries, path: Path):
    calc_files = [value for kind, _, value in calc_entries if kind == "file"]
    calc_blobs = [p.read_bytes() for p in calc_files]

    kept = []
    deleted = 0
    for i, entry in enumerate(small_entries):
        if i % 10 == 0:
            deleted += 1
            continue
        kept.append(entry)

    changed = 0
    added = len(calc_entries)
    with zipfile.ZipFile(path, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
        blob_index = 0
        for i, (kind, arcname, value) in enumerate(kept):
            if kind == "file" and i % 20 == 5:
                original = value.read_bytes()
                for _ in range(len(calc_blobs)):
                    candidate = calc_blobs[blob_index % len(calc_blobs)]
                    blob_index += 1
                    if candidate != original:
                        add_bytes(zf, arcname, candidate, mode=0o644)
                        changed += 1
                        break
                else:
                    add_file(zf, arcname, value)
            elif kind == "symlink":
                add_symlink(zf, arcname, value)
            else:
                add_file(zf, arcname, value)

        for kind, arcname, value in calc_entries:
            new_name = f"new_calc/{arcname}"
            if kind == "symlink":
                add_symlink(zf, new_name, value)
            else:
                add_file(zf, new_name, value)

    unchanged = len(kept) - changed
    stats = {
        "deleted": deleted,
        "changed": changed,
        "added": added,
        "unchanged": unchanged,
    }
    return stats


def run_checked(cmd, stdout=subprocess.DEVNULL):
    result = subprocess.run(
        [str(part) for part in cmd],
        stdout=stdout,
        stderr=subprocess.PIPE,
        text=True,
    )
    if result.returncode != 0:
        raise RuntimeError(
            f"command failed ({result.returncode}): {' '.join(map(str, cmd))}\n"
            f"{result.stderr}"
        )


def summarize(samples):
    return {
        "median": statistics.median(samples),
        "mean": statistics.mean(samples),
        "min": min(samples),
        "max": max(samples),
        "samples": samples,
    }


def timed_case(cmd, trials: int, init=None, reset=None):
    if init:
        init()
    samples = []
    for i in range(trials + 1):  # first run is warmup
        if reset:
            reset()
        start = time.perf_counter()
        run_checked(cmd)
        elapsed = time.perf_counter() - start
        if i > 0:
            samples.append(elapsed)
    return summarize(samples)


def fresh_cmd(tool: str, archive: Path, out: Path, template: Path, extra=()):
    if tool == "fastzip":
        return [FASTZIP, archive, "--templ", template, "--out", out, *extra]
    return [UNZIP, "-q", "-o", archive, "-d", out]


def reset_empty_dir(path: Path):
    if path.exists():
        shutil.rmtree(path)
    path.mkdir(parents=True)


def copy_tree(src: Path, dst: Path):
    if dst.exists():
        shutil.rmtree(dst)
    shutil.copytree(src, dst, symlinks=True, copy_function=shutil.copy2)


def tree_manifest(root: Path):
    items = {}

    def walk(directory: Path, prefix: str):
        for item in os.scandir(directory):
            rel = f"{prefix}/{item.name}" if prefix else item.name
            st = os.lstat(item.path)
            mode = st.st_mode
            if stat.S_ISLNK(mode):
                try:
                    items[rel] = ("symlink", os.readlink(item.path))
                except OSError:
                    if stat.S_ISREG(mode):
                        p = Path(item.path)
                        items[rel] = (
                            "file",
                            st.st_size,
                            hashlib.sha256(p.read_bytes()).hexdigest(),
                        )
                        continue
                    raise
            elif stat.S_ISDIR(mode):
                walk(Path(item.path), rel)
            elif stat.S_ISREG(mode):
                p = Path(item.path)
                items[rel] = (
                    "file",
                    st.st_size,
                    hashlib.sha256(p.read_bytes()).hexdigest(),
                )
            else:
                items[rel] = ("other", oct(mode))

    walk(root, "")
    return items


def validate_archive(archive: Path, work: Path, template: Path):
    """Run both extractors into fresh dirs and check identical content trees."""
    a = work / "validate-fastzip"
    b = work / "validate-unzip"
    for path in (a, b):
        if path.exists():
            shutil.rmtree(path)
    reset_empty_dir(template)
    run_checked([FASTZIP, archive, "--templ", template, "--out", a])
    run_checked([UNZIP, "-q", "-o", archive, "-d", b])
    manifest_a = tree_manifest(a)
    manifest_b = tree_manifest(b)
    if manifest_a != manifest_b:
        only_a = sorted(set(manifest_a) - set(manifest_b))
        only_b = sorted(set(manifest_b) - set(manifest_a))
        diff = sorted(
            k for k in set(manifest_a) & set(manifest_b) if manifest_a[k] != manifest_b[k]
        )
        raise RuntimeError(
            f"tree mismatch for {archive.name}: only fastzip={only_a[:5]} "
            f"only unzip={only_b[:5]} differing={diff[:5]}"
        )
    shutil.rmtree(a)
    shutil.rmtree(b)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--trials", type=int, default=3)
    parser.add_argument("--work", type=Path, default=WORK_DIR)
    parser.add_argument("--json", type=Path, default=Path("/root/fastzip/bench/results.json"))
    args = parser.parse_args()

    trials = args.trials
    work = args.work
    if work.exists():
        shutil.rmtree(work)
    work.mkdir(parents=True)

    print("Collecting source files...", flush=True)
    small_all = scan_tree(SMALL_TREE)
    small_entries = small_all[:SMALL_FILE_LIMIT]
    calc_entries = scan_tree(MIXED_TREE, exclude_dirs={".git"})
    mixed_entries = calc_entries + [
        ("file", "large/rustup", LARGE_FILES[1][1]),
        ("file", "large/typescript.js", LARGE_FILES[2][1]),
    ]
    large_entries = [("file", arcname, path) for arcname, path in LARGE_FILES]

    archives = {}
    print("Building archives...", flush=True)
    archives["small_deflate"] = build_archive(
        work / "small_deflate.zip", small_entries, zipfile.ZIP_DEFLATED
    )
    archives["small_stored"] = build_archive(
        work / "small_stored.zip", small_entries, zipfile.ZIP_STORED
    )
    archives["large_deflate"] = build_archive(
        work / "large_deflate.zip", large_entries, zipfile.ZIP_DEFLATED
    )
    archives["mixed_deflate"] = build_archive(
        work / "mixed_deflate.zip", mixed_entries, zipfile.ZIP_DEFLATED
    )
    archives["small_v1"] = build_archive(
        work / "small_v1.zip", small_entries, zipfile.ZIP_DEFLATED
    )
    v2_stats = build_v2_archive(small_entries, calc_entries, work / "small_v2.zip")
    archives["small_v2"] = work / "small_v2.zip"

    info = {key: archive_info(path) for key, path in archives.items()}
    for key, value in info.items():
        print(
            f"  {key}: {value['files']} files, {value['symlinks']} symlinks, "
            f"{value['uncompressed_bytes'] / 1048576:.1f} MiB raw, "
            f"{value['archive_bytes'] / 1048576:.1f} MiB zip",
            flush=True,
        )
    print(f"  small_v2 delta: {v2_stats}", flush=True)

    empty_template = work / "empty-template"
    empty_template.mkdir()

    print("Validating fresh extraction trees...", flush=True)
    for key in ("small_deflate", "large_deflate", "mixed_deflate", "small_v2"):
        validate_archive(archives[key], work, empty_template)

    results = []

    def record(dataset, case, tool, summary):
        results.append(
            {"dataset": dataset, "case": case, "tool": tool, **summary}
        )
        print(
            f"  {dataset:10s} {case:30s} {tool:16s} "
            f"median={summary['median']:.3f}s mean={summary['mean']:.3f}s",
            flush=True,
        )

    # ------------------------------------------------------------------
    # Case 1: fresh extraction, empty template, small files (deflate + stored)
    # ------------------------------------------------------------------
    for archive_key, case_name, dataset_name in [
        ("small_deflate", "fresh_extract_deflate", "small_many"),
        ("small_stored", "fresh_extract_stored", "small_many"),
        ("large_deflate", "fresh_extract_deflate", "large"),
        ("mixed_deflate", "fresh_extract_deflate", "mixed"),
    ]:
        archive = archives[archive_key]
        for tool in ("fastzip", "unzip"):
            out = work / f"out-fresh-{archive_key}-{tool}"
            record(
                dataset_name,
                case_name,
                tool,
                timed_case(
                    fresh_cmd(tool, archive, out, empty_template),
                    trials,
                    init=lambda out=out: (shutil.rmtree(out, ignore_errors=True)),
                    reset=lambda out=out: (shutil.rmtree(out, ignore_errors=True)),
                ),
            )

    # ------------------------------------------------------------------
    # Case 2: re-extract same archive over existing extraction
    # ------------------------------------------------------------------
    for archive_key, dataset_name in [
        ("small_deflate", "small_many"),
        ("large_deflate", "large"),
    ]:
        archive = archives[archive_key]
        variants = [
            ("fastzip", "fastzip_default", ()),
            ("fastzip", "fastzip_skip_identical", ("--skip-identical",)),
            ("unzip", "unzip_overwrite", ()),
        ]
        for tool, label, extra in variants:
            out = work / f"out-reextract-{archive_key}-{label}"
            init = lambda out=out, archive=archive: (
                shutil.rmtree(out, ignore_errors=True),
                run_checked([UNZIP, "-q", "-o", archive, "-d", out]),
            )
            record(
                dataset_name,
                "re_extract_same_archive",
                label,
                timed_case(
                    fresh_cmd(tool, archive, out, empty_template, extra),
                    trials,
                    init=init,
                ),
            )

    # ------------------------------------------------------------------
    # Case 3: incremental update from v1 to v2 (mirror semantics)
    # ------------------------------------------------------------------
    template_v1 = work / "template-v1"
    run_checked([UNZIP, "-q", "-o", archives["small_v1"], "-d", template_v1])
    for label, extra in [
        ("fastzip_default", ()),
        ("fastzip_skip_identical", ("--skip-identical",)),
    ]:
        out = work / f"out-update-{label}"
        reset = lambda out=out: copy_tree(template_v1, out)
        record(
            "small_many",
            "incremental_update_v1_to_v2",
            label,
            timed_case(
                [FASTZIP, archives["small_v2"], "--templ", template_v1, "--out", out, *extra],
                trials,
                init=lambda out=out: copy_tree(template_v1, out),
                reset=reset,
            ),
        )
    out = work / "out-update-unzip-clean"
    record(
        "small_many",
        "incremental_update_v1_to_v2",
        "unzip_clean_reextract",
        timed_case(
            [UNZIP, "-q", "-o", archives["small_v2"], "-d", out],
            trials,
            reset=lambda out=out: (shutil.rmtree(out, ignore_errors=True)),
        ),
    )

    # ------------------------------------------------------------------
    # Case 4: first run with a populated template folder (copy + sync)
    # ------------------------------------------------------------------
    for label, extra in [
        ("fastzip_template_copy_default", ()),
        ("fastzip_template_copy_skip", ("--skip-identical",)),
    ]:
        out = work / f"out-template-copy-{label}"
        record(
            "small_many",
            "first_run_from_populated_template",
            label,
            timed_case(
                [FASTZIP, archives["small_v2"], "--templ", template_v1, "--out", out, *extra],
                trials,
                reset=lambda out=out: (shutil.rmtree(out, ignore_errors=True)),
            ),
        )
    out = work / "out-template-copy-unzip-clean"
    record(
        "small_many",
        "first_run_from_populated_template",
        "unzip_clean_reextract",
        timed_case(
            [UNZIP, "-q", "-o", archives["small_v2"], "-d", out],
            trials,
            reset=lambda out=out: (shutil.rmtree(out, ignore_errors=True)),
        ),
    )

    payload = {
        "trials": trials,
        "max_file_size_bytes": MAX_FILE_SIZE,
        "fastzip": str(FASTZIP),
        "unzip": UNZIP,
        "archives": info,
        "v2_delta": v2_stats,
        "results": results,
    }
    args.json.write_text(json.dumps(payload, indent=2) + "\n")
    print(f"Wrote {args.json}", flush=True)

    # Print a compact markdown summary grouped by case.
    print("\n## Summary (medians, seconds)\n")
    grouped = {}
    for row in results:
        grouped.setdefault((row["dataset"], row["case"]), []).append(row)
    for (dataset, case), rows in grouped.items():
        print(f"### {dataset} / {case}")
        for row in rows:
            print(f"- {row['tool']}: {row['median']:.3f}s")
        print()


if __name__ == "__main__":
    main()
