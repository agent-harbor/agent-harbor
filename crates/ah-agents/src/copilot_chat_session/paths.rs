// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where VS Code keeps Copilot Chat sessions, and what a path is.
//!
//! VS Code's `ChatSessionStore` (`src/vs/workbench/contrib/chat/common/model/chatSessionStore.ts`,
//! <https://github.com/microsoft/vscode/blob/main/src/vs/workbench/contrib/chat/common/model/chatSessionStore.ts>)
//! writes one file per session, named after the session id:
//!
//! | directory | holds |
//! |-|-|
//! | `User/workspaceStorage/<workspace id>/chatSessions/` | the sessions of a folder or workspace window (`no-workspace/` for empty windows before 1.9x) |
//! | `User/globalStorage/emptyWindowChatSessions/` | the sessions of windows with no folder |
//! | `User/globalStorage/transferredChatSessions/` | a session handed to another window, until that window takes it |
//!
//! A session is `<id>.json` (one `ISerializableChatData` document, before
//! VS Code 1.109) or `<id>.jsonl` (the append log of
//! [`super::mutation_log`], 1.109 on). When both exist, VS Code reads the
//! log (`readSessionFromLocation`), so the log is the session and the flat
//! file a stale copy.
//!
//! `User/workspaceStorage/<workspace id>/chatEditingSessions/<id>/` is no
//! session: it is the editing session's state (`state.json`: the files a
//! session edited, their snapshots and undo stops, and `contents/<hash>`,
//! the snapshot contents), keyed by the chat session id. The conversation
//! is the chat session's file ([`is_editing_state_path`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::session_watchers::read_bounded_blocking;

/// The longest `workspace.json` read: VS Code writes a single URI there.
const WORKSPACE_MANIFEST_MAX_BYTES: u64 = 64 * 1024;

/// The longest multi-root workspace file read: a list of folders and
/// settings.
const WORKSPACE_FILE_MAX_BYTES: u64 = 1024 * 1024;

/// The VS Code data folders searched: the stable release and Insiders,
/// which keep separate stores.
pub const PRODUCTS: &[&str] = &["Code", "Code - Insiders"];

/// The directory of a window's chat sessions, under its workspace storage.
pub const WORKSPACE_SESSIONS_DIR: &str = "chatSessions";
/// The directory of a window's chat editing state, under its workspace
/// storage.
pub const EDITING_SESSIONS_DIR: &str = "chatEditingSessions";
/// The directory of empty windows' sessions, under the global storage.
pub const EMPTY_WINDOW_SESSIONS_DIR: &str = "emptyWindowChatSessions";
/// The directory of sessions handed between windows, under the global
/// storage.
pub const TRANSFERRED_SESSIONS_DIR: &str = "transferredChatSessions";

/// Which window's store a session file is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CopilotChatStore {
    /// `workspaceStorage/<id>/chatSessions/`.
    Workspace,
    /// `globalStorage/emptyWindowChatSessions/`.
    EmptyWindow,
    /// `globalStorage/transferredChatSessions/`: a copy in transit.
    Transferred,
}

impl CopilotChatStore {
    /// A stable name, for the rendered session record.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::EmptyWindow => "empty-window",
            Self::Transferred => "transferred",
        }
    }
}

/// How a session file is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CopilotChatFormat {
    /// `<id>.jsonl`: the mutation log VS Code 1.109 and later append to.
    Log,
    /// `<id>.json`: one `ISerializableChatData` document.
    Flat,
}

impl CopilotChatFormat {
    /// A stable name, for the rendered session record.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Log => "jsonl",
            Self::Flat => "json",
        }
    }
}

/// What a Copilot Chat session path is, by its name and place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CopilotChatSourceKind {
    pub store: CopilotChatStore,
    pub format: CopilotChatFormat,
}

impl CopilotChatSourceKind {
    /// What `path` is, or `None` when it is no Copilot Chat session file.
    /// Purely structural; the file is never opened.
    pub fn of_path(path: &Path) -> Option<Self> {
        let format = match path.extension()?.to_str()? {
            "jsonl" => CopilotChatFormat::Log,
            "json" => CopilotChatFormat::Flat,
            _ => return None,
        };
        let stem = path.file_stem()?.to_str()?;
        if stem.trim().is_empty() {
            return None;
        }
        let store = match (ancestor_name(path, 1)?, ancestor_name(path, 2)?) {
            (WORKSPACE_SESSIONS_DIR, _) if ancestor_name(path, 3) == Some("workspaceStorage") => {
                CopilotChatStore::Workspace
            }
            (EMPTY_WINDOW_SESSIONS_DIR, "globalStorage") => CopilotChatStore::EmptyWindow,
            (TRANSFERRED_SESSIONS_DIR, "globalStorage") => CopilotChatStore::Transferred,
            _ => return None,
        };
        Some(Self { store, format })
    }
}

/// The name of `path`'s ancestor `levels` above it (1 is its directory).
fn ancestor_name(path: &Path, levels: usize) -> Option<&str> {
    path.ancestors().nth(levels)?.file_name()?.to_str()
}

/// Whether `path` is a file of a chat editing session
/// (`workspaceStorage/<id>/chatEditingSessions/<session>/state.json` or
/// `…/contents/<hash>`): editor state, no conversation (see the module docs).
pub fn is_editing_state_path(path: &Path) -> bool {
    path.ancestors()
        .skip(1)
        .take(3)
        .any(|dir| dir.file_name().is_some_and(|name| name == EDITING_SESSIONS_DIR))
        && path
            .ancestors()
            .any(|dir| dir.file_name().is_some_and(|name| name == "workspaceStorage"))
}

/// The session id a session file names: its file stem.
pub fn session_id_from_path(path: &Path) -> Option<String> {
    CopilotChatSourceKind::of_path(path)?;
    Some(path.file_stem()?.to_str()?.to_string())
}

/// The workspace a window's session belongs to, from the `workspace.json`
/// VS Code writes beside `chatSessions/` (`{"folder": "<uri>"}` for a folder
/// window, `{"workspace": "<uri>"}` for a `.code-workspace` window).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceFolder {
    /// The URI, as recorded.
    pub uri: Option<String>,
    /// The local directory a `file://` folder URI names. A workspace file
    /// names several folders, and a remote URI none on this machine.
    pub path: Option<PathBuf>,
}

/// The workspace of the session file at `path`, when it is in a window's
/// workspace storage and its `workspace.json` can be read. Nothing else is
/// read.
pub fn workspace_folder(path: &Path) -> WorkspaceFolder {
    let Some(kind) = CopilotChatSourceKind::of_path(path) else {
        return WorkspaceFolder::default();
    };
    if kind.store != CopilotChatStore::Workspace {
        return WorkspaceFolder::default();
    }
    let Some(manifest) = path.parent().and_then(Path::parent).map(|dir| dir.join("workspace.json"))
    else {
        return WorkspaceFolder::default();
    };
    // A manifest names a folder or a workspace file: a longer one is no
    // manifest, and is not read (SEC-681).
    let Ok(Some(bytes)) = read_bounded_blocking(&manifest, WORKSPACE_MANIFEST_MAX_BYTES) else {
        return WorkspaceFolder::default();
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return WorkspaceFolder::default();
    };
    let text = |key: &str| value.get(key).and_then(serde_json::Value::as_str).map(str::to_string);
    match text("folder") {
        Some(folder) => WorkspaceFolder {
            path: crate::cursor_session::paths::file_uri_path(&folder),
            uri: Some(folder),
        },
        None => {
            let uri = text("workspace");
            let path = uri
                .as_deref()
                .and_then(crate::cursor_session::paths::file_uri_path)
                .and_then(|file| first_workspace_folder(&file));
            WorkspaceFolder { uri, path }
        }
    }
}

/// The first folder of the multi-root workspace file at `file` (a
/// `.code-workspace`, or VS Code's own `User/Workspaces/<id>/workspace.json`
/// for an untitled workspace): `folders[0].path`, relative to the file's
/// directory, or `folders[0].uri` when it is a `file` URI
/// (<https://code.visualstudio.com/docs/editing/workspaces/multi-root-workspaces#_workspace-file-schema>).
/// `None` when the file is gone, is not plain JSON (VS Code also accepts
/// comments there), or names no local folder.
fn first_workspace_folder(file: &Path) -> Option<PathBuf> {
    // The file a manifest names can be any path (a device, a FIFO, a huge
    // file): it is opened as a session file is, and read only when it is no
    // longer than a workspace file is (SEC-681).
    let bytes = read_bounded_blocking(file, WORKSPACE_FILE_MAX_BYTES).ok()??;
    let workspace: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let folder = workspace.get("folders")?.as_array()?.first()?;
    if let Some(path) = folder.get("path").and_then(serde_json::Value::as_str) {
        let path = Path::new(path);
        return Some(if path.is_absolute() {
            path.to_path_buf()
        } else {
            lexically_normal(&file.parent()?.join(path))
        });
    }
    folder
        .get("uri")
        .and_then(serde_json::Value::as_str)
        .and_then(crate::cursor_session::paths::file_uri_path)
}

/// `path` with its `.` and `..` components resolved without touching the
/// file system (the folder may not exist on this machine).
fn lexically_normal(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normal.pop() {
                    normal.push(component);
                }
            }
            other => normal.push(other),
        }
    }
    normal
}

/// The VS Code `User` directories of a home (stable and Insiders, every
/// platform; [`crate::vscode_user_dirs::user_dirs`]).
pub fn user_dirs(home: &Path, env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    PRODUCTS
        .iter()
        .flat_map(|product| crate::vscode_user_dirs::user_dirs(home, env, product))
        .collect()
}

/// The directories holding Copilot Chat sessions under a home: every
/// window's `chatSessions/` and `chatEditingSessions/` (the latter so that a
/// census counts its files as editing state) and the global
/// `emptyWindowChatSessions/` and `transferredChatSessions/`, of every
/// [`user_dirs`] entry that exists. A workspace storage directory is listed
/// once, here; nothing else is read.
pub fn store_dirs(home: &Path, env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for user in user_dirs(home, env) {
        let global = user.join("globalStorage");
        dirs.push(global.join(EMPTY_WINDOW_SESSIONS_DIR));
        dirs.push(global.join(TRANSFERRED_SESSIONS_DIR));
        let Ok(entries) = std::fs::read_dir(user.join("workspaceStorage")) else {
            continue;
        };
        let mut windows: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        windows.sort();
        for window in windows {
            for name in [WORKSPACE_SESSIONS_DIR, EDITING_SESSIONS_DIR] {
                let dir = window.join(name);
                if dir.is_dir() {
                    dirs.push(dir);
                }
            }
        }
    }
    dirs
}

/// Of `files` (Copilot Chat session paths), the ones to read, and how many
/// were left out as copies of a session another file holds.
///
/// A session is read once, from its best copy: a window's own store before a
/// transferred copy, the log (`.jsonl`) before the flat file (VS Code reads
/// the log first), then the most recently written. Files that are no
/// Copilot Chat session are kept as they are, in order.
pub fn keep_one_copy_per_session(files: Vec<PathBuf>) -> (Vec<PathBuf>, u64) {
    type Rank = (
        CopilotChatStore,
        CopilotChatFormat,
        std::cmp::Reverse<SystemTime>,
    );
    let rank = |path: &Path| -> Option<Rank> {
        let kind = CopilotChatSourceKind::of_path(path)?;
        let modified = std::fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        Some((kind.store, kind.format, std::cmp::Reverse(modified)))
    };
    let mut best: HashMap<(PathBuf, String), (Rank, usize)> = HashMap::new();
    let key = |path: &Path| -> Option<(PathBuf, String)> {
        let id = session_id_from_path(path)?;
        // A session id is unique within one VS Code user directory: two
        // windows' stores, or Insiders and stable, are different scopes only
        // across user directories.
        let user = path
            .ancestors()
            .find(|dir| dir.file_name().is_some_and(|name| name == "User"))
            .map(Path::to_path_buf)
            .unwrap_or_default();
        Some((user, id))
    };
    for (index, file) in files.iter().enumerate() {
        let (Some(key), Some(rank)) = (key(file), rank(file)) else {
            continue;
        };
        match best.get(&key) {
            Some((kept, _)) if *kept <= rank => {}
            _ => {
                best.insert(key, (rank, index));
            }
        }
    }
    let mut kept = Vec::with_capacity(files.len());
    let mut dropped = 0;
    for (index, file) in files.iter().enumerate() {
        match key(file).and_then(|key| best.get(&key)) {
            Some((_, chosen)) if *chosen != index => dropped += 1,
            _ => kept.push(file.clone()),
        }
    }
    (kept, dropped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn source_kinds_follow_vscodes_layout() {
        let cases = [
            (
                "/u/User/workspaceStorage/abc/chatSessions/s1.json",
                Some((CopilotChatStore::Workspace, CopilotChatFormat::Flat)),
            ),
            (
                "/u/User/workspaceStorage/abc/chatSessions/s1.jsonl",
                Some((CopilotChatStore::Workspace, CopilotChatFormat::Log)),
            ),
            (
                "/u/User/globalStorage/emptyWindowChatSessions/s2.json",
                Some((CopilotChatStore::EmptyWindow, CopilotChatFormat::Flat)),
            ),
            (
                "/u/User/globalStorage/transferredChatSessions/s3.json",
                Some((CopilotChatStore::Transferred, CopilotChatFormat::Flat)),
            ),
            (
                "/u/User/workspaceStorage/abc/chatEditingSessions/s1/state.json",
                None,
            ),
            ("/u/User/workspaceStorage/abc/workspace.json", None),
            ("/u/chatSessions/s1.json", None),
            ("/u/User/workspaceStorage/abc/chatSessions/s1.txt", None),
        ];
        for (path, expected) in cases {
            let kind = CopilotChatSourceKind::of_path(Path::new(path));
            assert_eq!(
                kind.map(|kind| (kind.store, kind.format)),
                expected,
                "{path}"
            );
        }
        assert!(is_editing_state_path(Path::new(
            "/u/User/workspaceStorage/abc/chatEditingSessions/s1/state.json"
        )));
        assert!(is_editing_state_path(Path::new(
            "/u/User/workspaceStorage/abc/chatEditingSessions/s1/contents/0f1e"
        )));
        assert!(!is_editing_state_path(Path::new(
            "/u/User/workspaceStorage/abc/chatSessions/s1.json"
        )));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn one_copy_per_session_prefers_the_log_and_the_windows_own_store() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = dir.path().join("Code/User");
        let sessions = user.join("workspaceStorage/w1/chatSessions");
        let transferred = user.join("globalStorage/transferredChatSessions");
        std::fs::create_dir_all(&sessions).expect("mkdir");
        std::fs::create_dir_all(&transferred).expect("mkdir");
        let flat = sessions.join("s1.json");
        let log = sessions.join("s1.jsonl");
        let moved = transferred.join("s1.json");
        let other = sessions.join("s2.json");
        let insiders = dir.path().join("Code - Insiders/User/workspaceStorage/w1/chatSessions");
        std::fs::create_dir_all(&insiders).expect("mkdir");
        let insiders_copy = insiders.join("s1.json");
        for file in [&flat, &log, &moved, &other, &insiders_copy] {
            std::fs::write(file, "{}").expect("write");
        }
        let unrelated = PathBuf::from("/not/a/session.txt");
        let (kept, dropped) = keep_one_copy_per_session(vec![
            flat,
            moved,
            log.clone(),
            other.clone(),
            unrelated.clone(),
            insiders_copy.clone(),
        ]);
        assert_eq!(kept, vec![log, other, unrelated, insiders_copy]);
        assert_eq!(dropped, 2);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_workspace_folder_comes_from_workspace_json() {
        let dir = tempfile::tempdir().expect("tempdir");
        let window = dir.path().join("User/workspaceStorage/w1");
        std::fs::create_dir_all(window.join("chatSessions")).expect("mkdir");
        let session = window.join("chatSessions/s1.json");
        assert_eq!(workspace_folder(&session), WorkspaceFolder::default());
        std::fs::write(
            window.join("workspace.json"),
            r#"{"folder":"file:///work/my%20project"}"#,
        )
        .expect("write");
        let folder = workspace_folder(&session);
        assert_eq!(folder.uri.as_deref(), Some("file:///work/my%20project"));
        assert_eq!(folder.path, Some(PathBuf::from("/work/my project")));
        // A multi-root workspace window: the workspace file's first folder,
        // relative to the file, is the working directory.
        let workspaces = dir.path().join("User/Workspaces/123");
        std::fs::create_dir_all(&workspaces).expect("mkdir");
        let workspace_file = workspaces.join("workspace.json");
        std::fs::write(
            &workspace_file,
            r#"{"folders":[{"path":"../../../project"},{"path":"/other"}]}"#,
        )
        .expect("write");
        let uri = url::Url::from_file_path(&workspace_file).expect("file URI").to_string();
        std::fs::write(
            window.join("workspace.json"),
            serde_json::json!({ "workspace": uri }).to_string(),
        )
        .expect("write");
        let folder = workspace_folder(&session);
        assert_eq!(folder.uri.as_deref(), Some(uri.as_str()));
        assert_eq!(folder.path, Some(dir.path().join("project")));
        // A workspace file that is gone (or JSONC VS Code alone parses)
        // names no directory.
        std::fs::remove_file(&workspace_file).expect("rm");
        assert_eq!(workspace_folder(&session).path, None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn store_dirs_list_each_windows_session_and_editing_directories() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        let user = home.join("Library/Application Support/Code/User");
        std::fs::create_dir_all(user.join("workspaceStorage/w1/chatSessions")).expect("mkdir");
        std::fs::create_dir_all(user.join("workspaceStorage/w1/chatEditingSessions"))
            .expect("mkdir");
        std::fs::create_dir_all(user.join("workspaceStorage/w2/other.extension")).expect("mkdir");
        let dirs = store_dirs(home, &|_| None);
        assert!(dirs.contains(&user.join("workspaceStorage/w1/chatSessions")));
        assert!(dirs.contains(&user.join("workspaceStorage/w1/chatEditingSessions")));
        assert!(dirs.contains(&user.join("globalStorage/emptyWindowChatSessions")));
        assert!(!dirs.iter().any(|dir| dir.starts_with(user.join("workspaceStorage/w2"))));
    }
}
