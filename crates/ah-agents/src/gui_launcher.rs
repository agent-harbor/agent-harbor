// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared machinery for GUI-class agent launchers (Cursor, Antigravity).
//!
//! CLI agents are launched as a child process, so the workspace they operate on
//! is unambiguous — it is the process's cwd. GUI agents are different: the
//! application is already running, it is usually single-instance, and asking it
//! to open a directory routes the request into *some* window. Delivering a
//! prompt without first proving which window received it risks typing into
//! whatever the operator happened to have focused.
//!
//! The shared concerns, specified once in `specs/Antigravity-Launcher.md`
//! and binding both launchers, are:
//!
//! 1. **Branch-exec composition** — the launcher runs *inside* the branch
//!    (`ah branch create --exec -- ah cursor …`), inheriting the workspace from
//!    cwd/`AH_BRANCH_ID` rather than re-implementing workspace resolution.
//! 2. **Window isolation** — the session must never bind to a pre-existing
//!    window or project. Force a new window, then *verify* through the
//!    accessibility tree that the focused window belongs to the branch
//!    workspace before anything is delivered.
//! 3. **Desktop-automation submit** — where the delivery mechanism only
//!    pre-fills (Cursor's deeplink is deliberately neutered for security), read
//!    the content back and submit through synthesized input.
//!
//! This module owns steps 2 and 3, which are identical for both agents. It
//! shells out to `ah desktop`, so it inherits that command's platform support
//! and its accessibility-permission diagnostics rather than duplicating either.

use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::process::Command;
use tracing::{debug, warn};

/// How long to wait for a freshly-launched window to appear.
const DEFAULT_WINDOW_TIMEOUT: Duration = Duration::from_secs(30);

/// Interval between window-appearance polls.
const WINDOW_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// A window as reported by `ah desktop windows --json`.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct DesktopWindow {
    /// Owning application name.
    pub app: String,
    /// Window title (empty when the window has none: the GuiAssert
    /// substrate, the Linux default, reports an untitled window's title as
    /// `null`).
    #[serde(default, deserialize_with = "null_as_empty")]
    pub title: String,
    /// `AXDocument`-style workspace identity, when the application publishes it.
    #[serde(default)]
    pub document: Option<String>,
    /// Whether the window currently holds focus.
    #[serde(default)]
    pub focused: bool,
    /// `[x, y, width, height]` in screen coordinates.
    #[serde(default)]
    pub bounds: Option<[f64; 4]>,
}

/// Deserialize a string that may be `null` as the empty string.
fn null_as_empty<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

/// Why window verification failed.
///
/// These are deliberately distinct: "no window appeared" is a timeout the
/// caller may retry, while "a window appeared but belongs to another
/// workspace" is a correctness failure that must abort before any prompt is
/// delivered.
#[derive(Debug, thiserror::Error)]
pub enum WindowVerificationError {
    #[error(
        "no {app} window for workspace {workspace} appeared within {timeout:?}; \
         the application may have failed to open the workspace"
    )]
    Timeout {
        app: String,
        workspace: PathBuf,
        timeout: Duration,
    },

    #[error(
        "the focused {app} window belongs to a different workspace \
         (expected {expected}, found {found}); refusing to deliver the prompt"
    )]
    WrongWorkspace {
        app: String,
        expected: PathBuf,
        found: String,
    },

    #[error(
        "found {count} {app} windows for workspace {workspace}; cannot decide \
         which one owns the session"
    )]
    Ambiguous {
        app: String,
        workspace: PathBuf,
        count: usize,
    },

    #[error("desktop automation is unavailable: {0}")]
    DesktopUnavailable(String),
}

/// Ask `ah desktop windows --json` for the current window list.
///
/// Uses the `ah` binary that is currently running, so a launcher invoked from a
/// build tree drives that build's desktop implementation rather than whatever
/// happens to be first on `PATH`.
pub async fn list_windows(app: Option<&str>) -> Result<Vec<DesktopWindow>, String> {
    let ah_bin = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("ah"));

    let mut cmd = Command::new(&ah_bin);
    cmd.arg("desktop").arg("windows").arg("--json");
    if let Some(app) = app {
        cmd.arg("--app").arg(app);
    }
    cmd.stdin(Stdio::null());

    let output = cmd
        .output()
        .await
        .map_err(|e| format!("failed to run `{} desktop windows`: {e}", ah_bin.display()))?;

    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }

    serde_json::from_slice(&output.stdout)
        .map_err(|e| format!("could not parse `ah desktop windows --json` output: {e}"))
}

/// Does this window belong to `workspace`?
///
/// `AXDocument` is authoritative when present: it is a `file://` URL naming the
/// open folder, so it distinguishes two branches that share a directory
/// basename. Titles are only consulted as a fallback, and then only against the
/// full path — matching on the basename alone is exactly the collision the
/// window-isolation requirement exists to prevent.
pub fn window_matches_workspace(window: &DesktopWindow, workspace: &Path) -> bool {
    let workspace_str = workspace.to_string_lossy();

    if let Some(document) = window.document.as_deref().filter(|d| !d.is_empty()) {
        let decoded = document.strip_prefix("file://").unwrap_or(document);
        // Compare canonically: the URL form usually carries a trailing slash.
        let decoded = decoded.trim_end_matches('/');
        return decoded == workspace_str.trim_end_matches('/');
    }

    // No document: fall back to a full-path title match. Editors commonly
    // render "basename — /full/path" or similar.
    !workspace_str.is_empty() && window.title.contains(workspace_str.as_ref())
}

/// Wait for exactly one window of `app` that belongs to `workspace`, and
/// return it.
///
/// This is the window-isolation guarantee in code: it does not merely wait for
/// *a* window, it insists the window it found is the branch workspace's. A
/// pre-existing window on another workspace can never satisfy it.
pub async fn wait_for_workspace_window(
    app: &str,
    workspace: &Path,
    timeout: Duration,
) -> Result<DesktopWindow, WindowVerificationError> {
    let deadline = Instant::now() + timeout;
    let mut last_error: Option<String> = None;

    loop {
        match list_windows(Some(app)).await {
            Ok(windows) => {
                let matching: Vec<&DesktopWindow> = windows
                    .iter()
                    .filter(|window| window_matches_workspace(window, workspace))
                    .collect();

                match matching.len() {
                    0 => debug!(
                        "no {app} window for {} yet ({} window(s) open)",
                        workspace.display(),
                        windows.len()
                    ),
                    1 => return Ok(matching[0].clone()),
                    count => {
                        // Two windows on one workspace means we cannot say which
                        // one the prompt would reach. Fail rather than guess.
                        return Err(WindowVerificationError::Ambiguous {
                            app: app.to_string(),
                            workspace: workspace.to_path_buf(),
                            count,
                        });
                    }
                }
            }
            Err(error) => {
                // Desktop automation being unavailable is terminal, not
                // transient: retrying cannot grant a missing permission.
                if error.contains("Accessibility permission")
                    || error.contains("no accessibility provider")
                {
                    return Err(WindowVerificationError::DesktopUnavailable(error));
                }
                last_error = Some(error);
            }
        }

        if Instant::now() >= deadline {
            if let Some(error) = last_error {
                warn!("window verification gave up after repeated errors: {error}");
            }
            return Err(WindowVerificationError::Timeout {
                app: app.to_string(),
                workspace: workspace.to_path_buf(),
                timeout,
            });
        }

        tokio::time::sleep(WINDOW_POLL_INTERVAL).await;
    }
}

/// Verify the focused window is the workspace's, immediately before acting.
///
/// Called again just before a submit even when the window was already verified:
/// focus can move between delivery and submission (a notification, the
/// operator, another launcher), and submitting into whatever now holds focus is
/// precisely the failure this guards against.
pub async fn verify_focused_window(
    app: &str,
    workspace: &Path,
) -> Result<DesktopWindow, WindowVerificationError> {
    let windows = list_windows(Some(app))
        .await
        .map_err(WindowVerificationError::DesktopUnavailable)?;

    let focused = windows.iter().find(|window| window.focused).ok_or_else(|| {
        WindowVerificationError::Timeout {
            app: app.to_string(),
            workspace: workspace.to_path_buf(),
            timeout: Duration::ZERO,
        }
    })?;

    if window_matches_workspace(focused, workspace) {
        return Ok(focused.clone());
    }

    Err(WindowVerificationError::WrongWorkspace {
        app: app.to_string(),
        expected: workspace.to_path_buf(),
        found: focused
            .document
            .clone()
            .unwrap_or_else(|| format!("window titled {:?}", focused.title)),
    })
}

/// Default window-appearance timeout.
pub fn default_window_timeout() -> Duration {
    DEFAULT_WINDOW_TIMEOUT
}

/// Type text into the focused window through `ah desktop type`.
pub async fn type_text(text: &str) -> Result<(), String> {
    run_desktop_verb(&["type", text]).await
}

/// Press a key combination through `ah desktop key`.
pub async fn press_key(combo: &str) -> Result<(), String> {
    run_desktop_verb(&["key", combo]).await
}

async fn run_desktop_verb(args: &[&str]) -> Result<(), String> {
    let ah_bin = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("ah"));
    let mut cmd = Command::new(&ah_bin);
    cmd.arg("desktop");
    for arg in args {
        cmd.arg(arg);
    }
    cmd.stdin(Stdio::null());

    let output = cmd.output().await.map_err(|e| {
        format!(
            "failed to run `{} desktop {}`: {e}",
            ah_bin.display(),
            args[0]
        )
    })?;

    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(document: Option<&str>, title: &str) -> DesktopWindow {
        DesktopWindow {
            app: "Cursor".to_string(),
            title: title.to_string(),
            document: document.map(str::to_string),
            focused: true,
            bounds: None,
        }
    }

    /// `ah desktop windows --json` on the GuiAssert substrate: camelCase
    /// fields of its own beside these, `bounds` as `[x, y, w, h]`, and a
    /// `null` title for an untitled window, which must parse.
    #[test]
    #[serial_test::parallel(env)]
    fn parses_a_guiassert_window_listing() {
        let listed: Vec<DesktopWindow> = serde_json::from_str(
            r#"[{"id":"5","pid":4711,"app":"cursor","appId":"org.invented.Editor",
                 "title":null,"document":null,"bounds":[0,0,1280,800],
                 "display":"HEADLESS-1","layer":0,"onScreen":true,"focused":true,
                 "minimized":false}]"#,
        )
        .expect("a GuiAssert window listing parses");
        assert_eq!(listed[0].title, "");
        assert_eq!(listed[0].bounds, Some([0.0, 0.0, 1280.0, 800.0]));
        assert!(listed[0].focused);
    }

    /// AXDocument is authoritative and must match the full path.
    #[test]
    #[serial_test::parallel(env)]
    fn matches_workspace_by_document_url() {
        let workspace = Path::new("/work/branches/feature-a");
        assert!(window_matches_workspace(
            &window(Some("file:///work/branches/feature-a"), "feature-a"),
            workspace
        ));
        // The URL form usually carries a trailing slash.
        assert!(window_matches_workspace(
            &window(Some("file:///work/branches/feature-a/"), "feature-a"),
            workspace
        ));
    }

    /// The collision the window-isolation requirement exists to prevent: two
    /// branches of one repository share a directory basename, so a window whose
    /// document points at a sibling branch must NOT match.
    #[test]
    #[serial_test::parallel(env)]
    fn rejects_sibling_branch_with_same_basename() {
        let workspace = Path::new("/work/branches/feature-a/repo");
        let sibling = window(Some("file:///work/branches/feature-b/repo"), "repo");
        assert!(!window_matches_workspace(&sibling, workspace));
    }

    /// Without a document, only a full-path title match counts — a bare
    /// basename in the title is not evidence of identity.
    #[test]
    #[serial_test::parallel(env)]
    fn title_fallback_requires_the_full_path() {
        let workspace = Path::new("/work/branches/feature-a/repo");
        assert!(window_matches_workspace(
            &window(None, "repo — /work/branches/feature-a/repo"),
            workspace
        ));
        assert!(!window_matches_workspace(&window(None, "repo"), workspace));
    }

    /// A window with an empty document string must fall through to the title
    /// rather than matching an empty workspace prefix.
    #[test]
    #[serial_test::parallel(env)]
    fn empty_document_falls_back_to_title() {
        let workspace = Path::new("/work/repo");
        assert!(!window_matches_workspace(
            &window(Some(""), "other"),
            workspace
        ));
        assert!(window_matches_workspace(
            &window(Some(""), "repo — /work/repo"),
            workspace
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn parses_desktop_windows_json() {
        let json = r#"[
            {"app":"Cursor","title":"repo","document":"file:///work/repo","focused":true,
             "bounds":[0.0,0.0,1440.0,900.0]},
            {"app":"Cursor","title":"other","document":null,"focused":false,"bounds":null}
        ]"#;
        let windows: Vec<DesktopWindow> = serde_json::from_str(json).unwrap();
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].document.as_deref(), Some("file:///work/repo"));
        assert!(windows[0].focused);
        assert!(windows[1].document.is_none());
    }
}
