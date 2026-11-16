// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Codex's native session store: where a rollout must live for
//! `codex resume <thread-id>` to find it, and how to install one there
//! (`specs/Fleet-Session-Archive.md` §5, the `native` import mode of
//! `specs/Agent-Session-Supervision.md` §7.3).
//!
//! Codex keeps one JSONL rollout per thread at
//!
//! ```text
//! $CODEX_HOME/sessions/YYYY/MM/DD/rollout-YYYY-MM-DDThh-mm-ss-<thread-id>.jsonl
//! ```
//!
//! `CODEX_HOME` defaults to `~/.codex`
//! (<https://developers.openai.com/codex/config-advanced#config-and-state-locations>).
//! `codex resume <id>` finds the thread by the UUID at the end of the file
//! name, under any date directory, so an ID is taken as soon as any rollout
//! under `sessions/` ends with it ([`CodexSessionStore::existing_rollouts`]).
//! The relative layout is [`ah_core::agent_paths::codex_rollout_relative_path`],
//! which the session forker uses as well.

use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::Serialize;

/// The environment variable that relocates Codex's state, sessions included.
pub const CODEX_HOME_ENV: &str = "CODEX_HOME";

/// Why a rollout could not be installed.
#[derive(Debug, thiserror::Error)]
pub enum CodexStoreError {
    #[error(
        "Codex's home directory is unknown: {CODEX_HOME_ENV} is not set and the home directory \
         cannot be determined"
    )]
    NoCodexHome,

    #[error(
        "a Codex rollout of thread {thread_id} already exists at {}; it is never overwritten. \
         Pass --session-id <new-uuid> to install the session under another thread ID",
        display_paths(.existing)
    )]
    ThreadExists {
        thread_id: String,
        existing: Vec<PathBuf>,
    },

    #[error("failed to read Codex's session directory {}: {source}", .path.display())]
    Scan {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to install the rollout at {}: {source}", .path.display())]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

fn display_paths(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// A Codex session store rooted at a Codex home.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CodexSessionStore {
    /// `$CODEX_HOME`, or `~/.codex`.
    pub codex_home: PathBuf,
}

impl CodexSessionStore {
    /// The store at `codex_home`.
    pub fn new(codex_home: impl Into<PathBuf>) -> Self {
        Self {
            codex_home: codex_home.into(),
        }
    }

    /// The store Codex itself uses for this process environment:
    /// `$CODEX_HOME` when set and non-empty, else `~/.codex`.
    pub fn from_env() -> Result<Self, CodexStoreError> {
        Self::from_env_value(std::env::var_os(CODEX_HOME_ENV), dirs::home_dir())
    }

    /// [`Self::from_env`] with its inputs explicit, for tests.
    pub fn from_env_value(
        codex_home: Option<std::ffi::OsString>,
        home: Option<PathBuf>,
    ) -> Result<Self, CodexStoreError> {
        match codex_home.filter(|value| !value.is_empty()) {
            Some(dir) => Ok(Self::new(PathBuf::from(dir))),
            None => home
                .map(|home| Self::new(home.join(".codex")))
                .ok_or(CodexStoreError::NoCodexHome),
        }
    }

    /// `<codex home>/sessions`.
    pub fn sessions_dir(&self) -> PathBuf {
        self.codex_home.join("sessions")
    }

    /// Where the rollout of `thread_id` created at `created_at` belongs.
    pub fn rollout_path(&self, thread_id: &str, created_at: DateTime<Utc>) -> PathBuf {
        self.codex_home.join(ah_core::agent_paths::codex_rollout_relative_path(
            thread_id, created_at,
        ))
    }

    /// Every rollout under `sessions/` whose file name ends with
    /// `-<thread_id>.jsonl`, at any depth. A store without a `sessions`
    /// directory holds nothing.
    pub fn existing_rollouts(&self, thread_id: &str) -> Result<Vec<PathBuf>, CodexStoreError> {
        let suffix = format!("-{thread_id}.jsonl");
        let mut found = Vec::new();
        let mut pending = vec![self.sessions_dir()];
        while let Some(dir) = pending.pop() {
            let entries = match std::fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(source) => return Err(CodexStoreError::Scan { path: dir, source }),
            };
            for entry in entries {
                let entry = entry.map_err(|source| CodexStoreError::Scan {
                    path: dir.clone(),
                    source,
                })?;
                let path = entry.path();
                // `symlink_metadata`: a symlink is not followed into another
                // tree, and a dangling one still occupies its name.
                let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                if metadata.is_dir() {
                    pending.push(path);
                } else if path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(&suffix))
                {
                    found.push(path);
                }
            }
        }
        found.sort();
        Ok(found)
    }

    /// Refuse when a rollout of `thread_id` is already in the store.
    pub fn ensure_thread_free(&self, thread_id: &str) -> Result<(), CodexStoreError> {
        let existing = self.existing_rollouts(thread_id)?;
        if existing.is_empty() {
            Ok(())
        } else {
            Err(CodexStoreError::ThreadExists {
                thread_id: thread_id.to_string(),
                existing,
            })
        }
    }

    /// Install `bytes` as the rollout of `thread_id` created at `created_at`,
    /// and return the installed path.
    ///
    /// The thread must be free in the whole store
    /// ([`Self::ensure_thread_free`]). The date directories are created as
    /// needed; the file is written to an owner-only temporary file in the
    /// same directory, flushed, and moved into place without replacing
    /// anything, as [`crate::claude_code::session_store::ClaudeSessionStore::install`]
    /// does, so Codex never reads a half-written rollout.
    pub fn install(
        &self,
        thread_id: &str,
        created_at: DateTime<Utc>,
        bytes: &[u8],
    ) -> Result<PathBuf, CodexStoreError> {
        self.ensure_thread_free(thread_id)?;
        let path = self.rollout_path(thread_id, created_at);
        let write_err = |source| CodexStoreError::Write {
            path: path.clone(),
            source,
        };
        let dir = path.parent().expect("a rollout path has a date directory");
        std::fs::create_dir_all(dir).map_err(write_err)?;
        let mut temp = tempfile::Builder::new()
            .prefix(&format!(".{thread_id}."))
            .suffix(".jsonl.tmp")
            .tempfile_in(dir)
            .map_err(write_err)?;
        temp.write_all(bytes).map_err(write_err)?;
        temp.as_file().sync_all().map_err(write_err)?;
        temp.persist_noclobber(&path).map_err(|err| {
            if err.error.kind() == std::io::ErrorKind::AlreadyExists {
                CodexStoreError::ThreadExists {
                    thread_id: thread_id.to_string(),
                    existing: vec![path.clone()],
                }
            } else {
                write_err(err.error)
            }
        })?;
        Ok(path)
    }
}

/// The copy-pasteable POSIX shell command that resumes `thread_id` in Codex:
/// `cd '<cwd>' && codex resume <thread-id>`, followed by the quoted `prompt`
/// when one is given; the registry's direct resume
/// ([`crate::claude_code::session_store::resume_display_command`]).
///
/// # Errors
///
/// The registry's recipe refuses the thread id or the prompt.
pub fn codex_resume_command(
    cwd: &Path,
    thread_id: &str,
    prompt: Option<&str>,
) -> Result<String, String> {
    crate::claude_code::session_store::resume_display_command(
        ah_domain_types::AgentSoftware::Codex,
        cwd,
        thread_id,
        prompt,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const THREAD: &str = "0198a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b";

    fn created() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-10-25T01:02:03Z")
            .expect("time")
            .with_timezone(&Utc)
    }

    #[test]
    #[serial_test::parallel(env)]
    fn from_env_prefers_codex_home_then_home() {
        let store = CodexSessionStore::from_env_value(Some("/x/codex".into()), None).unwrap();
        assert_eq!(store.codex_home, PathBuf::from("/x/codex"));
        let store =
            CodexSessionStore::from_env_value(Some("".into()), Some("/home/u".into())).unwrap();
        assert_eq!(store.codex_home, PathBuf::from("/home/u/.codex"));
        assert!(matches!(
            CodexSessionStore::from_env_value(None, None),
            Err(CodexStoreError::NoCodexHome)
        ));
    }

    /// The rollout lands at the forker's relative layout, owner-only, and a
    /// second install of the same thread, on any date, is refused without
    /// touching the first.
    #[test]
    #[serial_test::parallel(env)]
    fn install_places_the_rollout_and_never_overwrites_a_thread() {
        let home = tempfile::tempdir().unwrap();
        let store = CodexSessionStore::new(home.path());
        let path = store.install(THREAD, created(), b"{\"a\":1}\n").unwrap();
        assert_eq!(
            path,
            home.path().join(format!(
                "sessions/2026/10/25/rollout-2026-10-25T01-02-03-{THREAD}.jsonl"
            ))
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"a\":1}\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "a rollout is private history");
        }
        let later = created() + chrono::Duration::days(3);
        let err = store.install(THREAD, later, b"other").unwrap_err();
        assert!(
            matches!(&err, CodexStoreError::ThreadExists { existing, .. } if existing == &vec![path.clone()]),
            "{err}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"a\":1}\n");
        assert!(store.ensure_thread_free("another-thread").is_ok());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn resume_command_quotes_the_directory_and_prompt() {
        assert_eq!(
            codex_resume_command(Path::new("/w/it's"), THREAD, Some("go on"))
                .expect("a thread id renders"),
            format!("cd '/w/it'\\''s' && codex resume {THREAD} 'go on'")
        );
    }
}
