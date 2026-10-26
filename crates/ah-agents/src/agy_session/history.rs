// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AntiGravity's (`agy`) prompt history, `history.jsonl`.
//!
//! `agy` appends one JSON object per prompt to `<data root>/history.jsonl`
//! (`~/.gemini/antigravity-cli/history.jsonl` for the CLI;
//! `docs/research/AntiGravity-Session-File-Format.md`, "On-disk layout"):
//!
//! ```json
//! {"display":"<the prompt>","timestamp":1790000000000,"workspace":"C:\\w\\p","conversationId":"<uuid>"}
//! ```
//!
//! `display` is the prompt, `timestamp` the time it was sent (milliseconds
//! since the Unix epoch), `workspace` the directory `agy` ran in, written in
//! the form of the OS that ran it, and `conversationId` the conversation the
//! prompt went to. Releases differ in what they write: headless `--print`
//! runs of 1.0.15 and 1.1.10 wrote no history at all, the history of an
//! older release names no `conversationId`, and some entries carry a `type`.
//! Every field is therefore optional here.
//!
//! Two readers use it, through [`AgyHistoryEntry::parse`]:
//!
//! - the recorder, which proves that a live transcript belongs to the
//!   session it records by finding the transcript's first prompt in the
//!   history (`session_watchers::recorder_ingest`);
//! - the import's source identity, which takes a conversation's working
//!   directory from its history entries when the conversation database
//!   records no workspace ([`conversation_workspace`],
//!   `crate::session_identity::SourceIdentity::with_agy_prompt_history`).
//!
//! The file is opened read-only and read as it is; nothing is written beside
//! it. The import streams it, up to [`HISTORY_BYTE_LIMIT`]; the recorder
//! reads only a bounded tail of it.

use std::io::{BufRead as _, Read as _};
use std::path::{Path, PathBuf};

use ah_core::path_forms;

/// The prompt history's file name, in a data root.
pub const HISTORY_FILE_NAME: &str = "history.jsonl";

/// The most bytes of one prompt history the import reads for a
/// conversation's working directory. A history holds one short line per
/// prompt (eli-pc's 87 entries take a few kilobytes), so a file this large
/// is not one `agy` wrote in ordinary use. It is refused whole rather than
/// read in part, because the entries a partial read leaves out could name
/// another directory for the conversation (see [`conversation_workspace`]).
pub const HISTORY_BYTE_LIMIT: u64 = 64 * 1024 * 1024;

/// The data root of the `agy` CLI's own state (`~/.gemini/antigravity-cli`),
/// which keeps the prompt history even when the conversations live in
/// another root (`agy --app_data_dir=antigravity`).
const CLI_STATE_ROOT_NAME: &str = "antigravity-cli";

/// One line of `history.jsonl`, with the fields Agent Harbor reads. A field
/// that is absent, or not of the type `agy` writes, is `None`; text fields
/// are trimmed, and an empty one is `None`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgyHistoryEntry {
    /// `conversationId`: the conversation the prompt went to.
    pub conversation_id: Option<String>,
    /// `display`: the prompt, as `agy` shows it again. Not trimmed: the
    /// recorder compares it with the transcript's prompt exactly.
    pub display: Option<String>,
    /// `timestamp`, as written (milliseconds since the Unix epoch; the
    /// recorder also accepts an RFC 3339 string).
    pub timestamp: Option<serde_json::Value>,
    /// `workspace`: the directory `agy` ran in, in the form it was written.
    pub workspace: Option<String>,
}

impl AgyHistoryEntry {
    /// Parse one line. `None` when the line is not JSON (a torn last line
    /// while `agy` appends, say); JSON that is not an object is an entry
    /// with no field.
    pub fn parse(line: &str) -> Option<Self> {
        serde_json::from_str::<serde_json::Value>(line)
            .ok()
            .map(|value| Self::from_value(&value))
    }

    /// The fields of one parsed line.
    pub fn from_value(value: &serde_json::Value) -> Self {
        let text = |key: &str| value.get(key).and_then(serde_json::Value::as_str);
        let trimmed =
            |key: &str| text(key).map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned);
        Self {
            conversation_id: trimmed("conversationId"),
            display: text("display").map(str::to_owned),
            timestamp: value.get("timestamp").filter(|value| !value.is_null()).cloned(),
            workspace: trimmed("workspace"),
        }
    }
}

/// What the prompt history says about one conversation's working directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryWorkspace {
    /// No entry of the conversation names a workspace.
    Unrecorded,
    /// Every entry of the conversation that names a workspace names this
    /// directory (spellings of one directory are one, as
    /// [`path_forms::same_cwd`] reads them); the first entry's spelling.
    One(PathBuf),
    /// The entries name different directories, or a workspace that is not an
    /// absolute path in any OS's form, so none of them is the working
    /// directory. Every distinct spelling, in history order.
    Ambiguous(Vec<String>),
}

/// The prompt histories that can hold the prompts of a conversation whose
/// files are in `data_root`: the root's own `history.jsonl`, and the CLI's
/// (`<gemini dir>/antigravity-cli/history.jsonl`) when the root is another
/// one under the same Gemini directory. Only files that exist are returned.
pub fn history_files_for_data_root(data_root: &Path) -> Vec<PathBuf> {
    let mut files = vec![data_root.join(HISTORY_FILE_NAME)];
    if data_root.file_name().is_some_and(|name| name != CLI_STATE_ROOT_NAME) {
        if let Some(gemini_dir) = data_root.parent() {
            files.push(gemini_dir.join(CLI_STATE_ROOT_NAME).join(HISTORY_FILE_NAME));
        }
    }
    files.retain(|file| file.is_file());
    files
}

/// The working directory the entries of `histories` record for the
/// conversation `conversation_id`, matched by `conversationId` exactly.
///
/// Entries without a `conversationId`, or of another conversation, are not
/// looked at, so no prompt is attributed to a conversation by its text or
/// time. A line that does not parse (or is not UTF-8) is skipped: the
/// history is shared by every conversation and `agy` may be appending to it.
///
/// Each history is streamed line by line, and at most [`HISTORY_BYTE_LIMIT`]
/// bytes of it are read: a longer one is an error
/// ([`std::io::ErrorKind::FileTooLarge`]), not a partial answer, because the
/// entries left unread could disagree with the ones read.
pub fn conversation_workspace(
    histories: &[PathBuf],
    conversation_id: &str,
) -> std::io::Result<HistoryWorkspace> {
    conversation_workspace_within(histories, conversation_id, HISTORY_BYTE_LIMIT)
}

/// [`conversation_workspace`] with the byte limit as a parameter, so that a
/// test can exceed it with a small file.
fn conversation_workspace_within(
    histories: &[PathBuf],
    conversation_id: &str,
    byte_limit: u64,
) -> std::io::Result<HistoryWorkspace> {
    let conversation_id = conversation_id.trim();
    let mut workspaces: Vec<String> = Vec::new();
    for history in histories {
        // One byte past the limit is let through, so that a file longer than
        // the limit (or one `agy` grows past it during the read) is noticed,
        // while no line, however long, holds more memory than the limit.
        let file = std::fs::File::open(history)?.take(byte_limit.saturating_add(1));
        let mut reader = std::io::BufReader::new(file);
        let mut read: u64 = 0;
        let mut line = Vec::new();
        loop {
            line.clear();
            let length = reader.read_until(b'\n', &mut line)?;
            if length == 0 {
                break;
            }
            read = read.saturating_add(length as u64);
            if read > byte_limit {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::FileTooLarge,
                    format!(
                        "{} is longer than {byte_limit} bytes, more than a prompt history \
                         holds; it is not read",
                        history.display()
                    ),
                ));
            }
            let Some(entry) = std::str::from_utf8(&line).ok().and_then(AgyHistoryEntry::parse)
            else {
                continue;
            };
            if entry.conversation_id.as_deref() != Some(conversation_id) {
                continue;
            }
            if let Some(workspace) = entry.workspace {
                if !workspaces.contains(&workspace) {
                    workspaces.push(workspace);
                }
            }
        }
    }
    let Some(first) = workspaces.first() else {
        return Ok(HistoryWorkspace::Unrecorded);
    };
    let agree = workspaces.iter().all(|workspace| {
        path_forms::is_absolute_in_any_form(workspace) && path_forms::same_cwd(first, workspace)
    });
    Ok(if agree {
        HistoryWorkspace::One(PathBuf::from(first))
    } else {
        HistoryWorkspace::Ambiguous(workspaces)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0b0e2f8e-6666-4666-8666-000000000001";
    const OTHER: &str = "0b0e2f8e-6666-4666-8666-000000000002";

    fn history(dir: &Path, lines: &[serde_json::Value]) -> PathBuf {
        let path = dir.join(HISTORY_FILE_NAME);
        let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(&path, text).expect("write history");
        path
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_line_parses_with_every_field_optional() {
        let entry = AgyHistoryEntry::parse(
            r#"{"conversationId":" c1 ","display":" hi ","timestamp":1,"workspace":"C:\\w\\p"}"#,
        )
        .expect("an object");
        assert_eq!(entry.conversation_id.as_deref(), Some("c1"));
        assert_eq!(
            entry.display.as_deref(),
            Some(" hi "),
            "the prompt is kept as written"
        );
        assert_eq!(entry.timestamp, Some(serde_json::json!(1)));
        assert_eq!(entry.workspace.as_deref(), Some(r"C:\w\p"));

        let bare = AgyHistoryEntry::parse(r#"{"display":7,"workspace":"  "}"#).expect("object");
        assert_eq!(bare, AgyHistoryEntry::default());
        assert_eq!(
            AgyHistoryEntry::parse("[1]"),
            Some(AgyHistoryEntry::default())
        );
        assert_eq!(AgyHistoryEntry::parse(r#"{"display":"torn"#), None);
    }

    /// Entries of the conversation that agree (in any spelling of one
    /// directory) give its working directory in the first entry's spelling;
    /// other conversations' entries and entries without an ID do not count.
    #[test]
    #[serial_test::parallel(env)]
    fn agreeing_entries_give_the_workspace_as_written() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = history(
            dir.path(),
            &[
                serde_json::json!({"display": "x", "timestamp": 1, "workspace": "D:\\elsewhere"}),
                serde_json::json!({"conversationId": OTHER, "display": "x", "timestamp": 2,
                    "workspace": "E:\\other"}),
                serde_json::json!({"conversationId": ID, "display": "x", "timestamp": 3,
                    "workspace": "C:\\w\\p"}),
                serde_json::json!({"conversationId": ID, "display": "y", "timestamp": 4,
                    "type": "demo", "workspace": "c:/w/p/"}),
            ],
        );
        assert_eq!(
            conversation_workspace(&[file], ID).expect("read"),
            HistoryWorkspace::One(PathBuf::from(r"C:\w\p"))
        );
    }

    /// Entries of one conversation that name different directories, or a
    /// relative one, name no working directory.
    #[test]
    #[serial_test::parallel(env)]
    fn disagreeing_or_relative_entries_give_no_workspace() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = history(
            dir.path(),
            &[
                serde_json::json!({"conversationId": ID, "display": "x", "timestamp": 1,
                    "workspace": "C:\\w\\p"}),
                serde_json::json!({"conversationId": ID, "display": "y", "timestamp": 2,
                    "workspace": "C:\\w\\q"}),
            ],
        );
        assert_eq!(
            conversation_workspace(std::slice::from_ref(&file), ID).expect("read"),
            HistoryWorkspace::Ambiguous(vec![r"C:\w\p".into(), r"C:\w\q".into()])
        );

        let relative = history(
            dir.path(),
            &[
                serde_json::json!({"conversationId": ID, "display": "x", "timestamp": 1,
                "workspace": "w\\p"}),
            ],
        );
        assert_eq!(
            conversation_workspace(&[relative], ID).expect("read"),
            HistoryWorkspace::Ambiguous(vec![r"w\p".into()])
        );
        assert_eq!(
            conversation_workspace(&[], ID).expect("no history"),
            HistoryWorkspace::Unrecorded
        );
    }

    /// A history longer than the byte limit is refused whole, not read in
    /// part (its unread entries could disagree); one exactly at the limit is
    /// read to its end.
    #[test]
    #[serial_test::parallel(env)]
    fn a_history_past_the_byte_limit_is_refused_whole() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = history(
            dir.path(),
            &[
                serde_json::json!({"conversationId": ID, "display": "x", "timestamp": 1,
                    "workspace": "C:\\w\\p"}),
                serde_json::json!({"conversationId": ID, "display": "y", "timestamp": 2,
                    "workspace": "C:\\w\\q"}),
            ],
        );
        let length = std::fs::metadata(&file).expect("metadata").len();
        let error = conversation_workspace_within(std::slice::from_ref(&file), ID, length - 1)
            .expect_err("one byte past the limit");
        assert_eq!(error.kind(), std::io::ErrorKind::FileTooLarge, "{error}");
        assert_eq!(
            conversation_workspace_within(&[file], ID, length).expect("read"),
            HistoryWorkspace::Ambiguous(vec![r"C:\w\p".into(), r"C:\w\q".into()]),
            "the last entry, which disagrees, is read at the limit"
        );
    }

    /// A conversation of the `antigravity` root (`--app_data_dir`) finds
    /// the CLI's history too; the CLI's own root does not list it twice.
    #[test]
    #[serial_test::parallel(env)]
    fn the_cli_history_serves_every_root_of_its_gemini_dir() {
        let gemini = tempfile::tempdir().expect("tempdir");
        let cli = gemini.path().join(CLI_STATE_ROOT_NAME);
        let app = gemini.path().join("antigravity");
        std::fs::create_dir_all(&cli).expect("cli root");
        std::fs::create_dir_all(&app).expect("app root");
        assert!(history_files_for_data_root(&app).is_empty());
        let cli_history = history(&cli, &[]);
        assert_eq!(history_files_for_data_root(&app), vec![cli_history.clone()]);
        assert_eq!(history_files_for_data_root(&cli), vec![cli_history.clone()]);
        let app_history = history(&app, &[]);
        assert_eq!(
            history_files_for_data_root(&app),
            vec![app_history, cli_history]
        );
    }
}
