// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Claude Code's native session store: where a session file must live for
//! `claude --resume <session-id>` to find it, and how to install one there
//! (`specs/Native-Session-Migration.md` R5).
//!
//! Claude Code keeps one JSONL transcript per session at
//!
//! ```text
//! $CLAUDE_CONFIG_DIR/projects/<slug>/<session-id>.jsonl
//! ```
//!
//! - `CLAUDE_CONFIG_DIR` defaults to `~/.claude`
//!   (<https://code.claude.com/docs/en/settings#environment-variables>);
//! - `<slug>` is the project directory's encoding of the session's working
//!   directory ([`claude_project_slug`]);
//! - the file stem must equal the `sessionId` inside the file
//!   (<https://code.claude.com/docs/en/sessions>).
//!
//! The slug is **not** the key Claude Code uses for its trust configuration in
//! `.claude.json`; that one is the raw canonical path
//! ([`crate::claude::claude_project_key`]). The two are deliberately separate
//! functions.
//!
//! `claude --resume <id>` looks the ID up across **every** project directory,
//! not only the one for the current working directory: with Claude Code
//! 2.1.300, a session installed under `projects/<slug of A>/` resumes when the
//! command runs in an unrelated directory B, while an ID that exists nowhere
//! fails with `No conversation found with session ID`. An ID is therefore
//! taken as soon as any project directory holds it, and
//! [`ClaudeSessionStore::existing_sessions`] scans the whole store.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::Serialize;

/// The environment variable that relocates Claude Code's configuration and
/// session store.
pub const CLAUDE_CONFIG_DIR_ENV: &str = "CLAUDE_CONFIG_DIR";

/// Claude Code caps a project slug at this many characters; a longer slug is
/// truncated and suffixed with a hash of the path ([`claude_project_slug`]).
pub const MAX_PROJECT_SLUG_LEN: usize = ah_core::agent_paths::CLAUDE_MAX_PROJECT_DIR_NAME_LEN;

/// Claude Code's project-directory name for `path`.
///
/// Every UTF-16 code unit of the path other than an ASCII letter or digit
/// becomes `-`, which is what Claude Code's `path.replace(/[^a-zA-Z0-9]/g,
/// "-")` does. `/home/u/my.repo` becomes `-home-u-my-repo`; `é` becomes one
/// `-` and a character outside the Basic Multilingual Plane (a surrogate pair
/// in JavaScript) becomes two. A slug longer than [`MAX_PROJECT_SLUG_LEN`] is
/// cut to that length and suffixed with `-` and the base-36 Java-style hash
/// of the path, as Claude Code 2.1.300 does.
///
/// The encoding is documented only by example in
/// <https://code.claude.com/docs/en/sessions> ("`~/.claude/projects/`, one
/// directory per working directory"); the precise rule is what the released
/// binary does. The one implementation is
/// [`ah_core::agent_paths::claude_project_dir_name`], which the time-travel
/// forker also uses; this is its name in the session-store API.
///
/// This is a pure string function: it does not canonicalize. Pass the
/// canonical working directory ([`claude_project_dir_for_cwd`] does), because
/// Claude Code derives the slug from its process working directory, which the
/// kernel reports with symlinks resolved (`/tmp` is `/private/tmp` on macOS).
pub fn claude_project_slug(path: &Path) -> String {
    ah_core::agent_paths::claude_project_dir_name(path)
}

/// The canonical form of a working directory, as Claude Code sees it.
///
/// Symlinks are resolved (`dunce` keeps Windows paths in their ordinary
/// `C:\...` form). A directory that does not exist (an operator who passed
/// `--allow-missing-cwd`) cannot be canonicalized and is used as given.
pub fn canonical_working_directory(cwd: &Path) -> PathBuf {
    dunce::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf())
}

/// The project-directory name for the working directory `cwd`: its
/// [`claude_project_slug`] after [`canonical_working_directory`].
pub fn claude_project_dir_for_cwd(cwd: &Path) -> String {
    claude_project_slug(&canonical_working_directory(cwd))
}

/// Why a session could not be installed.
#[derive(Debug, thiserror::Error)]
pub enum ClaudeStoreError {
    #[error(
        "Claude Code's config directory is unknown: {CLAUDE_CONFIG_DIR_ENV} is not set and the \
         home directory cannot be determined"
    )]
    NoConfigDir,

    #[error(
        "a Claude Code session with ID {session_id} already exists at {}; it is never \
         overwritten. Pass --session-id <new-uuid> to install the migrated copy under another ID",
        display_paths(.existing)
    )]
    SessionExists {
        session_id: String,
        existing: Vec<PathBuf>,
    },

    #[error("failed to read Claude Code's project directory {}: {source}", .path.display())]
    Scan {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to install the session at {}: {source}", .path.display())]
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

/// A Claude Code session store rooted at a config directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClaudeSessionStore {
    /// `$CLAUDE_CONFIG_DIR`, or `~/.claude`.
    pub config_dir: PathBuf,
}

impl ClaudeSessionStore {
    /// The store at `config_dir`.
    pub fn new(config_dir: impl Into<PathBuf>) -> Self {
        Self {
            config_dir: config_dir.into(),
        }
    }

    /// The store Claude Code itself uses for this process environment:
    /// `$CLAUDE_CONFIG_DIR` when set and non-empty, else `~/.claude` (the home
    /// directory honors `HOME`, as Claude Code's `os.homedir()` does).
    pub fn from_env() -> Result<Self, ClaudeStoreError> {
        Self::from_env_value(std::env::var_os(CLAUDE_CONFIG_DIR_ENV), dirs::home_dir())
    }

    /// [`Self::from_env`] with its inputs explicit, for tests.
    pub fn from_env_value(
        config_dir: Option<std::ffi::OsString>,
        home: Option<PathBuf>,
    ) -> Result<Self, ClaudeStoreError> {
        match config_dir.filter(|value| !value.is_empty()) {
            Some(dir) => Ok(Self::new(PathBuf::from(dir))),
            None => home
                .map(|home| Self::new(home.join(".claude")))
                .ok_or(ClaudeStoreError::NoConfigDir),
        }
    }

    /// `<config dir>/projects`.
    pub fn projects_dir(&self) -> PathBuf {
        self.config_dir.join("projects")
    }

    /// Where the session `session_id` recorded in `cwd` belongs:
    /// `projects/<slug of canonical cwd>/<session-id>.jsonl`.
    pub fn session_path(&self, cwd: &Path, session_id: &str) -> PathBuf {
        self.projects_dir()
            .join(claude_project_dir_for_cwd(cwd))
            .join(format!("{session_id}.jsonl"))
    }

    /// Every place in the store that already holds `session_id`, in any
    /// project directory (see the module docs for why the whole store): its
    /// `<id>.jsonl` transcript, or the `<id>/` directory Claude Code keeps
    /// beside it for sub-agent transcripts and tool results. A store without
    /// a `projects` directory holds nothing.
    pub fn existing_sessions(&self, session_id: &str) -> Result<Vec<PathBuf>, ClaudeStoreError> {
        let projects = self.projects_dir();
        let entries = match std::fs::read_dir(&projects) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => {
                return Err(ClaudeStoreError::Scan {
                    path: projects,
                    source,
                });
            }
        };
        let mut found = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| ClaudeStoreError::Scan {
                path: projects.clone(),
                source,
            })?;
            let project = entry.path();
            if !project.is_dir() {
                continue;
            }
            for candidate in [
                project.join(format!("{session_id}.jsonl")),
                project.join(session_id),
            ] {
                // `symlink_metadata`: a dangling symlink still occupies the name.
                if std::fs::symlink_metadata(&candidate).is_ok() {
                    found.push(candidate);
                }
            }
        }
        found.sort();
        Ok(found)
    }

    /// Refuse when `session_id` is already in the store.
    pub fn ensure_session_id_free(&self, session_id: &str) -> Result<(), ClaudeStoreError> {
        let existing = self.existing_sessions(session_id)?;
        if existing.is_empty() {
            Ok(())
        } else {
            Err(ClaudeStoreError::SessionExists {
                session_id: session_id.to_string(),
                existing,
            })
        }
    }

    /// Install `bytes` as the session `session_id` recorded in `cwd`, and
    /// return the installed path.
    ///
    /// The ID must be free in the whole store ([`Self::ensure_session_id_free`]).
    /// The project directory is created as needed. The file is written to a
    /// temporary file in the same directory, flushed to disk, and moved into
    /// place without replacing anything (a rename that fails if the target
    /// appeared meanwhile), so Claude Code never sees a half-written
    /// transcript and a concurrent install of the same ID cannot be clobbered.
    /// The temporary file is created with owner-only permissions, which the
    /// installed file keeps: a transcript is private history.
    pub fn install(
        &self,
        cwd: &Path,
        session_id: &str,
        bytes: &[u8],
    ) -> Result<PathBuf, ClaudeStoreError> {
        self.ensure_session_id_free(session_id)?;
        let path = self.session_path(cwd, session_id);
        let write_err = |source| ClaudeStoreError::Write {
            path: path.clone(),
            source,
        };
        let dir = path.parent().expect("a session path has a project directory");
        std::fs::create_dir_all(dir).map_err(write_err)?;
        let mut temp = tempfile::Builder::new()
            .prefix(&format!(".{session_id}."))
            .suffix(".jsonl.tmp")
            .tempfile_in(dir)
            .map_err(write_err)?;
        temp.write_all(bytes).map_err(write_err)?;
        temp.as_file().sync_all().map_err(write_err)?;
        temp.persist_noclobber(&path).map_err(|err| {
            if err.error.kind() == std::io::ErrorKind::AlreadyExists {
                ClaudeStoreError::SessionExists {
                    session_id: session_id.to_string(),
                    existing: vec![path.clone()],
                }
            } else {
                write_err(err.error)
            }
        })?;
        Ok(path)
    }
}

/// Quote `word` for a POSIX shell, always: `'...'` with each `'` written as
/// `'\''`. Used for directories in printed commands, so that the command stays
/// correct for any path (spaces, quotes, `$`, newlines) and reads the same for
/// every path.
pub fn posix_single_quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// The copy-pasteable POSIX shell command that resumes `session_id` in
/// Claude Code: `cd '<cwd>' && claude --resume <session-id>`, followed by
/// `-- '<prompt>'` when a prompt is given (R7's re-arm prompt travels this
/// way). The words after `cd` are the recovery capability registry's direct
/// resume ([`resume_display_command`]).
///
/// `cwd` is printed canonical, as Claude Code will see it.
///
/// # Errors
///
/// The registry's recipe refuses the id (not a UUID) or the prompt.
pub fn claude_resume_command(
    cwd: &Path,
    session_id: &str,
    prompt: Option<&str>,
) -> Result<String, String> {
    let cwd = canonical_working_directory(cwd);
    resume_display_command(
        ah_domain_types::AgentSoftware::Claude,
        &cwd,
        session_id,
        prompt,
    )
}

/// The copy-pasteable POSIX shell command that resumes `native_id` in
/// `software` from `cwd`: `cd '<cwd>' && <program> <words>`, the words being
/// the registry recipe's direct resume
/// (`ah_recovery_capability::LaunchRecipe::direct_argv`), each quoted for a
/// POSIX shell only where it needs to be. It is text for a person to paste;
/// nothing launches from it.
///
/// # Errors
///
/// `software` has no native resume recipe, or the recipe refuses the id or
/// the prompt.
pub fn resume_display_command(
    software: ah_domain_types::AgentSoftware,
    cwd: &Path,
    native_id: &str,
    prompt: Option<&str>,
) -> Result<String, String> {
    let resume = ah_recovery_capability::registry()
        .native_resume(software)
        .map_err(|refusal| refusal.to_string())?;
    let words = resume.direct_argv(native_id, prompt).map_err(|error| error.to_string())?;
    let mut command = format!(
        "cd {} && {}",
        posix_single_quote(&cwd.to_string_lossy()),
        shell_words::quote(resume.program())
    );
    for word in &words {
        command.push(' ');
        command.push_str(&shell_words::quote(word));
    }
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slug(path: &str) -> String {
        claude_project_slug(Path::new(path))
    }

    #[test]
    #[serial_test::parallel(env)]
    fn slug_replaces_every_non_alphanumeric_character() {
        assert_eq!(slug("/home/u/project"), "-home-u-project");
        assert_eq!(slug("/home/u/my.repo"), "-home-u-my-repo");
        assert_eq!(slug("/home/u/snake_case"), "-home-u-snake-case");
        assert_eq!(slug("/home/u/with space"), "-home-u-with-space");
        assert_eq!(slug("/home/u/a-b"), "-home-u-a-b");
        assert_eq!(slug("/Users/U/Mixed09"), "-Users-U-Mixed09");
        // Claude Code's real directory for a macOS temp workspace.
        assert_eq!(
            slug("/private/tmp/claude-508/-Users-zahary-x"),
            "-private-tmp-claude-508--Users-zahary-x"
        );
        assert_eq!(slug(r"C:\Users\u\ws"), "C--Users-u-ws");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn slug_maps_non_ascii_per_utf16_code_unit() {
        // One BMP character (two UTF-8 bytes) is one code unit: one `-`.
        assert_eq!(slug("/tmp/café"), "-tmp-caf-");
        // A non-ASCII letter is not an ASCII letter, even though it is
        // alphanumeric in Unicode.
        assert_eq!(slug("/tmp/日本"), "-tmp---");
        // A character outside the BMP is a surrogate pair in JavaScript: two.
        assert_eq!(slug("/tmp/a😀b"), "-tmp-a--b");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn long_slug_is_truncated_with_claude_codes_hash() {
        // Reproduced from Claude Code 2.1.300: this 259-character working
        // directory is stored under a 207-character directory ending `-8am42f`.
        let path = format!(
            "/private/tmp/claude-508/-Users-zahary-ah-session-migration/\
             7a51eb70-6fb9-442d-9b57-8c56e676e5ad/scratchpad/xproj/long/{}/{}/{}/x",
            "a".repeat(60),
            "b.c_d ".repeat(12),
            "é".repeat(5)
        );
        assert_eq!(path.encode_utf16().count(), 259);
        let slug = claude_project_slug(Path::new(&path));
        assert_eq!(slug.len(), MAX_PROJECT_SLUG_LEN + 1 + 6);
        assert!(slug.ends_with("-8am42f"), "{slug}");
        assert!(slug.starts_with("-private-tmp-claude-508--Users-zahary-ah-session-migration-"));

        // Exactly the cap is kept whole.
        let at_cap = format!("/{}", "a".repeat(MAX_PROJECT_SLUG_LEN - 1));
        assert_eq!(
            claude_project_slug(Path::new(&at_cap)).len(),
            MAX_PROJECT_SLUG_LEN
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn project_dir_is_derived_from_the_canonical_cwd() {
        let temp = tempfile::tempdir().expect("temp dir");
        let real = temp.path().join("real.dir");
        std::fs::create_dir_all(&real).expect("create real dir");
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        let canonical = std::fs::canonicalize(&real).expect("canonicalize");

        assert_eq!(
            claude_project_dir_for_cwd(&link),
            claude_project_slug(&canonical),
            "a symlinked cwd is keyed by its target, as Claude Code's getcwd() reports it"
        );
        assert_ne!(
            claude_project_dir_for_cwd(&link),
            claude_project_slug(&link)
        );
        // A missing directory is used as given.
        let missing = temp.path().join("gone");
        assert_eq!(
            claude_project_dir_for_cwd(&missing),
            claude_project_slug(&missing)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn config_dir_honors_claude_config_dir_then_home() {
        let store = ClaudeSessionStore::from_env_value(
            Some("/cfg/claude".into()),
            Some(PathBuf::from("/home/u")),
        )
        .expect("store");
        assert_eq!(store.config_dir, PathBuf::from("/cfg/claude"));
        let store =
            ClaudeSessionStore::from_env_value(Some("".into()), Some(PathBuf::from("/home/u")))
                .expect("store");
        assert_eq!(store.config_dir, PathBuf::from("/home/u/.claude"));
        assert!(matches!(
            ClaudeSessionStore::from_env_value(None, None),
            Err(ClaudeStoreError::NoConfigDir)
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn install_is_atomic_and_never_reuses_an_id_from_any_project() {
        let temp = tempfile::tempdir().expect("temp dir");
        let store = ClaudeSessionStore::new(temp.path().join("cfg"));
        let cwd_a = temp.path().join("a");
        let cwd_b = temp.path().join("b");
        std::fs::create_dir_all(&cwd_a).expect("a");
        std::fs::create_dir_all(&cwd_b).expect("b");
        let id = "7d3c6a52-1f0e-4b7a-9b1e-2a6f0c1d9e11";

        assert!(store.existing_sessions(id).expect("scan empty").is_empty());
        let path = store.install(&cwd_a, id, b"{}\n").expect("install");
        assert_eq!(path, store.session_path(&cwd_a, id));
        assert_eq!(std::fs::read(&path).expect("read"), b"{}\n");
        // No temporary file is left behind.
        let leftovers = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter(|entry| entry.as_ref().unwrap().path() != path)
            .count();
        assert_eq!(leftovers, 0);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "a transcript is private history");
        }

        // The same ID under another project is refused: `--resume` would be
        // ambiguous across projects.
        let err = store.install(&cwd_b, id, b"other\n").expect_err("ID taken");
        let message = err.to_string();
        assert!(message.contains("--session-id"), "{message}");
        assert!(message.contains(&path.display().to_string()), "{message}");
        assert!(!store.session_path(&cwd_b, id).exists());
        assert_eq!(std::fs::read(&path).expect("re-read"), b"{}\n");

        // A sub-agent directory named after the ID also takes it.
        let other = "11111111-2222-4333-8444-555555555555";
        let dir = store.projects_dir().join("-elsewhere").join(other);
        std::fs::create_dir_all(&dir).expect("subagent dir");
        assert_eq!(store.existing_sessions(other).expect("scan"), vec![dir]);
        assert!(store.ensure_session_id_free(other).is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn resume_command_quotes_the_cwd_for_a_posix_shell() {
        let id = "7d3c6a52-1f0e-4b7a-9b1e-2a6f0c1d9e11";
        let cwd = Path::new("/nonexistent/it's a dir/$HOME");
        let command = claude_resume_command(cwd, id, None).expect("a UUID renders");
        assert_eq!(
            command,
            format!(r#"cd '/nonexistent/it'\''s a dir/$HOME' && claude --resume {id}"#)
        );
        assert_eq!(
            shell_words::split(&command).expect("parses"),
            vec![
                "cd",
                "/nonexistent/it's a dir/$HOME",
                "&&",
                "claude",
                "--resume",
                id
            ]
        );
        let with_prompt =
            claude_resume_command(cwd, id, Some("re-create 'cron'")).expect("a prompt renders");
        assert_eq!(
            shell_words::split(&with_prompt).expect("parses").last().map(String::as_str),
            Some("re-create 'cron'")
        );
    }
}
