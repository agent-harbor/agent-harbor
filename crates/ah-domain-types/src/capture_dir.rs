// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where a launch's capture directory is: the directory its capture wrapper
//! writes artifacts and its synthesized-turn ledger to
//! (`specs/Remote-LLM-Proxy-Launch.md` § "The relay's tunnel log (decision
//! Q104)", `specs/LLM-Request-Capture.md` LRC-AREQ8). Here rather than in
//! `llm-api-proxy`, which also makes the directories
//! (`llm_api_proxy::capture_dir`), so that the REST server can find a
//! session's ledger without depending on the proxy.
//!
//! The root is on disk, never in a RAM-backed `/tmp` (LRC-AREQ8): the user's
//! cache directory on Linux and macOS, the user's temporary directory on
//! Windows (which is on disk there). It is not under Agent Harbor's state
//! roots (`agent_harbor_state`), because a sandboxed agent cannot see those
//! and the agent reads the launch's CA copy from this directory.

use std::path::{Path, PathBuf};

/// The variable that moves the root of every launch's directory
/// (`llm-proxy.capture-dir`, which `ah` exports to it at startup).
pub const CAPTURE_ROOT_ENV: &str = "AH_REQUEST_CAPTURE_ROOT";

/// The variable that names one launch's directory outright.
pub const CAPTURE_OUT_DIR_ENV: &str = "AH_REQUEST_CAPTURE_OUT_DIR";

/// The default per-session cap on the recovery bodies a capture directory
/// holds (`llm-proxy.capture-max-bytes`): 2 GiB (operator, 2026-12-10).
pub const DEFAULT_CAPTURE_MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// How many days a closed session's directory is kept after its last write
/// (`llm-proxy.capture-retention-days`): 30 (operator, 2026-12-10).
pub const DEFAULT_CAPTURE_RETENTION_DAYS: u32 = 30;

/// The default host-wide cap on every session's capture directory together
/// (`llm-proxy.capture-total-max-bytes`, LRC-AREQ9): 10 GiB, the proposed
/// value. Pending the operator's decision. The configuration's documentation
/// and schema state the number too.
pub const DEFAULT_CAPTURE_TOTAL_MAX_BYTES: u64 = 10 * 1024 * 1024 * 1024;

/// The root of every launch's directory: [`CAPTURE_ROOT_ENV`] when it is set
/// to an absolute path, else [`platform_capture_root`] of this process's
/// environment.
pub fn default_capture_root() -> PathBuf {
    if let Some(root) = std::env::var_os(CAPTURE_ROOT_ENV)
        .map(PathBuf::from)
        .filter(|root| root.is_absolute())
    {
        return root;
    }
    platform_capture_root(&|name| std::env::var_os(name), &std::env::temp_dir())
}

/// The platform's default root, resolved through `var`, with `temp_dir` the
/// last resort for a process with no home:
///
/// - Linux and the other Unix systems: `$XDG_CACHE_HOME/agent-harbor/request-capture`,
///   `~/.cache/…` when it is unset;
/// - macOS: `~/Library/Caches/agent-harbor/request-capture`;
/// - Windows: `%TEMP%\agent-harbor\request-capture`, on disk there.
pub fn platform_capture_root(
    var: &dyn Fn(&str) -> Option<std::ffi::OsString>,
    temp_dir: &Path,
) -> PathBuf {
    let absolute = |name: &str| var(name).map(PathBuf::from).filter(|path| path.is_absolute());
    let tail = |base: PathBuf| base.join("agent-harbor").join("request-capture");
    if cfg!(windows) {
        return tail(temp_dir.to_path_buf());
    }
    if cfg!(target_os = "macos") {
        if let Some(home) = absolute("HOME") {
            return tail(home.join("Library").join("Caches"));
        }
        return tail(temp_dir.to_path_buf());
    }
    if let Some(cache) = absolute("XDG_CACHE_HOME") {
        return tail(cache);
    }
    if let Some(home) = absolute("HOME") {
        return tail(home.join(".cache"));
    }
    tail(temp_dir.to_path_buf())
}

/// The default directory of `agent`'s session `session_id`, under
/// [`default_capture_root`].
pub fn default_out_dir(agent: &str, session_id: &str) -> PathBuf {
    default_capture_root().join(agent).join(session_id)
}

/// The directory a launch of `agent`'s session `session_id` captures to:
/// `AH_REQUEST_CAPTURE_OUT_DIR` when it is set, else [`default_out_dir`].
/// The launcher passes it to the capture wrapper as `--out-dir`, and the
/// session's synthesized-turn ledger is in it, so whatever reads that
/// ledger back (the Manager's proxy-fed baseline host) finds it here.
pub fn session_out_dir(agent: &str, session_id: &str) -> PathBuf {
    std::env::var_os(CAPTURE_OUT_DIR_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| default_out_dir(agent, session_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn lookup(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<OsString> {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(value))
        }
    }

    /// LRC-AREQ8: the root is on disk, never the temporary directory, on the
    /// Unix systems whose `/tmp` may be a RAM-backed `tmpfs`.
    #[test]
    fn the_capture_root_is_the_users_cache_directory() {
        let temp = Path::new("/tmp-ram");
        let root = platform_capture_root(
            &lookup(&[("HOME", "/home/u"), ("XDG_CACHE_HOME", "/disk/cache")]),
            temp,
        );
        let home_only = platform_capture_root(&lookup(&[("HOME", "/home/u")]), temp);
        let relative = platform_capture_root(
            &lookup(&[("HOME", "/home/u"), ("XDG_CACHE_HOME", "cache")]),
            temp,
        );
        let homeless = platform_capture_root(&lookup(&[]), temp);
        if cfg!(windows) {
            assert_eq!(root, temp.join("agent-harbor").join("request-capture"));
        } else if cfg!(target_os = "macos") {
            let expected = Path::new("/home/u/Library/Caches/agent-harbor/request-capture");
            assert_eq!(root, expected);
            assert_eq!(home_only, expected);
        } else {
            assert_eq!(root, Path::new("/disk/cache/agent-harbor/request-capture"));
            let expected = Path::new("/home/u/.cache/agent-harbor/request-capture");
            assert_eq!(home_only, expected);
            assert_eq!(relative, expected, "a relative XDG_CACHE_HOME is ignored");
        }
        assert_eq!(
            homeless,
            temp.join("agent-harbor").join("request-capture"),
            "only a process with no home falls back to the temporary directory"
        );
    }
}
