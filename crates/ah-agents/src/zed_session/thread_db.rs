// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Zed's thread database, `threads/threads.db` (`ThreadsDatabase` in
//! `crates/agent/src/db.rs`,
//! <https://github.com/zed-industries/zed/blob/9e84b066b55bc3609a30dd965075c12255b38b45/crates/agent/src/db.rs>).
//!
//! The table is `threads(id TEXT PRIMARY KEY, summary TEXT, updated_at
//! TEXT, data_type TEXT, data BLOB)`, to which Zed added `parent_id`,
//! `folder_paths` and `folder_paths_order` (2026) and `created_at`. A
//! store written before those columns lacks them, so the reader selects
//! the columns the table has. `folder_paths` is Zed's `PathList`
//! serialized (`crates/util/src/path_list.rs`): the paths sorted and joined
//! by newlines, and `folder_paths_order` the original index of each, joined
//! by commas.
//!
//! The database is opened read-only, creating and writing no file beside it
//! (`ah_foreign_sqlite::ForeignOpenMode::NoSideFiles`).

use std::collections::HashSet;
use std::path::Path;

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension as _};

use super::render::ThreadRow;
use super::{ZedError, ZedThreadListing, decode_thread, render};
use crate::session_watchers::store_value_bounds::{
    CappedValueReader, MAX_RECORD_VALUE_BYTES, StoreValue, limit_value_length,
};

/// The optional columns, in the order [`row_select`] selects them.
const OPTIONAL_COLUMNS: [&str; 4] = [
    "parent_id",
    "folder_paths",
    "folder_paths_order",
    "created_at",
];

fn open(path: &Path) -> Result<Connection, ZedError> {
    let options = ah_foreign_sqlite::ForeignOpenOptions::new()
        .checking_tables(&["threads"])
        .without_side_files();
    let connection =
        ah_foreign_sqlite::open_foreign_sqlite(path, options).map_err(|source| ZedError::Open {
            path: path.to_path_buf(),
            source: Box::new(source),
        })?;
    // No value longer than a record is loaded: `data` is fetched through a
    // capped reader, and any other value that long fails the query (SEC-681).
    limit_value_length(&connection);
    Ok(connection)
}

fn query_error(path: &Path) -> impl Fn(rusqlite::Error) -> ZedError + '_ {
    move |source| ZedError::Query {
        path: path.to_path_buf(),
        source,
    }
}

/// The `SELECT` list of a thread row: the fixed columns, then each optional
/// one the table has, else `NULL`.
fn row_select(connection: &Connection, path: &Path) -> Result<String, ZedError> {
    let mut statement = connection
        .prepare("SELECT name FROM pragma_table_info('threads')")
        .map_err(query_error(path))?;
    let present: HashSet<String> = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(query_error(path))?
        .collect::<Result<_, _>>()
        .map_err(query_error(path))?;
    let optional: Vec<String> = OPTIONAL_COLUMNS
        .iter()
        .map(|column| {
            if present.contains(*column) {
                (*column).to_string()
            } else {
                format!("NULL AS {column}")
            }
        })
        .collect();
    // `data` is never selected: its `typeof()` is (answered from the record
    // header), and the value is fetched by `rowid` through a capped reader
    // ([`fetch_data`], SEC-681). `rowid` comes last, so that the other columns
    // keep their places.
    Ok(format!(
        "id, summary, updated_at, data_type, typeof(data), {}, rowid",
        optional.join(", ")
    ))
}

/// Text of a column that may hold text or a blob.
fn text(value: ValueRef<'_>) -> Option<String> {
    match value {
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => {
            Some(String::from_utf8_lossy(bytes).into_owned())
        }
        ValueRef::Integer(number) => Some(number.to_string()),
        _ => None,
    }
}

/// The folder paths in the order the user gave them, as Zed's
/// `PathList::deserialize` reads `folder_paths` and `folder_paths_order`.
fn folder_paths(paths: Option<&str>, order: Option<&str>) -> Vec<String> {
    let paths: Vec<String> = match paths {
        Some(paths) if !paths.is_empty() => paths.split('\n').map(str::to_string).collect(),
        _ => return Vec::new(),
    };
    let order: Vec<usize> = order
        .unwrap_or_default()
        .split(',')
        .filter_map(|index| index.trim().parse().ok())
        .collect();
    // Zed falls back to the sorted order when the two do not match.
    let mut sorted = paths.clone();
    sorted.sort();
    let mut indices: Vec<usize> = order.clone();
    indices.sort_unstable();
    if sorted != paths
        || order.len() != paths.len()
        || indices != (0..paths.len()).collect::<Vec<_>>()
    {
        return sorted;
    }
    let mut original = vec![String::new(); paths.len()];
    for (path, index) in paths.into_iter().zip(order) {
        original[index] = path;
    }
    original
}

/// One row: its facts, data type, and where its data is.
struct Row {
    facts: ThreadRow,
    data_type: String,
    /// `typeof(data)`.
    value_type: String,
    rowid: i64,
}

impl Row {
    /// The row's data, read through `values` (a reader of `threads.data`):
    /// empty when it is NULL or a number; [`ZedError::TooLarge`] when it is
    /// longer than a record, which is not read (SEC-681).
    fn fetch_data(
        &self,
        values: &mut CappedValueReader<'_>,
        path: &Path,
    ) -> Result<Vec<u8>, ZedError> {
        match values.read(self.rowid, &self.value_type).map_err(query_error(path))? {
            StoreValue::Missing => Ok(Vec::new()),
            StoreValue::Bytes(bytes) => Ok(bytes),
            StoreValue::OverCap(_) => Err(ZedError::TooLarge {
                id: self.facts.id.clone(),
                limit: values.cap(),
            }),
        }
    }
}

/// A reader of `threads.data`, capped at a record's length.
fn data_reader(connection: &Connection) -> CappedValueReader<'_> {
    CappedValueReader::new(connection, "threads", "data", MAX_RECORD_VALUE_BYTES)
}

fn read_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    let column =
        |index: usize| -> rusqlite::Result<Option<String>> { Ok(text(row.get_ref(index)?)) };
    Ok(Row {
        facts: ThreadRow {
            id: column(0)?.unwrap_or_default(),
            title: column(1)?,
            updated_at: column(2)?,
            parent_id: column(5)?.filter(|id| !id.is_empty()),
            folder_paths: folder_paths(column(6)?.as_deref(), column(7)?.as_deref()),
            created_at: column(8)?,
            store: "threads.db",
        },
        data_type: column(3)?.unwrap_or_default(),
        value_type: column(4)?.unwrap_or_default(),
        rowid: row.get(9)?,
    })
}

/// Every thread of the store, with its message count (each thread's data
/// is decoded to count them; one that does not decode counts one, so that
/// its reader reports why).
pub(super) fn list(path: &Path) -> Result<Vec<ZedThreadListing>, ZedError> {
    let connection = open(path)?;
    let select = row_select(&connection, path)?;
    let mut values = data_reader(&connection);
    let mut statement = connection
        .prepare(&format!("SELECT {select} FROM threads"))
        .map_err(query_error(path))?;
    let rows = statement.query_map([], read_row).map_err(query_error(path))?;
    let mut listings = Vec::new();
    for row in rows {
        let row = row.map_err(query_error(path))?;
        let decoded = row
            .fetch_data(&mut values, path)
            .and_then(|data| decode_thread(&row.facts.id, &row.data_type, &data));
        let (message_count, cwd) = match decoded {
            Ok(thread) => (
                render::message_count(&thread),
                render::thread_cwd(&row.facts, &thread),
            ),
            Err(_) => (1, row.facts.folder_paths.first().cloned()),
        };
        listings.push(ZedThreadListing {
            cwd,
            id: row.facts.id,
            message_count,
            updated_at: row.facts.updated_at,
        });
    }
    Ok(listings)
}

/// The thread ids of the store.
pub(super) fn ids(path: &Path) -> Result<HashSet<String>, ZedError> {
    let connection = open(path)?;
    let mut statement = connection.prepare("SELECT id FROM threads").map_err(query_error(path))?;
    let ids = statement
        .query_map([], |row| Ok(text(row.get_ref(0)?).unwrap_or_default()))
        .map_err(query_error(path))?
        .collect::<Result<_, _>>()
        .map_err(query_error(path))?;
    Ok(ids)
}

/// The thread `id`: its row facts and its JSON.
pub(super) fn read(path: &Path, id: &str) -> Result<(ThreadRow, serde_json::Value), ZedError> {
    let connection = open(path)?;
    let select = row_select(&connection, path)?;
    let row = connection
        .query_row(
            &format!("SELECT {select} FROM threads WHERE id = ?1"),
            [id],
            read_row,
        )
        .optional()
        .map_err(query_error(path))?
        .ok_or_else(|| ZedError::ThreadMissing {
            path: path.to_path_buf(),
            id: id.to_string(),
        })?;
    let data = row.fetch_data(&mut data_reader(&connection), path)?;
    let thread = decode_thread(&row.facts.id, &row.data_type, &data)?;
    Ok((row.facts, thread))
}

#[cfg(test)]
mod tests {
    use super::folder_paths;

    #[test]
    #[serial_test::parallel(env)]
    fn folder_paths_come_back_in_the_order_the_user_gave_them() {
        // `PathList::new(["/b", "/a"])` sorts to "/a\n/b" with order "1,0".
        assert_eq!(folder_paths(Some("/a\n/b"), Some("1,0")), ["/b", "/a"]);
        assert_eq!(folder_paths(Some("/a\n/b"), Some("0,1")), ["/a", "/b"]);
        // A mismatched order falls back to the sorted paths, as Zed does.
        assert_eq!(folder_paths(Some("/b\n/a"), Some("0")), ["/a", "/b"]);
        assert!(folder_paths(None, None).is_empty());
        assert!(folder_paths(Some(""), Some("")).is_empty());
    }
}
