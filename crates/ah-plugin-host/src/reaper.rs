// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The reaper entry point every owner executable must install.
//!
//! On Linux and macOS each child generation is supervised by its own small
//! *reaper* process (the child's parent, the owner-death watchdog and the only
//! process that signals the tree; see [`process`](crate::process)). The reaper
//! is **not** a fork of the owner: a fork that never executes keeps a private,
//! copy-on-write image of the owner — every page the owner writes afterwards
//! is duplicated into it, so a daemon would pay up to its own resident size
//! once per live plugin generation, and the reaper would share the owner's
//! out-of-memory score. Instead the owner starts a fresh program with
//! `posix_spawn` (no Rust code runs between the fork and the `exec`), and that
//! program becomes the reaper: its memory is what loading that program costs
//! (a few hundred KiB for a small executable; about 14.5 MiB private for a
//! debug build of the large `ah` binary, mostly relocated read-only pages),
//! independent of the owner's heap.
//!
//! # The contract
//!
//! The program the reaper runs is, by default, **the owner's own executable**
//! ([`ReaperExecutable::CurrentExe`](crate::ReaperExecutable)) — so the `ah`
//! binary needs no second shipped artifact, installer entry or Nix output.
//! Every executable that embeds a [`PluginHost`](crate::PluginHost) on Linux
//! or macOS must therefore call [`main_if_requested`] **first thing in
//! `main`**, before it starts threads, parses arguments, reads configuration
//! or builds an async runtime:
//!
//! ```text
//! fn main() {
//!     ah_plugin_host::reaper::main_if_requested();
//!     // … the program's own work …
//! }
//! ```
//!
//! In an ordinary run the call only records that the hook is installed and
//! returns. When the process was started as a reaper (a reserved `argv[1]`,
//! [`REAPER_ARGUMENT`]) it never returns: it serves its generation and exits.
//!
//! A missing hook fails loudly, never silently: an owner whose executable
//! never called [`main_if_requested`] gets no child at all — the child halts
//! at its first launch with the persistent condition
//! [`PersistentReason::ContainmentUnavailable`](crate::PersistentReason) (and
//! a `warn` trace naming the missing hook). A reaper executable that does not
//! answer the reaper handshake (a program without the hook, or of another
//! protocol version), or cannot be executed at all (missing, not executable),
//! halts the child the same way. Passing conditions never halt it: running
//! out of descriptors, memory or processes while starting the reaper, or a
//! reaper killed (by the out-of-memory killer, say) before it answered, fail
//! that launch as an ordinary spawn failure, retried with backoff.
//!
//! On macOS the reaper runs the owner's executable *by path* (there is no
//! name for the running image), so this hook also records which file that
//! path named at start-up. An upgrade that replaces the binary under a
//! long-running owner is then recognised: a replacement that still answers as
//! a reaper is used, a path being rewritten or removed is retried, and a
//! replacement of another reaper protocol halts the child with a diagnostic
//! that the owner must be restarted.
//!
//! An owner that cannot add the hook to its own `main` — a test harness, whose
//! `main` belongs to `libtest` — names another executable that has it, with
//! [`ReaperExecutable::Path`](crate::ReaperExecutable); this crate's test
//! fixture binary is such an executable. That executable is trusted exactly as
//! the owner itself is (it runs with the owner's identity and environment).
//!
//! On Windows there is no reaper (a kill-on-close Job contains the tree);
//! [`main_if_requested`] only records the hook and returns.

use std::sync::atomic::{AtomicBool, Ordering};

/// The reserved `argv[1]` that starts an executable as a reaper. The version
/// suffix changes whenever the owner/reaper protocol does, so an executable
/// of another version never mistakes the request for its own.
pub const REAPER_ARGUMENT: &str = "--ah-plugin-host-reaper-v1";

/// Whether [`main_if_requested`] ran in this process.
static HOOK_INSTALLED: AtomicBool = AtomicBool::new(false);

/// Serve as a per-generation reaper if this process was started as one;
/// otherwise record that the hook is installed and return. Call it first
/// thing in `main` (see the [module docs](self)).
pub fn main_if_requested() {
    HOOK_INSTALLED.store(true, Ordering::Release);
    #[cfg(unix)]
    {
        let mut args = std::env::args_os();
        let _program = args.next();
        if args.next().is_some_and(|first| first == REAPER_ARGUMENT) {
            crate::process::serve_as_reaper();
        }
    }
    // macOS runs `CurrentExe` reapers by path: remember which file that path
    // named at start-up, so an upgrade that replaces it is recognised.
    #[cfg(target_os = "macos")]
    crate::process::record_owner_image();
}

/// Whether this process installed the hook (so its own executable can serve
/// as its reapers).
#[cfg(unix)]
pub(crate) fn hook_installed() -> bool {
    HOOK_INSTALLED.load(Ordering::Acquire)
}
