// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah gc agent-home-caches`: report the toolchain caches held inside
//! AH-managed agent homes (`$AH_HOME/agents/<agent>/`).
//!
//! Until agent launches kept the developer's cache locations
//! (`specs/Credentials-Management.md` § "Developer Caches In An AH-Managed
//! Home"), every build an agent ran landed in its managed home's `.cache` —
//! hundreds of gigabytes that nothing reclaimed. Removing them is the user's
//! data-retention decision, so this command only measures and reports; it
//! deletes nothing.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use clap::Args;
use serde::Serialize;

use crate::agent::managed_home_env::{XDG_CACHE_HOME, managed_home_toolchain_dirs};

/// Arguments for `ah gc agent-home-caches`.
#[derive(Debug, Clone, Args)]
pub struct GcAgentHomeCachesArgs {
    /// How many of the largest entries to list under each cache directory.
    #[arg(long, default_value_t = 5)]
    pub top: usize,

    /// Output a machine-readable report.
    #[arg(long)]
    pub json: bool,
}

/// One entry below a toolchain directory, two levels deep (for example
/// `ah/cargo-target` under `.cache`), with its disk usage.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct CacheEntry {
    pub path: PathBuf,
    pub bytes: u64,
}

/// The entries below a managed home's `.cache`, relative to it, that the
/// report suggests removing: the repository dev shell's build output
/// (`nix/devshell.nix`'s `CARGO_TARGET_DIR`), which a build recreates. This is
/// an allow-list on purpose. The dev shell's Cargo home (`ah/cargo-home`) is
/// left out: besides its registry and git caches it is a complete
/// `CARGO_HOME`, which can hold `credentials.toml` (after `cargo login`),
/// `config.toml` and `cargo install`ed binaries. The same `.cache` also holds Agent Harbor's own
/// state, which must never be suggested: the Git snapshot provider's shadow
/// repositories and live session worktrees (`ah/git-shadows`,
/// `ah/git-worktrees`, `ah-fs-snapshots` `git.rs`), AgentHarborFS backing
/// stores and live FUSE mount points (`agent-harbor/agentharborfs-*`), VM
/// snapshot metadata (`ah-vm/…`), and whatever a future provider adds there.
const REBUILDABLE_BUILD_CACHES: &[&str] = &["ah/cargo-target"];

/// Whether `entry` (relative to `.cache`) is, or lies inside, an allow-listed
/// build cache. An entry that is an *ancestor* of one (`ah`, when `.cache/ah`
/// could not be listed) is not: removing it would take Agent Harbor's state
/// with it.
fn is_rebuildable(entry: &Path) -> bool {
    REBUILDABLE_BUILD_CACHES.iter().any(|cache| entry.starts_with(cache))
}

/// A toolchain directory present in a managed home.
#[derive(Debug, Clone, Serialize)]
pub struct ToolchainDir {
    pub path: PathBuf,
    pub bytes: u64,
    /// Whether new agent launches still put tool caches here. `.cache` no
    /// longer receives build caches: launches set `XDG_CACHE_HOME` to the
    /// developer's. (Agent Harbor itself may still write its own state under
    /// it, see [`REBUILDABLE_BUILD_CACHES`].)
    pub still_written: bool,
    pub largest: Vec<CacheEntry>,
    /// The entries a user may remove to reclaim the space: the allow-listed
    /// build caches ([`REBUILDABLE_BUILD_CACHES`]) of a directory launches no
    /// longer put tool caches in. Empty while launches still write it.
    pub reclaimable: Vec<CacheEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentHomeReport {
    pub agent: String,
    pub home: PathBuf,
    pub dirs: Vec<ToolchainDir>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentHomeCachesReport {
    pub agents_root: PathBuf,
    pub homes: Vec<AgentHomeReport>,
    pub total_bytes: u64,
}

impl GcAgentHomeCachesArgs {
    pub async fn run(&self) -> Result<()> {
        let agents_root = crate::agent::start::ah_managed_state_root()?.join("agents");
        let top = self.top;
        let report = tokio::task::spawn_blocking(move || inventory(&agents_root, top))
            .await
            .context("agent-home cache inventory panicked")??;
        if self.json {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else {
            print!("{}", render(&report));
        }
        Ok(())
    }
}

/// How many bytes one file-system object accounts for.
type Measure = fn(&std::fs::Metadata) -> u64;

/// Measure every toolchain directory of every managed home under `agents_root`
/// by allocated size, what removing it would reclaim.
pub fn inventory(agents_root: &Path, top: usize) -> Result<AgentHomeCachesReport> {
    inventory_with(agents_root, top, allocated)
}

fn inventory_with(
    agents_root: &Path,
    top: usize,
    measure: Measure,
) -> Result<AgentHomeCachesReport> {
    let mut homes = Vec::new();
    let entries = match std::fs::read_dir(agents_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(AgentHomeCachesReport {
                agents_root: agents_root.to_path_buf(),
                homes,
                total_bytes: 0,
            });
        }
        Err(error) => {
            return Err(error).with_context(|| format!("read {}", agents_root.display()));
        }
    };
    let mut agent_homes: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect();
    agent_homes.sort();

    let mut total_bytes = 0;
    for home in agent_homes {
        let mut dirs = Vec::new();
        for dir in managed_home_toolchain_dirs(&home) {
            if !std::fs::symlink_metadata(&dir).is_ok_and(|meta| meta.is_dir()) {
                continue;
            }
            let mut entries = measure_entries(&dir, measure);
            let bytes = entries.iter().map(|entry| entry.bytes).sum();
            entries.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
            let still_written = dir != home.join(".cache");
            let reclaimable = if still_written {
                Vec::new()
            } else {
                entries.iter().filter(|entry| is_rebuildable(&entry.path)).cloned().collect()
            };
            entries.truncate(top);
            total_bytes += bytes;
            dirs.push(ToolchainDir {
                still_written,
                path: dir,
                bytes,
                largest: entries,
                reclaimable,
            });
        }
        if !dirs.is_empty() {
            homes.push(AgentHomeReport {
                agent: home.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                home,
                dirs,
            });
        }
    }
    Ok(AgentHomeCachesReport {
        agents_root: agents_root.to_path_buf(),
        homes,
        total_bytes,
    })
}

/// The disk usage of every entry two levels below `dir` (a file one level
/// below counts as its own entry), measured in parallel. A file with several
/// hard links (cargo links `deps/` artifacts into the profile directory) is
/// counted once.
fn measure_entries(dir: &Path, measure: Measure) -> Vec<CacheEntry> {
    let mut units = Vec::new();
    for child in read_dir_paths(dir) {
        let is_dir = std::fs::symlink_metadata(&child).is_ok_and(|meta| meta.is_dir());
        let grandchildren = if is_dir {
            read_dir_paths(&child)
        } else {
            Vec::new()
        };
        if grandchildren.is_empty() {
            units.push(child);
        } else {
            units.extend(grandchildren);
        }
    }

    let queue = Mutex::new(units);
    let seen = Mutex::new(HashSet::new());
    let results = Mutex::new(Vec::new());
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).min(16);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let Some(unit) = queue.lock().expect("queue").pop() else {
                        break;
                    };
                    let bytes = disk_usage(&unit, &seen, measure);
                    let path = unit.strip_prefix(dir).unwrap_or(&unit).to_path_buf();
                    results.lock().expect("results").push(CacheEntry { path, bytes });
                }
            });
        }
    });
    results.into_inner().expect("results")
}

fn read_dir_paths(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|entries| entries.filter_map(Result::ok).map(|entry| entry.path()).collect())
        .unwrap_or_default()
}

/// Bytes under `path`, without following symbolic links. Unreadable entries
/// count as zero: this is a report, not an audit.
fn disk_usage(path: &Path, seen: &Mutex<HashSet<(u64, u64)>>, measure: Measure) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    let mut total = if first_link(path, &meta, seen) {
        measure(&meta)
    } else {
        0
    };
    if meta.is_dir() {
        for child in read_dir_paths(path) {
            total += disk_usage(&child, seen, measure);
        }
    }
    total
}

/// Whether this is the first time the walk meets this file (a file with
/// several hard links is met once per link).
#[cfg(unix)]
fn first_link(_path: &Path, meta: &std::fs::Metadata, seen: &Mutex<HashSet<(u64, u64)>>) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.is_dir()
        || meta.nlink() <= 1
        || seen.lock().expect("seen").insert((meta.dev(), meta.ino()))
}

/// [`first_link`] on Windows, where `std` exposes neither a file's link
/// count nor its identity on stable Rust (`MetadataExt::file_index` is
/// unstable), so they are read from the file itself: the volume serial
/// number and file index identify a file on its volume, as the device and
/// inode numbers do on Unix
/// (<https://learn.microsoft.com/en-us/windows/win32/api/fileapi/ns-fileapi-by_handle_file_information>).
/// Cargo hard-links `deps/` artifacts into the profile directory on Windows
/// too; without this every such artifact was counted once per link. A file
/// that cannot be opened counts, as an unreadable one does elsewhere.
#[cfg(windows)]
fn first_link(path: &Path, meta: &std::fs::Metadata, seen: &Mutex<HashSet<(u64, u64)>>) -> bool {
    if !meta.is_file() {
        return true;
    }
    match windows_file_identity(path) {
        Some((links, identity)) if links > 1 => seen.lock().expect("seen").insert(identity),
        _ => true,
    }
}

/// The link count of the file at `path` (not following a final symbolic
/// link) and its `(volume serial number, file index)` identity.
#[cfg(windows)]
fn windows_file_identity(path: &Path) -> Option<(u32, (u64, u64))> {
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle,
    };

    // No access rights are needed to query the identity, and sharing every
    // access keeps a file another process holds open measurable.
    let file = std::fs::OpenOptions::new()
        .access_mode(0)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    // SAFETY: `info` is plain data that the call fills in, and the handle is
    // valid for the call: `file` owns it until the end of this function.
    let info = unsafe {
        let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        (GetFileInformationByHandle(file.as_raw_handle(), &mut info) != 0).then_some(info)
    }?;
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Some((
        info.nNumberOfLinks,
        (u64::from(info.dwVolumeSerialNumber), index),
    ))
}

#[cfg(not(any(unix, windows)))]
fn first_link(_path: &Path, _meta: &std::fs::Metadata, _seen: &Mutex<HashSet<(u64, u64)>>) -> bool {
    true
}

#[cfg(unix)]
fn allocated(meta: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.blocks() * 512
}

#[cfg(not(unix))]
fn allocated(meta: &std::fs::Metadata) -> u64 {
    meta.len()
}

/// `value` as one POSIX shell word: single-quoted, with each embedded single
/// quote closed, escaped and reopened.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// The human-readable report, ending with what a user would run to reclaim
/// the space.
pub fn render(report: &AgentHomeCachesReport) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    if report.homes.is_empty() {
        let _ = writeln!(
            out,
            "No toolchain caches in AH-managed agent homes under {}.",
            report.agents_root.display()
        );
        return out;
    }
    let _ = writeln!(
        out,
        "Toolchain caches in AH-managed agent homes under {} (report only; nothing is deleted):",
        report.agents_root.display()
    );
    let mut reclaimable = Vec::new();
    for home in &report.homes {
        for dir in &home.dirs {
            let name = dir.path.file_name().unwrap_or_default().to_string_lossy();
            let note = if dir.still_written {
                ""
            } else {
                "  (agent launches no longer put build caches here)"
            };
            let _ = writeln!(
                out,
                "  {:<12} {:<10} {:>10}{note}",
                home.agent,
                name,
                human(dir.bytes)
            );
            for entry in &dir.largest {
                let _ = writeln!(
                    out,
                    "      {:<40} {:>10}",
                    entry.path.display(),
                    human(entry.bytes)
                );
            }
            reclaimable.extend(
                dir.reclaimable
                    .iter()
                    .filter(|entry| entry.bytes > 0)
                    .map(|entry| dir.path.join(&entry.path)),
            );
        }
    }
    let _ = writeln!(out, "Total: {}", human(report.total_bytes));
    if !reclaimable.is_empty() {
        let _ = writeln!(
            out,
            "\nAgent launches now use the developer's {XDG_CACHE_HOME} \
             (specs/Credentials-Management.md § \"Developer Caches In An AH-Managed Home\"), so \
             the build caches earlier launches left in the managed homes are no longer used. \
             Only those are suggested ({}); everything else under .cache is listed for \
             information only, because it may be Agent Harbor's own state (snapshot \
             repositories, live session worktrees, AgentHarborFS stores and mount points, which \
             `ah branch rm` reclaims with their branch; VM snapshot metadata, which is kept per \
             VM). To reclaim the build caches, end the agent \
             sessions started before the change and run:",
            REBUILDABLE_BUILD_CACHES.join(", ")
        );
        for path in reclaimable {
            let _ = writeln!(out, "  rm -rf {}", shell_quote(&path.display().to_string()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tests measure apparent size: allocation is filesystem-specific, and
    /// ZFS reports a fresh file's blocks only once its transaction group syncs.
    fn apparent(meta: &std::fs::Metadata) -> u64 {
        if meta.is_dir() { 0 } else { meta.len() }
    }

    fn inventory(agents_root: &Path, top: usize) -> Result<AgentHomeCachesReport> {
        inventory_with(agents_root, top, apparent)
    }

    fn write_noise(path: &Path, len: usize) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, vec![0x5a; len]).expect("write");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn reports_managed_home_caches_largest_first_and_suggests_only_dot_cache() {
        let root = tempfile::tempdir().expect("tempdir");
        let agents = root.path().join("agents");
        let claude = agents.join("claude");
        write_noise(&claude.join(".cache/ah/cargo-target/aaaa/big"), 4 << 20);
        write_noise(&claude.join(".cache/ah/cargo-home/small"), 64 << 10);
        write_noise(&claude.join(".cache/pip/x"), 256 << 10);
        // The agent's credentials are not a toolchain directory.
        write_noise(&claude.join(".claude/.credentials.json"), 1 << 20);
        write_noise(&claude.join(".cargo/registry/index"), 128 << 10);
        // A home without toolchain directories is not listed.
        std::fs::create_dir_all(agents.join("codex/.codex")).expect("mkdir");

        let report = inventory(&agents, 2).expect("inventory");
        assert_eq!(report.homes.len(), 1, "{report:?}");
        let home = &report.homes[0];
        assert_eq!(home.agent, "claude");
        let names: Vec<_> = home.dirs.iter().map(|dir| dir.path.clone()).collect();
        assert_eq!(names, vec![claude.join(".cache"), claude.join(".cargo")]);

        let cache = &home.dirs[0];
        assert!(!cache.still_written);
        assert!(home.dirs[1].still_written);
        assert_eq!(
            cache.largest.iter().map(|entry| entry.path.clone()).collect::<Vec<_>>(),
            vec![PathBuf::from("ah/cargo-target"), PathBuf::from("pip/x")],
            "the largest entries two levels deep, truncated to --top"
        );
        assert_eq!(cache.largest[0].bytes, 4 << 20, "{cache:?}");
        assert_eq!(
            cache.bytes,
            (4 << 20) + (64 << 10) + (256 << 10),
            "{cache:?}"
        );
        assert_eq!(
            report.total_bytes,
            home.dirs.iter().map(|dir| dir.bytes).sum::<u64>()
        );

        let text = render(&report);
        // Joined a component at a time, so the expected text has the
        // platform's separators throughout, as the report's paths do.
        assert!(
            text.contains(&format!(
                "rm -rf '{}'",
                claude.join(".cache").join("ah").join("cargo-target").display()
            )),
            "{text}"
        );
        assert!(
            !text.contains(&format!("rm -rf '{}'\n", claude.join(".cache").display())),
            "the whole .cache is never suggested: {text}"
        );
        assert!(
            !text.contains(".cargo'"),
            "only .cache is suggested for removal: {text}"
        );
        assert!(
            claude.join(".cache/ah/cargo-target/aaaa/big").exists(),
            "nothing is deleted"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn only_allow_listed_build_caches_are_suggested_for_removal() {
        let root = tempfile::tempdir().expect("tempdir");
        let agents = root.path().join("agents");
        // Joined a component at a time where it reaches the expected text,
        // so the platform's separators are used throughout, as the report's.
        let cache = agents.join("claude").join(".cache");
        write_noise(&cache.join("ah/cargo-target/aaaa/big"), 1 << 20);
        write_noise(&cache.join("ah/cargo-home/registry/x"), 32 << 10);
        // Agent Harbor's own state, and a tool cache nobody vouched for.
        write_noise(&cache.join("ah/git-shadows/repo-1/HEAD"), 64 << 10);
        write_noise(&cache.join("ah/git-worktrees/s_b/file"), 64 << 10);
        write_noise(
            &cache.join("agent-harbor/agentharborfs-backstores/b/x"),
            64 << 10,
        );
        write_noise(&cache.join("ah-vm/lima-snapshots/x"), 64 << 10);
        write_noise(&cache.join("pip/x"), 64 << 10);
        let report = inventory(&agents, 10).expect("inventory");
        let text = render(&report);
        let suggested: Vec<String> = text
            .lines()
            .filter_map(|line| line.trim_start().strip_prefix("rm -rf "))
            .map(str::to_string)
            .collect();
        assert_eq!(
            suggested,
            vec![format!(
                "'{}'",
                cache.join("ah").join("cargo-target").display()
            )],
            "{text}"
        );
        assert!(
            report.homes[0].dirs[0]
                .largest
                .iter()
                .any(|e| e.path == Path::new("ah/git-worktrees")),
            "Agent Harbor state is still measured and listed, only not suggested: {report:?}"
        );
    }

    /// An entry that is an ancestor of an allow-listed cache (`.cache/ah`
    /// measured as a leaf, as it is when it cannot be listed) is never
    /// suggested: removing it would take Agent Harbor's state with it.
    #[test]
    #[serial_test::parallel(env)]
    fn an_ancestor_of_a_build_cache_is_never_suggested() {
        let root = tempfile::tempdir().expect("tempdir");
        let agents = root.path().join("agents");
        let cache = agents.join("claude/.cache");
        write_noise(&cache.join("ah"), 1 << 20);
        let report = inventory(&agents, 5).expect("inventory");
        assert!(
            report.homes[0].dirs[0].largest.iter().any(|e| e.path == Path::new("ah")),
            "{report:?}"
        );
        assert!(!render(&report).contains("rm -rf"), "{}", render(&report));
        assert!(!is_rebuildable(Path::new("ah")));
        assert!(is_rebuildable(Path::new("ah/cargo-target")));
        assert!(is_rebuildable(Path::new("ah/cargo-target/aaaa")));
        assert!(!is_rebuildable(Path::new("ah/git-worktrees")));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn suggested_paths_are_quoted_as_one_shell_word() {
        assert_eq!(shell_quote("/a/b"), "'/a/b'");
        assert_eq!(shell_quote("/it's"), "'/it'\\''s'");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn hard_links_are_counted_once() {
        let root = tempfile::tempdir().expect("tempdir");
        let agents = root.path().join("agents");
        let target = agents.join("claude/.cache/ah/cargo-target");
        write_noise(&target.join("deps/libx.rlib"), 1 << 20);
        std::fs::hard_link(target.join("deps/libx.rlib"), target.join("libx.rlib")).expect("link");
        let report = inventory(&agents, 5).expect("inventory");
        let bytes = report.homes[0].dirs[0].bytes;
        assert_eq!(bytes, 1 << 20, "a hard-linked artifact is counted once");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_missing_agents_root_is_an_empty_report() {
        let root = tempfile::tempdir().expect("tempdir");
        let report = inventory(&root.path().join("agents"), 5).expect("inventory");
        assert!(report.homes.is_empty());
        assert!(render(&report).starts_with("No toolchain caches"));
    }
}
