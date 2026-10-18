// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::macro_metavars_in_unsafe)]

extern crate libc;

#[doc(hidden)]
pub use paste::paste as __stackable_paste;

#[cfg(target_env = "gnu")]
pub mod ld_preload;

#[cfg(target_env = "gnu")]
pub use ld_preload::{HookGuard, disable_hooks, enable_hooks, hooks_allowed, with_reentrancy};

#[cfg(any(target_os = "macos", target_os = "ios"))]
pub mod dyld_insert_libraries;

#[cfg(any(target_os = "macos", target_os = "ios"))]
pub use dyld_insert_libraries::{
    HookGuard, disable_hooks, enable_hooks, hooks_allowed, with_reentrancy,
};

#[cfg(windows)]
pub mod detours_windows;

#[cfg(windows)]
pub use detours_windows::{HookGuard, disable_hooks, enable_hooks, hooks_allowed, with_reentrancy};

// Auto-propagation module for automatic shim injection into child processes
#[cfg(any(target_env = "gnu", any(target_os = "macos", target_os = "ios")))]
pub mod auto_propagation;
#[cfg(any(target_env = "gnu", any(target_os = "macos", target_os = "ios")))]
pub use auto_propagation::{disable_auto_propagation, enable_auto_propagation};
#[cfg(windows)]
pub mod auto_propagation_windows;
#[cfg(windows)]
pub use auto_propagation_windows::{
    disable_auto_propagation, enable_auto_propagation, libraries_to_inject,
};
#[cfg(not(any(target_env = "gnu", any(target_os = "macos", target_os = "ios"))))]
#[cfg(not(windows))]
pub fn enable_auto_propagation() {}
#[cfg(not(any(target_env = "gnu", any(target_os = "macos", target_os = "ios"))))]
#[cfg(not(windows))]
pub fn disable_auto_propagation() {}

// SIP binary rewriting module for macOS
// Rewrites paths like /bin/bash to sandbox-tools equivalents when available
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub mod sip_rewrite;

// `#!/usr/bin/env NAME` scripts run through their interpreter directly, so the
// propagated libraries reach it (macOS: `/usr/bin/env` cannot take them).
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub mod env_script_rewrite;

// Whether an exec target can run with the propagated libraries inserted
// (macOS: dyld kills a process whose inserted library it cannot load — an
// arm64e image the kernel runs with pointer authentication enabled, a Node.js
// single executable application). See `exec_image_compat`.
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub use exec_image_compat as image_compat;

// Subprocess spawning hooks for auto-propagation
// Enabled by default via the `propagation-hooks` feature. An optional
// `propagation-hooks-env-control` feature gates runtime environment variable
// checks for deployments that need to disable propagation dynamically.
#[cfg(feature = "propagation-hooks")]
#[cfg(any(target_env = "gnu", any(target_os = "macos", target_os = "ios")))]
mod propagation_hooks;
