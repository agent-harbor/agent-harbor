// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process containment traits and types for the anti-halting system.
//!
//! This crate provides platform-agnostic abstractions for containing and
//! managing groups of processes. It is designed to support the anti-halting
//! detection and termination system, which needs to reliably track and
//! terminate agent processes that become stuck or unresponsive.
//!
//! # Architecture
//!
//! The crate is organized into several modules:
//!
//! - [`tier`]: The [`ContainmentTier`] enum indicating the level of containment
//!   capability available on the current system.
//! - [`id`]: The [`ContainerId`] opaque identifier for process containers.
//! - [`error`]: Error types ([`ContainError`]) for containment operations.
//! - [`timeout`]: The [`Deadline`] type for timeout-bounded operations, and
//!   [`join_within`], the bounded thread join that keeps a teardown path from
//!   blocking forever in `pthread_join`.
//! - [`traits`]: The [`ProcessContainer`] and [`ContainedProcess`] traits
//!   defining the containment interface.
//! - [`bounded_output`]: [`bounded_output::output_within`], a time-limited
//!   [`std::process::Command::output`] for probes such as `<tool> --version`
//!   that kills the probe's whole process group when it does not answer.
//! - [`reap_on_drop`]: [`ReapOnDrop`], the child handle a long-lived process
//!   drops to let a helper go without leaving it a zombie once it exits.
//!
//! # Containment Tiers
//!
//! Different systems provide different levels of containment capability:
//!
//! - **Full Containment**: Atomic operations on all contained processes,
//!   no escape possible. Available with Linux cgroup v2 or unrestricted
//!   Windows Job Objects.
//!
//! - **Partial Containment**: Must enumerate PIDs for operations, possible
//!   race conditions with `fork()`. Available in nested containers or when
//!   some controllers are unavailable.
//!
//! - **Process Group Only**: Processes can escape via `setsid()`. Used as
//!   a fallback when cgroups/Job Objects are unavailable.
//!
//! # Platform Implementations
//!
//! This crate defines traits and types; the implementations live with the
//! platform primitive they wrap:
//!
//! - **Linux**: `linux::CgroupContainer`, in this crate (cgroup v2). The module
//!   is compiled only under `#[cfg(target_os = "linux")]`, so it is absent from
//!   this documentation unless you are reading a Linux build.
//! - **Windows**: `ah_sandbox_windows::job_object::JobObjectContainer`, in the
//!   `ah-sandbox-windows` crate, wraps Job Objects and implements
//!   [`ContainedProcess`]. No type implements [`ProcessContainer`] on Windows;
//!   only the Linux and macOS containers above do. Separately, the `windows`
//!   module *in this crate* provides Windows command containment —
//!   `windows::WindowsCommandJob` and `windows::WindowsAtomicCommand` — which
//!   deliberately implements neither trait: it is not a reusable container that
//!   processes are later added to, but a launcher that establishes ownership of
//!   one process tree before its root can execute, and reports retirement only
//!   against exact retained process objects. The module is compiled only under
//!   `#[cfg(windows)]`, so it is absent from this documentation unless you are
//!   reading a Windows build.
//! - **macOS**: `macos::ProcessTreeContainer`, in this crate. The module is
//!   compiled only under `#[cfg(target_os = "macos")]`, so it is absent from
//!   this documentation unless you are reading a macOS build.
//!
//! macOS has no cgroup equivalent, no `pidfd` and no Job Object, so there is no
//! containment *boundary* for the trait to describe. What there is, and what
//! the macOS implementation is built on, is the PPID link: it survives
//! `setsid()`, which is exactly the evasion that defeats `killpg`. The
//! container therefore spawns children into their own process group (free, and
//! it keeps a stray `kill(-pgid, …)` off the invoking shell) but **terminates
//! by walking PPID links**, deepest-first, with every process identified by PID
//! *and* start time so a recycled PID cannot receive a signal meant for its
//! predecessor. `ah_mux_ah::AhPane::kill` implements the same algorithm against
//! its own PTY-owning state.
//!
//! Consequently [`ContainmentTier::ProcessGroupOnly`], the tier macOS reports,
//! names the containment *primitive* the platform makes available — and bounds
//! its capabilities correctly: no atomic freeze, not escape-proof, requires PID
//! enumeration. It is not a description of the mechanism the macOS kill path
//! uses, which is strictly stronger than `killpg`. See the `macos` module for the full
//! tier-vocabulary argument, and `specs/Agent-Anti-Halting.md`,
//! "macOS: Process-Tree Snapshot Termination", for the normative description.
//!
//! # Dedicated Unix session launchers
//!
//! Four Unix-only modules supply the process-tree supervision shared by plugin
//! reapers, recorded commands and branch launchers, so none of them depends on
//! `ah-plugin-host` for it (`linux::process_tree` composes them for a branch
//! launcher):
//!
//! - `walk`: the pidfd-pinned `walk::Guard` every signal passes through
//!   (ancestry proven by parent links and start times, never the caller, its
//!   ancestors or the anchor) and the `walk::Walker` that lists, remembers,
//!   stops and kills an anchor's descendants. The `*_where` variants
//!   (`walk::Walker::remember_where`, `walk::Walker::kill_tree_where`,
//!   `walk::Guard::signal_members_where`) add a caller predicate on each
//!   `walk::Entry` — for example "`/proc/<pid>/ns/mnt` is this branch's mount
//!   namespace" — which only ever *narrows* the selection; it never replaces
//!   identity checks.
//! - `retirement`: `retirement::Subreaper` (scoped `PR_SET_CHILD_SUBREAPER`
//!   adoption of orphans, restored on drop; a no-op on macOS) and
//!   `retirement::Retirement`, a bounded TERM → optional CONT → KILL
//!   schedule (cut short by `retirement::Retirement::hurry`) whose
//!   `retirement::RetirementState::TimedOut` names the unconfirmed survivors
//!   instead of claiming success.
//! - `deferral`: termination signals held back while a launcher tears down —
//!   `deferral::DeferredSignals` (a mask, for a single-threaded launcher that
//!   consumes them synchronously, with a `pre_exec` hook restoring the
//!   inherited mask in children) and `deferral::TerminationDeferral` (a
//!   recording handler, for a multithreaded one). Both leave an already
//!   ignored signal ignored.
//! - `command_supervisor`: the private re-exec (`ARGUMENT`,
//!   `run_if_requested`, `executable`) that runs one command under a
//!   dedicated subreaper and retires its tree with a `Retirement`, when its
//!   parent asks through a `command_supervisor::StopChannel` (or, without
//!   one, signals it).
//!
//! A branch launcher (a dedicated, single-threaded process per session — these
//! are process-wide settings, never for a multi-session daemon) composes them:
//!
//! ```ignore
//! let signals = DeferredSignals::new()?;          // before threads/children
//! let _adoption = Subreaper::acquire()?;           // orphans re-parent to us
//! let me = std::process::id() as i32;
//! let mut guard = Guard::new(me, walk::start_time(me).unwrap()).unwrap();
//! let mut walker = Walker::with_capacity(64);
//! // spawn the session with `pre_exec(signals.child_restore_hook())` …
//! let in_branch = |entry: &Entry| mount_ns(entry.pid()) == Some(branch_ns); // fast, nonblocking
//! let mut retirement = Retirement::new(grace, kill_budget, /* resume */ true);
//! loop {
//!     reap_children_with_waitpid();                // the caller owns reaping
//!     match retirement.step(&mut walker, &mut guard, in_branch) {
//!         RetirementState::Pending => wait_until(retirement.next_deadline()),
//!         RetirementState::Complete => break,
//!         RetirementState::TimedOut(survivors) => { report(survivors); break }
//!     }
//! }
//! drop(signals);                                   // after resource teardown
//! ```
//!
//! Use one guard per stable predicate. A partial listing (`hidepid`, unreadable
//! state, a full member set) never yields `Complete`. Do not fall back to an
//! unfiltered child kill (`walk::Walker::kill_children`) for a
//! predicate-filtered selection: it cannot evaluate the predicate.
//!
//! # Usage
//!
//! ```
//! use ah_proc_contain::{ContainmentTier, ContainerId, Deadline};
//! use std::time::Duration;
//!
//! // Check containment capabilities
//! let tier = ContainmentTier::FullContainment;
//! if tier.supports_atomic_freeze() {
//!     println!("Atomic freeze is available");
//! }
//!
//! // Create a container identifier
//! let id = ContainerId::new("/sys/fs/cgroup/agent-harbor/session-42");
//! println!("Container: {id}");
//!
//! // Create a deadline for timeout-bounded operations
//! let deadline = Deadline::from_duration(Duration::from_secs(30));
//! while !deadline.is_expired() {
//!     // Perform work with timeout checking
//!     break;
//! }
//! ```
//!
//! # Safety
//!
//! This crate denies the use of `unwrap` and `expect` to ensure robust
//! error handling throughout the codebase.
//!
//! # Related Crates
//!
//! - `ah-proc-inspect`: Process inspection traits (M0 dependency)
//! - Future platform-specific implementation crates

// Deny unsafe unwrap/expect patterns for safety
#![deny(clippy::unwrap_used, clippy::expect_used)]

pub mod bounded_output;
mod command_rebuild;
pub mod contract;
pub mod error;
pub mod id;
pub mod identity;
pub mod launch_secrets;
pub mod reap_on_drop;
pub mod server_secrets;
pub mod tier;
pub mod timeout;
pub mod traits;

// Platform-specific implementations
#[cfg(target_os = "linux")]
pub mod linux;

#[cfg(target_os = "macos")]
pub mod macos;

// Private Job Object ownership for Windows command subprocesses. The module's
// own `//!` docs carry the rationale; an outer doc comment here would move
// intra-doc link resolution for them into this (crate) scope and break the
// module's references to its own re-exports.
#[cfg(windows)]
pub mod windows;

// Re-export Linux cgroup container for convenience
#[cfg(target_os = "linux")]
pub use linux::CgroupContainer;

// Re-export the macOS process-tree container for convenience
#[cfg(target_os = "macos")]
pub use macos::{ProcessTreeContainedProcess, ProcessTreeContainer};

// Re-export commonly used types for convenience
pub use error::ContainError;
pub use id::ContainerId;
pub use reap_on_drop::ReapOnDrop;
pub use tier::ContainmentTier;
pub use timeout::{Deadline, join_within};
pub use traits::{ContainedProcess, PauseMechanism, ProcessContainer};

#[cfg(test)]
mod tests {
    use super::*;

    /// Integration test verifying all public types are accessible and work together.
    #[test]
    fn test_public_api_integration() {
        // Test ContainmentTier
        let tier = ContainmentTier::FullContainment;
        assert!(tier.supports_atomic_freeze());
        assert!(tier.is_escape_proof());

        // Test ContainerId
        let id = ContainerId::new("test-container");
        assert_eq!(id.as_str(), "test-container");

        // Test Deadline
        let deadline = Deadline::from_duration(std::time::Duration::from_secs(1));
        assert!(!deadline.is_expired());

        // Test ContainError
        let error = ContainError::Timeout;
        assert!(error.is_retryable());
    }
}

// Pipes and received descriptors that are close-on-exec from creation (#666).
#[cfg(unix)]
mod cloexec;
#[cfg(unix)]
pub mod command_supervisor;
#[cfg(unix)]
pub mod deferral;
#[cfg(unix)]
pub mod fd_passing;
#[cfg(unix)]
pub mod private_socket;
#[cfg(unix)]
pub mod retirement;
#[cfg(unix)]
pub mod runner_env;
#[cfg(unix)]
pub mod session_join;
#[cfg(unix)]
pub mod stdin_handoff;
// The race of #666 (descriptors made while another thread spawns), for the
// tests of each place that makes one.
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod test_inheritance;
#[cfg(all(test, unix))]
mod test_log;
#[cfg(unix)]
pub mod tree_stops;
#[cfg(unix)]
pub mod walk;
// Termination signals a launcher passes on to the command it waits for.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod forward_signals;
