// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! tmux binary selection helpers for CLI startup.
//!
//! Some environments expose multiple tmux binaries on PATH. If the first binary is broken
//! (for example, immediately failing with "server exited unexpectedly" on `new-session`),
//! TUI startup fails before dashboard rendering. We probe PATH candidates with an isolated
//! socket and prefer the first healthy candidate for this process.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

pub(crate) const AH_TMUX_SOCKET_ENV: &str = "AH_TMUX_SOCKET";

/// Prefer a healthy tmux binary from PATH for the current process.
///
/// This function is best-effort and never fails hard. If no healthy candidate is found,
/// PATH remains unchanged and later command invocations report their own errors.
pub(crate) fn prefer_healthy_tmux_binary_on_path() {
    let target_socket = std::env::var(AH_TMUX_SOCKET_ENV).ok();
    prefer_healthy_tmux_binary_for_socket(target_socket.as_deref());
}

/// Prefer a healthy tmux binary from PATH for a specific tmux socket.
///
/// When `target_socket` points at a live tmux server, this prefers a PATH tmux binary that can
/// actually talk to that server. This is important for named-instance workflows where an older
/// tmux client can still create isolated sockets successfully, yet fail with `server exited
/// unexpectedly` when targeting the long-running Agent Harbor server socket.
pub(crate) fn prefer_healthy_tmux_binary_for_socket(target_socket: Option<&str>) {
    let target_socket = target_socket.map(str::trim).filter(|value| !value.is_empty());

    let path = match std::env::var_os("PATH") {
        Some(path) => path,
        None => return,
    };

    let candidates = tmux_candidates_from_path(&path);
    if candidates.is_empty() {
        return;
    }

    if let Some(socket) = target_socket {
        if let Some(selected) = select_tmux_binary_for_socket(&candidates, socket) {
            apply_selected_tmux_binary(&path, &candidates, selected);
            return;
        }
    }

    if let Some(selected) = select_healthy_tmux_binary(&candidates) {
        apply_selected_tmux_binary(&path, &candidates, selected);
        return;
    }

    if target_socket.is_some() {
        tracing::warn!(
            tmux_socket = target_socket.unwrap_or_default(),
            "No PATH tmux binary could communicate with the requested tmux socket"
        );
        return;
    }

    if let Some(fallback) = select_socket_fallback_tmux_binary(&candidates) {
        let socket_name = format!("ah-cli-{}", std::process::id());
        std::env::set_var(AH_TMUX_SOCKET_ENV, &socket_name);
        tracing::warn!(
            tmux_bin = %fallback.display(),
            tmux_socket = %socket_name,
            "No healthy tmux binary found for default socket; falling back to dedicated tmux socket"
        );
        return;
    }

    tracing::warn!("No healthy tmux binary found on PATH candidates");
}

fn apply_selected_tmux_binary(path: &OsStr, candidates: &[PathBuf], selected: PathBuf) {
    if candidates.first().is_some_and(|first| first == &selected) {
        tracing::debug!(tmux_bin = %selected.display(), "Primary PATH tmux binary is healthy");
        return;
    }

    let Some(selected_dir) = selected.parent() else {
        return;
    };

    match prepend_dir_to_path(path, selected_dir) {
        Some(updated_path) => {
            std::env::set_var("PATH", &updated_path);
            tracing::warn!(
                selected_tmux = %selected.display(),
                "Primary tmux binary is unhealthy; preferring alternate PATH tmux binary"
            );
        }
        None => {
            tracing::warn!(
                selected_tmux = %selected.display(),
                "Found healthy tmux binary but failed to update PATH"
            );
        }
    }
}

fn select_healthy_tmux_binary(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates.iter().find(|candidate| tmux_binary_is_healthy(candidate)).cloned()
}

fn select_tmux_binary_for_socket(candidates: &[PathBuf], socket: &str) -> Option<PathBuf> {
    candidates
        .iter()
        .find(|candidate| tmux_binary_can_query_socket(candidate, socket))
        .cloned()
}

fn select_socket_fallback_tmux_binary(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates
        .iter()
        .find(|candidate| tmux_binary_supports_isolated_socket(candidate))
        .cloned()
}

fn tmux_binary_can_query_socket(tmux_bin: &Path, socket: &str) -> bool {
    if !tmux_binary_reports_version(tmux_bin) {
        return false;
    }

    Command::new(tmux_bin)
        .args(["-L", socket, "list-sessions"])
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn tmux_binary_is_healthy(tmux_bin: &Path) -> bool {
    if !tmux_binary_reports_version(tmux_bin) {
        return false;
    }

    // If the default socket reports "server exited unexpectedly", this binary cannot reliably
    // interact with the user's active tmux server and should be avoided.
    if default_socket_reports_server_exit(tmux_bin) {
        return false;
    }

    tmux_binary_supports_isolated_socket(tmux_bin)
}

fn tmux_binary_reports_version(tmux_bin: &Path) -> bool {
    Command::new(tmux_bin)
        .arg("-V")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn tmux_binary_supports_isolated_socket(tmux_bin: &Path) -> bool {
    if !tmux_binary_reports_version(tmux_bin) {
        return false;
    }

    let probe_id = format!("{}-{}", std::process::id(), monotonic_probe_suffix());
    let socket_name = format!("ah-health-{probe_id}");
    let session_name = format!("ah-health-session-{probe_id}");

    let mut command = Command::new(tmux_bin);
    command.args([
        "-f",
        "/dev/null",
        "-L",
        socket_name.as_str(),
        "new-session",
        "-d",
        "-s",
        session_name.as_str(),
    ]);

    if let Ok(cwd) = std::env::current_dir() {
        command.arg("-c").arg(cwd);
    }

    let result = command.output();

    // Best-effort cleanup of probe server/socket.
    let _ = Command::new(tmux_bin)
        .args(["-L", socket_name.as_str(), "kill-server"])
        .output();

    result.is_ok_and(|output| output.status.success())
}

fn default_socket_reports_server_exit(tmux_bin: &Path) -> bool {
    let output = match Command::new(tmux_bin).arg("list-sessions").output() {
        Ok(output) => output,
        Err(_) => return true,
    };

    if output.status.success() {
        return false;
    }

    let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    stderr.contains("server exited unexpectedly")
}

fn monotonic_probe_suffix() -> u128 {
    use std::time::{SystemTime, UNIX_EPOCH};

    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}

fn tmux_candidates_from_path(path: &OsStr) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut candidates = Vec::new();

    for dir in std::env::split_paths(path) {
        let candidate = dir.join("tmux");
        if !is_executable_file(&candidate) {
            continue;
        }

        if seen.insert(candidate.clone()) {
            candidates.push(candidate);
        }
    }

    candidates
}

fn is_executable_file(path: &Path) -> bool {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(_) => return false,
    };

    if !metadata.is_file() {
        return false;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }

    #[cfg(not(unix))]
    {
        true
    }
}

fn prepend_dir_to_path(existing_path: &OsStr, preferred_dir: &Path) -> Option<OsString> {
    let mut new_paths = Vec::new();
    new_paths.push(preferred_dir.to_path_buf());

    for existing_dir in std::env::split_paths(existing_path) {
        if existing_dir != preferred_dir {
            new_paths.push(existing_dir);
        }
    }

    std::env::join_paths(new_paths).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    static UNIQUE_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn unique_temp_dir(test_name: &str) -> PathBuf {
        let mut path = std::env::temp_dir();
        let nonce = UNIQUE_COUNTER.fetch_add(1, Ordering::Relaxed);
        path.push(format!(
            "ah-cli-tmux-binary-test-{}-{}-{}",
            test_name,
            std::process::id(),
            nonce
        ));
        path
    }

    #[cfg(unix)]
    fn write_executable_script(path: &Path, contents: &str) {
        std::fs::write(path, contents).expect("write script");
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path).expect("script metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).expect("set executable bit");
    }

    fn fake_tmux_failure_script() -> &'static str {
        r#"#!/usr/bin/env bash
if [ "$1" = "-V" ]; then
  echo "tmux 3.5a"
  exit 0
fi
if [ "$1" = "list-sessions" ]; then
  echo "server exited unexpectedly" >&2
  exit 1
fi
if [ "$1" = "-L" ]; then
  if [ "$3" = "kill-server" ]; then
    exit 0
  fi
fi
if [[ "$*" == *"new-session"* ]]; then
  echo "server exited unexpectedly" >&2
  exit 1
fi
exit 0
"#
    }

    fn fake_tmux_server_exit_on_default_socket_script() -> &'static str {
        r#"#!/usr/bin/env bash
if [ "$1" = "-V" ]; then
  echo "tmux 3.5a"
  exit 0
fi
if [ "$1" = "list-sessions" ]; then
  echo "server exited unexpectedly" >&2
  exit 1
fi
if [ "$1" = "-L" ] && [ "$3" = "kill-server" ]; then
  exit 0
fi
if [[ "$*" == *"new-session"* ]]; then
  exit 0
fi
exit 0
"#
    }

    fn fake_tmux_success_script() -> &'static str {
        r#"#!/usr/bin/env bash
if [ "$1" = "-V" ]; then
  echo "tmux 3.6a"
  exit 0
fi
if [ "$1" = "-L" ] && [ "$3" = "kill-server" ]; then
  exit 0
fi
if [[ "$*" == *"new-session"* ]]; then
  exit 0
fi
exit 0
"#
    }

    fn fake_tmux_socket_mismatch_script() -> &'static str {
        r#"#!/usr/bin/env bash
if [ "$1" = "-V" ]; then
  echo "tmux 3.5a"
  exit 0
fi
if [ "$1" = "-L" ] && [ "$3" = "list-sessions" ]; then
  echo "server exited unexpectedly" >&2
  exit 1
fi
if [ "$1" = "list-sessions" ]; then
  exit 0
fi
if [ "$1" = "-L" ] && [ "$3" = "kill-server" ]; then
  exit 0
fi
if [[ "$*" == *"new-session"* ]]; then
  exit 0
fi
exit 0
"#
    }

    fn fake_tmux_only_isolated_socket_script() -> &'static str {
        r#"#!/usr/bin/env bash
if [ "$1" = "-V" ]; then
  echo "tmux 3.5a"
  exit 0
fi
if [ "$1" = "list-sessions" ]; then
  echo "server exited unexpectedly" >&2
  exit 1
fi
if [ "$1" = "-L" ] && [ "$3" = "kill-server" ]; then
  exit 0
fi
if [[ "$*" == *"new-session"* ]]; then
  exit 0
fi
exit 0
"#
    }

    struct EnvVarGuard {
        key: &'static str,
        original: Option<OsString>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, value: impl AsRef<OsStr>) -> Self {
            let original = std::env::var_os(key);
            std::env::set_var(key, value.as_ref());
            Self { key, original }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            if let Some(value) = self.original.take() {
                std::env::set_var(self.key, value);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }

    #[test]
    #[cfg(unix)]
    fn selects_second_candidate_when_first_fails_new_session_health_probe() {
        let temp_root = unique_temp_dir("selects_second_candidate");
        let first_dir = temp_root.join("first");
        let second_dir = temp_root.join("second");
        std::fs::create_dir_all(&first_dir).expect("create first dir");
        std::fs::create_dir_all(&second_dir).expect("create second dir");

        let first_tmux = first_dir.join("tmux");
        let second_tmux = second_dir.join("tmux");
        write_executable_script(&first_tmux, fake_tmux_failure_script());
        write_executable_script(&second_tmux, fake_tmux_success_script());

        let path =
            std::env::join_paths([first_dir.clone(), second_dir.clone()]).expect("join path list");
        let candidates = tmux_candidates_from_path(path.as_os_str());
        assert_eq!(candidates.len(), 2, "expected two tmux candidates");

        let selected = select_healthy_tmux_binary(&candidates).expect("select healthy tmux");
        assert_eq!(selected, second_tmux, "expected fallback tmux binary");

        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    #[cfg(unix)]
    fn selects_second_candidate_when_first_reports_server_exit_on_default_socket() {
        let temp_root = unique_temp_dir("default_socket_server_exit");
        let first_dir = temp_root.join("first");
        let second_dir = temp_root.join("second");
        std::fs::create_dir_all(&first_dir).expect("create first dir");
        std::fs::create_dir_all(&second_dir).expect("create second dir");

        let first_tmux = first_dir.join("tmux");
        let second_tmux = second_dir.join("tmux");
        write_executable_script(
            &first_tmux,
            fake_tmux_server_exit_on_default_socket_script(),
        );
        write_executable_script(&second_tmux, fake_tmux_success_script());

        let path =
            std::env::join_paths([first_dir.clone(), second_dir.clone()]).expect("join path list");
        let candidates = tmux_candidates_from_path(path.as_os_str());
        assert_eq!(candidates.len(), 2, "expected two tmux candidates");

        let selected = select_healthy_tmux_binary(&candidates).expect("select healthy tmux");
        assert_eq!(selected, second_tmux, "expected fallback tmux binary");

        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    #[cfg(unix)]
    fn prepends_selected_tmux_directory_and_preserves_others() {
        let temp_root = unique_temp_dir("prepend_path");
        let first = temp_root.join("first");
        let second = temp_root.join("second");
        let third = temp_root.join("third");
        std::fs::create_dir_all(&first).expect("create first");
        std::fs::create_dir_all(&second).expect("create second");
        std::fs::create_dir_all(&third).expect("create third");

        let original = std::env::join_paths([first.clone(), second.clone(), third.clone()])
            .expect("join original path");
        let rewritten = prepend_dir_to_path(original.as_os_str(), &second).expect("rewrite path");
        let rewritten_dirs: Vec<PathBuf> = std::env::split_paths(&rewritten).collect();

        assert_eq!(rewritten_dirs.first(), Some(&second));
        assert!(rewritten_dirs.contains(&first));
        assert!(rewritten_dirs.contains(&third));
        assert_eq!(
            rewritten_dirs.iter().filter(|entry| *entry == &second).count(),
            1,
            "selected directory should not be duplicated"
        );

        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    #[cfg(unix)]
    fn tmux_candidates_from_path_filters_missing_and_non_executable_files() {
        let temp_root = unique_temp_dir("candidate_filter");
        let executable_dir = temp_root.join("exec");
        let nonexec_dir = temp_root.join("nonexec");
        let missing_dir = temp_root.join("missing");
        std::fs::create_dir_all(&executable_dir).expect("create exec dir");
        std::fs::create_dir_all(&nonexec_dir).expect("create nonexec dir");

        let exec_tmux = executable_dir.join("tmux");
        write_executable_script(&exec_tmux, fake_tmux_success_script());

        let nonexec_tmux = nonexec_dir.join("tmux");
        let mut file = std::fs::File::create(&nonexec_tmux).expect("create nonexec file");
        writeln!(file, "#!/usr/bin/env bash").expect("write nonexec script");

        let path = std::env::join_paths([executable_dir.clone(), nonexec_dir.clone(), missing_dir])
            .expect("join candidate path");
        let candidates = tmux_candidates_from_path(path.as_os_str());

        assert_eq!(candidates, vec![exec_tmux]);

        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    #[cfg(unix)]
    fn selects_socket_fallback_when_default_socket_is_unhealthy_but_isolated_probe_succeeds() {
        let temp_root = unique_temp_dir("socket_fallback");
        let first_dir = temp_root.join("first");
        let second_dir = temp_root.join("second");
        std::fs::create_dir_all(&first_dir).expect("create first dir");
        std::fs::create_dir_all(&second_dir).expect("create second dir");

        let first_tmux = first_dir.join("tmux");
        let second_tmux = second_dir.join("tmux");
        write_executable_script(&first_tmux, fake_tmux_only_isolated_socket_script());
        write_executable_script(&second_tmux, fake_tmux_failure_script());

        let candidates = vec![first_tmux.clone(), second_tmux];
        let selected = select_socket_fallback_tmux_binary(&candidates)
            .expect("should choose isolated-socket fallback candidate");
        assert_eq!(selected, first_tmux);

        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    #[cfg(unix)]
    fn prefers_binary_that_can_talk_to_explicit_socket() {
        let temp_root = unique_temp_dir("socket_specific_selection");
        let first_dir = temp_root.join("first");
        let second_dir = temp_root.join("second");
        std::fs::create_dir_all(&first_dir).expect("create first dir");
        std::fs::create_dir_all(&second_dir).expect("create second dir");

        let first_tmux = first_dir.join("tmux");
        let second_tmux = second_dir.join("tmux");
        write_executable_script(&first_tmux, fake_tmux_socket_mismatch_script());
        write_executable_script(&second_tmux, fake_tmux_success_script());

        let mut path_entries = vec![first_dir.clone(), second_dir.clone()];
        path_entries.extend(
            std::env::var_os("PATH")
                .map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
                .unwrap_or_default(),
        );
        let path = std::env::join_paths(path_entries).expect("join path list");
        let _path_guard = EnvVarGuard::set("PATH", &path);
        let _socket_guard = EnvVarGuard::set(AH_TMUX_SOCKET_ENV, "agent-harbor-agents-first");

        prefer_healthy_tmux_binary_on_path();

        let resolved_path = std::env::var_os("PATH").expect("resolved path");
        let resolved_dirs: Vec<PathBuf> = std::env::split_paths(&resolved_path).collect();
        assert_eq!(resolved_dirs.first(), Some(&second_dir));
        assert_eq!(
            std::env::var(AH_TMUX_SOCKET_ENV).ok().as_deref(),
            Some("agent-harbor-agents-first"),
            "explicit socket should remain unchanged"
        );

        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    #[cfg(unix)]
    fn explicit_socket_does_not_force_path_rewrite_when_primary_binary_can_query_it() {
        let temp_root = unique_temp_dir("socket_specific_primary_ok");
        let first_dir = temp_root.join("first");
        let second_dir = temp_root.join("second");
        std::fs::create_dir_all(&first_dir).expect("create first dir");
        std::fs::create_dir_all(&second_dir).expect("create second dir");

        let first_tmux = first_dir.join("tmux");
        let second_tmux = second_dir.join("tmux");
        write_executable_script(&first_tmux, fake_tmux_success_script());
        write_executable_script(&second_tmux, fake_tmux_failure_script());

        let mut path_entries = vec![first_dir.clone(), second_dir.clone()];
        path_entries.extend(
            std::env::var_os("PATH")
                .map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
                .unwrap_or_default(),
        );
        let path = std::env::join_paths(path_entries).expect("join path list");
        let _path_guard = EnvVarGuard::set("PATH", &path);
        let _socket_guard = EnvVarGuard::set(AH_TMUX_SOCKET_ENV, "agent-harbor-agents-first");

        prefer_healthy_tmux_binary_on_path();

        let resolved_path = std::env::var_os("PATH").expect("resolved path");
        let resolved_dirs: Vec<PathBuf> = std::env::split_paths(&resolved_path).collect();
        assert_eq!(resolved_dirs.first(), Some(&first_dir));

        let _ = std::fs::remove_dir_all(&temp_root);
    }
}
