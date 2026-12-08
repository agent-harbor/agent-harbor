// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The heap bound of the server and of every long-lived `ah` process
//! (`specs/Fleet-Session-Archive.md` §4, "Memory while indexing (FSA13)";
//! `specs/Process-Memory-Bounds.md` PMB-AREQ5, the agent wrappers).
//!
//! glibc's `malloc` gives each thread that contends for the heap its own
//! arena, up to eight per core (`M_ARENA_MAX`,
//! <https://man7.org/linux/man-pages/man3/mallopt.3.html>), and an arena keeps
//! the memory its blocks are freed to. The server indexes a session on the
//! blocking pool, a different thread each time, with transient buffers of up
//! to tens of MB (a 16 MiB entry rendered, sealed and parsed), so every
//! blocking thread grew an arena of its own and kept it: measured on FSA13's
//! throwaway store, about 20 arenas held some 650 MiB of the server's
//! 860 MiB while it indexed its backlog, and 465 MiB with two arenas over the
//! same work. An `ah claude` wrapper had the same pattern: 62 arena heaps of
//! 64 MiB over 56 threads, 5.49 GB resident after 15 hours (bare-001,
//! 2026-11-29).
//!
//! `mallopt` changes only the calling process, so the bound does not reach a
//! program the process executes (an agent): that would take
//! `MALLOC_ARENA_MAX` in its environment, which nothing here sets.

/// The arenas the `malloc` of the server and of a long-lived `ah` process
/// may use.
pub const SERVER_MALLOC_ARENAS: i32 = 2;

/// Bound glibc's `malloc` to [`SERVER_MALLOC_ARENAS`] arenas. Call it first
/// in the process, before its threads start; a no-op where the C
/// library is not glibc. Returns whether the bound was set.
pub fn bound_malloc_arenas() -> bool {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: `mallopt` only sets a parameter of the allocator; it is
        // safe to call at any time, and returns 0 when it refuses the value.
        unsafe { libc::mallopt(libc::M_ARENA_MAX, SERVER_MALLOC_ARENAS) == 1 }
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_arena_bound_is_accepted_on_glibc() {
        let set = super::bound_malloc_arenas();
        assert_eq!(set, cfg!(all(target_os = "linux", target_env = "gnu")));
    }
}
