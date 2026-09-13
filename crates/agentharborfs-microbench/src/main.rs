// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// This is a developer-facing microbench binary, not part of the
// shipping daemon/host surface — `println!` to stdout is the
// intended output channel here. The same goes for the closure /
// default-then-assign patterns clippy nudges towards; flipping
// them costs readability without buying anything for a one-shot
// benchmarking tool.
#![allow(
    clippy::disallowed_methods,
    clippy::field_reassign_with_default,
    clippy::redundant_closure
)]

//! Synthetic microbenchmark isolating **in-process AgentHarborFS VFS overhead**
//! from the IPC + kernel-FS overhead the real bench-nim cells incur.
//!
//! ## What this measures
//!
//! Four representative op suites are run twice each — once against
//! `std::fs` directly (the "native" baseline) and once against an
//! `agentharborfs_core::FsCore` instance linked into this binary with a
//! `BackstoreMode::HostFs` backstore + overlay configured over the same
//! corpus.  We report wall-clock ratios per op.
//!
//! Crucially this **does not** go through the WinFsp / FUSE host or
//! the agentharborfs-daemon named-pipe / Unix-socket round-trip — we hold
//! the `FsCore` in the same process and call its `pub fn open/read/
//! readdir_plus/stat/...` methods directly.
//!
//! ## How to read the result
//!
//! - **FsCore/Native ≈ 1.0** across all ops → the in-process VFS adds
//!   negligible cost.  The 1.4–1.9× overhead bench-nim reports for
//!   `sandbox-agentharborfs-*` cells must therefore live in **WinFsp kernel
//!   dispatch + named-pipe IPC + daemon round-trip**, which points
//!   optimisation work at the host process (request batching, ioctl
//!   coalescing, syscall-handler caching) rather than `agentharborfs-core`.
//! - **FsCore/Native ≥ 1.5×** → `FsCore` itself has overhead worth
//!   profiling.  Usual suspects: lock contention on the global
//!   `nodes`/`handles` mutexes, per-op `Arc<Mutex<_>>` traffic, or
//!   hash-map ops for path resolution.
//! - **Mixed** (some ops cheap, some expensive) → the expensive op
//!   tells us which subsystem to attack first.
//!
//! ## Limits
//!
//! - We don't measure the WinFsp/FUSE kernel-boundary cost.  A
//!   follow-up bench could spawn the WinFsp host and drive it via
//!   real syscalls to split the IPC cost into "kernel boundary" vs
//!   "named-pipe to daemon".
//! - The native baseline is `std::fs` on the host filesystem; on
//!   Windows that's NTFS / ReFS (whatever the corpus lives on), so
//!   the absolute numbers depend on the host FS.  Only the ratio is
//!   transferable across machines.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use agentharborfs_core::config::{
    BackstoreMode, CopyUpMode, FsConfig, MaterializationMode, OverlayConfig, PathPolicyConfig,
};
use agentharborfs_core::{FsCore, OpenOptions};
use anyhow::{Context, Result, anyhow};
use clap::Parser;

const TEST_UID: u32 = 1000;
const TEST_GID: u32 = 1000;

#[derive(Parser, Debug)]
#[command(about = "Compare std::fs vs agentharborfs_core::FsCore on representative ops")]
struct Args {
    /// Corpus root to traverse / read / copy.  Default:
    /// `<workspace>/crates`, where `<workspace>` is auto-detected from
    /// CWD by `agentharborfs_core::workspace::detect_workspace_root`.
    #[arg(long)]
    corpus: Option<PathBuf>,

    /// Number of small files to create in the bulk-write op.
    #[arg(long, default_value_t = 10_000)]
    bulk_writes: usize,

    /// Number of bytes per file in the bulk-write op.
    #[arg(long, default_value_t = 1024)]
    bulk_bytes: usize,

    /// Operations to run, comma-separated.  Valid:
    /// `readdir,read,write,copy`.  Default: all four.
    #[arg(long, default_value = "readdir,read,write,copy")]
    ops: String,

    /// Per-op iteration count; results are averaged.  Each iteration
    /// gets its own backstore/scratch dir so write/copy ops don't
    /// inherit state from the previous run.
    #[arg(long, default_value_t = 1)]
    iterations: u32,
}

// ─── main ───────────────────────────────────────────────────────────────

fn main() -> Result<()> {
    let args = Args::parse();
    let ops: Vec<&str> = args.ops.split(',').map(str::trim).collect();

    let corpus = match args.corpus.clone() {
        Some(p) => p,
        None => default_corpus()?,
    };
    if !corpus.is_dir() {
        anyhow::bail!("corpus path is not a directory: {}", corpus.display());
    }
    println!("corpus: {}", corpus.display());

    let mut all_results: Vec<OpReport> = Vec::new();
    for op in &ops {
        match *op {
            "readdir" => {
                all_results.push(run_iters(
                    args.iterations,
                    "recursive_readdir_stat",
                    &corpus,
                    |c, core, _scratch| op_readdir_stat(c, core),
                )?);
            }
            "read" => {
                all_results.push(run_iters(
                    args.iterations,
                    "cold_sequential_read",
                    &corpus,
                    |c, core, _scratch| op_sequential_read(c, core),
                )?);
            }
            "write" => {
                let n = args.bulk_writes;
                let sz = args.bulk_bytes;
                all_results.push(run_iters(
                    args.iterations,
                    "bulk_small_writes",
                    &corpus,
                    move |_c, core, scratch| op_bulk_writes(scratch, core, n, sz),
                )?);
            }
            "copy" => {
                all_results.push(run_iters(
                    args.iterations,
                    "copy_tree",
                    &corpus,
                    |c, core, scratch| op_copy_tree(c, core, scratch),
                )?);
            }
            other => anyhow::bail!("unknown op `{}` — valid: readdir,read,write,copy", other),
        }
    }

    print_table(&all_results);
    report_copy_up_breakdown();
    Ok(())
}

fn default_corpus() -> Result<PathBuf> {
    // Walk up from CWD looking for the nearest ancestor that itself
    // contains a `crates/` subdirectory — the agent-harbor worktree
    // root.  The workspace detector returns the *multi-repo parent*
    // when multiple worktrees are checked out side by side, which
    // doesn't have a `crates/` of its own.
    let cwd = std::env::current_dir()?;
    for dir in cwd.ancestors() {
        let candidate = dir.join("crates");
        if candidate.is_dir() {
            return Ok(candidate);
        }
    }
    Err(anyhow!(
        "could not find a `crates/` directory in any ancestor of {} \
         — pass --corpus <path> explicitly",
        cwd.display()
    ))
}

// ─── per-iteration scaffolding ──────────────────────────────────────────

/// Build a fresh `FsCore` whose overlay's lower-root is `corpus` and
/// whose backstore lives in a freshly-created scratch directory.  Both
/// the backstore dir and a "scratch upper" dir (where write/copy ops
/// land) are returned so each iteration gets isolated state.
///
/// **Backstore + scratch are placed on the same volume as `corpus`** —
/// matters for reflink-aware backstores (HostFs on ReFS / APFS /
/// Btrfs).  Putting them in `std::env::temp_dir()` would land them on
/// a different volume on most Windows boxes (`%TEMP%` is on `C:`,
/// most agent-harbor checkouts are on `D:`), defeating reflink and
/// making the microbench measure the wrong thing.  We co-locate them
/// under `<corpus>/../.ah/microbench-tmp/<uniq>/` so the volume
/// matches; the `.ah/` prefix keeps `git status` clean per the repo's
/// `.gitignore`.
fn fresh_fscore(corpus: &Path) -> Result<(FsCore, tempfile::TempDir, tempfile::TempDir)> {
    let parent = corpus
        .parent()
        .ok_or_else(|| anyhow!("corpus path has no parent: {}", corpus.display()))?;
    let scratch_root = parent.join(".ah").join("microbench-tmp");
    std::fs::create_dir_all(&scratch_root)
        .with_context(|| format!("creating {}", scratch_root.display()))?;

    let backstore_dir = tempfile::Builder::new()
        .prefix("backstore-")
        .tempdir_in(&scratch_root)
        .context("creating backstore tempdir on corpus volume")?;
    let scratch_dir = tempfile::Builder::new()
        .prefix("scratch-")
        .tempdir_in(&scratch_root)
        .context("creating scratch tempdir on corpus volume")?;

    let config = FsConfig {
        backstore: BackstoreMode::HostFs {
            root: backstore_dir.path().to_path_buf(),
            prefer_native_snapshots: true,
        },
        overlay: OverlayConfig {
            enabled: true,
            lower_root: Some(corpus.to_path_buf()),
            // `Lazy` keeps startup O(1) so we don't pay a one-time
            // upfront materialisation cost that would dwarf the
            // per-op timings.  This matches what bench-nim uses.
            materialization: MaterializationMode::Lazy,
            copyup_mode: CopyUpMode::Lazy,
            visible_subdir: None,
            require_reflink: false,
            path_policy: PathPolicyConfig::default(),
        },
        ..Default::default()
    };

    let core = FsCore::new(config).context("FsCore::new")?;
    Ok((core, backstore_dir, scratch_dir))
}

fn run_iters(
    iters: u32,
    name: &'static str,
    corpus: &Path,
    mut f: impl FnMut(&Path, &FsCore, &Path) -> Result<IterTiming>,
) -> Result<OpReport> {
    let _ = name;
    let mut native_total = Duration::ZERO;
    let mut fscore_total = Duration::ZERO;
    let mut items = 0usize;
    for _ in 0..iters {
        let (core, _backstore, scratch) = fresh_fscore(corpus)?;
        let t = f(corpus, &core, scratch.path())?;
        native_total += t.native;
        fscore_total += t.fscore;
        items = t.items;
        // _backstore + scratch dropped here, releasing their dirs.
    }
    let n = iters.max(1);
    Ok(OpReport {
        name,
        native: native_total / n,
        fscore: fscore_total / n,
        items,
    })
}

struct IterTiming {
    native: Duration,
    fscore: Duration,
    items: usize,
}

struct OpReport {
    name: &'static str,
    native: Duration,
    fscore: Duration,
    items: usize,
}

fn report_copy_up_breakdown() {
    let r = agentharborfs_core::copy_up_stats::reflink_count();
    let c = agentharborfs_core::copy_up_stats::byte_copy_count();
    let total = r + c;
    if total == 0 {
        return;
    }
    let pct_reflink = (r as f64 / total as f64) * 100.0;
    println!(
        "copy-up breakdown (all iters): {} reflink ({:.1}%), {} byte-copy ({:.1}%)",
        r,
        pct_reflink,
        c,
        100.0 - pct_reflink,
    );
}

fn print_table(rows: &[OpReport]) {
    println!();
    println!(
        "{:<28} {:>10} {:>10} {:>9} {:>10}",
        "Op", "Native", "FsCore", "Ratio", "Items"
    );
    println!("{:-<28} {:->10} {:->10} {:->9} {:->10}", "", "", "", "", "");
    for r in rows {
        let ratio = r.fscore.as_secs_f64() / r.native.as_secs_f64().max(1e-9);
        println!(
            "{:<28} {:>9}ms {:>9}ms {:>8.2}x {:>10}",
            r.name,
            r.native.as_millis(),
            r.fscore.as_millis(),
            ratio,
            r.items,
        );
    }
}

// ─── Op 1: recursive readdir + stat ─────────────────────────────────────

fn op_readdir_stat(corpus: &Path, core: &FsCore) -> Result<IterTiming> {
    let pid = register_pid(core);

    // Native baseline: std::fs walk + metadata per entry.
    let start = Instant::now();
    let mut native_items = 0usize;
    walk_native(corpus, &mut |entry_path, _is_dir| {
        // Force the stat — metadata() is what readdir_plus's
        // attributes are equivalent to.
        let _ = entry_path.metadata()?;
        native_items += 1;
        Ok(())
    })?;
    let native = start.elapsed();

    // FsCore: recursive readdir_plus from "/" (which maps to corpus
    // via the overlay's lower_root).
    let start = Instant::now();
    let mut fscore_items = 0usize;
    walk_fscore(core, &pid, Path::new("/"), &mut |_entry_path, _is_dir| {
        // readdir_plus already returned Attributes per entry, so the
        // "stat" cost is folded into the readdir_plus call itself —
        // which is the apples-to-apples shape: readdir on an overlay
        // FS always produces attributes synchronously.  We count
        // entries only.
        fscore_items += 1;
        Ok(())
    })?;
    let fscore = start.elapsed();

    Ok(IterTiming {
        native,
        fscore,
        items: native_items.max(fscore_items),
    })
}

// ─── Op 2: cold sequential read ─────────────────────────────────────────

fn op_sequential_read(corpus: &Path, core: &FsCore) -> Result<IterTiming> {
    let pid = register_pid(core);

    // First collect the list of files (don't time this — same input
    // for both runs).
    let mut files: Vec<PathBuf> = Vec::new();
    walk_native(corpus, &mut |p, is_dir| {
        if !is_dir {
            files.push(p.to_path_buf());
        }
        Ok(())
    })?;
    let n = files.len();

    let mut buf = vec![0u8; 64 * 1024];

    // Native baseline.
    let start = Instant::now();
    for f in &files {
        let mut fh = match std::fs::File::open(f) {
            Ok(h) => h,
            Err(_) => continue, // race with file disappearance — ignore
        };
        use std::io::Read;
        loop {
            let r = fh.read(&mut buf)?;
            if r == 0 {
                break;
            }
        }
    }
    let native = start.elapsed();

    // FsCore: same files via the overlay.  Paths must be relative to
    // the FsCore root (so we strip the corpus prefix).
    let mut opts = OpenOptions::default();
    opts.read = true;
    let start = Instant::now();
    for f in &files {
        let rel = f.strip_prefix(corpus).unwrap_or(f);
        let vfs_path = Path::new("/").join(rel);
        let h = match core.open(&pid, &vfs_path, &opts) {
            Ok(h) => h,
            Err(_) => continue, // same race tolerance
        };
        let mut offset = 0u64;
        loop {
            let r = core.read(&pid, h, offset, &mut buf).unwrap_or(0);
            if r == 0 {
                break;
            }
            offset += r as u64;
        }
        let _ = core.close(&pid, h);
    }
    let fscore = start.elapsed();

    Ok(IterTiming {
        native,
        fscore,
        items: n,
    })
}

// ─── Op 3: bulk small-file creates ──────────────────────────────────────

fn op_bulk_writes(scratch: &Path, core: &FsCore, n: usize, sz: usize) -> Result<IterTiming> {
    let pid = register_pid(core);
    let payload: Vec<u8> = (0..sz).map(|i| (i & 0xff) as u8).collect();

    // Native: write into the scratch tempdir (host FS directly).
    let native_dir = scratch.join("native");
    std::fs::create_dir_all(&native_dir)?;
    let start = Instant::now();
    for i in 0..n {
        let p = native_dir.join(format!("f_{:06}", i));
        std::fs::write(&p, &payload)?;
    }
    let native = start.elapsed();

    // FsCore: write into a fresh subdir under "/__microbench_writes/".
    // mkdir + create-with-write + write.
    let vfs_dir = Path::new("/__microbench_writes");
    let _ = core.mkdir(&pid, vfs_dir, 0o755);
    let mut opts = OpenOptions::default();
    opts.read = true;
    opts.write = true;
    opts.create = true;
    opts.truncate = true;
    let start = Instant::now();
    for i in 0..n {
        let vfs_path = vfs_dir.join(format!("f_{:06}", i));
        let h = core
            .create(&pid, &vfs_path, &opts)
            .with_context(|| format!("FsCore::create {}", vfs_path.display()))?;
        let _ = core.write(&pid, h, 0, &payload)?;
        let _ = core.close(&pid, h);
    }
    let fscore = start.elapsed();

    Ok(IterTiming {
        native,
        fscore,
        items: n,
    })
}

// ─── Op 4: copy-tree ────────────────────────────────────────────────────

fn op_copy_tree(corpus: &Path, core: &FsCore, scratch: &Path) -> Result<IterTiming> {
    let pid = register_pid(core);

    // Collect files (cap at 5K so this op doesn't dominate; the
    // ratio is what we care about).
    let mut files: Vec<PathBuf> = Vec::new();
    walk_native(corpus, &mut |p, is_dir| {
        if !is_dir && files.len() < 5_000 {
            files.push(p.to_path_buf());
        }
        Ok(())
    })?;
    let n = files.len();

    // Native: read each file, write to scratch/native_copy/<flat-name>.
    // Flat naming avoids needing to mirror the dir tree.
    let native_dst = scratch.join("native_copy");
    std::fs::create_dir_all(&native_dst)?;
    let mut buf = Vec::with_capacity(64 * 1024);
    let start = Instant::now();
    for (i, src) in files.iter().enumerate() {
        buf.clear();
        let mut fh = match std::fs::File::open(src) {
            Ok(h) => h,
            Err(_) => continue,
        };
        use std::io::Read;
        fh.read_to_end(&mut buf)?;
        std::fs::write(native_dst.join(format!("c_{:06}", i)), &buf)?;
    }
    let native = start.elapsed();

    // FsCore: same, into "/__microbench_copy/c_NNNNNN" via the FsCore
    // overlay.  Reads the source from the lower layer; writes land in
    // the HostFs backstore.
    let vfs_dst = Path::new("/__microbench_copy");
    let _ = core.mkdir(&pid, vfs_dst, 0o755);
    let mut read_opts = OpenOptions::default();
    read_opts.read = true;
    let mut write_opts = OpenOptions::default();
    write_opts.read = true;
    write_opts.write = true;
    write_opts.create = true;
    write_opts.truncate = true;
    let start = Instant::now();
    let mut read_buf = vec![0u8; 64 * 1024];
    for (i, src) in files.iter().enumerate() {
        let rel = src.strip_prefix(corpus).unwrap_or(src);
        let vfs_src = Path::new("/").join(rel);
        let r = match core.open(&pid, &vfs_src, &read_opts) {
            Ok(h) => h,
            Err(_) => continue,
        };
        let w = match core.create(&pid, &vfs_dst.join(format!("c_{:06}", i)), &write_opts) {
            Ok(h) => h,
            Err(_) => {
                let _ = core.close(&pid, r);
                continue;
            }
        };
        let mut roff = 0u64;
        let mut woff = 0u64;
        loop {
            let nread = core.read(&pid, r, roff, &mut read_buf).unwrap_or(0);
            if nread == 0 {
                break;
            }
            let _ = core.write(&pid, w, woff, &read_buf[..nread])?;
            roff += nread as u64;
            woff += nread as u64;
        }
        let _ = core.close(&pid, r);
        let _ = core.close(&pid, w);
    }
    let fscore = start.elapsed();

    Ok(IterTiming {
        native,
        fscore,
        items: n,
    })
}

// ─── helpers ────────────────────────────────────────────────────────────

fn register_pid(core: &FsCore) -> agentharborfs_core::PID {
    // Fresh PID per call so the cache lines we exercise look like
    // a real process arriving at the daemon.
    let raw = std::process::id();
    core.register_process(raw, 0, TEST_UID, TEST_GID)
}

/// Pre-order recursive walk of `root` using std::fs.  `visit` is
/// called for each entry (including `root` itself).
fn walk_native<F>(root: &Path, visit: &mut F) -> Result<()>
where
    F: FnMut(&Path, bool) -> Result<()>,
{
    visit(root, true)?;
    let read_dir = match std::fs::read_dir(root) {
        Ok(rd) => rd,
        Err(_) => return Ok(()),
    };
    for entry in read_dir {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };
        let path = entry.path();
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if is_dir {
            walk_native(&path, visit)?;
        } else {
            visit(&path, false)?;
        }
    }
    Ok(())
}

/// Pre-order recursive walk of `vfs_dir` via FsCore::readdir_plus.
/// `visit` is called for each entry.
fn walk_fscore<F>(
    core: &FsCore,
    pid: &agentharborfs_core::PID,
    vfs_dir: &Path,
    visit: &mut F,
) -> Result<()>
where
    F: FnMut(&Path, bool) -> Result<()>,
{
    visit(vfs_dir, true)?;
    let entries = match core.readdir_plus(pid, vfs_dir) {
        Ok(e) => e,
        Err(_) => return Ok(()),
    };
    for (entry, _attrs) in entries {
        // Skip "." / ".." if present.
        if entry.name == "." || entry.name == ".." {
            continue;
        }
        let child = vfs_dir.join(&entry.name);
        if entry.is_dir {
            walk_fscore(core, pid, &child, visit)?;
        } else {
            visit(&child, false)?;
        }
    }
    Ok(())
}
