// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **queue-location marker**: how a reader that finds no daemon tells a
//! hub whose agent-notification queue is in PostgreSQL from a host whose queue
//! is in the daemon's SQLite file (`specs/Agent-Notification-Channel.md` § "The
//! daemon is the single writer", "The queue-location marker"; FHA-M4).
//!
//! ## Why a file
//!
//! On a SQLite host a reader that finds no daemon answering falls back to the
//! file, which holds the queue. On a hub whose queue is in PostgreSQL the file
//! holds none of it, so a reader that fell back would drain an empty queue and
//! report a quiet session. When no daemon answers, nothing else is left to tell
//! the reader which case it is in. The marker outlives the daemon, which is when
//! readers need it, and it reaches readers the daemon did not launch (a hook, a
//! hand-run `ah agent monitor`).
//!
//! It is a hint derived from the daemon's configuration and rewritten at every
//! start, not hub state: it holds nothing another replica would need, so it
//! does not touch FHA-AREQ3 (the hub holds no state outside its database), and
//! it is one of the writes FHA-M4's read-only state directory check allows.
//!
//! ## Where
//!
//! `queue-location`, in the directory of the daemon database path. Readers
//! resolve that path exactly as the daemon resolves it (its overrides
//! included, never a hard-coded default): every function here takes the
//! database path the caller resolved, and derives the marker from it.
//!
//! ## What a reader concludes
//!
//! Only a clean "no such file" means the SQLite fallback
//! ([`QueueLocation::DaemonFile`]). A marker that says `postgresql` means the
//! queue is in PostgreSQL ([`QueueLocation::Postgres`]). Anything else (a
//! permission error, a marker that does not parse, a directory a sandboxed
//! reader cannot see) is a [`MarkerUnreadable`] error, and the reader fails
//! closed: no fallback, retry, and say why once. Failing closed costs a SQLite
//! host nothing: a reader that cannot see the directory could not open the
//! database there either.

use std::io::Write;
use std::path::{Path, PathBuf};

/// The marker's file name, in the directory of the daemon database path.
pub const QUEUE_LOCATION_FILE: &str = "queue-location";

/// The first word of the marker of a hub whose queue is in PostgreSQL.
const POSTGRESQL: &str = "postgresql";

/// Where a host's agent-notification queue is, as its marker says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueLocation {
    /// No marker: the queue is in the daemon's SQLite file, and a reader that
    /// finds no daemon may read the file.
    DaemonFile,
    /// The queue is in the hub's PostgreSQL: a reader that finds no daemon
    /// retries, and never reads the file.
    Postgres {
        /// The hub's deployment id, as its daemon recorded it, for the
        /// reader's message.
        deployment_id: String,
    },
}

/// The marker exists but cannot be read or understood. The reader must not
/// fall back to the file.
#[derive(Debug, thiserror::Error)]
#[error(
    "the queue-location marker {path} cannot be used ({reason}); not falling back to the daemon database"
)]
pub struct MarkerUnreadable {
    /// The marker's path.
    pub path: PathBuf,
    /// Why.
    pub reason: String,
}

/// The marker's path for the daemon database at `database`.
#[must_use]
pub fn marker_path(database: &Path) -> PathBuf {
    database.with_file_name(QUEUE_LOCATION_FILE)
}

/// Where the queue of the daemon whose database is `database` is, by its
/// marker (module docs, "What a reader concludes").
///
/// # Errors
///
/// [`MarkerUnreadable`] for any outcome but a clean "no such file" or a marker
/// that says `postgresql`.
pub fn read(database: &Path) -> Result<QueueLocation, MarkerUnreadable> {
    let path = marker_path(database);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(QueueLocation::DaemonFile);
        }
        Err(error) => {
            return Err(MarkerUnreadable {
                path,
                reason: error.to_string(),
            });
        }
    };
    let mut words = text.split_whitespace();
    match (words.next(), words.next(), words.next()) {
        (Some(POSTGRESQL), Some(deployment_id), None) => Ok(QueueLocation::Postgres {
            deployment_id: deployment_id.to_string(),
        }),
        _ => Err(MarkerUnreadable {
            path,
            reason: format!("it does not read `{POSTGRESQL} <deployment id>`: {text:?}"),
        }),
    }
}

/// Record, beside the daemon database at `database`, that this daemon's queue
/// is in PostgreSQL for the deployment `deployment_id`. Written atomically: a
/// temporary file in the same directory, renamed over the marker, so a reader
/// never sees a partial marker (<https://pubs.opengroup.org/onlinepubs/9799919799/functions/rename.html>).
///
/// # Errors
///
/// The I/O error of the write or the rename; `deployment_id` must be one word.
pub fn write_postgres(database: &Path, deployment_id: &str) -> std::io::Result<()> {
    if deployment_id.is_empty() || deployment_id.split_whitespace().count() != 1 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("a deployment id is one word, not {deployment_id:?}"),
        ));
    }
    let path = marker_path(database);
    // In the marker's own directory, so the rename never crosses a file
    // system; named by this process, so two starts racing on one directory
    // do not write one temporary file.
    let temporary =
        path.with_file_name(format!("{QUEUE_LOCATION_FILE}.{}.tmp", std::process::id()));
    let written = (|| {
        let mut file = std::fs::File::create(&temporary)?;
        writeln!(file, "{POSTGRESQL} {deployment_id}")?;
        file.sync_all()?;
        std::fs::rename(&temporary, &path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

/// Remove the marker beside the daemon database at `database`, if there is
/// one: this daemon's queue is in its SQLite file, and a marker left from an
/// earlier start on PostgreSQL would keep readers from it.
///
/// # Errors
///
/// Any I/O error but "no such file".
pub fn remove(database: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(marker_path(database)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn database(dir: &tempfile::TempDir) -> PathBuf {
        dir.path().join("daemon.sqlite")
    }

    #[test]
    fn no_marker_means_the_daemon_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            read(&database(&dir)).expect("read"),
            QueueLocation::DaemonFile
        );
    }

    #[test]
    fn a_written_marker_reads_back_and_a_removed_one_is_gone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = database(&dir);
        write_postgres(&db, "hub-1").expect("write");
        assert_eq!(
            read(&db).expect("read"),
            QueueLocation::Postgres {
                deployment_id: "hub-1".to_string()
            }
        );
        // Rewritten at the next start: one marker, the new id.
        write_postgres(&db, "hub-2").expect("rewrite");
        assert_eq!(
            read(&db).expect("read"),
            QueueLocation::Postgres {
                deployment_id: "hub-2".to_string()
            }
        );
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .expect("list")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(
            leftovers,
            vec![std::ffi::OsString::from(QUEUE_LOCATION_FILE)]
        );
        // A start on SQLite removes it, and removing nothing is not an error.
        remove(&db).expect("remove");
        assert_eq!(read(&db).expect("read"), QueueLocation::DaemonFile);
        remove(&db).expect("remove again");
    }

    #[test]
    fn the_marker_follows_the_database_path_given() {
        let dir = tempfile::tempdir().expect("tempdir");
        let elsewhere = dir.path().join("alt-root").join("db").join("daemon.sqlite");
        std::fs::create_dir_all(elsewhere.parent().expect("parent")).expect("mkdir");
        write_postgres(&elsewhere, "hub-1").expect("write");
        assert!(elsewhere.with_file_name(QUEUE_LOCATION_FILE).exists());
        assert_eq!(
            read(&database(&dir)).expect("read"),
            QueueLocation::DaemonFile
        );
    }

    #[test]
    fn an_unparsable_marker_fails_closed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = database(&dir);
        for text in [
            "",
            "sqlite\n",
            "postgresql\n",
            "postgresql a b\n",
            "garbage",
        ] {
            std::fs::write(marker_path(&db), text).expect("write");
            assert!(read(&db).is_err(), "{text:?} must not read as a location");
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_marker_directory_fails_closed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let hidden = dir.path().join("hidden");
        std::fs::create_dir(&hidden).expect("mkdir");
        let db = hidden.join("daemon.sqlite");
        write_postgres(&db, "hub-1").expect("write");
        std::fs::set_permissions(&hidden, std::fs::Permissions::from_mode(0o000)).expect("chmod");
        // A process that can still list a mode-000 directory (root) reads
        // through permissions; the case is meaningful only for one that cannot.
        let bypasses_permissions = std::fs::read_dir(&hidden).is_ok();
        let outcome = read(&db);
        std::fs::set_permissions(&hidden, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        if !bypasses_permissions {
            assert!(
                outcome.is_err(),
                "a marker the reader cannot reach is not 'no marker'"
            );
        }
    }

    #[test]
    fn a_deployment_id_is_one_word() {
        let dir = tempfile::tempdir().expect("tempdir");
        for id in ["", "two words"] {
            assert!(write_postgres(&database(&dir), id).is_err(), "{id:?}");
        }
    }
}
