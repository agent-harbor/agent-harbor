// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where Cursor keeps its sessions, and what a path says about one.
//!
//! The rules here are those of `cursor-agent` 2026.10.14 (its
//! `cursor-config/dist/paths.js`, `src/state/index.ts` and
//! `agent-transcript/dist/paths.js` modules) and of the Cursor IDE 3.14
//! (`vs/code/electron-utility/conversationSearch/conversationSearchMain.js`);
//! `docs/research/Cursor-Session-File-Format.md` records them.
//!
//! - The CLI keeps one SQLite store per conversation at
//!   `<config>/chats/<md5(cwd)>/<agentId>/store.db`, where `<config>` is
//!   `$CURSOR_CONFIG_DIR`, else `$XDG_CONFIG_HOME/cursor`, else `~/.cursor`,
//!   and `<md5(cwd)>` is the hex MD5 of the resolved working directory.
//! - It also writes a lossy JSONL projection of each conversation to
//!   `<data>/projects/<slug(cwd)>/agent-transcripts/<id>/<id>.jsonl` (a
//!   sub-agent's to `…/agent-transcripts/<parent>/subagents/<id>.jsonl`, and
//!   older releases to `…/agent-transcripts/<id>.jsonl`), where `<data>` is
//!   `$CURSOR_DATA_DIR`, else `~/.cursor`. The IDE writes the same files.
//! - The IDE keeps its conversations ("composers") in the VS Code global
//!   state database, `<Cursor user dir>/globalStorage/state.vscdb`.

use std::path::{Path, PathBuf};

use md5::{Digest as _, Md5};

/// The file name of a Cursor CLI conversation store.
pub const CLI_STORE_FILE: &str = "store.db";

/// The directory of a Cursor CLI conversation store's parents.
pub const CLI_CHATS_DIR: &str = "chats";

/// The directory holding Cursor's agent transcripts in a project directory.
pub const TRANSCRIPTS_DIR: &str = "agent-transcripts";

/// The directory holding a conversation's sub-agent transcripts.
pub const SUBAGENTS_DIR: &str = "subagents";

/// The file name of the VS Code state database the Cursor IDE keeps its
/// conversations in.
pub const IDE_STATE_FILE: &str = "state.vscdb";

/// Which of Cursor's session sources a path is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CursorSourceKind {
    /// A CLI conversation store, `chats/<md5>/<id>/store.db`.
    CliStore,
    /// A JSONL agent transcript, `agent-transcripts/<id>/<id>.jsonl`,
    /// `agent-transcripts/<parent>/subagents/<id>.jsonl` or
    /// `agent-transcripts/<id>.jsonl`.
    Transcript,
    /// The IDE's global state database, `User/globalStorage/state.vscdb`,
    /// holding many conversations.
    IdeStore,
}

impl CursorSourceKind {
    /// What `path` is, by its name and place, or `None` when it is none of
    /// Cursor's session sources.
    pub fn of_path(path: &Path) -> Option<Self> {
        let name = path.file_name()?.to_str()?;
        let parent_name = |levels: usize| {
            let mut dir = path.parent();
            for _ in 0..levels {
                dir = dir?.parent();
            }
            dir?.file_name()?.to_str()
        };
        if name == CLI_STORE_FILE && parent_name(2) == Some(CLI_CHATS_DIR) {
            return Some(Self::CliStore);
        }
        if name == IDE_STATE_FILE
            && parent_name(0) == Some("globalStorage")
            && parent_name(1) == Some("User")
            && parent_name(2).is_some_and(|app| app.eq_ignore_ascii_case("cursor"))
        {
            return Some(Self::IdeStore);
        }
        if path.extension().is_some_and(|extension| extension == "jsonl") {
            let stem = path.file_stem()?.to_str()?;
            let primary = parent_name(0) == Some(stem) && parent_name(1) == Some(TRANSCRIPTS_DIR);
            let subagent =
                parent_name(0) == Some(SUBAGENTS_DIR) && parent_name(2) == Some(TRANSCRIPTS_DIR);
            let legacy = parent_name(0) == Some(TRANSCRIPTS_DIR);
            if primary || subagent || legacy {
                return Some(Self::Transcript);
            }
        }
        None
    }
}

/// The conversation a CLI store or a transcript belongs to: the store's
/// directory (`chats/<md5>/<id>/`), the transcript's file stem. `None` for the
/// IDE store, which holds many.
pub fn conversation_id_from_path(path: &Path) -> Option<String> {
    let id = match CursorSourceKind::of_path(path)? {
        CursorSourceKind::CliStore => path.parent()?.file_name()?.to_str()?,
        CursorSourceKind::Transcript => path.file_stem()?.to_str()?,
        CursorSourceKind::IdeStore => return None,
    };
    (!id.trim().is_empty()).then(|| id.to_string())
}

/// The parent conversation a sub-agent transcript names
/// (`agent-transcripts/<parent>/subagents/<id>.jsonl`).
pub fn transcript_parent_conversation(path: &Path) -> Option<String> {
    if CursorSourceKind::of_path(path)? != CursorSourceKind::Transcript {
        return None;
    }
    let subagents = path.parent()?;
    if subagents.file_name()? != SUBAGENTS_DIR {
        return None;
    }
    Some(subagents.parent()?.file_name()?.to_str()?.to_string())
}

/// The `<md5(cwd)>` directory a CLI store sits in, when it is one (32 hex
/// digits).
pub fn cli_store_workspace_hash(path: &Path) -> Option<String> {
    let hash = path.parent()?.parent()?.file_name()?.to_str()?;
    (hash.len() == 32 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| hash.to_ascii_lowercase())
}

/// The hex MD5 of `cwd`, as `cursor-agent` names a workspace's chats
/// directory (`createHash("md5").update(path.resolve(cwd))`).
pub fn workspace_hash(cwd: &str) -> String {
    hex::encode(Md5::digest(cwd.as_bytes()))
}

/// The project directory name Cursor derives from `cwd`
/// (`agent-transcript`'s `r_`: every character that is not an ASCII letter
/// or digit becomes `-`, runs of `-` collapse, and leading and trailing `-`
/// are dropped).
pub fn project_slug(cwd: &str) -> String {
    let mut slug = String::with_capacity(cwd.len());
    for character in cwd.chars() {
        if character.is_ascii_alphanumeric() {
            slug.push(character);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.trim_matches('-').to_string()
}

/// The project directory a transcript sits in (`projects/<slug>/…`).
pub fn transcript_project_slug(path: &Path) -> Option<String> {
    let transcripts = path
        .ancestors()
        .skip(1)
        .find(|dir| dir.file_name().is_some_and(|name| name == TRANSCRIPTS_DIR))?;
    Some(transcripts.parent()?.file_name()?.to_str()?.to_string())
}

/// The working directory of an agent transcript's conversation, and how it
/// was established, from what the transcript records and where it is.
///
/// A transcript records no working directory, but its project directory is
/// `slug(cwd)` ([`project_slug`]), which is not reversible (`/a-b` and
/// `/a/b` share it). A candidate is accepted only when its slug is the
/// project directory's: first the `working_directory` (or `cwd`) arguments of
/// the transcript's tool calls (`tool-working-directory`), then, on Unix, the
/// one existing directory of this host whose slug it is (`project-slug`),
/// found by walking down from `/` along the slug (at most
/// [`MAX_SLUG_RESOLUTION_DIRS`] directories are listed; two matches are
/// ambiguous and give none).
pub fn transcript_cwd<'a>(
    path: &Path,
    tool_working_directories: impl IntoIterator<Item = &'a str>,
) -> Option<(PathBuf, &'static str)> {
    let slug = transcript_project_slug(path)?;
    if slug.is_empty() {
        return None;
    }
    if let Some(found) = tool_working_directories
        .into_iter()
        .map(str::trim)
        .find(|candidate| !candidate.is_empty() && project_slug(candidate) == slug)
    {
        return Some((PathBuf::from(found), "tool-working-directory"));
    }
    resolve_project_slug(&slug).map(|found| (found, "project-slug"))
}

/// How many directories [`resolve_project_slug`] lists before giving up.
pub const MAX_SLUG_RESOLUTION_DIRS: usize = 2_000;

/// The one existing directory whose [`project_slug`] is `slug` (see
/// [`transcript_cwd`]).
#[cfg(unix)]
fn resolve_project_slug(slug: &str) -> Option<PathBuf> {
    let mut matches = Vec::new();
    let mut stack = vec![PathBuf::from("/")];
    let mut listed = 0usize;
    while let Some(dir) = stack.pop() {
        if listed >= MAX_SLUG_RESOLUTION_DIRS || matches.len() > 1 {
            return None;
        }
        listed += 1;
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let candidate = entry.path();
            if !candidate.is_dir() {
                continue;
            }
            let candidate_slug = project_slug(&candidate.to_string_lossy());
            if candidate_slug.is_empty() {
                continue;
            }
            if candidate_slug == slug {
                matches.push(candidate);
            } else if slug.starts_with(&candidate_slug)
                && slug.as_bytes().get(candidate_slug.len()) == Some(&b'-')
            {
                stack.push(candidate);
            }
        }
    }
    (matches.len() == 1).then(|| matches.remove(0))
}

/// Windows paths are not walked: a drive letter's slug is ambiguous, and the
/// tool arguments are the only source there.
#[cfg(not(unix))]
fn resolve_project_slug(_slug: &str) -> Option<PathBuf> {
    None
}

/// The path a recorded `file://` URI names (Cursor, and VS Code's chat
/// sessions, record workspaces as `file:///…` URIs), percent-decoded, in the
/// path form of the OS that wrote it, whatever the host reading the store
/// ([`ah_core::path_forms::file_uri_to_path_any_form`]): a store copied
/// from another OS is read where it is archived. `None` for any other URI.
pub fn file_uri_path(uri: &str) -> Option<PathBuf> {
    ah_core::path_forms::file_uri_to_path_any_form(uri)
}

/// The CLI chats directories of a home: `$CURSOR_CONFIG_DIR/chats`, else
/// `$XDG_CONFIG_HOME/cursor/chats`, else `~/.cursor/chats`. `env` looks a
/// variable up (`None` when it is unset or ignored).
pub fn cli_chats_dirs(home: &Path, env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let set = |name: &str| env(name).filter(|value| !value.trim().is_empty());
    let config = set("CURSOR_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| set("XDG_CONFIG_HOME").map(|xdg| PathBuf::from(xdg).join("cursor")))
        .unwrap_or_else(|| home.join(".cursor"));
    let mut dirs = vec![config.join(CLI_CHATS_DIR)];
    // A store written before the variable was set stays in the default place.
    let default = home.join(".cursor").join(CLI_CHATS_DIR);
    if !dirs.contains(&default) {
        dirs.push(default);
    }
    dirs
}

/// The project directories of a home holding agent transcripts:
/// `$CURSOR_DATA_DIR/projects`, else `~/.cursor/projects`.
pub fn transcript_project_dirs(home: &Path, env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let data = env("CURSOR_DATA_DIR")
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".cursor"));
    let mut dirs = vec![data.join("projects")];
    let default = home.join(".cursor").join("projects");
    if !dirs.contains(&default) {
        dirs.push(default);
    }
    dirs
}

/// The IDE's `globalStorage` directories of a home, on every platform the
/// IDE runs on: `~/Library/Application Support/Cursor/User` (macOS),
/// `$XDG_CONFIG_HOME/Cursor/User` or `~/.config/Cursor/User` (Linux), and
/// `%APPDATA%\Cursor\User` (Windows, `<home>\AppData\Roaming` when unset).
/// Only the existing ones matter to callers.
pub fn ide_global_storage_dirs(home: &Path, env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    crate::vscode_user_dirs::user_dirs(home, env, "Cursor")
        .into_iter()
        .map(|user| user.join("globalStorage"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn source_kinds_follow_cursors_layouts() {
        let cases = [
            (
                "/h/.cursor/chats/0123/abc/store.db",
                Some(CursorSourceKind::CliStore),
            ),
            (
                "/h/.cursor/projects/p/agent-transcripts/abc/abc.jsonl",
                Some(CursorSourceKind::Transcript),
            ),
            (
                "/h/.cursor/projects/p/agent-transcripts/abc/subagents/def.jsonl",
                Some(CursorSourceKind::Transcript),
            ),
            (
                "/h/.cursor/projects/p/agent-transcripts/abc.jsonl",
                Some(CursorSourceKind::Transcript),
            ),
            (
                "/h/Library/Application Support/Cursor/User/globalStorage/state.vscdb",
                Some(CursorSourceKind::IdeStore),
            ),
            (
                "/h/.config/Cursor/User/globalStorage/state.vscdb",
                Some(CursorSourceKind::IdeStore),
            ),
            // Another VS Code fork's state database is not Cursor's.
            ("/h/.config/Code/User/globalStorage/state.vscdb", None),
            // A transcript whose directory does not name it.
            (
                "/h/.cursor/projects/p/agent-transcripts/abc/other.jsonl",
                None,
            ),
            ("/h/.cursor/chats/abc/store.db", None),
            ("/h/.cursor/chats/0123/abc/store.db-wal", None),
        ];
        for (path, expected) in cases {
            assert_eq!(
                CursorSourceKind::of_path(Path::new(path)),
                expected,
                "{path}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn conversation_ids_and_workspace_rules() {
        let store = Path::new("/h/.cursor/chats/d41d8cd98f00b204e9800998ecf8427e/abc/store.db");
        assert_eq!(conversation_id_from_path(store).as_deref(), Some("abc"));
        assert_eq!(
            cli_store_workspace_hash(store).as_deref(),
            Some("d41d8cd98f00b204e9800998ecf8427e")
        );
        // MD5 of the empty string, the standard test vector.
        assert_eq!(workspace_hash(""), "d41d8cd98f00b204e9800998ecf8427e");
        let subagent = Path::new("/h/.cursor/projects/p/agent-transcripts/abc/subagents/def.jsonl");
        assert_eq!(conversation_id_from_path(subagent).as_deref(), Some("def"));
        assert_eq!(
            transcript_parent_conversation(subagent).as_deref(),
            Some("abc")
        );
        assert_eq!(transcript_project_slug(subagent).as_deref(), Some("p"));
        assert_eq!(
            project_slug("/Users/me/my_repo.git/"),
            "Users-me-my-repo-git"
        );
        // Cursor's workspace URIs are read in the form they were written in,
        // on any host (`ah_core::path_forms::file_uri_to_path_any_form`).
        assert_eq!(
            file_uri_path("file:///w/a%20b").as_deref(),
            Some(Path::new("/w/a b"))
        );
        assert_eq!(
            file_uri_path("file:///c%3A/w/a%20b").as_deref(),
            Some(Path::new(r"c:\w\a b"))
        );
        assert_eq!(file_uri_path("vscode-remote://ssh/w"), None);
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn transcript_cwd_accepts_only_candidates_matching_the_project_slug() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = dir.path().join("my-repo");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let cwd = workspace.to_string_lossy().into_owned();
        let transcript = dir
            .path()
            .join(".cursor/projects")
            .join(project_slug(&cwd))
            .join("agent-transcripts/c/c.jsonl");
        // A tool's working directory that matches the slug.
        assert_eq!(
            transcript_cwd(&transcript, ["/elsewhere", cwd.as_str()]),
            Some((workspace.clone(), "tool-working-directory"))
        );
        // Otherwise the one existing directory with that slug.
        let resolved = transcript_cwd(&transcript, ["/elsewhere"])
            .map(|(path, source)| (std::fs::canonicalize(path).expect("exists"), source));
        assert_eq!(
            resolved,
            Some((
                std::fs::canonicalize(&workspace).expect("exists"),
                "project-slug"
            ))
        );
        // A slug no directory has gives none.
        let missing =
            dir.path().join(".cursor/projects/no-such-dir-zz9/agent-transcripts/c/c.jsonl");
        assert_eq!(transcript_cwd(&missing, std::iter::empty()), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn store_roots_honour_cursors_variables() {
        let home = Path::new("/h");
        let none = |_: &str| None;
        assert_eq!(
            cli_chats_dirs(home, &none),
            vec![PathBuf::from("/h/.cursor/chats")]
        );
        let xdg = |name: &str| (name == "XDG_CONFIG_HOME").then(|| "/x".to_string());
        assert_eq!(
            cli_chats_dirs(home, &xdg),
            vec![
                PathBuf::from("/x/cursor/chats"),
                PathBuf::from("/h/.cursor/chats")
            ]
        );
        let config = |name: &str| (name == "CURSOR_CONFIG_DIR").then(|| "/c".to_string());
        assert_eq!(cli_chats_dirs(home, &config)[0], PathBuf::from("/c/chats"));
        let data = |name: &str| (name == "CURSOR_DATA_DIR").then(|| "/d".to_string());
        assert_eq!(
            transcript_project_dirs(home, &data)[0],
            PathBuf::from("/d/projects")
        );
        assert!(
            ide_global_storage_dirs(home, &none).contains(&PathBuf::from(
                "/h/Library/Application Support/Cursor/User/globalStorage"
            ))
        );
    }
}
