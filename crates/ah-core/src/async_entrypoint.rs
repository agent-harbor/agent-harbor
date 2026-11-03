// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Running a process entrypoint on a stack whose size we choose.
//!
//! # Why this exists
//!
//! `#[tokio::main]` expands to `Runtime::block_on(main_future)` executed on the
//! process **main** thread. Every `poll` of that future — and of every future it
//! awaits, transitively — is a nested call frame on that one stack. For a small
//! CLI that is invisible. For Agent Harbor's server entrypoints it is not: the
//! daemon's `run_unified_server` awaits the composed
//! `ah_rest_server::Server::with_state` future, which itself awaits the whole
//! dependency graph, and a debug build materialises every one of those frames.
//!
//! A process main thread does not get to pick its stack. It is whatever the
//! platform decided:
//!
//! * macOS — 8 MiB, fixed at link time and not growable.
//! * Linux — `RLIMIT_STACK`, conventionally 8 MiB.
//! * Windows — the PE header reservation; `rustc` emits 8 MiB.
//!
//! Those defaults are all the *same order* as what these entrypoints actually
//! need, which is the dangerous case: the binary does not fail everywhere or
//! nowhere, it fails on whichever platform's frame layout crosses the line
//! first, with `fatal runtime error: stack overflow` and no backtrace.
//!
//! # Measurement
//!
//! The requirement was measured through the production path. Only
//! [`run_on_entrypoint_stack`] was instrumented, and only to take its
//! `stack_size` from an environment variable, so the probe sits in the *outer*
//! frame on the calling thread and contributes nothing to the chain being
//! measured. Keeping the probe out of the measured frames matters more than it
//! sounds — see the caution below. The daemon command the failing review test
//! spawns was then run once per size:
//!
//! ```text
//! ah --log-file <log> server start --no-access-point-loop
//!    --acp-uds <sock> --fleet-listen 127.0.0.1:0 --rest-port 0
//! ```
//!
//! with a fresh `AH_HOME`, PID file, control socket, socket directory and
//! database each time. The verdict is whether the daemon wrote its PID file
//! (ready) or exited. Windows x86_64, `rustc` 1.92.0 MSVC, `dev` profile,
//! 2026-09-20:
//!
//! | requested stack  | outcome                                              |
//! |------------------|------------------------------------------------------|
//! | ≤ 7168 KiB       | `has overflowed its stack`, exit 0xC00000FD          |
//! | 7680 KiB         | overflows on 3 of 3 runs                             |
//! | **7936 KiB**     | **ready, writes its PID file, still serving after 20 s** |
//! | 8064 … 16384 KiB | ready, still serving after 20 s                      |
//!
//! Daemon initialisation on this target therefore needs **~7.8 MiB** — just
//! *under* the 8 MiB the platform hands it, with roughly 3% to spare.
//!
//! Two properties of that table matter more than the number. The threshold is
//! **sharp**: 256 KiB separates "never survives" from "always survives", and
//! above it the process finishes initialising and serves indefinitely. And it
//! is **deterministic**: the three 7680 KiB failures each produced a daemon log
//! of the same length (18 664–18 666 bytes, the spread being only the run
//! directory's own path echoed in it) ending on the same
//! `ah-rest-server/src/auth.rs:158` line, and every passing size likewise
//! agreed. Unbounded recursion has neither property — it has no threshold to
//! find, is not cured by 256 KiB, and does not consume a fixed depth
//! independent of input. What is consumed is the *chain* of `poll` frames,
//! whose depth the call graph fixes at compile time. The entrypoint future
//! itself is only about 175,000 bytes, three orders below the total.
//!
//! This was reproduced twice, independently: once from an incremental build,
//! and once from a clean `CARGO_INCREMENTAL=0` build in an empty target
//! directory. Both put the threshold in the same 7680 → 7936 KiB window, which
//! is what rules out incremental codegen-unit partitioning as the explanation
//! for the numbers.
//!
//! A caution for anyone repeating this. A first attempt at this measurement
//! read ~8.25 MiB and concluded that the requirement *exceeded* the default.
//! It did not reproduce, and the sign was wrong. The likeliest explanation — a
//! hypothesis, not a measured fact — is that its instrumentation also bound
//! `size_of_val` of the entrypoint future, placing those ~175,000 bytes on the
//! very stack under test, which is about the size of the discrepancy. Keep the
//! probe in the outer frame.
//!
//! # Which platform actually tips over
//!
//! ~7.8 MiB against an 8 MiB default is not comfort; it is a ~3% margin, and it
//! describes **x86_64 Windows only**. Frame sizes follow the target's ABI,
//! calling convention and register allocation, so the same call graph does not
//! consume the same number of bytes on another architecture.
//!
//! The macOS CI lane is `aarch64-darwin`, and there the daemon did overflow. In
//! job 106081470443 the spawned review-recording daemon logged the M8b import
//! loop, the session-sharing loopback warning
//! (`ah-rest-server/src/server.rs:3121`), the auth-not-configured warning
//! (`ah-rest-server/src/auth.rs:158`) and `Runner started
//! tag=scheduled-tasks-runner` — all from inside `Server::with_state`, the same
//! region of initialisation the under-threshold x86_64 runs die in — and then:
//!
//! ```text
//! thread 'main' has overflowed its stack
//! fatal runtime error: stack overflow, aborting
//! ```
//!
//! An 8 MiB main thread was therefore *not* enough on aarch64 macOS. How much
//! would have been is **not known**: no aarch64 host was available, and a
//! measurement needs execution rather than a cross-compile, so no figure is
//! claimed for that target. The table above is the evidence for x86_64; the CI
//! crash is the evidence for aarch64. Together they give the shape of the
//! problem — the requirement sits within a few percent of the 8 MiB default,
//! close enough that per-target frame layout decides whether the daemon starts,
//! and on at least one supported target it decided against.
//!
//! # Why 16 MiB
//!
//! [`ENTRYPOINT_STACK_BYTES`] is 16 MiB — 2.1x the measured x86_64 requirement,
//! and, more to the point, far enough above it that the outcome stops depending
//! on which target is compiling. A constant chosen to clear 8 MiB by a hair
//! would re-acquire exactly the fragility described above, where a few percent
//! of frame growth or a change of architecture flips the result. The cost is
//! reserved address space, not committed memory: pages are faulted in only as
//! they are touched. 16 MiB is also what the in-tree precedent in
//! `ah-rest-server`'s mock server binary had already chosen for this bug class,
//! so no new number enters the tree.
//!
//! # Why not shrink the future instead
//!
//! `Box::pin`-ing the top-level arms moves the *state machine* to the heap but
//! not the `poll` frames, and in a `dev` build the boxed temporary is still
//! materialised on the stack before the move. Sizing the stack fixes the cause
//! for every arm at once and cannot regress silently.

use std::io;

/// Stack given to a process entrypoint driven by [`run_on_entrypoint_stack`].
///
/// See the module documentation for the measurement this is derived from, and
/// for why the margin over that measurement is deliberately wide rather than
/// tight: the measured figure is x86_64 Windows only, and the whole point of
/// the constant is that the entrypoint stops depending on per-target frame
/// layout. Do not lower it without repeating that measurement.
pub const ENTRYPOINT_STACK_BYTES: usize = 16 * 1024 * 1024;

/// Run `entrypoint` on a freshly spawned thread with [`ENTRYPOINT_STACK_BYTES`]
/// of stack, and return what it returned.
///
/// The calling thread blocks in `join` until `entrypoint` finishes, so this is
/// a drop-in replacement for calling `entrypoint()` directly: the process still
/// has exactly one thread of control at the entrypoint, and the calling thread
/// remains the process main thread for anything that observes it.
///
/// A panic inside `entrypoint` is re-raised on the calling thread with
/// [`std::panic::resume_unwind`], so the panic payload, the default panic hook
/// output and the resulting exit status are all what they would have been
/// without the extra thread.
///
/// `Err` is returned only when the thread could not be created at all.
pub fn run_on_entrypoint_stack<T, F>(thread_name: &str, entrypoint: F) -> io::Result<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let handle = std::thread::Builder::new()
        .name(thread_name.to_owned())
        .stack_size(ENTRYPOINT_STACK_BYTES)
        .spawn(entrypoint)?;
    match handle.join() {
        Ok(value) => Ok(value),
        Err(panic_payload) => std::panic::resume_unwind(panic_payload),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bytes of stack each [`consume_stack`] frame is forced to occupy.
    const PROBE_FRAME_BYTES: usize = 64 * 1024;
    /// Depth probed: 10 MiB of frames. This is deliberately chosen to be more
    /// than the 8 MiB every supported platform gives a thread by default, and
    /// comfortably less than [`ENTRYPOINT_STACK_BYTES`], so the test fails if
    /// and only if the helper stops applying an enlarged stack.
    const PROBE_DEPTH: usize = 10 * 1024 * 1024 / PROBE_FRAME_BYTES;

    /// Recurse `depth` frames, touching `PROBE_FRAME_BYTES` on each one.
    ///
    /// `black_box` on both the buffer and the result prevents the optimiser
    /// from eliding the array or turning the recursion into a loop, which would
    /// make the probe vacuous in a release build.
    #[inline(never)]
    fn consume_stack(depth: usize) -> u8 {
        let mut frame = [0u8; PROBE_FRAME_BYTES];
        frame[0] = depth as u8;
        frame[PROBE_FRAME_BYTES - 1] = depth as u8;
        let frame = std::hint::black_box(&mut frame);
        if depth == 0 {
            return std::hint::black_box(frame[0]);
        }
        frame[0] ^ consume_stack(depth - 1)
    }

    /// The probe must stay inside the configured stack while still exceeding
    /// the 8 MiB default. Checked at compile time, so shrinking
    /// [`ENTRYPOINT_STACK_BYTES`] to the 10 MiB probe or below fails the build
    /// rather than quietly turning the probe into a crash or a no-op.
    const _: () = {
        assert!(PROBE_DEPTH * PROBE_FRAME_BYTES > 8 * 1024 * 1024);
        assert!(PROBE_DEPTH * PROBE_FRAME_BYTES < ENTRYPOINT_STACK_BYTES);
    };

    /// The helper must actually hand the entrypoint more stack than the
    /// platform default, otherwise it is decoration and the daemon overflows
    /// again. Touching 10 MiB proves the enlargement is real.
    #[test]
    #[serial_test::parallel(env)]
    fn test_entrypoint_thread_has_more_stack_than_the_platform_default() {
        let touched =
            run_on_entrypoint_stack("entrypoint-stack-probe", || consume_stack(PROBE_DEPTH))
                .expect("spawn entrypoint thread");
        // The value is incidental; reaching this line without a stack overflow
        // is the assertion.
        let _ = std::hint::black_box(touched);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_value_is_returned_from_the_entrypoint_thread() {
        let value = run_on_entrypoint_stack("entrypoint-value-probe", || 7u32 * 6)
            .expect("spawn entrypoint thread");
        assert_eq!(value, 42);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn panics_propagate_to_the_caller() {
        let outcome = std::panic::catch_unwind(|| {
            run_on_entrypoint_stack("entrypoint-panic-probe", || {
                panic!("entrypoint blew up");
            })
        });
        let payload = outcome.expect_err("panic must propagate through join");
        let message = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or_default();
        assert_eq!(message, "entrypoint blew up");
    }
}
