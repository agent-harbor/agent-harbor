// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Each SQLite connection's page-cache readings, summed per pool
//! (`specs/State-Persistence.md` § Concurrency and Locking, "The page cache
//! is observed per pool").
//!
//! - [`ensure_registered`] registers the SQL function `ah_db_status` with
//!   `sqlite3_auto_extension`, once per process: every connection opened after
//!   it has the function. Every pool of the hub calls it before it opens
//!   ([`observed`]), and so does the backup connection.
//! - A pool made with [`observed`] runs `SELECT ah_db_status('<pool>',
//!   <lifetime ms>, <idle ms>)` when a connection is released to it, at most
//!   once a second per connection. The call names the connection's pool (the
//!   first call does), reads the connection's `SQLITE_DBSTATUS_CACHE_HIT`,
//!   `SQLITE_DBSTATUS_CACHE_MISS` and `SQLITE_DBSTATUS_CACHE_USED`, and adds
//!   their change since its last read to its pool's [`totals`]. The release
//!   never fails because of it: a failed call is counted in
//!   [`PoolTotals::status_errors`].
//! - When a named connection closes, SQLite drops the function, and its
//!   destructor counts the close by [`CloseReason`] and takes the
//!   connection's cache bytes out of its pool's total.
//!
//! The other forms: `ah_db_status()` reads the connection like the named form
//! and answers its pool's name (`NULL`, reading nothing, on a connection no
//! pool has named); `ah_db_status(op)` answers the connection's current
//! `sqlite3_db_status` value for `op` and changes nothing.

use std::ffi::{c_char, c_int, c_void};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Mutex, Once, PoisonError};
use std::time::{Duration, Instant};

use libsqlite3_sys as ffi;
use sqlx::pool::{PoolConnectionMetadata, PoolOptions};

/// The name of the SQL function.
pub const FUNCTION: &str = "ah_db_status";

/// A connection is read at most once per this interval.
pub const READ_INTERVAL: Duration = Duration::from_secs(1);

/// The pools whose connections are observed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Pool {
    /// The hub's `daemon.sqlite` pool, which writes.
    Main,
    /// `daemon.sqlite`'s read-only pool (`Database::read_pool`).
    Read,
    /// The watcher's own read-only connection (`Database::side_read_connection`).
    Side,
    /// Notification routing's pool (`NotificationStore`).
    Notification,
    /// Notification routing's pool of background polls.
    NotificationPoll,
    /// `history.sqlite`'s pool (`Fts5HistoryStore`).
    History,
    /// The connection a history backup reads through.
    Backup,
}

impl Pool {
    /// Every pool, in the order the metrics list them.
    pub const ALL: [Pool; 7] = [
        Pool::Main,
        Pool::Read,
        Pool::Side,
        Pool::Notification,
        Pool::NotificationPoll,
        Pool::History,
        Pool::Backup,
    ];

    /// The `pool` label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Pool::Main => "main",
            Pool::Read => "read",
            Pool::Side => "side",
            Pool::Notification => "notification",
            Pool::NotificationPoll => "notification_poll",
            Pool::History => "history",
            Pool::Backup => "backup",
        }
    }

    /// The pool a `pool` label names.
    pub fn from_name(name: &str) -> Option<Pool> {
        Pool::ALL.into_iter().find(|pool| pool.as_str() == name)
    }

    /// The pool's slow-acquire threshold. `sqlx` names no pool in its
    /// acquisition event, so each pool has its own threshold, and the
    /// threshold the event carries names the pool
    /// (`ah_logging::hub_perf::pool_of_acquire`): `read` 1 s, `main` 2 s
    /// (`sqlx`'s default), the others 2 s plus a millisecond each.
    pub const fn slow_acquire_threshold(self) -> Duration {
        Duration::from_millis(match self {
            Pool::Read => 1000,
            Pool::Main => 2000,
            Pool::Side => 2001,
            Pool::Notification => 2002,
            Pool::NotificationPoll => 2003,
            Pool::History => 2004,
            Pool::Backup => 2005,
        })
    }

    const fn index(self) -> usize {
        self as usize
    }
}

/// Why a connection of a pool was closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseReason {
    /// Unused for the pool's idle timeout.
    Idle,
    /// Older than the pool's maximum lifetime.
    Lifetime,
    /// Any other close, such as a connection that failed.
    Error,
}

impl CloseReason {
    /// Every reason, in the order the metrics list them.
    pub const ALL: [CloseReason; 3] =
        [CloseReason::Idle, CloseReason::Lifetime, CloseReason::Error];

    /// The `reason` label.
    pub const fn as_str(self) -> &'static str {
        match self {
            CloseReason::Idle => "idle",
            CloseReason::Lifetime => "lifetime",
            CloseReason::Error => "error",
        }
    }
}

/// A pool's totals, summed over its connections.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PoolTotals {
    /// Page-cache hits (`SQLITE_DBSTATUS_CACHE_HIT`).
    pub hits: u64,
    /// Page-cache misses (`SQLITE_DBSTATUS_CACHE_MISS`).
    pub misses: u64,
    /// Bytes the open connections' page caches use (`SQLITE_DBSTATUS_CACHE_USED`).
    pub used_bytes: i64,
    /// Status reads that failed.
    pub status_errors: u64,
    /// Connections closed after their idle timeout.
    pub closed_idle: u64,
    /// Connections closed for their maximum lifetime.
    pub closed_lifetime: u64,
    /// Connections closed for any other reason.
    pub closed_error: u64,
}

impl PoolTotals {
    /// The connections closed for `reason`.
    pub fn closed(&self, reason: CloseReason) -> u64 {
        match reason {
            CloseReason::Idle => self.closed_idle,
            CloseReason::Lifetime => self.closed_lifetime,
            CloseReason::Error => self.closed_error,
        }
    }
}

/// `pool`'s totals now.
pub fn totals(pool: Pool) -> PoolTotals {
    let cells = &CELLS[pool.index()];
    PoolTotals {
        hits: cells.hits.load(Ordering::Relaxed),
        misses: cells.misses.load(Ordering::Relaxed),
        used_bytes: cells.used_bytes.load(Ordering::Relaxed),
        status_errors: cells.status_errors.load(Ordering::Relaxed),
        closed_idle: cells.closed_idle.load(Ordering::Relaxed),
        closed_lifetime: cells.closed_lifetime.load(Ordering::Relaxed),
        closed_error: cells.closed_error.load(Ordering::Relaxed),
    }
}

struct Cells {
    hits: AtomicU64,
    misses: AtomicU64,
    used_bytes: AtomicI64,
    status_errors: AtomicU64,
    closed_idle: AtomicU64,
    closed_lifetime: AtomicU64,
    closed_error: AtomicU64,
    /// When each connection of the pool was last read ([`should_read`]).
    gates: Mutex<Vec<Gate>>,
}

impl Cells {
    const fn new() -> Self {
        Self {
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            used_bytes: AtomicI64::new(0),
            status_errors: AtomicU64::new(0),
            closed_idle: AtomicU64::new(0),
            closed_lifetime: AtomicU64::new(0),
            closed_error: AtomicU64::new(0),
            gates: Mutex::new(Vec::new()),
        }
    }

    fn closed(&self, reason: CloseReason) -> &AtomicU64 {
        match reason {
            CloseReason::Idle => &self.closed_idle,
            CloseReason::Lifetime => &self.closed_lifetime,
            CloseReason::Error => &self.closed_error,
        }
    }
}

#[allow(clippy::declare_interior_mutable_const)]
const NEW_CELLS: Cells = Cells::new();
static CELLS: [Cells; 7] = [NEW_CELLS; 7];

/// Count a failed status read of `pool`.
fn count_error(pool: Pool) {
    CELLS[pool.index()].status_errors.fetch_add(1, Ordering::Relaxed);
}

/// Register `ah_db_status` for every SQLite connection this process opens
/// from now on. Idempotent; a failed registration is logged once, and the
/// pools then count every read as a status error.
pub fn ensure_registered() {
    static REGISTERED: Once = Once::new();
    REGISTERED.call_once(|| {
        // SAFETY: `register_on_connection` has the signature SQLite calls an
        // automatic extension with, and lives for the whole process.
        let rc = unsafe { ffi::sqlite3_auto_extension(Some(register_on_connection)) };
        if rc != ffi::SQLITE_OK {
            tracing::warn!(
                rc,
                "registering {FUNCTION} failed: the page-cache metrics stay empty"
            );
        }
    });
}

/// `options` with `pool`'s slow-acquire threshold, and its connections read
/// when they are released (see the module documentation). Call it after the
/// pool's maximum lifetime and idle timeout are set: the close reasons are
/// told from them. Registers the function first ([`ensure_registered`]).
pub fn observed<DB>(options: PoolOptions<DB>, pool: Pool) -> PoolOptions<DB>
where
    DB: sqlx::Database,
    for<'c> &'c mut DB::Connection: sqlx::Executor<'c, Database = DB>,
{
    ensure_registered();
    let statement: std::sync::Arc<str> =
        naming_statement(pool, options.get_max_lifetime(), options.get_idle_timeout()).into();
    options.acquire_slow_threshold(pool.slow_acquire_threshold()).after_release(
        move |connection, metadata| {
            let statement = statement.clone();
            Box::pin(async move {
                read_on_release::<DB>(connection, pool, &statement, &metadata).await;
                Ok(true)
            })
        },
    )
}

/// [`observed`] for a pool notification routing names (`notification`,
/// `notification_poll`): its process-wide pool observer
/// (`ah_notification_routing::store::install_sqlite_pool_observer`). Another
/// name leaves `options` as they are.
pub fn observe_named_sqlite_pool(
    name: &'static str,
    options: sqlx::sqlite::SqlitePoolOptions,
) -> sqlx::sqlite::SqlitePoolOptions {
    match Pool::from_name(name) {
        Some(pool) => observed(options, pool),
        None => options,
    }
}

/// Name a connection that belongs to no pool (the backup's) as `pool`'s,
/// reading it once. A failure is counted, never returned.
pub async fn name_connection<'c, E>(connection: E, pool: Pool)
where
    E: sqlx::Executor<'c>,
{
    ensure_registered();
    let statement = naming_statement(pool, None, None);
    if let Err(error) = connection.execute(statement.as_str()).await {
        count_error(pool);
        tracing::debug!(pool = pool.as_str(), %error, "{FUNCTION} could not name a connection");
    }
}

/// The statement that names a connection as `pool`'s and reads it.
fn naming_statement(pool: Pool, lifetime: Option<Duration>, idle: Option<Duration>) -> String {
    let millis = |duration: Option<Duration>| {
        duration.map_or_else(
            || "NULL".to_string(),
            |duration| duration.as_millis().to_string(),
        )
    };
    format!(
        "SELECT {FUNCTION}('{}', {}, {})",
        pool.as_str(),
        millis(lifetime),
        millis(idle)
    )
}

async fn read_on_release<DB>(
    connection: &mut DB::Connection,
    pool: Pool,
    statement: &str,
    metadata: &PoolConnectionMetadata,
) where
    DB: sqlx::Database,
    for<'c> &'c mut DB::Connection: sqlx::Executor<'c, Database = DB>,
{
    if !should_read(pool, metadata.age, Instant::now()) {
        return;
    }
    if let Err(error) = sqlx::Executor::execute(&mut *connection, statement).await {
        count_error(pool);
        tracing::debug!(pool = pool.as_str(), %error, "{FUNCTION} failed on release");
    }
}

/// Two connections of a pool opened this close together share a gate. Each is
/// then read less often, never more than once a second.
const SAME_CONNECTION: Duration = Duration::from_millis(5);

/// A gate not passed for this long is dropped.
const GATE_FORGET: Duration = Duration::from_secs(3600);

struct Gate {
    opened: Instant,
    last: Instant,
}

/// Whether to read the connection of `pool` opened `age` ago, released at
/// `now`. A pool's after-release hook is not told which connection it holds,
/// only its age, so the connection is told apart by when it was opened.
fn should_read(pool: Pool, age: Duration, now: Instant) -> bool {
    let Some(opened) = now.checked_sub(age) else {
        return true;
    };
    let mut gates = CELLS[pool.index()].gates.lock().unwrap_or_else(PoisonError::into_inner);
    gates.retain(|gate| now.saturating_duration_since(gate.last) < GATE_FORGET);
    let same = |gate: &&mut Gate| {
        gate.opened.max(opened).saturating_duration_since(gate.opened.min(opened))
            <= SAME_CONNECTION
    };
    match gates.iter_mut().find(same) {
        Some(gate) if now.saturating_duration_since(gate.last) < READ_INTERVAL => false,
        Some(gate) => {
            gate.last = now;
            true
        }
        None => {
            gates.push(Gate { opened, last: now });
            true
        }
    }
}

/// The state of one connection, owned by its `ah_db_status` function.
struct ConnectionState {
    pool: Option<Pool>,
    opened: Instant,
    last_read: Instant,
    lifetime: Option<Duration>,
    idle: Option<Duration>,
    hits: u32,
    misses: u32,
    used: i64,
}

impl ConnectionState {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            pool: None,
            opened: now,
            last_read: now,
            lifetime: None,
            idle: None,
            hits: 0,
            misses: 0,
            used: 0,
        }
    }

    fn close_reason(&self, now: Instant) -> CloseReason {
        if self
            .lifetime
            .is_some_and(|lifetime| now.saturating_duration_since(self.opened) >= lifetime)
        {
            CloseReason::Lifetime
        } else if self
            .idle
            .is_some_and(|idle| now.saturating_duration_since(self.last_read) >= idle)
        {
            CloseReason::Idle
        } else {
            CloseReason::Error
        }
    }
}

const FUNCTION_C: &[u8] = b"ah_db_status\0";

/// SQLite's automatic-extension entry point: adds `ah_db_status` to `db`.
/// Never fails the open: a connection without the function opens, and its
/// pool counts its failed reads.
unsafe extern "C" fn register_on_connection(
    db: *mut ffi::sqlite3,
    _error: *mut *const c_char,
    _api: *const ffi::sqlite3_api_routines,
) -> c_int {
    let state = Box::into_raw(Box::new(Mutex::new(ConnectionState::new())));
    // SAFETY: `db` is the connection SQLite is opening. SQLite owns `state`
    // from here: it calls `destroy` with it when the connection closes, or at
    // once if the registration fails.
    unsafe {
        ffi::sqlite3_create_function_v2(
            db,
            FUNCTION_C.as_ptr().cast(),
            -1,
            ffi::SQLITE_UTF8 | ffi::SQLITE_DIRECTONLY,
            state.cast(),
            Some(call),
            None,
            None,
            Some(destroy),
        );
    }
    ffi::SQLITE_OK
}

/// The function's destructor: the connection closed.
unsafe extern "C" fn destroy(state: *mut c_void) {
    // SAFETY: `state` is the box `register_on_connection` gave SQLite, which
    // calls this once.
    let state = unsafe { Box::from_raw(state.cast::<Mutex<ConnectionState>>()) };
    let state = state.into_inner().unwrap_or_else(PoisonError::into_inner);
    if let Some(pool) = state.pool {
        let cells = &CELLS[pool.index()];
        cells.used_bytes.fetch_sub(state.used, Ordering::Relaxed);
        cells.closed(state.close_reason(Instant::now())).fetch_add(1, Ordering::Relaxed);
    }
}

unsafe extern "C" fn call(
    context: *mut ffi::sqlite3_context,
    argc: c_int,
    argv: *mut *mut ffi::sqlite3_value,
) {
    // SAFETY: the user data is the state `register_on_connection` registered,
    // alive until `destroy`; SQLite runs one call of a connection at a time.
    let state = unsafe { &*ffi::sqlite3_user_data(context).cast::<Mutex<ConnectionState>>() };
    let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
    // SAFETY: SQLite passes `argc` valid values in `argv`.
    let args = unsafe { std::slice::from_raw_parts(argv, usize::try_from(argc).unwrap_or(0)) };
    // SAFETY: `context` is the call's context, valid for this call.
    unsafe {
        match args {
            [] => match state.pool {
                Some(pool) => match read(context, &mut state, pool) {
                    Ok(()) => result_text(context, pool.as_str()),
                    Err(message) => result_error(context, message),
                },
                None => ffi::sqlite3_result_null(context),
            },
            [op] => match status(
                ffi::sqlite3_context_db_handle(context),
                ffi::sqlite3_value_int(*op),
            ) {
                Ok((current, _)) => ffi::sqlite3_result_int64(context, i64::from(current)),
                Err(message) => result_error(context, message),
            },
            [name, lifetime, idle] => match value_text(*name).and_then(Pool::from_name) {
                Some(pool) => {
                    if state.pool.is_none() {
                        state.pool = Some(pool);
                        state.lifetime = value_millis(*lifetime);
                        state.idle = value_millis(*idle);
                    }
                    let named = state.pool.unwrap_or(pool);
                    match read(context, &mut state, named) {
                        Ok(()) => result_text(context, named.as_str()),
                        Err(message) => result_error(context, message),
                    }
                }
                None => result_error(context, "ah_db_status: unknown pool name"),
            },
            _ => result_error(context, "ah_db_status takes 0, 1 or 3 arguments"),
        }
    }
}

/// Read the connection's cache counters and add their change to `pool`'s totals.
///
/// # Safety
/// `context` is a live call's context.
unsafe fn read(
    context: *mut ffi::sqlite3_context,
    state: &mut ConnectionState,
    pool: Pool,
) -> Result<(), &'static str> {
    // SAFETY: the caller's context is live; its handle is the connection's.
    let db = unsafe { ffi::sqlite3_context_db_handle(context) };
    // SAFETY: `db` is the open connection the call runs on.
    let (hits, misses, used) = unsafe {
        (
            status(db, ffi::SQLITE_DBSTATUS_CACHE_HIT)?.0,
            status(db, ffi::SQLITE_DBSTATUS_CACHE_MISS)?.0,
            status(db, ffi::SQLITE_DBSTATUS_CACHE_USED)?.0,
        )
    };
    // The counters are C `int`s that only grow; read as unsigned, a wrapped
    // counter still gives the right change.
    let (hits, misses) = (hits as u32, misses as u32);
    let cells = &CELLS[pool.index()];
    cells
        .hits
        .fetch_add(u64::from(hits.wrapping_sub(state.hits)), Ordering::Relaxed);
    cells.misses.fetch_add(
        u64::from(misses.wrapping_sub(state.misses)),
        Ordering::Relaxed,
    );
    cells.used_bytes.fetch_add(i64::from(used) - state.used, Ordering::Relaxed);
    state.hits = hits;
    state.misses = misses;
    state.used = i64::from(used);
    state.last_read = Instant::now();
    Ok(())
}

/// `sqlite3_db_status(db, op)`'s current and highest values, not reset.
///
/// # Safety
/// `db` is an open connection.
unsafe fn status(db: *mut ffi::sqlite3, op: c_int) -> Result<(c_int, c_int), &'static str> {
    let (mut current, mut highest) = (0, 0);
    // SAFETY: `db` is open, and both out-pointers are valid.
    let rc = unsafe { ffi::sqlite3_db_status(db, op, &mut current, &mut highest, 0) };
    if rc == ffi::SQLITE_OK {
        Ok((current, highest))
    } else {
        Err("ah_db_status: sqlite3_db_status failed")
    }
}

/// # Safety
/// `context` is a live call's context.
unsafe fn result_text(context: *mut ffi::sqlite3_context, text: &'static str) {
    let length = c_int::try_from(text.len()).unwrap_or(0);
    // SAFETY: `text` lives for the whole process, so SQLite may keep it
    // (`SQLITE_STATIC`, no destructor).
    unsafe { ffi::sqlite3_result_text(context, text.as_ptr().cast(), length, None) };
}

/// # Safety
/// `context` is a live call's context.
unsafe fn result_error(context: *mut ffi::sqlite3_context, message: &'static str) {
    let length = c_int::try_from(message.len()).unwrap_or(0);
    // SAFETY: SQLite copies the message.
    unsafe { ffi::sqlite3_result_error(context, message.as_ptr().cast(), length) };
}

/// # Safety
/// `value` is a live argument of the call.
unsafe fn value_text(value: *mut ffi::sqlite3_value) -> Option<&'static str> {
    // SAFETY: a live argument; the text is copied out before the call ends.
    unsafe {
        if ffi::sqlite3_value_type(value) != ffi::SQLITE_TEXT {
            return None;
        }
        let text = ffi::sqlite3_value_text(value);
        let length = usize::try_from(ffi::sqlite3_value_bytes(value)).ok()?;
        if text.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(text, length);
        let name = std::str::from_utf8(bytes).ok()?;
        Pool::ALL.into_iter().map(Pool::as_str).find(|known| *known == name)
    }
}

/// # Safety
/// `value` is a live argument of the call.
unsafe fn value_millis(value: *mut ffi::sqlite3_value) -> Option<Duration> {
    // SAFETY: a live argument.
    unsafe {
        if ffi::sqlite3_value_type(value) == ffi::SQLITE_NULL {
            return None;
        }
        u64::try_from(ffi::sqlite3_value_int64(value)).ok().map(Duration::from_millis)
    }
}

#[cfg(test)]
#[path = "db_status_tests.rs"]
mod tests;
