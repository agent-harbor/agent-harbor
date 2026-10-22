// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Read a conversation's identity and workspaces from the AntiGravity (`agy`)
//! conversation database, `conversations/<id>.db`.
//!
//! This is the "native metadata" source of R3 and R4 in
//! `specs/Native-Session-Migration.md`: the transcripts carry neither a
//! conversation ID nor a working directory, but the database does.
//!
//! - The conversation ID is `trajectory_meta.cascade_id` (a plain SQL column;
//!   in real stores it equals the `<id>` of `conversations/<id>.db` and
//!   `brain/<id>/`).
//! - The workspaces are in `trajectory_metadata_blob.data` (row `main`), an
//!   `exa.cortex_pb.CortexTrajectoryMetadata` protobuf message. Field numbers
//!   come from the descriptor embedded in the `agy` 1.3.6 binary (see the M0
//!   notes in `milestones/Native-Session-Migration.milestones.org`): field 1 is
//!   `repeated CortexWorkspaceMetadata workspaces`, whose field 1 is
//!   `workspace_folder_absolute_uri`; field 7 is `repeated string
//!   workspace_uris`. Both hold `file://` URIs (RFC 8089), percent-encoded.
//!
//! The message is decoded with `prost` against structs that declare only these
//! fields; every other field is skipped as unknown, as the protobuf wire
//! format allows (<https://protobuf.dev/programming-guides/encoding/>).

use std::path::{Path, PathBuf};

use serde::Serialize;

/// `exa.cortex_pb.CortexWorkspaceMetadata`, the fields AH reads.
#[derive(Clone, PartialEq, prost::Message)]
struct CortexWorkspaceMetadata {
    /// `workspace_folder_absolute_uri`: a `file://` URI.
    #[prost(string, tag = "1")]
    workspace_folder_absolute_uri: String,
}

/// `exa.cortex_pb.CortexTrajectoryMetadata`, the fields AH reads.
#[derive(Clone, PartialEq, prost::Message)]
struct CortexTrajectoryMetadata {
    #[prost(message, repeated, tag = "1")]
    workspaces: Vec<CortexWorkspaceMetadata>,
    #[prost(string, repeated, tag = "7")]
    workspace_uris: Vec<String>,
}

/// One workspace a conversation records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgyWorkspace {
    /// The URI as recorded.
    pub uri: String,
    /// The local directory it names, when it is a local `file://` URI.
    pub path: Option<PathBuf>,
}

/// What the conversation database says about a conversation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct AgyConversationMetadata {
    /// `trajectory_meta.cascade_id`, when the table names exactly one
    /// conversation.
    pub conversation_id: Option<String>,
    /// The recorded workspaces, de-duplicated, in recorded order (field 1
    /// before field 7).
    pub workspaces: Vec<AgyWorkspace>,
}

/// Why the conversation database could not be read.
#[derive(Debug, thiserror::Error)]
pub enum AgyMetadataError {
    #[error("cannot open AntiGravity conversation database {}: {source}", .path.display())]
    Open {
        path: PathBuf,
        // Boxed: the hardened-open error carries its own path and SQLite
        // error, and would make every `Result` of this module large.
        source: Box<ah_foreign_sqlite::ForeignSqliteError>,
    },
    #[error("cannot read {table} from AntiGravity conversation database {}: {source}", .path.display())]
    Query {
        path: PathBuf,
        table: &'static str,
        source: rusqlite::Error,
    },
    #[error(
        "cannot decode trajectory_metadata_blob in AntiGravity conversation database {} as \
         CortexTrajectoryMetadata (has the agy format changed?): {source}",
        .path.display()
    )]
    Decode {
        path: PathBuf,
        source: prost::DecodeError,
    },
    #[error("cannot read AntiGravity trajectory {}: {source}", .path.display())]
    Store {
        path: PathBuf,
        source: Box<super::trajectory::AgyStoreError>,
    },
}

/// Read the conversation ID and workspaces from `conversations/<id>.db`, or
/// from the IDE's sealed `conversations/<id>.pb` (its `cascade_id` and its
/// `CortexTrajectoryMetadata`, [`super::trajectory`]).
///
/// The database is opened read-only, creating and writing no file beside
/// it. `agy` keeps it in WAL mode while it runs: its WAL is read through the
/// existing `-shm`, and a store with no usable `-shm` is read as an
/// immutable snapshot (`ah_foreign_sqlite::ForeignOpenMode::NoSideFiles`).
pub fn read_conversation_metadata(
    database: &Path,
) -> Result<AgyConversationMetadata, AgyMetadataError> {
    if super::trajectory::AgyStoreKind::of_path(database)
        == Some(super::trajectory::AgyStoreKind::Protobuf)
    {
        return read_protobuf_metadata(database);
    }
    let conn = open_read_only(database)?;

    let mut stmt = conn
        .prepare("SELECT cascade_id FROM trajectory_meta WHERE cascade_id IS NOT NULL")
        .map_err(|source| query_error(database, "trajectory_meta", source))?;
    let mut ids = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
        .map_err(|source| query_error(database, "trajectory_meta", source))?;
    ids.retain(|id| !id.trim().is_empty());
    ids.sort();
    ids.dedup();
    // Several distinct cascade IDs would not say which one this is.
    let conversation_id = (ids.len() == 1).then(|| ids.remove(0));

    let blob: Option<Vec<u8>> = conn
        .query_row(
            "SELECT data FROM trajectory_metadata_blob WHERE id = 'main'",
            [],
            |row| row.get(0),
        )
        .map(Some)
        .or_else(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })
        .map_err(|source| query_error(database, "trajectory_metadata_blob", source))?;
    let workspaces = match blob {
        Some(blob) => decode_workspace_uris(&blob).map_err(|source| AgyMetadataError::Decode {
            path: database.to_path_buf(),
            source,
        })?,
        None => Vec::new(),
    };

    Ok(AgyConversationMetadata {
        conversation_id,
        workspaces: unique_workspaces(workspaces),
    })
}

/// The metadata of a sealed `.pb` trajectory: its conversation ID and the
/// workspaces of its `CortexTrajectoryMetadata`.
fn read_protobuf_metadata(path: &Path) -> Result<AgyConversationMetadata, AgyMetadataError> {
    let read =
        super::trajectory::read_protobuf(path).map_err(|source| AgyMetadataError::Store {
            path: path.to_path_buf(),
            source: Box::new(source),
        })?;
    let workspaces = match read.trajectory_metadata.as_deref() {
        Some(blob) => decode_workspace_uris(blob).map_err(|source| AgyMetadataError::Decode {
            path: path.to_path_buf(),
            source,
        })?,
        None => Vec::new(),
    };
    Ok(AgyConversationMetadata {
        conversation_id: read.conversation_id,
        workspaces: unique_workspaces(workspaces),
    })
}

/// Workspaces of `uris`, de-duplicated by decoded path (by URI when it
/// names no local path), in recorded order.
fn unique_workspaces(uris: Vec<String>) -> Vec<AgyWorkspace> {
    uris.into_iter()
        .map(|uri| AgyWorkspace {
            path: file_uri_to_path(&uri),
            uri,
        })
        .fold(Vec::<AgyWorkspace>::new(), |mut unique, workspace| {
            let duplicate = unique.iter().any(|seen| match (&seen.path, &workspace.path) {
                (Some(a), Some(b)) => ah_core::path_forms::same_cwd(a, b),
                _ => seen.uri == workspace.uri,
            });
            if !duplicate {
                unique.push(workspace);
            }
            unique
        })
}

/// Decode the workspace URIs from a `CortexTrajectoryMetadata` message:
/// every `workspaces[].workspace_folder_absolute_uri` (field 1.1), then every
/// `workspace_uris[]` (field 7). Empty strings are dropped; duplicates are
/// kept (the caller de-duplicates by decoded path).
pub fn decode_workspace_uris(blob: &[u8]) -> Result<Vec<String>, prost::DecodeError> {
    use prost::Message as _;
    let metadata = CortexTrajectoryMetadata::decode(blob)?;
    Ok(metadata
        .workspaces
        .into_iter()
        .map(|workspace| workspace.workspace_folder_absolute_uri)
        .chain(metadata.workspace_uris)
        .filter(|uri| !uri.trim().is_empty())
        .collect())
}

/// The directory a `file://` URI names, percent-decoded (RFC 8089,
/// <https://www.rfc-editor.org/rfc/rfc8089>; RFC 3986 §2.1,
/// <https://www.rfc-editor.org/rfc/rfc3986#section-2.1>), in the path form of
/// the OS that wrote the URI, whatever the host reading it; `None` for
/// another scheme or a path that is not UTF-8 once decoded (the editor
/// encodes a JavaScript string, which is always valid UTF-8).
///
/// The path is decoded once and then split, so an encoded `/` (`%2F`) is a
/// separator, as `url::Url::to_file_path` reads it: no file name can contain
/// one. `+` is a literal `+` (RFC 3986 gives it no meaning in a path), and an
/// invalid escape (`%ZZ`) is kept as written.
///
/// - `file:///c:/w/p` (and `file:///c%3A/w/p`, as VS Code-based editors
///   encode the colon) is the Windows drive path `c:\w\p`; a bare
///   `file:///c:` is the drive root `c:\`;
/// - `file://server/share/p` is the UNC path `\\server\share\p` (RFC 8089
///   Appendix E.3.1), and `localhost` is the local host;
/// - anything else is a POSIX path, `file:///home/u/p` is `/home/u/p`.
///
/// `url::Url::to_file_path` cannot be used: it parses for the host OS, so a
/// conversation store copied from Windows would give `/c:/w/p` on Linux, and
/// one from Linux nothing on Windows. Archived sessions are read on any
/// executor (`specs/Fleet-Session-Archive.md`). Empty and `.` segments and a
/// trailing separator are dropped, so `file:///a/b/` and `file:///a/b` name
/// the same directory.
pub fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let url = url::Url::parse(uri.trim()).ok()?;
    if url.scheme() != "file" {
        return None;
    }
    let decoded = percent_encoding::percent_decode_str(url.path()).decode_utf8().ok()?;
    let mut segments = decoded
        .split('/')
        .filter(|segment| !segment.is_empty() && *segment != ".")
        .peekable();
    let host = url
        .host_str()
        .filter(|host| !host.is_empty() && !host.eq_ignore_ascii_case("localhost"));
    let path = if let Some(host) = host {
        // A UNC path names at least a share.
        let share = segments.next()?;
        join_path_segments(format!(r"\\{host}\{share}"), '\\', segments)
    } else if let Some(drive) = segments.next_if(|first| is_drive_segment(first)) {
        join_path_segments(format!(r"{drive}\"), '\\', segments)
    } else {
        join_path_segments("/".to_string(), '/', segments)
    };
    Some(PathBuf::from(path))
}

/// Is `segment` a Windows drive (`c:`), as the first segment of a `file:`
/// URI's path?
fn is_drive_segment(segment: &str) -> bool {
    let mut chars = segment.chars();
    matches!(
        (chars.next(), chars.next(), chars.next()),
        (Some(letter), Some(':'), None) if letter.is_ascii_alphabetic()
    )
}

/// `head` followed by `segments`, each after one `separator`.
fn join_path_segments<'a>(
    head: String,
    separator: char,
    segments: impl Iterator<Item = &'a str>,
) -> String {
    segments.fold(head, |mut path, segment| {
        if !path.ends_with(separator) {
            path.push(separator);
        }
        path.push_str(segment);
        path
    })
}

/// Open agy's store, a foreign file, with the untrusted-database hardening
/// (`ah-foreign-sqlite`, `quick_check` included), creating and writing no
/// file beside it: the WAL is honoured through an existing `-shm`, and a
/// store without a usable one is read as an immutable snapshot
/// (`ah_foreign_sqlite::ForeignOpenMode::NoSideFiles`).
fn open_read_only(database: &Path) -> Result<rusqlite::Connection, AgyMetadataError> {
    use ah_foreign_sqlite::{ForeignOpenOptions, open_foreign_sqlite};
    open_foreign_sqlite(database, ForeignOpenOptions::new().without_side_files()).map_err(
        |source| AgyMetadataError::Open {
            path: database.to_path_buf(),
            source: Box::new(source),
        },
    )
}

/// `CortexStepStatus` values stored in the `steps.status` column, from the
/// descriptor embedded in the `agy` 1.3.6 binary.
pub mod step_status {
    pub const PENDING: i64 = 1;
    pub const RUNNING: i64 = 2;
    pub const DONE: i64 = 3;
    pub const CANCELED: i64 = 6;
    pub const ERROR: i64 = 7;
}

/// The authoritative status of every step: `steps.idx` to `steps.status`
/// (a [`step_status`] value). The transcripts mirror these statuses as
/// `"RUNNING"`/`"DONE"` strings, but the mirror can lag the database, so
/// R7's liveness rules read them from here when the database is available.
pub fn read_step_statuses(
    database: &Path,
) -> Result<std::collections::BTreeMap<u64, i64>, AgyMetadataError> {
    let conn = open_read_only(database)?;
    let mut stmt = conn
        .prepare("SELECT idx, status FROM steps WHERE idx IS NOT NULL")
        .map_err(|source| query_error(database, "steps", source))?;
    let rows = stmt
        .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))
        .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
        .map_err(|source| query_error(database, "steps", source))?;
    Ok(rows
        .into_iter()
        .filter_map(|(idx, status)| Some((u64::try_from(idx).ok()?, status)))
        .collect())
}

fn query_error(path: &Path, table: &'static str, source: rusqlite::Error) -> AgyMetadataError {
    AgyMetadataError::Query {
        path: path.to_path_buf(),
        table,
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message as _;

    /// The full message as the fixture and `agy` write it, including fields
    /// the reader does not declare (2, 6, 18), so decoding must skip them.
    #[derive(Clone, PartialEq, prost::Message)]
    struct FullWorkspace {
        #[prost(string, tag = "1")]
        workspace_folder_absolute_uri: String,
        #[prost(string, tag = "2")]
        git_root_absolute_uri: String,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    struct FullTimestamp {
        #[prost(int64, tag = "1")]
        seconds: i64,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    struct FullMetadata {
        #[prost(message, repeated, tag = "1")]
        workspaces: Vec<FullWorkspace>,
        #[prost(message, optional, tag = "2")]
        created_at: Option<FullTimestamp>,
        #[prost(string, tag = "6")]
        root_conversation_id: String,
        #[prost(string, repeated, tag = "7")]
        workspace_uris: Vec<String>,
        #[prost(string, tag = "18")]
        project_id: String,
    }

    fn encode(field_1: &[&str], field_7: &[&str]) -> Vec<u8> {
        FullMetadata {
            workspaces: field_1
                .iter()
                .map(|uri| FullWorkspace {
                    workspace_folder_absolute_uri: uri.to_string(),
                    git_root_absolute_uri: "file:///git/root".to_string(),
                })
                .collect(),
            created_at: Some(FullTimestamp { seconds: 1 }),
            root_conversation_id: "not-a-workspace".to_string(),
            workspace_uris: field_7.iter().map(|uri| uri.to_string()).collect(),
            project_id: "file:///not/a/workspace".to_string(),
        }
        .encode_to_vec()
    }

    #[test]
    fn workspace_uris_come_from_fields_1_and_7_only() {
        let blob = encode(&["file:///a/one"], &["file:///a/one", "file:///b/two"]);
        assert_eq!(
            decode_workspace_uris(&blob).unwrap(),
            vec!["file:///a/one", "file:///a/one", "file:///b/two"],
            "git_root_absolute_uri (1.2) and project_id (18) are not workspaces"
        );
        assert!(decode_workspace_uris(&encode(&[], &[])).unwrap().is_empty());
        assert!(decode_workspace_uris(&[]).unwrap().is_empty());
    }

    #[test]
    fn a_blob_that_is_not_the_message_is_a_decode_error() {
        // Field 1 with wire type 0 (varint) where a message is declared.
        assert!(decode_workspace_uris(&[0x08, 0x01]).is_err());
        // A length prefix that runs past the end.
        assert!(decode_workspace_uris(&[0x0a, 0x10, b'x']).is_err());
    }

    #[test]
    fn file_uris_are_percent_decoded_to_paths() {
        assert_eq!(
            file_uri_to_path("file:///Users/me/My%20Project"),
            Some(PathBuf::from("/Users/me/My Project"))
        );
        assert_eq!(
            file_uri_to_path("file:///srv/caf%C3%A9/100%25/a%2Bb"),
            Some(PathBuf::from("/srv/café/100%/a+b"))
        );
        assert_eq!(
            file_uri_to_path("file:///a/b/"),
            Some(PathBuf::from("/a/b"))
        );
        assert_eq!(
            file_uri_to_path("file://localhost/a/b"),
            Some(PathBuf::from("/a/b"))
        );
        // Another host names a UNC share, the same on every host.
        assert_eq!(
            file_uri_to_path("file://remote-host/a/b"),
            Some(PathBuf::from(r"\\remote-host\a\b"))
        );
        assert_eq!(file_uri_to_path("file://remote-host/"), None);
        assert_eq!(file_uri_to_path("file:///srv/%FF"), None);
        // `+` is literal, an encoded `/` separates, an invalid escape stays.
        assert_eq!(
            file_uri_to_path("file:///srv/a+b"),
            Some(PathBuf::from("/srv/a+b"))
        );
        assert_eq!(
            file_uri_to_path("file:///srv/a%2Fb"),
            Some(PathBuf::from("/srv/a/b"))
        );
        assert_eq!(
            file_uri_to_path("file:///srv/100%ZZ"),
            Some(PathBuf::from("/srv/100%ZZ"))
        );
        assert_eq!(file_uri_to_path("vscode-remote://ssh/a/b"), None);
        assert_eq!(file_uri_to_path("/not/a/uri"), None);
    }

    /// A conversation store is read wherever it is imported, so a workspace
    /// URI names the directory in the form of the OS that wrote it, whatever
    /// the host: `url::Url::to_file_path` would give `/c:/w/p` for a Windows
    /// URI on a POSIX host and nothing for a POSIX URI on Windows.
    #[test]
    fn workspace_uris_keep_the_path_form_they_were_written_in() {
        for (uri, path) in [
            ("file:///c:/w/My%20Project", r"c:\w\My Project"),
            ("file:///C:/w/p/", r"C:\w\p"),
            ("file:///C%3A/w/p", r"C:\w\p"),
            ("file:///D:/", r"D:\"),
            ("file:///D:", r"D:\"),
            ("file://server/share/p", r"\\server\share\p"),
            ("file:///home/u/caf%C3%A9", "/home/u/café"),
            ("file:///home/u/p/", "/home/u/p"),
            ("file://localhost/home/u/p", "/home/u/p"),
        ] {
            assert_eq!(file_uri_to_path(uri), Some(PathBuf::from(path)), "{uri}");
        }
        // One directory under two spellings is one workspace.
        let workspaces = unique_workspaces(vec![
            "file:///c:/w/p".to_string(),
            "file:///C:/w/p/".to_string(),
        ]);
        assert_eq!(workspaces.len(), 1, "{workspaces:?}");
    }

    fn write_db(path: &Path, cascade_ids: &[&str], blob: Option<Vec<u8>>) {
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE `trajectory_meta` (`trajectory_id` text,`cascade_id` text,\
             `trajectory_type` integer,`source` integer,PRIMARY KEY (`trajectory_id`));\
             CREATE TABLE `trajectory_metadata_blob` (`id` text DEFAULT \"main\",`data` blob,\
             PRIMARY KEY (`id`));",
        )
        .unwrap();
        for (n, id) in cascade_ids.iter().enumerate() {
            conn.execute(
                "INSERT INTO trajectory_meta VALUES (?1, ?2, 4, 17)",
                rusqlite::params![format!("t{n}"), id],
            )
            .unwrap();
        }
        if let Some(blob) = blob {
            conn.execute(
                "INSERT INTO trajectory_metadata_blob (id, data) VALUES ('main', ?1)",
                rusqlite::params![blob],
            )
            .unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn database_metadata_is_read_and_deduplicated_by_path() {
        let temp = tempfile::tempdir().unwrap();
        let db = temp.path().join("c.db");
        write_db(
            &db,
            &["11111111-1111-4111-8111-111111111111"],
            Some(encode(
                &["file:///w/one%20two/"],
                &["file:///w/one%20two", "https://example.com/x"],
            )),
        );
        let metadata = read_conversation_metadata(&db).unwrap();
        assert_eq!(
            metadata.conversation_id.as_deref(),
            Some("11111111-1111-4111-8111-111111111111")
        );
        assert_eq!(
            metadata.workspaces,
            vec![
                AgyWorkspace {
                    uri: "file:///w/one%20two/".into(),
                    path: Some(PathBuf::from("/w/one two")),
                },
                AgyWorkspace {
                    uri: "https://example.com/x".into(),
                    path: None,
                },
            ]
        );
    }

    #[test]
    fn missing_blob_and_ambiguous_cascade_ids_yield_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let db = temp.path().join("c.db");
        write_db(&db, &["a", "b"], None);
        assert_eq!(
            read_conversation_metadata(&db).unwrap(),
            AgyConversationMetadata::default()
        );
    }

    #[test]
    fn a_corrupt_blob_is_reported_not_ignored() {
        let temp = tempfile::tempdir().unwrap();
        let db = temp.path().join("c.db");
        write_db(&db, &[], Some(vec![0x08, 0x01]));
        let err = read_conversation_metadata(&db).unwrap_err();
        assert!(matches!(err, AgyMetadataError::Decode { .. }), "{err}");
    }

    #[test]
    fn a_file_that_is_not_a_database_is_an_error() {
        let temp = tempfile::tempdir().unwrap();
        let db = temp.path().join("c.db");
        std::fs::write(&db, b"not sqlite").unwrap();
        assert!(read_conversation_metadata(&db).is_err());
    }
}
