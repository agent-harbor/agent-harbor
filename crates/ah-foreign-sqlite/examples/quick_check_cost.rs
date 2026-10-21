// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS2 measurement: what the hardened open's integrity scan costs on a large
//! Cursor `state.vscdb`.
//!
//! The Cursor credential lookup reads a handful of `cursorAuth/*` rows from
//! `ItemTable`, but a long-used Cursor profile's `state.vscdb` grows to
//! hundreds of megabytes, almost all of it in `cursorDiskKV` (chat and
//! composer state). A whole-file `PRAGMA quick_check` reads every page of it.
//! This tool builds a synthetic store of that shape (invented keys and
//! values, deterministic), then times the lookup through
//! `open_foreign_sqlite` under each integrity scan:
//!
//! - `quick_check`: the whole-file scan (the default);
//! - `quick_check(ItemTable)`: the scan bounded to the table the lookup reads
//!   ([`IntegrityScan::QuickCheckTables`], which also checks the schema
//!   table);
//! - none: only `cell_size_check` (the polling readers' setting), the floor.
//!
//! Each mode is timed with a warm page cache and, on Linux, with the file's
//! pages evicted first (`posix_fadvise(POSIX_FADV_DONTNEED)`, which needs no
//! privileges), which approximates the first lookup after boot.
//!
//! Usage (release build, the engine production links):
//! `cargo run --release -p ah-foreign-sqlite --example quick_check_cost --
//! [--size-mb N] [--runs N] [--dir PATH]`. Defaults: 200 MB, 5 runs, the
//! system temporary directory. The store is deleted on exit.

// A measurement tool: its whole output is the table it prints to stdout.
#![allow(clippy::disallowed_methods)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_foreign_sqlite::{ForeignOpenOptions, IntegrityScan, open_foreign_sqlite};
use rusqlite::{Connection, params};

/// Cursor's `state.vscdb` schema (VS Code's storage database).
const SCHEMA: &str = "CREATE TABLE ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB);
CREATE TABLE cursorDiskKV (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB);";

/// The credential lookup `CursorAgent::extract_all_cursor_auth_data` runs.
const LOOKUP: &str = "SELECT key, value FROM ItemTable WHERE key LIKE 'cursorAuth/%'";

struct Args {
    size_mb: u64,
    runs: usize,
    dir: PathBuf,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        size_mb: 200,
        runs: 5,
        dir: std::env::temp_dir(),
    };
    let mut iter = std::env::args().skip(1);
    while let Some(flag) = iter.next() {
        let value = iter.next().ok_or_else(|| format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--size-mb" => args.size_mb = value.parse().map_err(|e| format!("--size-mb: {e}"))?,
            "--runs" => args.runs = value.parse().map_err(|e| format!("--runs: {e}"))?,
            "--dir" => args.dir = PathBuf::from(value),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if args.runs == 0 {
        return Err("--runs must be at least 1".to_string());
    }
    Ok(args)
}

/// SplitMix64, for deterministic invented content.
/// <https://prng.di.unimi.it/splitmix64.c>
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

/// Build the synthetic store: a few hundred `ItemTable` rows (a handful of
/// them invented `cursorAuth/*` keys) and `cursorDiskKV` values of 2–34 KB
/// until the file reaches `size_mb`.
fn build_store(path: &Path, size_mb: u64) -> rusqlite::Result<()> {
    let conn = Connection::open(path)?;
    conn.execute_batch(SCHEMA)?;
    let mut rng = Rng(0x5D5_2026);
    let tx = conn.unchecked_transaction()?;
    for index in 0..400 {
        tx.execute(
            "INSERT INTO ItemTable (key, value) VALUES (?1, ?2)",
            params![
                format!("workbench.fixture.{index}"),
                format!("{{\"invented\":{}}}", rng.next())
            ],
        )?;
    }
    for name in ["accessToken", "refreshToken", "cachedEmail"] {
        tx.execute(
            "INSERT INTO ItemTable (key, value) VALUES (?1, ?2)",
            params![format!("cursorAuth/{name}"), "invented-not-a-secret"],
        )?;
    }
    tx.commit()?;

    let target = size_mb * 1024 * 1024;
    let mut row = 0_u64;
    loop {
        let tx = conn.unchecked_transaction()?;
        for _ in 0..500 {
            let len = 2048 + (rng.next() % 32_768) as usize;
            let mut value = String::with_capacity(len);
            while value.len() < len {
                value.push_str(&format!("{:016x}", rng.next()));
            }
            tx.execute(
                "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
                params![format!("composerData:{row:08}"), value],
            )?;
            row += 1;
        }
        tx.commit()?;
        if std::fs::metadata(path).map(|m| m.len()).unwrap_or(0) >= target {
            break;
        }
    }
    Ok(())
}

/// Drop the file's pages from the page cache, so the next read comes from
/// the disk. Linux only; elsewhere every measurement is warm.
#[cfg(target_os = "linux")]
fn evict(path: &Path) -> bool {
    use std::os::fd::AsRawFd as _;
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    // SAFETY: a valid open descriptor; offset 0 and length 0 mean the whole
    // file. https://man7.org/linux/man-pages/man2/posix_fadvise.2.html
    unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) == 0 }
}

#[cfg(not(target_os = "linux"))]
fn evict(_path: &Path) -> bool {
    false
}

/// One timed lookup: hardened open with `scan`, then the credential query.
fn lookup(path: &Path, scan: IntegrityScan) -> Result<(Duration, usize), String> {
    let options = ForeignOpenOptions {
        integrity: scan,
        ..ForeignOpenOptions::new()
    };
    let start = Instant::now();
    let conn = open_foreign_sqlite(path, options).map_err(|e| e.to_string())?;
    let mut statement = conn.prepare(LOOKUP).map_err(|e| e.to_string())?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .count();
    Ok((start.elapsed(), rows))
}

fn median(mut samples: Vec<Duration>) -> Duration {
    samples.sort();
    samples[samples.len() / 2]
}

fn main() -> Result<(), String> {
    let args = parse_args()?;
    let dir = tempfile::Builder::new()
        .prefix("ah-quick-check-cost-")
        .tempdir_in(&args.dir)
        .map_err(|e| format!("temporary directory: {e}"))?;
    let path = dir.path().join("state.vscdb");

    let built = Instant::now();
    build_store(&path, args.size_mb).map_err(|e| format!("building the store: {e}"))?;
    // Write the pages back first: `POSIX_FADV_DONTNEED` drops only clean
    // pages, so without this the "cold" runs would read dirty cached pages.
    std::fs::File::open(&path)
        .and_then(|file| file.sync_all())
        .map_err(|e| format!("syncing the store: {e}"))?;
    let size = std::fs::metadata(&path).map_err(|e| e.to_string())?.len();
    let engine: String = Connection::open(&path)
        .and_then(|c| c.query_row("SELECT sqlite_version()", [], |r| r.get(0)))
        .map_err(|e| e.to_string())?;
    println!(
        "store: {:.1} MB, built in {:.1?}; engine: SQLite {engine}; runs: {}",
        size as f64 / 1_048_576.0,
        built.elapsed(),
        args.runs
    );
    println!("| scan | warm median | cold median (evicted) | rows |");
    println!("|---|---|---|---|");

    let modes: [(&str, IntegrityScan); 3] = [
        ("quick_check (whole file)", IntegrityScan::QuickCheck),
        (
            "quick_check(ItemTable)",
            IntegrityScan::QuickCheckTables(&["ItemTable"]),
        ),
        (
            "none (cell_size_check only)",
            IntegrityScan::PerPageChecksOnly,
        ),
    ];
    for (name, scan) in modes {
        let mut warm = Vec::new();
        let mut cold = Vec::new();
        let mut rows = 0;
        lookup(&path, scan)?; // prime the cache for the warm runs
        for _ in 0..args.runs {
            let (elapsed, found) = lookup(&path, scan)?;
            warm.push(elapsed);
            rows = found;
        }
        for _ in 0..args.runs {
            if !evict(&path) {
                break;
            }
            cold.push(lookup(&path, scan)?.0);
        }
        let cold = if cold.is_empty() {
            "n/a".to_string()
        } else {
            format!("{:.1?}", median(cold))
        };
        println!("| {name} | {:.1?} | {cold} | {rows} |", median(warm));
    }
    Ok(())
}
