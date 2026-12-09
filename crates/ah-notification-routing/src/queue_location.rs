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
//! Only "no such file" in a state directory the reader can see means the
//! SQLite fallback ([`QueueLocation::DaemonFile`]). A marker that says
//! `postgresql` means the queue is in PostgreSQL ([`QueueLocation::Postgres`]).
//! Anything else (a permission error, a marker that does not parse, a state
//! directory that is not there, as in a sandbox that does not bind it) is a
//! [`MarkerUnreadable`] error, and the reader fails closed: no fallback,
//! retry, and say why once. Failing closed costs a SQLite host nothing: a
//! reader that cannot see the directory could not open the database there
//! either.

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

/// Whether `database` itself holds its daemon's queue, so a reader may open
/// it: only when [`read`] finds cleanly no marker. A marker that says
/// PostgreSQL, and one that cannot be read (said at warn), mean the daemon's
/// route, never the file (fail closed).
pub fn holds_the_queue(database: &Path) -> bool {
    match read(database) {
        Ok(QueueLocation::DaemonFile) => true,
        Ok(QueueLocation::Postgres { .. }) => false,
        Err(unreadable) => {
            tracing::warn!(
                component = "ah-notification-routing",
                operation = "queue_location",
                "{unreadable}"
            );
            false
        }
    }
}

/// Where the queue of the daemon whose database is `database` is, by its
/// marker (module docs, "What a reader concludes").
///
/// # Errors
///
/// [`MarkerUnreadable`] for any outcome but "no such file" in a state
/// directory that is there, or a marker that says `postgresql`.
pub fn read(database: &Path) -> Result<QueueLocation, MarkerUnreadable> {
    let path = marker_path(database);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // "No marker" only where the state directory itself is seen: a
            // directory that is not there (a sandbox that does not bind it)
            // says nothing about where the queue is.
            let directory = match path.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
                _ => PathBuf::from("."),
            };
            return match std::fs::metadata(&directory) {
                Ok(metadata) if metadata.is_dir() => Ok(QueueLocation::DaemonFile),
                Ok(_) => Err(MarkerUnreadable {
                    path,
                    reason: format!("{} is not a directory", directory.display()),
                }),
                Err(error) => Err(MarkerUnreadable {
                    path,
                    reason: format!(
                        "the state directory {} is not visible here: {error}",
                        directory.display()
                    ),
                }),
            };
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

/// Why a **writer** that finds no daemon must not create or write the daemon
/// database at `database`, or `None` when it may, as RA-M1b lets it
/// (`specs/Auto-Daemonization.md` § "Work that runs once per host"; FHA-M4).
/// `lookup` is the writer's environment.
///
/// - Its environment selects a PostgreSQL hub
///   (`ah_domain_types::hub_mode::selects_single_owner_postgres`, the
///   daemon's own predicate): never the file, whatever the directory holds.
/// - The state directory does not exist at all: a host that never ran a
///   daemon, whose first writer creates the directory and the file as before.
///   That is said once per process, at info, naming the path, so a writer
///   that resolved another state directory than its daemon's is visible.
/// - Otherwise as a reader concludes ([`read`]): a clean "no marker" is the
///   file; a marker that says PostgreSQL, or one that cannot be used (garbage,
///   a permission error), is never the file.
pub fn writer_hub_reason(
    database: &Path,
    lookup: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    if ah_domain_types::hub_mode::selects_single_owner_postgres(lookup) {
        return Some(format!(
            "this process's environment selects a PostgreSQL hub ({})",
            ah_domain_types::hub_mode::HUB_POSTGRES_URL_ENV
        ));
    }
    let directory = database
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if matches!(std::fs::symlink_metadata(directory), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    {
        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
            tracing::info!(
                component = "ah-notification-routing",
                operation = "queue_location",
                database = %database.display(),
                "no state directory and no sign of a PostgreSQL hub: a host that never ran a \
                 daemon; this writer creates the daemon database"
            );
        }
        return None;
    }
    match read(database) {
        Ok(QueueLocation::DaemonFile) => None,
        Ok(QueueLocation::Postgres { .. }) => {
            Some("this hub keeps its state in PostgreSQL, not in daemon.sqlite".to_string())
        }
        Err(unreadable) => Some(format!(
            "it cannot tell where this host keeps its state ({})",
            unreadable.reason
        )),
    }
}

/// Record, beside the daemon database at `database`, that this daemon's queue
/// is in PostgreSQL for the deployment `deployment_id`. Written atomically: a
/// temporary file in the same directory, renamed over the marker, so a reader
/// never sees a partial marker (<https://pubs.opengroup.org/onlinepubs/9799919799/functions/rename.html>).
/// The temporary file is this write's own, created exclusively (`O_CREAT |
/// O_EXCL`, so never a link followed or a file another writer made) with mode
/// 0600 on Unix, as `ah-vault` writes its files.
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
    let (temporary, mut file) = create_private_temporary(&path)?;
    let written = (|| {
        writeln!(file, "{POSTGRESQL} {deployment_id}")?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, &path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

/// A temporary sibling of `path` that only this write uses, in the marker's
/// own directory so the rename never crosses a file system: named by the
/// process, the time and a count, created exclusively with mode 0600 on Unix.
/// A name that exists already (left by a crash) is skipped for the next.
fn create_private_temporary(path: &Path) -> std::io::Result<(PathBuf, std::fs::File)> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let mut last_error = None;
    for _ in 0..16 {
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let temporary = path.with_file_name(format!(
            ".{QUEUE_LOCATION_FILE}.{}.{nanos}.{n}.tmp",
            std::process::id()
        ));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        match options.open(&temporary) {
            Ok(file) => return Ok((temporary, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                last_error = Some(error);
            }
            Err(error) => return Err(error),
        }
    }
    Err(last_error.unwrap_or_else(|| std::io::Error::other("no free temporary name")))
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

    /// A state directory that is not there (a sandbox that does not bind
    /// it) is not "no marker": the reader cannot tell where the queue is.
    /// Nor is a "directory" that is a file.
    #[test]
    fn a_state_directory_that_is_not_there_fails_closed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let unbound = dir.path().join("state").join("daemon.sqlite");
        let outcome = read(&unbound);
        assert!(
            outcome.is_err(),
            "an unseen state directory read as {outcome:?}"
        );
        let file = dir.path().join("a-file");
        std::fs::write(&file, "").expect("write");
        assert!(read(&file.join("daemon.sqlite")).is_err());
        // Seen, and empty: the daemon file.
        std::fs::create_dir(dir.path().join("state")).expect("mkdir");
        assert_eq!(read(&unbound).expect("read"), QueueLocation::DaemonFile);
    }

    /// The marker is written owner-only, through a temporary file of the
    /// write's own that is never a link followed.
    #[cfg(unix)]
    #[test]
    fn the_marker_is_written_owner_only_through_a_temporary_of_its_own() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let db = database(&dir);
        // A link where the old fixed temporary name was: never followed.
        let target = dir.path().join("elsewhere");
        let planted = marker_path(&db)
            .with_file_name(format!("{QUEUE_LOCATION_FILE}.{}.tmp", std::process::id()));
        std::os::unix::fs::symlink(&target, &planted).expect("symlink");
        write_postgres(&db, "hub-1").expect("write");
        assert!(!target.exists(), "the write followed a planted link");
        let mode = std::fs::metadata(marker_path(&db)).expect("stat").permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{mode:o}");
    }

    /// FHA-M4: what a writer with no daemon concludes (hub-ha's guards on the
    /// missing state directory).
    #[test]
    fn a_writer_creates_the_file_only_on_a_plain_host() {
        let plain = |_: &str| None;
        let hub = |name: &str| {
            (name == ah_domain_types::hub_mode::HUB_POSTGRES_URL_ENV)
                .then(|| "postgresql:///hub".to_string())
        };
        let dir = tempfile::tempdir().expect("tempdir");
        // No state directory, plain host: the file, as before.
        let fresh = dir.path().join("never-started").join("daemon.sqlite");
        assert_eq!(writer_hub_reason(&fresh, plain), None);
        // No state directory, the hub's selector set: never the file.
        assert!(writer_hub_reason(&fresh, hub).is_some_and(|why| why.contains("selects")));
        assert!(
            !fresh.parent().expect("parent").exists(),
            "nothing was created"
        );
        // An existing directory: no marker is the file; a hub's marker or a
        // garbage one is not.
        let db = database(&dir);
        assert_eq!(writer_hub_reason(&db, plain), None);
        assert!(
            writer_hub_reason(&db, hub).is_some(),
            "the selector wins over no marker"
        );
        write_postgres(&db, "hub-1").expect("write");
        assert!(writer_hub_reason(&db, plain).is_some_and(|why| why.contains("PostgreSQL")));
        std::fs::write(marker_path(&db), "garbage").expect("write");
        assert!(writer_hub_reason(&db, plain).is_some_and(|why| why.contains("cannot tell")));
        assert!(!db.exists(), "nothing was created");
    }

    #[test]
    fn a_deployment_id_is_one_word() {
        let dir = tempfile::tempdir().expect("tempdir");
        for id in ["", "two words"] {
            assert!(write_postgres(&database(&dir), id).is_err(), "{id:?}");
        }
    }
}
