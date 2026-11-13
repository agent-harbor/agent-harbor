// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah health --caches` — enumerate configured devcontainer cache mounts
//! with on-disk sizes.
//!
//! Per `specs/Nix-Devcontainer/Devcontainer-Cache-Guidelines.md`
//! the recommended observability hook is "expose cache directories and
//! sizes via `ah health`".  This module is the implementation of that
//! hook (SC25 C4b).
//!
//! Mount discovery
//! ----------------
//! Caches are discovered from two sources, merged with explicit
//! overrides winning:
//!
//! 1. `~/.config/agent-harbor/cache-mounts.toml` — user/site-level
//!    overrides authored manually or by the devcontainer bootstrap.
//!    Schema (top-level table per entry):
//!    ```toml
//!    [cargo]
//!    path = "~/.cargo"
//!    type = "cargo"
//!    ```
//!    Unknown `type` strings are preserved verbatim.
//!
//! 2. Autodetect — well-known cache paths per the Devcontainer-Cache-
//!    Guidelines.md package-manager patterns table.

use ah_process_output::ReliableOutput;
use anyhow::Result;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// A single configured cache mount and its on-disk footprint.
#[derive(Debug, Clone, Serialize)]
pub struct CacheMountInfo {
    /// Logical name (e.g. "cargo", "nix-store", "pnpm").
    pub name: String,
    /// Resolved absolute path on the host (`~` expanded).
    pub path: PathBuf,
    /// Cache type per the guidelines table (cargo / pnpm / nix-store /
    /// pip / maven / sccache / unknown).
    pub kind: String,
    /// Whether the path exists at all on the host.
    pub exists: bool,
    /// Total size on disk in bytes (recursive). `None` if the path
    /// could not be stat'd or did not exist.
    pub size_bytes: Option<u64>,
    /// Human-readable size string (e.g. "1.2 GiB"); `None` if size is
    /// not available.
    pub size_human: Option<String>,
}

/// Output mode for the `--caches` report.
#[derive(Clone, Copy, Debug)]
pub enum OutputMode {
    Table,
    Json,
}

/// Run the `--caches` report and print to stdout.
pub fn run(mode: OutputMode) -> Result<()> {
    let mounts = collect_cache_mounts()?;
    let measured: Vec<CacheMountInfo> = mounts.into_iter().map(measure_cache_mount).collect();
    match mode {
        OutputMode::Json => print_json(&measured)?,
        OutputMode::Table => print_table(&measured),
    }
    Ok(())
}

/// Discover cache mounts from the user config + the autodetect table.
/// Returns (name -> (path, kind)).
fn collect_cache_mounts() -> Result<Vec<RawCacheEntry>> {
    let mut entries: BTreeMap<String, RawCacheEntry> = BTreeMap::new();

    // Autodetect first; user config overrides.
    for (name, path, kind) in autodetected_mounts() {
        entries.insert(
            name.to_string(),
            RawCacheEntry {
                name: name.to_string(),
                path,
                kind: kind.to_string(),
            },
        );
    }

    if let Some(user_path) = user_cache_mounts_toml() {
        if user_path.exists() {
            match std::fs::read_to_string(&user_path) {
                Ok(text) => {
                    if let Ok(table) = toml::from_str::<toml::Table>(&text) {
                        for (name, value) in table {
                            if let Some(entry) = entry_from_toml(&name, &value) {
                                entries.insert(name, entry);
                            }
                        }
                    }
                }
                Err(_) => {
                    // ignore – the user config is optional
                }
            }
        }
    }

    Ok(entries.into_values().collect())
}

#[derive(Debug)]
struct RawCacheEntry {
    name: String,
    path: PathBuf,
    kind: String,
}

fn entry_from_toml(name: &str, value: &toml::Value) -> Option<RawCacheEntry> {
    let table = value.as_table()?;
    let path_str = table.get("path")?.as_str()?;
    let kind = table.get("type").and_then(|v| v.as_str()).unwrap_or("unknown").to_string();
    Some(RawCacheEntry {
        name: name.to_string(),
        path: expand_tilde(path_str),
        kind,
    })
}

fn user_cache_mounts_toml() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("agent-harbor").join("cache-mounts.toml"))
}

fn expand_tilde(p: &str) -> PathBuf {
    if let Some(stripped) = p.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(stripped);
        }
    }
    if p == "~" {
        if let Some(home) = dirs::home_dir() {
            return home;
        }
    }
    PathBuf::from(p)
}

/// Canonical set of well-known cache paths per Devcontainer-Cache-
/// Guidelines.md §Package Manager Patterns.  Each tuple is
/// (logical-name, absolute-path, kind).
fn autodetected_mounts() -> Vec<(&'static str, PathBuf, &'static str)> {
    let mut out: Vec<(&'static str, PathBuf, &'static str)> = Vec::new();
    let home = dirs::home_dir();

    // Nix store. This is shared, system-level — listed first because
    // it's by far the largest cache the SC15 / devcontainer image
    // ever mounts.
    let nix_store = PathBuf::from("/nix/store");
    if nix_store.exists() {
        out.push(("nix-store", nix_store, "nix-store"));
    }

    if let Some(home) = home {
        // Per-user package manager caches; each is gated on the
        // directory actually existing — if it doesn't, it isn't
        // mounted into the devcontainer either, so omit it.
        for (name, rel, kind) in [
            ("cargo", ".cargo", "cargo"),
            ("rustup", ".rustup", "rustup"),
            ("npm", ".npm", "npm"),
            ("pnpm", ".cache/pnpm", "pnpm"),
            ("yarn", ".yarn", "yarn"),
            ("pip", ".cache/pip", "pip"),
            ("pipx", ".cache/pipx", "pipx"),
            ("go-mod", "go/pkg/mod", "go"),
            ("go-build", ".cache/go-build", "go"),
            ("maven", ".m2", "maven"),
            ("gradle", ".gradle", "gradle"),
            ("ccache", ".ccache", "ccache"),
            ("sccache", ".cache/sccache", "sccache"),
            ("bazel-disk", ".cache/bazel/disk", "bazel"),
            ("bazel-repo", ".cache/bazel/repo", "bazel"),
            ("buck2", ".cache/buck2/cache", "buck2"),
        ] {
            let path = home.join(rel);
            if path.exists() {
                out.push((name, path, kind));
            }
        }
    }

    out
}

fn measure_cache_mount(raw: RawCacheEntry) -> CacheMountInfo {
    let exists = raw.path.exists();
    let size_bytes = if exists { du_bytes(&raw.path) } else { None };
    let size_human = size_bytes.map(format_bytes);
    CacheMountInfo {
        name: raw.name,
        path: raw.path,
        kind: raw.kind,
        exists,
        size_bytes,
        size_human,
    }
}

/// Recursively measure `path` via the platform `du -sk` utility.
/// We shell out rather than walk in-process because `du` is
/// dramatically faster on huge trees (it uses cached
/// blocks-per-inode rather than `stat`+sum), and the Nix store
/// alone can be hundreds of thousands of files.
///
/// Returns bytes (the `-k` switch reports kibibytes; we multiply).
fn du_bytes(path: &std::path::Path) -> Option<u64> {
    let out = std::process::Command::new("du").arg("-sk").arg(path).reliable_output().ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let kib: u64 = stdout.split_whitespace().next()?.parse().ok()?;
    Some(kib.saturating_mul(1024))
}

fn format_bytes(n: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    const TIB: u64 = 1024 * GIB;
    if n >= TIB {
        format!("{:.2} TiB", n as f64 / TIB as f64)
    } else if n >= GIB {
        format!("{:.2} GiB", n as f64 / GIB as f64)
    } else if n >= MIB {
        format!("{:.1} MiB", n as f64 / MIB as f64)
    } else if n >= KIB {
        format!("{:.1} KiB", n as f64 / KIB as f64)
    } else {
        format!("{n} B")
    }
}

fn print_json(mounts: &[CacheMountInfo]) -> Result<()> {
    let total: u64 = mounts.iter().filter_map(|m| m.size_bytes).sum();
    let payload = serde_json::json!({
        "mounts": mounts,
        "total_bytes": total,
        "total_human": format_bytes(total),
    });
    println!("{}", serde_json::to_string_pretty(&payload)?);
    Ok(())
}

fn print_table(mounts: &[CacheMountInfo]) {
    if mounts.is_empty() {
        println!("No cache mounts configured or detected.");
        println!("Author ~/.config/agent-harbor/cache-mounts.toml to register custom mounts.");
        return;
    }
    let name_w = mounts.iter().map(|m| m.name.len()).max().unwrap_or(4).max(4);
    let kind_w = mounts.iter().map(|m| m.kind.len()).max().unwrap_or(4).max(4);
    let size_w = mounts
        .iter()
        .map(|m| m.size_human.as_deref().unwrap_or("-").len())
        .max()
        .unwrap_or(4)
        .max(4);
    println!(
        "{:name_w$}  {:kind_w$}  {:>size_w$}  PATH",
        "NAME",
        "TYPE",
        "SIZE",
        name_w = name_w,
        kind_w = kind_w,
        size_w = size_w
    );
    println!(
        "{}  {}  {}  {}",
        "-".repeat(name_w),
        "-".repeat(kind_w),
        "-".repeat(size_w),
        "-".repeat(4)
    );
    let mut total: u64 = 0;
    for m in mounts {
        let size = m.size_human.as_deref().unwrap_or(if m.exists { "?" } else { "missing" });
        if let Some(b) = m.size_bytes {
            total = total.saturating_add(b);
        }
        println!(
            "{:name_w$}  {:kind_w$}  {:>size_w$}  {}",
            m.name,
            m.kind,
            size,
            m.path.display(),
            name_w = name_w,
            kind_w = kind_w,
            size_w = size_w
        );
    }
    println!(
        "{}  {}  {}  {}",
        "-".repeat(name_w),
        "-".repeat(kind_w),
        "-".repeat(size_w),
        "-".repeat(4)
    );
    println!(
        "{:name_w$}  {:kind_w$}  {:>size_w$}  ({} mount{})",
        "total",
        "",
        format_bytes(total),
        mounts.len(),
        if mounts.len() == 1 { "" } else { "s" },
        name_w = name_w,
        kind_w = kind_w,
        size_w = size_w
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn format_bytes_pretty_prints() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1024), "1.0 KiB");
        assert!(format_bytes(1024 * 1024).ends_with("MiB"));
        assert!(format_bytes(1024u64 * 1024 * 1024).ends_with("GiB"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn expand_tilde_resolves_home() {
        if let Some(home) = dirs::home_dir() {
            assert_eq!(expand_tilde("~/foo"), home.join("foo"));
            assert_eq!(expand_tilde("~"), home);
        }
        assert_eq!(expand_tilde("/abs/path"), PathBuf::from("/abs/path"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn entry_from_toml_parses_minimal() {
        let v: toml::Value = toml::from_str(
            r#"
            path = "/tmp/example"
            type = "custom"
            "#,
        )
        .unwrap();
        let entry = entry_from_toml("example", &v).expect("parses");
        assert_eq!(entry.name, "example");
        assert_eq!(entry.kind, "custom");
        assert_eq!(entry.path, PathBuf::from("/tmp/example"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn entry_from_toml_defaults_kind_to_unknown() {
        let v: toml::Value = toml::from_str(r#"path = "/tmp/x""#).unwrap();
        let entry = entry_from_toml("x", &v).expect("parses");
        assert_eq!(entry.kind, "unknown");
    }
}
