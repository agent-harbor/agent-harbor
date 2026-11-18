// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The process-isolation tripwire between foreign databases and the history
//! key.
//!
//! `specs/Encrypted-Chat-History-Database.md` accepts the SDS2 engine downgrade
//! only if no foreign database is opened in a process that holds the unlocked
//! history key, so that a memory-corruption bug triggered by a malformed
//! browser or agent database cannot reach the key. The rule is a property of a
//! *process*, so it is enforced with two process-global flags:
//!
//! - [`declare_history_key_holder`] is called by every code path that brings
//!   the history key into memory to use it (`ah-local-db`'s SQLCipher keying
//!   helpers call it). From then on, [`crate::open_foreign_sqlite`] and
//!   [`crate::open_foreign_sqlite_read_write`] refuse.
//! - Every foreign open records that the process has parsed a foreign file.
//!   From then on, [`declare_history_key_holder`] refuses, because the earlier
//!   parse may already have corrupted the process.
//!
//! The flags never reset: a process that crossed either line stays on its
//! side. This is a tripwire, not the isolation itself. The isolation is an
//! architecture in which the key-holding process (the history store) and the
//! processes that read foreign files (the cookie importer, the session
//! watchers) are different processes; the tripwire turns a violation of that
//! architecture into an error instead of a silent exposure.
//!
//! Both flags use `SeqCst` and are stored before the other is loaded, so two
//! threads racing to cross opposite lines cannot both succeed: at least one of
//! them observes the other's store and fails.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::ForeignSqliteError;

static HISTORY_KEY_HOLDER: AtomicBool = AtomicBool::new(false);
static FOREIGN_DATABASE_OPENED: AtomicBool = AtomicBool::new(false);

/// A process that has opened a foreign database tried to declare itself the
/// holder of the history key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "refusing to hold the history key: this process has already opened a foreign SQLite database"
)]
pub struct ForeignDatabaseAlreadyOpened;

/// Declare that this process holds (or is about to hold) the unlocked history
/// key. Idempotent. Fails if the process has already opened a foreign
/// database; the declaration stays in force either way, so foreign opens are
/// refused from now on.
pub fn declare_history_key_holder() -> Result<(), ForeignDatabaseAlreadyOpened> {
    HISTORY_KEY_HOLDER.store(true, Ordering::SeqCst);
    if FOREIGN_DATABASE_OPENED.load(Ordering::SeqCst) {
        return Err(ForeignDatabaseAlreadyOpened);
    }
    Ok(())
}

/// Whether this process has declared itself the history-key holder.
pub fn is_history_key_holder() -> bool {
    HISTORY_KEY_HOLDER.load(Ordering::SeqCst)
}

/// Whether this process has opened (or tried to open) a foreign database.
pub fn has_opened_foreign_database() -> bool {
    FOREIGN_DATABASE_OPENED.load(Ordering::SeqCst)
}

/// Record a foreign open, or refuse it in a key-holding process.
pub(crate) fn enter_foreign_open(path: &Path) -> Result<(), ForeignSqliteError> {
    // A process that declared it must never parse a foreign file (the daemon,
    // [`require_isolation`]) refuses before the open counts as
    // one: such work belongs in its helper, and a caller that did not route it
    // there is a defect this turns into an error.
    if isolation_required() {
        return Err(ForeignSqliteError::IsolatedProcess {
            path: path.to_path_buf(),
        });
    }
    FOREIGN_DATABASE_OPENED.store(true, Ordering::SeqCst);
    if HISTORY_KEY_HOLDER.load(Ordering::SeqCst) {
        return Err(ForeignSqliteError::KeyHolderProcess {
            path: path.to_path_buf(),
        });
    }
    Ok(())
}

static ISOLATION_REQUIRED: AtomicBool = AtomicBool::new(false);

/// Declare that this process must never parse a foreign database itself (the
/// daemon, which will hold the history key). From then on every foreign open
/// refuses ([`crate::ForeignSqliteError::IsolatedProcess`]), and the
/// `ah-foreign-helper` crate sends such work to a helper process or fails it.
/// It never resets, like the other flags here.
pub fn require_isolation() {
    ISOLATION_REQUIRED.store(true, Ordering::SeqCst);
}

/// Whether this process declared [`require_isolation`].
pub fn isolation_required() -> bool {
    ISOLATION_REQUIRED.load(Ordering::SeqCst)
}
