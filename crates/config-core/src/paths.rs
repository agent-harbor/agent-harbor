// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration file path discovery

use std::path::{Path, PathBuf};

/// Configuration file paths for different scopes
#[derive(Debug, Clone)]
pub struct Paths {
    pub system: PathBuf,
    pub user: PathBuf,
    pub repo: Option<PathBuf>,
    pub repo_user: Option<PathBuf>,
    pub cli_config: Option<PathBuf>,
}

/// Discover configuration file paths for the current environment
pub fn discover_paths(repo_root: Option<&Path>) -> Paths {
    let system = system_config_path();
    let user = resolve_user_config_path(&system);

    let (repo, repo_user) = if let Some(repo_root) = repo_root {
        let repo = repo_root.join(REPO_CONFIG_DIR).join("config.toml");
        let repo_user = repo_root.join(REPO_CONFIG_DIR).join("config.user.toml");
        (Some(repo), Some(repo_user))
    } else {
        (None, None)
    };

    Paths {
        system,
        user,
        repo,
        repo_user,
        cli_config: None,
    }
}

/// The directory name a repository's configuration layers live in.
///
/// One spelling in one place: [`discover_paths`] joins it twice and
/// [`discover_repo_root`] tests for it, and three literals is how they end up
/// disagreeing about what a repository root looks like.
pub const REPO_CONFIG_DIR: &str = ".agents";

/// Walk **up** from `start` to the nearest ancestor holding a `.agents` directory.
///
/// # Why this exists (TPWI M17 residual 2)
///
/// [`discover_paths`] reads `<repo>/.agents/config.toml` at the path it is handed and
/// does no discovery of its own. That is correct for a library, and it made
/// `ah config --explain-security` — the one audit surface an operator would point at a
/// freshly cloned repository — report **nothing** from that repository unless `--repo`
/// was passed. M17's *launch gate* already resolved the root itself, because a gate
/// that can be bypassed by omitting a flag is not a gate; the report was left alone
/// because changing global `--repo` resolution ripples through every `ah config`
/// subcommand. M18 surfaces credential-storage policy to an operator, so the report is
/// this milestone's to make honest by default.
///
/// The walk lives **here**, next to `discover_paths`, rather than in the CLI, because
/// the gate and the report must agree about which repository they are talking about and
/// two independent walks is how they stop agreeing.
///
/// # `None` rather than a fallback
///
/// Returning `Some(start)` when nothing is found would make "outside any repository"
/// indistinguishable from "at a repository root with no config" — and distinguishing
/// exactly those two is the required positive control for the report: run outside a
/// repository, and the security-critical keys must read `(no scope set it)` rather than
/// a scope the tool invented.
///
/// The walk is bounded by the filesystem root, so it terminates on any path, and it
/// touches only directory metadata, so it is cheap enough to run on every invocation.
pub fn discover_repo_root(start: &Path) -> Option<PathBuf> {
    let mut candidate: &Path = start;
    loop {
        if candidate.join(REPO_CONFIG_DIR).is_dir() {
            return Some(candidate.to_path_buf());
        }
        candidate = candidate.parent()?;
    }
}

/// [`discover_repo_root`] from the process working directory.
///
/// Separate so a caller that has an explicit starting directory (a `--cwd` flag) cannot
/// accidentally get the process's instead.
pub fn discover_repo_root_from_cwd() -> Option<PathBuf> {
    discover_repo_root(&std::env::current_dir().ok()?)
}

/// The per-platform system configuration file path (`/etc/agent-harbor/…`,
/// `/Library/Application Support/…`, `%ProgramData%/…`). Public so the loader,
/// the CLI and the TUI resolve the user path against the same system file.
pub fn system_config_path() -> PathBuf {
    get_system_config_path()
}

/// How the user configuration file path was resolved. Recorded so
/// `ah config --explain` can print the reason alongside the resolved path, as
/// `specs/Configuration.md` requires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserConfigLocationReason {
    /// `AH_HOME` was set; the user file is `$AH_HOME/config.toml` and
    /// `user-config-location` is not consulted.
    AhHome,
    /// The `AH_USER_CONFIG_LOCATION` environment variable selected it (carries
    /// the raw value).
    EnvVar(String),
    /// The system layer's `user-config-location` key selected it (carries the
    /// raw value).
    SystemKey(String),
    /// No override in force; the per-platform default location.
    PlatformDefault,
}

/// Resolve the user-scope configuration file path, honoring the three
/// overrides from `specs/Configuration.md` §"Choosing the user configuration
/// location", in precedence order:
///
/// 1. `AH_HOME` ⇒ `$AH_HOME/config.toml` (wins; the key is not consulted).
/// 2. `AH_USER_CONFIG_LOCATION` (same values as the key) ⇒ its resolution.
/// 3. The **system** file's `user-config-location` key ⇒ its resolution.
/// 4. Otherwise the per-platform default.
///
/// Resolution happens while loading because the key decides where the user
/// layer comes from; every user-scope writer targets the path this returns, so
/// the loader and the writers never disagree about where the user file lives.
pub fn resolve_user_config_path(system_path: &Path) -> PathBuf {
    resolve_user_config_path_with_reason(system_path).0
}

/// [`resolve_user_config_path`] with the reason it chose, for `--explain`.
pub fn resolve_user_config_path_with_reason(
    system_path: &Path,
) -> (PathBuf, UserConfigLocationReason) {
    if let Ok(ah_home) = std::env::var("AH_HOME") {
        if !ah_home.is_empty() {
            return (
                PathBuf::from(ah_home).join("config.toml"),
                UserConfigLocationReason::AhHome,
            );
        }
    }
    if let Ok(value) = std::env::var("AH_USER_CONFIG_LOCATION") {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            if let Some(path) = resolve_location_value(trimmed) {
                return (path, UserConfigLocationReason::EnvVar(trimmed.to_string()));
            }
        }
    }
    if let Some(value) = read_system_user_config_location(system_path) {
        if let Some(path) = resolve_location_value(&value) {
            return (path, UserConfigLocationReason::SystemKey(value));
        }
    }
    (
        platform_user_config_path(),
        UserConfigLocationReason::PlatformDefault,
    )
}

/// Resolve one `user-config-location` value (from the key or the env var) to a
/// path. `None` means the value is rejected (a relative path), in which case
/// the caller falls back to the platform default.
fn resolve_location_value(value: &str) -> Option<PathBuf> {
    match value {
        "platform" => Some(platform_user_config_path()),
        "xdg" => Some(xdg_user_config_path()),
        "~" => home_dir().map(PathBuf::from),
        other => {
            if let Some(rest) = other.strip_prefix("~/") {
                home_dir().map(|home| PathBuf::from(home).join(rest))
            } else {
                let path = PathBuf::from(other);
                // Relative paths are rejected per the spec; only an absolute
                // path is a valid explicit location.
                path.is_absolute().then_some(path)
            }
        }
    }
}

/// Read the top-level `user-config-location` key out of the system file, if the
/// file exists, parses, and carries the key as a string. Independent of schema
/// validation: resolution must happen before any layer is loaded.
fn read_system_user_config_location(system_path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(system_path).ok()?;
    let value: toml::Value = text.parse().ok()?;
    value.get("user-config-location")?.as_str().map(str::to_string)
}

/// The home directory, from `HOME` (Unix) or `USERPROFILE` (Windows).
fn home_dir() -> Option<String> {
    std::env::var("HOME").ok().or_else(|| std::env::var("USERPROFILE").ok())
}

/// `$XDG_CONFIG_HOME/agent-harbor/config.toml` when `XDG_CONFIG_HOME` is set,
/// otherwise `$HOME/.config/agent-harbor/config.toml` — on **every** OS. This
/// is the `"xdg"` value of `user-config-location`.
pub fn xdg_user_config_path() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("agent-harbor").join("config.toml");
        }
    }
    PathBuf::from(home_dir().unwrap_or_else(|| "/tmp".into()))
        .join(".config")
        .join("agent-harbor")
        .join("config.toml")
}

/// Get system configuration path based on platform
fn get_system_config_path() -> PathBuf {
    if cfg!(target_os = "linux") {
        PathBuf::from("/etc/agent-harbor/config.toml")
    } else if cfg!(target_os = "macos") {
        PathBuf::from("/Library/Application Support/agent-harbor/config.toml")
    } else if cfg!(target_os = "windows") {
        PathBuf::from(std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into()))
            .join("agent-harbor")
            .join("config.toml")
    } else {
        // Fallback for other platforms
        PathBuf::from("/etc/agent-harbor/config.toml")
    }
}

/// The per-platform **default** user configuration file path — the
/// `"platform"` value of `user-config-location`.
///
/// This is the location when no override is in force. `AH_HOME` is handled one
/// level up in [`resolve_user_config_path`] (it overrides the location
/// entirely), so it is intentionally not consulted here.
pub fn platform_user_config_path() -> PathBuf {
    if cfg!(target_os = "linux") {
        std::env::var("XDG_CONFIG_HOME")
            .map(|p| PathBuf::from(p).join("agent-harbor").join("config.toml"))
            .unwrap_or_else(|_| {
                PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()))
                    .join(".config")
                    .join("agent-harbor")
                    .join("config.toml")
            })
    } else if cfg!(target_os = "macos") {
        PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()))
            .join("Library")
            .join("Application Support")
            .join("agent-harbor")
            .join("config.toml")
    } else if cfg!(target_os = "windows") {
        // On Windows, ~/.config takes precedence over %APPDATA% when both exist
        let home_config = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "C:\\".into()))
            .join(".config")
            .join("agent-harbor")
            .join("config.toml");

        if home_config.exists() {
            home_config
        } else {
            PathBuf::from(std::env::var("APPDATA").unwrap_or_else(|_| "C:\\".into()))
                .join("agent-harbor")
                .join("config.toml")
        }
    } else {
        // Fallback for other platforms
        PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()))
            .join(".config")
            .join("agent-harbor")
            .join("config.toml")
    }
}

#[cfg(test)]
mod m18_discovery_tests {
    //! TPWI **M18**, discharging M17 residual 2.
    //!
    //! The walk lives here so the gate and the report share one implementation, and it is
    //! tested here so the rows that mutate it have a catcher that costs seconds rather
    //! than an `ah-cli` rebuild.

    use super::*;

    /// A repository root with a nested working directory inside it.
    fn repo_tree() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let root = tempfile::tempdir().expect("tempdir");
        let repo = root.path().join("project");
        let nested = repo.join("crates").join("thing").join("src");
        std::fs::create_dir_all(&nested).expect("mkdir nested");
        std::fs::create_dir_all(repo.join(REPO_CONFIG_DIR)).expect("mkdir .agents");
        (root, repo, nested)
    }

    /// THE residual: the walk goes **up**. A starting directory several levels below the
    /// root must resolve to the root.
    #[test]
    fn discovery_walks_up_to_the_nearest_agents_directory() {
        let (_root, repo, nested) = repo_tree();
        assert_eq!(discover_repo_root(&nested).as_deref(), Some(repo.as_path()));
        // ... and from the root itself, which is the case the pre-residual code handled.
        assert_eq!(discover_repo_root(&repo).as_deref(), Some(repo.as_path()));
    }

    /// THE POSITIVE CONTROL, one variable changed: no `.agents` anywhere above, and the
    /// answer is `None` rather than the starting directory.
    ///
    /// This is the half the report needs: `Some(start)` would make "outside any
    /// repository" indistinguishable from "at a root with no config", and distinguishing
    /// exactly those two is what the named test asserts.
    #[test]
    fn discovery_answers_none_outside_any_repository() {
        let root = tempfile::tempdir().expect("tempdir");
        let nested = root.path().join("a").join("b").join("c");
        std::fs::create_dir_all(&nested).expect("mkdir");
        // The precondition: nothing above the temporary directory carries `.agents`
        // either, or this test would pass for an unrelated reason.
        let mut ancestor: Option<&Path> = Some(nested.as_path());
        while let Some(dir) = ancestor {
            assert!(
                !dir.join(REPO_CONFIG_DIR).is_dir(),
                "{} carries a .agents directory, so this fixture is not outside a repository",
                dir.display()
            );
            ancestor = dir.parent();
        }
        assert_eq!(discover_repo_root(&nested), None);
    }

    /// The nearest ancestor wins, not the outermost. A nested repository inside a
    /// workspace must resolve to itself.
    #[test]
    fn discovery_stops_at_the_nearest_ancestor() {
        let root = tempfile::tempdir().expect("tempdir");
        let outer = root.path().join("workspace");
        let inner = outer.join("member");
        let start = inner.join("src");
        std::fs::create_dir_all(&start).expect("mkdir");
        std::fs::create_dir_all(outer.join(REPO_CONFIG_DIR)).expect("mkdir outer .agents");
        std::fs::create_dir_all(inner.join(REPO_CONFIG_DIR)).expect("mkdir inner .agents");
        assert_eq!(discover_repo_root(&start).as_deref(), Some(inner.as_path()));
    }

    /// A **file** named `.agents` is not a repository root.
    ///
    /// The degrade this pins is `is_dir()` -> `exists()`. Without the fixture, that
    /// mutation is invisible — and its consequence is that any directory containing a file
    /// called `.agents` becomes a configuration root, so `<repo>/.agents/config.toml`
    /// resolves inside a *file* and the layer silently reads as absent.
    #[test]
    fn a_file_named_agents_is_not_a_repository_root() {
        let root = tempfile::tempdir().expect("tempdir");
        let fake = root.path().join("not-a-repo");
        let start = fake.join("src");
        std::fs::create_dir_all(&start).expect("mkdir");
        std::fs::write(fake.join(REPO_CONFIG_DIR), b"not a directory").expect("write");
        assert!(
            fake.join(REPO_CONFIG_DIR).exists(),
            "the fixture must make `exists()` answer true, or it cannot distinguish the two"
        );
        assert_eq!(discover_repo_root(&start), None);
        // The positive control, one variable changed: replace the file with a directory
        // and the same starting point resolves.
        std::fs::remove_file(fake.join(REPO_CONFIG_DIR)).expect("rm");
        std::fs::create_dir_all(fake.join(REPO_CONFIG_DIR)).expect("mkdir");
        assert_eq!(discover_repo_root(&start).as_deref(), Some(fake.as_path()));
    }

    /// The walk terminates on the filesystem root rather than looping.
    #[test]
    fn discovery_terminates_at_the_filesystem_root() {
        // `/` either carries `.agents` (it does not, on any sane host) or the walk ends.
        // Either way this must return, which is the property under test.
        let _ = discover_repo_root(Path::new("/"));
    }

    /// `discover_paths` joins the same constant the walk tests for, so the root the walk
    /// finds is the root whose layers get read. Two literals is how those two stop
    /// agreeing.
    #[test]
    fn discovered_paths_are_under_the_discovered_root() {
        let (_root, repo, nested) = repo_tree();
        let found = discover_repo_root(&nested).expect("found");
        let paths = discover_paths(Some(&found));
        assert_eq!(
            paths.repo.as_deref(),
            Some(repo.join(REPO_CONFIG_DIR).join("config.toml").as_path())
        );
        assert_eq!(
            paths.repo_user.as_deref(),
            Some(repo.join(REPO_CONFIG_DIR).join("config.user.toml").as_path())
        );
    }
}
