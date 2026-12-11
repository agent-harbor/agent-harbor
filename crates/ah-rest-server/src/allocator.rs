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

/// Give the memory the allocator holds free back to the system (glibc
/// `malloc_trim(0)`, <https://man7.org/linux/man-pages/man3/malloc_trim.3.html>):
/// after a large transient (a whole history decoded and replayed) its many
/// small blocks return to the arenas and stay resident otherwise (production
/// 0.6.18 HF-hydrate-bound). Blocking; a no-op where the C library is not
/// glibc. Returns whether memory was released.
pub fn trim_freed_memory() -> bool {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: `malloc_trim` takes no pointers and may be called at any time.
        unsafe { libc::malloc_trim(0) == 1 }
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    {
        false
    }
}

/// The process's resident memory in bytes, from `/proc/self/statm` (its
/// second field, in pages; <https://man7.org/linux/man-pages/man5/proc_pid_statm.5.html>),
/// or `None` where that file does not exist.
pub fn resident_bytes() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    #[cfg(unix)]
    let page = {
        // SAFETY: `sysconf` reads a constant of the system; no pointers.
        let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        u64::try_from(size).ok().filter(|size| *size > 0)?
    };
    #[cfg(not(unix))]
    let page = 4096;
    pages.checked_mul(page)
}

#[cfg(test)]
mod tests {
    /// How long one trim takes on a fragmented heap of ~2-3 GB of small
    /// blocks (HF-hydrate-bound's cooldown): a measurement, not an assertion.
    /// Run it by name with `--ignored`; it prints the time. Measured with the
    /// same glibc on gpu-server-002 (2026-12-02, M_ARENA_MAX=2, 20 M blocks of
    /// 48-207 B, ~2.81 GB): 675-726 ms with every other block freed (nothing
    /// released), 967 ms keeping 1 in 10 (nothing released), 1,263 ms keeping
    /// 1 in 100 (RSS 2.81 -> 0.94 GB), and 141-253 ms for a second trim with
    /// nothing left to release, all under the arena lock.
    #[test]
    #[ignore = "a measurement: allocates ~3 GB"]
    // A measurement's report on stderr (nextest captures it unless asked).
    #[allow(clippy::disallowed_methods)]
    fn measure_one_trim_on_a_fragmented_heap() {
        const BLOCKS: usize = 20_000_000;
        let mut blocks: Vec<Option<Box<[u8]>>> = (0..BLOCKS)
            .map(|n| Some(vec![1_u8; 48 + (n * 7_919) % 160].into_boxed_slice()))
            .collect();
        // Keep one block in a hundred alive, as a few long-lived values
        // between a freed history's events.
        for (n, block) in blocks.iter_mut().enumerate() {
            if n % 100 != 0 {
                *block = None;
            }
        }
        let started = std::time::Instant::now();
        let released = super::trim_freed_memory();
        eprintln!(
            "one trim over a fragmented heap took {:?} (released: {released})",
            started.elapsed()
        );
        drop(blocks);
    }

    #[test]
    fn the_arena_bound_is_accepted_on_glibc() {
        let set = super::bound_malloc_arenas();
        assert_eq!(set, cfg!(all(target_os = "linux", target_env = "gnu")));
    }
}
