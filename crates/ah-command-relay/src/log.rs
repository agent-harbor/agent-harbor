// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The relay's and keeper's diagnostics.
//!
//! Both run between an agent and its command, where nothing may reach the
//! command's standard streams but the command's own output, so they never
//! write diagnostics there. With [`LOG_ENV`] naming a file they append one
//! JSON line per event to it (`O_APPEND` writes of one line each, so the
//! processes of a session can share the file); without it they log nothing.
//! The recorder sets it beside its own log when it is debugging.

use std::io::Write as _;

/// The file the relay and the keeper append their diagnostics to.
pub const LOG_ENV: &str = "AH_COMMAND_RELAY_LOG";

/// A relay-side diagnostic log (inert without [`LOG_ENV`]).
#[derive(Debug, Clone, Default)]
pub struct Log {
    path: Option<std::path::PathBuf>,
}

impl Log {
    /// The log [`LOG_ENV`] names, if any.
    #[must_use]
    pub fn from_env() -> Self {
        Self {
            path: std::env::var_os(LOG_ENV)
                .filter(|path| !path.is_empty())
                .map(std::path::PathBuf::from),
        }
    }

    /// Append `event` (with `detail`) as one JSON line, tagged with the
    /// process's role and pid. Failures are ignored: diagnostics never change
    /// what the command sees.
    pub fn event(&self, role: &str, event: &str, detail: &str) {
        let Some(path) = &self.path else {
            return;
        };
        let line = serde_json::json!({
            "component": "ah-command-relay",
            "role": role,
            // SAFETY: getpid has no preconditions.
            "pid": unsafe { libc::getpid() },
            "event": event,
            "detail": detail,
            "unix_ms": std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_millis() as u64),
        });
        let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) else {
            return;
        };
        let _ = file.write_all(format!("{line}\n").as_bytes());
    }
}
