// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where a session's **agent-written report** and its durable artifacts live
//! (`specs/Sub-Session-Reporting.md` § "How the result reaches the parent").
//!
//! The launcher creates `$AH_SESSION_ARTIFACTS_DIR` and names
//! `$AH_SESSION_REPORT_FILE` inside it; when the session settles,
//! `ah session report` copies that file into the session's stored report. Both
//! sides — the launch side that creates the directory and exports the two
//! variables, and the report side that reads the file back — resolve the path
//! through [`session_report_file`] and nothing else, so they cannot drift
//! apart.
//!
//! ## Why the session's recording directory
//!
//! The spec asks for a location "the sandbox can write and that outlives the
//! sandbox ... never the private `/tmp`". The session's own directory under
//! the recordings root, `<recordings_root>/<session_id>/`, is the directory the
//! recorder already owns for the session (it holds `recording.ahr`), it is
//! keyed by the id `session.finished` names, and it is outside the working
//! copy — so a report the agent writes is never itself an uncommitted change
//! of the repository it worked in, which is one of the things the settlement
//! checks for.

use std::path::{Path, PathBuf};

/// The environment variable naming the report file the agent writes.
pub const SESSION_REPORT_FILE_ENV: &str = "AH_SESSION_REPORT_FILE";

/// The environment variable naming the durable artifacts directory.
pub const SESSION_ARTIFACTS_DIR_ENV: &str = "AH_SESSION_ARTIFACTS_DIR";

/// The artifacts directory's name inside the session's recording directory.
pub const SESSION_ARTIFACTS_DIR_NAME: &str = "artifacts";

/// The report file's name inside the artifacts directory.
pub const SESSION_REPORT_FILE_NAME: &str = "report.md";

/// The root every session's recording directory sits under: `AH_RECORDINGS_DIR`,
/// else `AH_HOME/recordings`, else `recordings/` beside the daemon database
/// `AH_DAEMON_DB_PATH` names, else `<data_dir>/agent-harbor[/<worktree
/// suffix>]/recordings` — the order the direct launcher's recorder uses for
/// `<session_id>/recording.ahr` (`ah-cli` `agent_launchers::compute_ahr_path`)
/// and the daemon's recording store
/// (`ah_server::recorder::default_recordings_dir`). An empty variable is
/// unset, as there.
///
/// # Why the pinned database decides
///
/// In the default layout the daemon database (`Database::default_daemon_path`)
/// and the recordings root share one directory, `<data_dir>/agent-harbor[/<worktree
/// suffix>]`, so this step changes nothing there. It matters when the database
/// was pinned for a process whose working directory differs from the one it
/// was resolved in: a task manager pins it for every task window
/// (`local_task_manager::build_pane_env_vars`), because the dev-mode worktree
/// suffix follows the working directory. Deriving the recordings root again
/// from the window's directory gave a daemon whose database was a worktree
/// namespace's the user's primary `recordings/`, which it then indexed and
/// summarized into the namespace's database
/// (`issues/2026-11-20-a-test-daemon-in-a-dev-namespace-of-the-users-home-uses-the-users-config-and-sync-servers.org`).
/// A namespaced daemon's recordings are its namespace's
/// (`specs/Local-State-Channels.md` § "Build channels").
#[must_use]
pub fn session_recordings_root() -> PathBuf {
    let non_empty =
        |name: &str| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    if non_empty("AH_RECORDINGS_DIR").is_none() && non_empty("AH_HOME").is_none() {
        if let Some(database_dir) = non_empty("AH_DAEMON_DB_PATH")
            .and_then(|database| database.parent().map(Path::to_path_buf))
            .filter(|dir| !dir.as_os_str().is_empty())
        {
            return database_dir.join("recordings");
        }
    }
    data_subdirectory("AH_RECORDINGS_DIR", "recordings")
}

/// `$<override_var>`, else `AH_HOME/<name>`, else
/// `<data_dir>/agent-harbor[/<worktree suffix>]/<name>`: where this user's
/// Agent Harbor keeps one kind of per-session data. An empty variable is
/// unset.
pub(crate) fn data_subdirectory(override_var: &str, name: &str) -> PathBuf {
    let non_empty =
        |name: &str| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    non_empty(override_var)
        .or_else(|| non_empty("AH_HOME").map(|home| home.join(name)))
        .unwrap_or_else(|| {
            let base = dirs::data_dir()
                .or_else(|| {
                    crate::resolve_effective_user_home().map(|home| home.join(".local/share"))
                })
                .unwrap_or_else(|| PathBuf::from("."))
                .join("agent-harbor");
            let base = match ah_domain_types::workspace::get_worktree_suffix() {
                Some(suffix) => base.join(suffix),
                None => base,
            };
            base.join(name)
        })
}

/// `$AH_SESSION_ARTIFACTS_DIR` for `session_id`:
/// `<recordings_root>/<session_id>/artifacts`.
///
/// `None` when `session_id` is not one safe path component, so an id can never
/// name a directory outside the recordings root.
#[must_use]
pub fn session_artifacts_dir(session_id: &str) -> Option<PathBuf> {
    session_artifacts_dir_in(&session_recordings_root(), session_id)
}

/// `$AH_SESSION_REPORT_FILE` for `session_id`:
/// `<recordings_root>/<session_id>/artifacts/report.md`.
///
/// **The one mapping from a session id to its report file.** The launcher
/// exports it and `ah session report` reads it back; see the module docs.
#[must_use]
pub fn session_report_file(session_id: &str) -> Option<PathBuf> {
    session_report_file_in(&session_recordings_root(), session_id)
}

/// [`session_artifacts_dir`] under an explicit recordings root.
#[must_use]
pub fn session_artifacts_dir_in(recordings_root: &Path, session_id: &str) -> Option<PathBuf> {
    is_safe_path_component(session_id)
        .then(|| recordings_root.join(session_id).join(SESSION_ARTIFACTS_DIR_NAME))
}

/// [`session_report_file`] under an explicit recordings root.
#[must_use]
pub fn session_report_file_in(recordings_root: &Path, session_id: &str) -> Option<PathBuf> {
    session_artifacts_dir_in(recordings_root, session_id)
        .map(|dir| dir.join(SESSION_REPORT_FILE_NAME))
}

/// One normal path component: not empty, not `.`/`..`, no separator or NUL.
fn is_safe_path_component(component: &str) -> bool {
    if component.is_empty() || component.chars().any(|c| matches!(c, '/' | '\\' | '\0')) {
        return false;
    }
    let mut components = Path::new(component).components();
    matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn a_session_s_report_file_sits_in_its_recording_directory() {
        let root = Path::new("/state/recordings");
        assert_eq!(
            session_report_file_in(root, "0b9c6c1e-5d3f-4b8e-9d1a-2f0e3c4b5a69"),
            Some(PathBuf::from(
                "/state/recordings/0b9c6c1e-5d3f-4b8e-9d1a-2f0e3c4b5a69/artifacts/report.md"
            ))
        );
        assert_eq!(
            session_artifacts_dir_in(root, "ses_1"),
            Some(PathBuf::from("/state/recordings/ses_1/artifacts"))
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_id_that_would_leave_the_recordings_root_has_no_report_file() {
        let root = Path::new("/state/recordings");
        for hostile in ["", ".", "..", "a/b", "a\\b", "../x", "/abs", "a\0b"] {
            assert_eq!(session_report_file_in(root, hostile), None, "{hostile:?}");
        }
    }

    /// Restores the variables it changed when dropped.
    struct EnvGuard(Vec<(&'static str, Option<std::ffi::OsString>)>);

    impl EnvGuard {
        fn set(changes: &[(&'static str, Option<&std::ffi::OsStr>)]) -> Self {
            let saved = changes.iter().map(|(key, _)| (*key, std::env::var_os(key))).collect();
            for (key, value) in changes {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
            Self(saved)
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in &self.0 {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    /// A process whose daemon database was pinned for it (`AH_DAEMON_DB_PATH`,
    /// as a task manager pins it for every task window, and with no
    /// `AH_HOME` or `AH_RECORDINGS_DIR`) keeps its recordings beside that
    /// database, wherever its own working directory is.
    ///
    /// The defect
    /// (`issues/2026-11-20-a-test-daemon-in-a-dev-namespace-of-the-users-home-uses-the-users-config-and-sync-servers.org`):
    /// the recordings root was derived again from the process's working
    /// directory (the dev-mode worktree suffix), so a daemon whose database
    /// was a worktree namespace's but whose working directory was in no
    /// worktree resolved the user's primary `recordings/`, and indexed and
    /// summarized the user's own recordings into the namespace's database.
    ///
    /// No mock: a scratch `HOME`, the real resolver, a working directory
    /// outside any git worktree.
    #[test]
    #[serial_test::serial(env)]
    fn the_recordings_root_follows_a_pinned_daemon_database() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("home");
        let namespace = home.join("ns").join("agent-harbor").join("repo-0123abcd");
        let outside = temp.path().join("not-a-worktree");
        std::fs::create_dir_all(&outside).expect("create the working directory");
        let database = namespace.join("daemon.sqlite");
        let _env = EnvGuard::set(&[
            ("HOME", Some(home.as_os_str())),
            ("XDG_DATA_HOME", None),
            ("AH_HOME", None),
            ("AH_RECORDINGS_DIR", None),
            ("AH_DEV_MODE", Some(std::ffi::OsStr::new("1"))),
            ("GIT_CEILING_DIRECTORIES", Some(temp.path().as_os_str())),
            ("AH_DAEMON_DB_PATH", Some(database.as_os_str())),
        ]);
        let original = std::env::current_dir().expect("a working directory");
        std::env::set_current_dir(&outside).expect("leave every worktree");
        let root = session_recordings_root();
        std::env::set_current_dir(&original).expect("restore the working directory");
        assert_eq!(
            root,
            namespace.join("recordings"),
            "the recordings must sit beside the daemon database the process was given"
        );
    }

    /// The explicit overrides still win over the pinned database.
    #[test]
    #[serial_test::serial(env)]
    fn the_explicit_recordings_overrides_win_over_a_pinned_daemon_database() {
        let temp = tempfile::tempdir().expect("tempdir");
        let database = temp.path().join("db").join("daemon.sqlite");
        let ah_home = temp.path().join("ah-home");
        let recordings = temp.path().join("rec");
        let _env = EnvGuard::set(&[
            ("AH_DAEMON_DB_PATH", Some(database.as_os_str())),
            ("AH_HOME", Some(ah_home.as_os_str())),
            ("AH_RECORDINGS_DIR", None),
        ]);
        assert_eq!(session_recordings_root(), ah_home.join("recordings"));
        let _env = EnvGuard::set(&[("AH_RECORDINGS_DIR", Some(recordings.as_os_str()))]);
        assert_eq!(session_recordings_root(), recordings);
    }

    /// The launcher and `ah session report` resolve a session's artifacts directory and report
    /// file under the recordings root the environment names
    /// (`<recordings_root>/<session_id>/artifacts`, `.../artifacts/report.md`), and resolve
    /// neither for an id that is not one safe path component, "so an id can never name a
    /// directory outside the recordings root".
    #[test]
    #[serial_test::serial(env)]
    fn the_env_resolved_artifacts_dir_and_report_file_sit_under_the_recordings_root() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("recordings");
        let _env = EnvGuard::set(&[("AH_RECORDINGS_DIR", Some(root.as_os_str()))]);
        for id in ["ses_1", "0b9c6c1e-5d3f-4b8e-9d1a-2f0e3c4b5a69"] {
            let artifacts = root.join(id).join("artifacts");
            assert_eq!(session_artifacts_dir(id), Some(artifacts.clone()), "{id}");
            assert_eq!(
                session_report_file(id),
                Some(artifacts.join("report.md")),
                "{id}"
            );
        }
        for hostile in ["", ".", "..", "../x", "a/b"] {
            assert_eq!(session_artifacts_dir(hostile), None, "{hostile:?}");
            assert_eq!(session_report_file(hostile), None, "{hostile:?}");
        }
    }
}
