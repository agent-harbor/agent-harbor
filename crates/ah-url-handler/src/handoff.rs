// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Handing a link to `ah open` and telling the user what came of it
//! (`specs/Handling-AH-URL-Scheme.md` § The URL handler and `ah open`).
//!
//! `ah open` prints one JSON line, `{"outcome": …}`. The outcomes that put
//! something on the screen (`delivered`, `app`, `browser`) need no notice; the
//! others name why nothing opened ([`notice_for`]). The handler never shows
//! text taken from the link: a notice is built from the outcome's fixed words.

use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ah_process_output::ReliableOutput;
use serde_json::Value;

/// A notification: its title and body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub title: &'static str,
    pub body: &'static str,
}

/// What `ah open` answered for a link.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    /// Whether `ah open` exited with success.
    pub success: bool,
    /// Its JSON line; `None` when it printed none (it failed to run, or
    /// failed before deciding).
    pub line: Option<Value>,
}

impl Answer {
    /// The `outcome` field, or `"failed"` when there is no line.
    pub fn outcome(&self) -> &str {
        self.line
            .as_ref()
            .and_then(|line| line.get("outcome"))
            .and_then(Value::as_str)
            .unwrap_or("failed")
    }
}

/// The notice for `answer`; `None` when the link opened something.
pub fn notice_for(answer: &Answer) -> Option<Notice> {
    let reason = answer.line.as_ref().and_then(|line| line.get("reason")).and_then(Value::as_str);
    match (answer.outcome(), reason) {
        ("delivered" | "app" | "browser" | "joined", _) => None,
        ("nowhere", _) => Some(Notice {
            title: "Agent Harbor is not running",
            body: "No viewer, app or WebUI could open the link. Start one with `ah tui` or \
                   `ah webui`, then open the link again.",
        }),
        ("no-primary", _) => Some(Notice {
            title: "No dashboard is running",
            body: "Start one with `ah tui`, then open the link again.",
        }),
        ("refused", Some("needs-confirmation")) => Some(Notice {
            title: "The link needs a confirmation",
            body: "No Agent Harbor window could ask for it, so nothing was opened. Open the \
                   session in `ah session view`, or run `ah open` with the link in a terminal.",
        }),
        ("refused", Some("not-offered")) => Some(Notice {
            title: "Agent Harbor does not open this link",
            body: "Links that create a task or prepare a command are not opened from other \
                   applications.",
        }),
        ("refused", _) => Some(Notice {
            title: "Agent Harbor did not open the link",
            body: "The link is not one Agent Harbor opens.",
        }),
        _ => Some(Notice {
            title: "Agent Harbor could not open the link",
            body: "`ah open` failed. See url-handler.log in Agent Harbor's log directory.",
        }),
    }
}

/// The `ah` executable's file name on this system.
pub fn ah_file_name() -> &'static str {
    if cfg!(windows) { "ah.exe" } else { "ah" }
}

/// The `ah` the handler runs: the one beside `own_exe` (an installation puts
/// them together), else the one `register` recorded (`recorded`: the macOS
/// helper bundle's, since an application Launch Services starts gets a
/// minimal `PATH`), else the first on `path`.
pub fn find_ah(
    own_exe: &Path,
    recorded: Option<PathBuf>,
    path: Option<OsString>,
) -> Option<PathBuf> {
    let beside = own_exe.parent().map(|dir| dir.join(ah_file_name()));
    if let Some(found) = beside.into_iter().chain(recorded).find(|candidate| candidate.is_file()) {
        return Some(found);
    }
    std::env::split_paths(&path?)
        .map(|dir| dir.join(ah_file_name()))
        .find(|candidate| candidate.is_file())
}

/// Run `ah open <url>` with no terminal (its standard input is empty, so it
/// cannot ask on one: AUL-AREQ5) and read its last JSON line.
pub fn run_ah_open(ah: &Path, url: &str) -> std::io::Result<Answer> {
    let output = Command::new(ah)
        .arg("open")
        .arg(url)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .reliable_output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .filter(Value::is_object);
    Ok(Answer {
        success: output.status.success(),
        line,
    })
}

/// Agent Harbor's log directory on this system: `${cacheDir}/agent-harbor/logs`.
pub fn log_dir() -> Option<PathBuf> {
    let cache = if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library/Caches"))
    } else if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CACHE_HOME")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
    }?;
    Some(cache.join("agent-harbor").join("logs"))
}

/// Append one line to `url-handler.log`: the time and the outcome. The link is
/// not written: `ah open`'s answer carries only validated ids.
pub fn log_answer(answer: &Answer) {
    let Some(dir) = log_dir() else { return };
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default();
    let line = match &answer.line {
        Some(line) => line.to_string(),
        None => format!("{{\"outcome\":\"failed\",\"success\":{}}}", answer.success),
    };
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("url-handler.log"))
    {
        let _ = writeln!(file, "{seconds} {line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn answer(line: Value) -> Answer {
        Answer {
            success: true,
            line: Some(line),
        }
    }

    #[test]
    fn what_opened_something_needs_no_notice() {
        for outcome in ["delivered", "app", "browser"] {
            assert_eq!(notice_for(&answer(json!({ "outcome": outcome }))), None);
        }
    }

    #[test]
    fn each_outcome_that_opened_nothing_says_why() {
        let title = |line| notice_for(&answer(line)).expect("a notice").title;
        assert_eq!(
            title(json!({"outcome": "nowhere"})),
            "Agent Harbor is not running"
        );
        assert!(
            notice_for(&answer(json!({"outcome": "nowhere"})))
                .unwrap()
                .body
                .contains("`ah tui` or `ah webui`"),
            "AUL-AREQ4 names both"
        );
        assert_eq!(
            title(json!({"outcome": "no-primary"})),
            "No dashboard is running"
        );
        assert_eq!(
            title(json!({"outcome": "refused", "reason": "needs-confirmation"})),
            "The link needs a confirmation"
        );
        assert_eq!(
            title(json!({"outcome": "refused", "reason": "not-offered"})),
            "Agent Harbor does not open this link"
        );
        assert_eq!(
            title(json!({"outcome": "refused", "reason": "unknown-host"})),
            "Agent Harbor did not open the link"
        );
        let failed = Answer {
            success: false,
            line: None,
        };
        assert_eq!(failed.outcome(), "failed");
        assert_eq!(
            notice_for(&failed).unwrap().title,
            "Agent Harbor could not open the link"
        );
    }

    #[test]
    fn ah_is_found_beside_the_handler_first_then_on_the_path() {
        let beside = tempfile::tempdir().unwrap();
        let on_path = tempfile::tempdir().unwrap();
        let handler = beside.path().join("ah-url-handler");
        std::fs::write(on_path.path().join(ah_file_name()), "").unwrap();
        let path = std::env::join_paths([on_path.path()]).unwrap();
        assert_eq!(
            find_ah(&handler, None, Some(path.clone())),
            Some(on_path.path().join(ah_file_name()))
        );
        let recorded = tempfile::tempdir().unwrap();
        let recorded_ah = recorded.path().join("ah-recorded");
        std::fs::write(&recorded_ah, "").unwrap();
        assert_eq!(
            find_ah(&handler, Some(recorded_ah.clone()), Some(path.clone())),
            Some(recorded_ah.clone()),
            "the recorded one before the PATH"
        );
        std::fs::write(beside.path().join(ah_file_name()), "").unwrap();
        assert_eq!(
            find_ah(&handler, Some(recorded_ah), Some(path)),
            Some(beside.path().join(ah_file_name())),
            "the one beside the handler first"
        );
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(find_ah(&empty.path().join("h"), None, None), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_last_json_line_is_the_answer_and_stdin_is_empty() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("ah");
        // Fails when it is given a terminal or any input, as a prompt would
        // wait for one; prints a log line and then the answer.
        std::fs::write(
            &fake,
            "#!/bin/sh\nif [ -t 0 ] || [ -n \"$(cat)\" ]; then exit 3; fi\n\
             echo 'not json'\necho \"{\\\"outcome\\\":\\\"delivered\\\",\\\"arg\\\":\\\"$2\\\"}\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let answer = run_ah_open(&fake, "agent-harbor://task/abcdef").unwrap();
        assert!(answer.success);
        assert_eq!(answer.outcome(), "delivered");
        assert_eq!(answer.line.unwrap()["arg"], "agent-harbor://task/abcdef");
    }
}
