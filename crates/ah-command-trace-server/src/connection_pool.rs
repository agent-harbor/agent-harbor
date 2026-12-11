// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The connection slots every command-trace server in a process shares
//! (agent-harbor #640).
//!
//! One server serves one session's socket, and some processes host many
//! sessions' servers at once (the REST executor's per-session bridges, the
//! in-VM services). Each server caps its own connections (its session's
//! **share**), but descriptors are a property of the process: before this
//! pool, one session's 1024 connections were the whole default soft
//! `RLIMIT_NOFILE`, so a single session could leave the process unable to
//! `accept` anything, and every other session's exec-time veto failed closed
//! with it.
//!
//! So every server also draws each connection from one process-wide pool:
//!
//! - the pool's **capacity** is derived from the open-file limit: half of
//!   what is left after [`RESERVED_DESCRIPTORS`] for everything else the
//!   process opens (see [`ConnectionPool::for_open_file_limit`]);
//! - a session's **share** of it is a quarter of the capacity (and never more
//!   than [`ServerLimits::max_connections`](crate::ServerLimits)), so no one
//!   session can take more than a quarter of the pool, and a session at its
//!   share leaves the others three quarters;
//! - the process's soft `RLIMIT_NOFILE` is raised to its hard limit once,
//!   when the process pool is first needed ([`raise_open_file_limit`]), so
//!   the capacity is taken from the limit the process can actually reach.
//!
//! What a server does with a connection it cannot take is in the crate root
//! (`CommandTraceServer::run`): over its session's share, the session's own
//! request is answered "trace server busy". So a session at its share never
//! costs another session its exec checks: it leaves three quarters of the
//! pool. A **full** pool (four sessions at their shares, or connections a
//! finished session's processes still hold) is different: there an exec check
//! sent as a connection's first frame is still judged, but a handshake is
//! refused, and the shim's exec-time veto and the recorder's safety gate both
//! handshake before their check, so theirs fail closed "trace server busy".
//! Telling those one-shot connections from a thread's long-lived one at the
//! handshake needs a change on the client side.

// cspell:ignore rlim getrlimit setrlimit syslimits
use std::sync::{Arc, OnceLock};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tracing::info;

/// Descriptors the pool leaves for everything else the process opens: its
/// own files and databases, its other sockets, the pipes of the children it
/// starts, and the connections a server answers and closes while it is over
/// a limit (at most `MAX_REFUSALS_IN_FLIGHT` per session, for a couple of
/// seconds each).
pub const RESERVED_DESCRIPTORS: u64 = 256;

/// The smallest pool [`ConnectionPool::for_open_file_limit`] builds, however
/// low the limit: enough for a session's handshakes and exec checks.
pub const MIN_POOL_CONNECTIONS: usize = 16;

/// The largest pool [`ConnectionPool::for_open_file_limit`] builds, however
/// high the limit: 64 sessions at the default per-session share of
/// [`MAX_CONNECTIONS`](crate::MAX_CONNECTIONS). Every connection is a task and
/// socket buffers as well as a descriptor, so the pool stops growing with the
/// limit somewhere; this is far above what a host serves in practice.
pub const MAX_POOL_CONNECTIONS: usize = 64 * crate::MAX_CONNECTIONS;

/// The pool a process uses when the platform has no `RLIMIT_NOFILE` (Windows,
/// whose named-pipe handles are limited per process in the millions).
pub const POOL_CONNECTIONS_WITHOUT_AN_OPEN_FILE_LIMIT: usize = 16 * crate::MAX_CONNECTIONS;

/// A session's share is the capacity divided by this: at least this many
/// sessions must each hold their whole share before the pool is full.
pub const SESSION_SHARES_PER_POOL: usize = 4;

/// Connection slots shared by every [`CommandTraceServer`](crate::CommandTraceServer)
/// that holds it, and the most any one of them may take.
///
/// Every server uses [`ConnectionPool::process`] unless it is given another
/// with `CommandTraceServer::with_connection_pool` (tests do, so that two
/// servers in a test share a small pool of their own).
#[derive(Debug)]
pub struct ConnectionPool {
    capacity: usize,
    session_share: usize,
    slots: Arc<Semaphore>,
}

impl ConnectionPool {
    /// A pool of `capacity` connections of which one session may hold at
    /// most `session_share`. Both are at least one; the share is at most
    /// the capacity.
    pub fn new(capacity: usize, session_share: usize) -> Arc<Self> {
        let capacity = capacity.clamp(1, Semaphore::MAX_PERMITS);
        Arc::new(Self {
            capacity,
            session_share: session_share.clamp(1, capacity),
            slots: Arc::new(Semaphore::new(capacity)),
        })
    }

    /// The pool a process whose soft `RLIMIT_NOFILE` is `limit` uses: half of
    /// the descriptors left after [`RESERVED_DESCRIPTORS`], between
    /// [`MIN_POOL_CONNECTIONS`] and [`MAX_POOL_CONNECTIONS`], and a share of
    /// one [`SESSION_SHARES_PER_POOL`]th of that.
    ///
    /// Half, because a descriptor the pool hands out is one a connection may
    /// hold for as long as its thread lives, and the process needs the rest
    /// for work that cannot wait for one to close. At the default Linux soft
    /// limit of 1024 (a hard limit that could not be raised) that is 384
    /// connections and a share of 96; at a raised limit of 2^20 it is
    /// [`MAX_POOL_CONNECTIONS`], and the share is the per-session default of
    /// 1024.
    pub fn for_open_file_limit(limit: u64) -> Arc<Self> {
        let usable = limit.saturating_sub(RESERVED_DESCRIPTORS) / 2;
        let capacity = usize::try_from(usable)
            .unwrap_or(usize::MAX)
            .clamp(MIN_POOL_CONNECTIONS, MAX_POOL_CONNECTIONS);
        Self::new(capacity, capacity / SESSION_SHARES_PER_POOL)
    }

    /// The process's pool, built the first time any server in the process
    /// runs: the soft `RLIMIT_NOFILE` is raised to the hard limit first
    /// ([`raise_open_file_limit`]), and the pool is sized from the limit
    /// that results.
    pub fn process() -> Arc<Self> {
        static PROCESS: OnceLock<Arc<ConnectionPool>> = OnceLock::new();
        Arc::clone(PROCESS.get_or_init(|| {
            let pool = Self::for_this_process();
            info!(
                capacity = pool.capacity,
                session_share = pool.session_share,
                "Command trace connection pool for this process"
            );
            pool
        }))
    }

    #[cfg(unix)]
    fn for_this_process() -> Arc<Self> {
        match raise_open_file_limit() {
            Ok(limits) => {
                if limits.after > limits.before {
                    info!(
                        before = limits.before,
                        after = limits.after,
                        hard = limits.hard,
                        "Raised the open-file soft limit for command trace connections"
                    );
                }
                Self::for_open_file_limit(limits.after)
            }
            Err(e) => {
                // Not raised: size the pool from whatever limit is in force.
                tracing::warn!(error = %e, "Could not raise the open-file soft limit");
                Self::for_open_file_limit(
                    open_file_limits().map_or(RESERVED_DESCRIPTORS * 4, |limits| limits.after),
                )
            }
        }
    }

    #[cfg(not(unix))]
    fn for_this_process() -> Arc<Self> {
        Self::new(
            POOL_CONNECTIONS_WITHOUT_AN_OPEN_FILE_LIMIT,
            POOL_CONNECTIONS_WITHOUT_AN_OPEN_FILE_LIMIT / SESSION_SHARES_PER_POOL,
        )
    }

    /// The connections the pool holds across all sessions.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// The most connections one session may hold.
    pub fn session_share(&self) -> usize {
        self.session_share
    }

    /// The connections free right now.
    pub fn available(&self) -> usize {
        self.slots.available_permits()
    }

    /// Take a slot without waiting, or `None` when the pool is full. The slot
    /// is returned when the permit is dropped.
    pub(crate) fn try_acquire(&self) -> Option<OwnedSemaphorePermit> {
        Arc::clone(&self.slots).try_acquire_owned().ok()
    }
}

/// The process's soft open-file limit before and after
/// [`raise_open_file_limit`], and the hard limit it may not pass.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenFileLimits {
    /// The soft limit before the raise.
    pub before: u64,
    /// The soft limit in force afterwards; `before` when nothing was raised.
    pub after: u64,
    /// The hard limit (`u64::MAX` for unlimited).
    pub hard: u64,
}

/// The highest soft limit `setrlimit` accepts on macOS, `OPEN_MAX` in
/// `<sys/syslimits.h>`: above it the call fails even when the hard limit is
/// unlimited (`setrlimit(2)`,
/// <https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man2/setrlimit.2.html>).
/// The same ceiling `ah-cli`'s daemon raises its own limit to.
#[cfg(target_os = "macos")]
const SOFT_LIMIT_CEILING: u64 = 10_240;

/// Elsewhere the soft limit stops at 2^20 rather than at an unlimited hard
/// limit: the soft limit is inherited by every child the process starts, and
/// a child that closes descriptors up to it would loop for an unbounded
/// count. 2^20 is Linux's default `fs.nr_open`, which no `RLIMIT_NOFILE`
/// passes anyway.
#[cfg(all(unix, not(target_os = "macos")))]
const SOFT_LIMIT_CEILING: u64 = 1 << 20;

/// This process's open-file limits, unchanged (`before == after`).
#[cfg(unix)]
// `rlim_t` is `u64` where this crate is built, but not on every Unix.
#[allow(clippy::unnecessary_cast)]
pub fn open_file_limits() -> std::io::Result<OpenFileLimits> {
    let mut current = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `getrlimit` writes the limit into the struct it is given, which
    // is valid and exclusively borrowed.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut current) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let soft = current.rlim_cur as u64;
    Ok(OpenFileLimits {
        before: soft,
        after: soft,
        hard: if current.rlim_max == libc::RLIM_INFINITY {
            u64::MAX
        } else {
            current.rlim_max as u64
        },
    })
}

/// Raise this process's soft `RLIMIT_NOFILE` to its hard limit (at most
/// [`SOFT_LIMIT_CEILING`]), and return the limits before and after.
///
/// A soft limit already at the target is left alone. The new soft limit is
/// inherited by the children the process starts afterwards, as the hard
/// limit already is; a child that wants the old one sets it itself.
#[cfg(unix)]
// `rlim_t` is `u64` where this crate is built, but not on every Unix.
#[allow(clippy::unnecessary_cast)]
pub fn raise_open_file_limit() -> std::io::Result<OpenFileLimits> {
    let current = open_file_limits()?;
    let target = current.hard.min(SOFT_LIMIT_CEILING);
    if current.before >= target {
        return Ok(current);
    }
    let raised = libc::rlimit {
        rlim_cur: target as libc::rlim_t,
        rlim_max: if current.hard == u64::MAX {
            libc::RLIM_INFINITY
        } else {
            current.hard as libc::rlim_t
        },
    };
    // SAFETY: `setrlimit` reads the struct it is given, which is valid, and
    // changes only this process's `RLIMIT_NOFILE`; the soft limit it asks for
    // is at most the hard limit, which an unprivileged process may set.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raised) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(OpenFileLimits {
        after: target,
        ..current
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The capacity is half of what the reserve leaves, within its bounds,
    /// and a session's share is a quarter of it.
    #[test]
    fn the_pool_is_sized_from_the_open_file_limit() {
        let default_linux = ConnectionPool::for_open_file_limit(1024);
        assert_eq!(default_linux.capacity(), 384);
        assert_eq!(default_linux.session_share(), 96);

        let raised = ConnectionPool::for_open_file_limit(1 << 20);
        assert_eq!(raised.capacity(), MAX_POOL_CONNECTIONS);
        assert_eq!(raised.session_share(), MAX_POOL_CONNECTIONS / 4);

        let tiny = ConnectionPool::for_open_file_limit(100);
        assert_eq!(tiny.capacity(), MIN_POOL_CONNECTIONS);
        assert_eq!(tiny.session_share(), MIN_POOL_CONNECTIONS / 4);

        let unlimited = ConnectionPool::for_open_file_limit(u64::MAX);
        assert_eq!(unlimited.capacity(), MAX_POOL_CONNECTIONS);
    }

    /// A slot is held by its permit and comes back when the permit goes; a
    /// share is never zero nor more than the pool.
    #[test]
    fn slots_come_back_and_shares_stay_within_the_pool() {
        let pool = ConnectionPool::new(2, 5);
        assert_eq!(pool.session_share(), 2);
        let first = pool.try_acquire().expect("a first slot");
        let second = pool.try_acquire().expect("a second slot");
        assert!(
            pool.try_acquire().is_none(),
            "a full pool handed out a slot"
        );
        drop(first);
        assert_eq!(pool.available(), 1);
        drop(second);
        assert_eq!(ConnectionPool::new(0, 0).session_share(), 1);
    }
}
