// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unified AgentHarborFS FSKit Library
//!
//! This crate combines all FSKit-related crates into a single static library
//! to avoid duplicate symbol issues when linking with Swift Package Manager.
//!
//! ## Background
//!
//! Rust staticlib files bundle their own copy of the std library, leading to
//! symbol conflicts when linking multiple staticlibs together. The recommended
//! approach is to combine all Rust code into one staticlib.
//!
//! See:
//! - https://mozilla.github.io/application-services/book/design/swift-package-manager.html
//! - https://users.rust-lang.org/t/dark-hole-of-linking-duplicate-symbols/43434
//! - https://github.com/rust-lang/rust/issues/33221
//!
//! ## How It Works
//!
//! This crate doesn't re-export APIs. Instead, it simply declares dependencies
//! on all the component crates. When compiled as a staticlib, Rust will bundle
//! all the code together with a single copy of the std library, eliminating
//! duplicate symbol errors.

// Ensure all dependencies are compiled into this staticlib
// The actual FFI functions are exported via #[no_mangle] in the component crates
extern crate agentharborfs_ffi;
extern crate agentharborfs_fskit_bridge;
extern crate agentharborfs_fskit_sys;
