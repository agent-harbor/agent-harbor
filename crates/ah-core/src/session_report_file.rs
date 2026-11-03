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
/// else `AH_HOME/recordings`, else `<data_dir>/agent-harbor/recordings` — the
/// order the direct launcher's recorder uses for `<session_id>/recording.ahr`
/// (`ah-cli` `agent_launchers::compute_ahr_path`) and the daemon's
/// recording store (`ah_server::recorder::default_recordings_dir`). An empty
/// variable is unset, as there.
#[must_use]
pub fn session_recordings_root() -> PathBuf {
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
}
