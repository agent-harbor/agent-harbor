// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The process's connection pool raises the open-file soft limit to the hard
//! limit when it is first built, and is sized from the raised limit
//! (agent-harbor #640). A process started with the default soft limit (1024
//! on Linux, 256 on macOS) would otherwise size its pool, and every
//! session's share, from a limit it could have raised itself.
//!
//! It is the only test in this binary, because the limit and the pool it
//! changes are the process's.

#![cfg(unix)]
// cspell:ignore rlim setrlimit

use ah_command_trace_server::ConnectionPool;
use ah_command_trace_server::connection_pool::open_file_limits;

/// The soft limit the test starts the pool from.
const LOWERED: u64 = 300;

#[test]
fn the_process_pool_raises_the_soft_open_file_limit_and_is_sized_from_it() {
    let start = open_file_limits().expect("read the open-file limit");
    assert!(
        start.hard > LOWERED,
        "the hard limit ({}) leaves nothing to raise to",
        start.hard
    );
    let lowered = libc::rlimit {
        rlim_cur: LOWERED as libc::rlim_t,
        rlim_max: if start.hard == u64::MAX {
            libc::RLIM_INFINITY
        } else {
            start.hard as libc::rlim_t
        },
    };
    // SAFETY: `setrlimit` reads the struct it is given and changes only this
    // process's limit; lowering the soft limit is always permitted.
    let result = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &lowered) };
    assert_eq!(
        result,
        0,
        "lower the soft limit: {}",
        std::io::Error::last_os_error()
    );

    let pool = ConnectionPool::process();

    let now = open_file_limits().expect("read the open-file limit again");
    #[cfg(target_os = "macos")]
    let expected = start.hard.min(10_240);
    #[cfg(not(target_os = "macos"))]
    let expected = start.hard.min(1 << 20);
    assert_eq!(
        now.after, expected,
        "the process pool did not raise the soft limit from {LOWERED} to the hard limit"
    );
    let from_raised = ConnectionPool::for_open_file_limit(now.after);
    assert_eq!(
        (pool.capacity(), pool.session_share()),
        (from_raised.capacity(), from_raised.session_share()),
        "the process pool was not sized from the raised limit"
    );
}
