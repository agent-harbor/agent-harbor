// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The developer's toolchain caches in an agent launched into an AH-managed home.
//!
//! Spec: `specs/Credentials-Management.md` § "Developer Caches In An AH-Managed
//! Home".
//!
//! An isolated launch sets `HOME` to `$AH_HOME/agents/<agent>/`, and every
//! location a tool derives from `HOME` follows it. For build caches that is the
//! wrong place: the managed home is live host state shared by every session of
//! that agent family, not the developer's warm cache and not the branch's clone.
//! The repository dev shell keys `CARGO_TARGET_DIR` on
//! `${XDG_CACHE_HOME:-$HOME/.cache}`, so an agent with a managed `HOME` built
//! cold into the managed home, outside its branch, sharing one target directory
//! with every concurrent branch.
//!
//! The rule implemented here: the agent sees the launcher's cache locations.
//! Only the cache locations listed by the sandbox's default tool-cache table
//! ([`sandbox_fs::policy::DEFAULT_TOOL_CACHE_DIRS`], Local-Sandboxing-on-Linux
//! §5.4.1) that are named by an environment variable are considered:
//!
//! - `XDG_CACHE_HOME` is always set: the launcher's value, or the launcher's
//!   `$HOME/.cache`. The XDG Base Directory specification defines an unset
//!   `XDG_CACHE_HOME` as `$HOME/.cache`, so setting it explicitly is
//!   indistinguishable for every conforming consumer.
//! - The tool-specific variables (`CARGO_HOME`, `RUSTUP_HOME`, `GOPATH`) are
//!   passed on when the launcher sets them, and never invented when it does not:
//!   an environment may treat "unset" differently from the tool's default path
//!   (the repository dev shell moves an unset `CARGO_HOME` under
//!   `XDG_CACHE_HOME`), and a different `CARGO_HOME` changes every registry
//!   dependency's fingerprint.
//!
//! The values are paths, not mounts: inside a path-preserving branch view the
//! developer's cache path is the branch's copy, so the agent's writes land in
//! the clone.
//!
//! The channel is the launcher's own process environment
//! ([`export_developer_cache_env`]): every agent adapter inherits what it does
//! not set, on every execution path (raw exec, spawn, the sandbox's bounded
//! environment, which allows these variables), so no adapter can be missed.
//! Adapters must therefore not point `XDG_CACHE_HOME` into the managed home.

use std::path::{Path, PathBuf};

// From `sandbox-fs` directly: `sandbox-core` (which re-exports it) is Linux-only,
// and the managed home exists on every platform.
use sandbox_fs::policy::{DEFAULT_TOOL_CACHE_DIRS, is_normalized_absolute};

/// The XDG base directory for non-essential, regenerable data.
pub const XDG_CACHE_HOME: &str = "XDG_CACHE_HOME";

/// The environment an agent launched into an AH-managed home receives so that
/// its toolchain caches are the launcher's, given the launcher's environment.
///
/// Returns nothing when the launcher's cache directory cannot be determined
/// (no absolute `XDG_CACHE_HOME` and no absolute `HOME`): the launch then keeps
/// the managed home's defaults rather than guessing.
pub fn developer_cache_env(launcher_env: impl Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    let absolute = |var: &str| {
        launcher_env(var).map(PathBuf::from).filter(|path| is_normalized_absolute(path))
    };
    let mut env = Vec::new();
    for var in DEFAULT_TOOL_CACHE_DIRS.iter().filter_map(|(var, _)| *var) {
        let value = if var == XDG_CACHE_HOME {
            absolute(XDG_CACHE_HOME).or_else(|| absolute("HOME").map(|home| home.join(".cache")))
        } else {
            absolute(var)
        };
        if let Some(value) = value {
            env.push((var.to_string(), value.to_string_lossy().into_owned()));
        }
    }
    env
}

/// Whether `key` names one of the tool-cache locations above.
pub fn is_tool_cache_env_var(key: &str) -> bool {
    DEFAULT_TOOL_CACHE_DIRS.iter().any(|(var, _)| *var == Some(key))
}

/// Export [`developer_cache_env`] of the current process into the current
/// process, so the agent it launches inherits it.
///
/// The values are this process's own effective locations (an explicit
/// `XDG_CACHE_HOME` equal to the XDG default; the others only re-exported), so
/// nothing changes for the launcher itself.
pub fn export_developer_cache_env() {
    for (key, value) in developer_cache_env(|var| std::env::var(var).ok()) {
        std::env::set_var(key, value);
    }
}

/// Toolchain directories an agent family's managed home can still hold: the
/// sandbox's default tool-cache fallbacks relative to `HOME`.
///
/// Before the rule above, `.cache` received every build an agent ran. The
/// others still fill when the launcher leaves the corresponding variable unset
/// (see the module documentation). `ah gc agent-home-caches` reports them.
pub fn managed_home_toolchain_dirs(agent_home: &Path) -> Vec<PathBuf> {
    DEFAULT_TOOL_CACHE_DIRS
        .iter()
        .map(|(_, fallback)| agent_home.join(fallback))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_test_paths::platform_absolute as abs;
    use std::collections::HashMap;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> =
            pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |key| map.get(key).cloned()
    }

    /// The environment as paths, so that an expected path matches whichever
    /// separator the platform joins with (`C:/home/dev` joined with `.cache`
    /// is `C:/home/dev\.cache` on Windows).
    fn as_map(env: Vec<(String, String)>) -> HashMap<String, PathBuf> {
        env.into_iter().map(|(key, value)| (key, PathBuf::from(value))).collect()
    }

    /// `(XDG_CACHE_HOME, <unix_path>)`, `unix_path` absolute on this platform.
    fn xdg_cache_home(unix_path: &str) -> HashMap<String, PathBuf> {
        HashMap::from([(XDG_CACHE_HOME.to_string(), PathBuf::from(abs(unix_path)))])
    }

    /// The measured case: the developer leaves `XDG_CACHE_HOME` unset. The agent
    /// must get the developer's `$HOME/.cache`, which is what the developer's
    /// own processes resolve, and no invented tool-specific variable.
    ///
    /// The paths are absolute on the platform the test runs on. On Windows this
    /// fails if a drive-qualified `HOME` is not taken for an absolute one (the
    /// managed home then kept every build cache).
    #[test]
    #[serial_test::parallel(env)]
    fn unset_xdg_cache_home_resolves_to_the_launchers_home_cache() {
        let env = as_map(developer_cache_env(env_of(&[("HOME", &abs("/home/dev"))])));
        assert_eq!(env, xdg_cache_home("/home/dev/.cache"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn explicit_launcher_locations_are_passed_on() {
        let env = as_map(developer_cache_env(env_of(&[
            ("HOME", &abs("/home/dev")),
            ("XDG_CACHE_HOME", &abs("/srv/cache")),
            ("CARGO_HOME", &abs("/home/dev/.cache/ah/cargo-home")),
            ("RUSTUP_HOME", &abs("/opt/rustup")),
            ("GOPATH", &abs("/home/dev/go")),
        ])));
        let expected = |unix_path: &str| Some(PathBuf::from(abs(unix_path)));
        assert_eq!(env.get("XDG_CACHE_HOME").cloned(), expected("/srv/cache"));
        assert_eq!(
            env.get("CARGO_HOME").cloned(),
            expected("/home/dev/.cache/ah/cargo-home")
        );
        assert_eq!(env.get("RUSTUP_HOME").cloned(), expected("/opt/rustup"));
        assert_eq!(env.get("GOPATH").cloned(), expected("/home/dev/go"));
    }

    /// A relative or non-normalized value is not a location the launcher's own
    /// tools would agree on; it is dropped rather than resolved against the
    /// agent's working directory.
    #[test]
    #[serial_test::parallel(env)]
    fn relative_values_are_not_passed_on() {
        let env = as_map(developer_cache_env(env_of(&[
            ("HOME", &abs("/home/dev")),
            ("XDG_CACHE_HOME", "relative/cache"),
            ("CARGO_HOME", &abs("/home/dev/../etc")),
        ])));
        assert_eq!(env, xdg_cache_home("/home/dev/.cache"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn no_home_and_no_cache_dir_sets_nothing() {
        assert!(developer_cache_env(env_of(&[])).is_empty());
    }
}
