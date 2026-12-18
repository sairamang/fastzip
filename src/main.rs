mod archive;
mod fsops;
mod plan;

use anyhow::{Context, Result, bail};
use clap::Parser;
use plan::Plan;
use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};

#[derive(Parser, Debug)]
#[command(
    name = "fastzip",
    version,
    about = "Template-based zip extraction/sync for Linux"
)]
struct Cli {
    /// Zip archive to extract
    archive: PathBuf,

    /// Previously extracted folder used as a read-only template/backup
    #[arg(long, value_name = "DIR")]
    templ: PathBuf,

    /// Working output folder (defaults to <templ>.work)
    #[arg(long, value_name = "DIR")]
    out: Option<PathBuf>,

    /// Optional directory for timestamped backups of the working folder
    #[arg(long, value_name = "DIR")]
    backup: Option<PathBuf>,

    /// Show planned actions without modifying the filesystem
    #[arg(long)]
    dry_run: bool,

    /// Skip rewriting files whose size and CRC32 match the archive
    #[arg(long)]
    skip_identical: bool,
}

fn main() {
    if let Err(err) = run() {
        eprintln!("error: {err:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();

    let templ_meta = fs::symlink_metadata(&cli.templ)
        .with_context(|| format!("reading template {}", cli.templ.display()))?;
    if !templ_meta.file_type().is_dir() {
        bail!("--templ is not a directory: {}", cli.templ.display());
    }
    let templ_abs = fs::canonicalize(&cli.templ)?;

    let out = match &cli.out {
        Some(path) => path.clone(),
        None => default_out(&cli.templ)?,
    };
    let out_abs = absolute_path(&out)?;
    if paths_overlap(&templ_abs, &out_abs) {
        bail!(
            "--out ({}) must not overlap --templ ({})",
            out.display(),
            cli.templ.display()
        );
    }
    if out.exists() && !out.is_dir() {
        bail!("--out exists but is not a directory: {}", out.display());
    }

    let archive_abs = absolute_path(&cli.archive)?;
    if archive_abs.starts_with(&out_abs) {
        bail!("archive must not be inside the working output folder");
    }

    if let Some(backup) = &cli.backup {
        let backup_abs = absolute_path(backup)?;
        if backup_abs == out_abs || backup_abs.starts_with(&out_abs) {
            bail!("--backup must not be inside --out");
        }
        if backup_abs.starts_with(&templ_abs) {
            bail!("--backup must not be inside --templ");
        }
    }

    let desired = archive::read_archive(&cli.archive)?;
    let out_existed = out.exists();

    // For a dry run with no working copy yet, preview against the template.
    let scan_root = if out_existed {
        out.clone()
    } else {
        cli.templ.clone()
    };
    let existing = plan::scan_tree(&scan_root)?;
    let plan = plan::build_plan(&desired, &existing, &scan_root, cli.skip_identical)?;

    if cli.dry_run {
        print_plan(&plan, &desired);
        println!("dry-run: no changes written");
        return Ok(());
    }

    if !out_existed {
        fsops::copy_tree(&cli.templ, &out).with_context(|| {
            format!(
                "initializing working folder {} from template {}",
                out.display(),
                cli.templ.display()
            )
        })?;
    } else if let Some(backup_dir) = &cli.backup {
        let snapshot = fsops::create_backup(&out, backup_dir)?;
        println!("backup: {}", snapshot.display());
    }

    fsops::execute_plan(&plan, &desired, &cli.archive, &out)?;
    print_summary(&plan);
    Ok(())
}

fn default_out(templ: &Path) -> Result<PathBuf> {
    let name = templ
        .file_name()
        .with_context(|| format!("cannot derive --out from template {}", templ.display()))?;
    let mut work_name = name.to_os_string();
    work_name.push(".work");
    Ok(templ.with_file_name(work_name))
}

fn absolute_path(path: &Path) -> Result<PathBuf> {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()?.join(path)
    };

    if joined.exists() {
        return Ok(fs::canonicalize(&joined)?);
    }
    if let Some(parent) = joined.parent()
        && parent.exists()
    {
        let parent = fs::canonicalize(parent)?;
        if let Some(name) = joined.file_name() {
            return Ok(parent.join(name));
        }
    }

    let mut normalized = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::RootDir => normalized.push(Path::new("/")),
            Component::Prefix(_) => {}
            Component::Normal(part) => normalized.push(part),
        }
    }
    Ok(normalized)
}

fn paths_overlap(a: &Path, b: &Path) -> bool {
    a == b || a.starts_with(b) || b.starts_with(a)
}

fn print_plan(plan: &Plan, desired: &std::collections::BTreeMap<PathBuf, archive::Entry>) {
    for rel in &plan.deletes {
        println!("delete    {}", rel.display());
    }
    for rel in &plan.mkdirs {
        println!("mkdir     {}", rel.display());
    }
    for op in &plan.writes {
        let verb = if op.overwrite { "overwrite" } else { "add" };
        let kind = match desired.get(&op.path).map(|e| e.kind) {
            Some(archive::Kind::Symlink) => "symlink",
            _ => "file",
        };
        println!("{verb:<9} {} ({kind})", op.path.display());
    }
    for rel in &plan.skipped {
        println!("skip      {}", rel.display());
    }
    print_summary(plan);
}

fn print_summary(plan: &Plan) {
    println!(
        "done: {} added, {} overwritten, {} skipped, {} dirs created, {} deleted",
        plan.add_count(),
        plan.overwrite_count(),
        plan.skipped.len(),
        plan.mkdirs.len(),
        plan.deletes.len()
    );
}
