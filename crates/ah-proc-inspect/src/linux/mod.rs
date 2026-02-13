// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linux-specific process inspection via the `/proc` filesystem.
//!
//! This module provides a Linux implementation of the [`ProcessInspector`] trait
//! using the procfs pseudo-filesystem. The procfs filesystem exposes kernel data
//! structures as files that can be read to obtain process information.
//!
//! # Architecture
//!
//! The module is organized into submodules for parsing different procfs files:
//!
//! - [`procfs::stat`] — Parses `/proc/[pid]/stat` for process state, CPU, memory
//! - [`procfs::syscall`] — Parses `/proc/[pid]/syscall` for current syscall info
//! - [`procfs::wchan`] — Reads `/proc/[pid]/wchan` for kernel wait channel
//! - [`procfs::fdinfo`] — Parses `/proc/[pid]/fdinfo/*` for file descriptor details
//! - [`procfs::task`] — Enumerates threads via `/proc/[pid]/task/`
//!
//! # References
//!
//! - Linux kernel documentation: <https://www.kernel.org/doc/html/latest/filesystems/proc.html>
//! - proc(5) man page: <https://man7.org/linux/man-pages/man5/proc.5.html>
//!
//! [`ProcessInspector`]: crate::ProcessInspector

mod inspector;
pub mod procfs;

pub use inspector::LinuxProcessInspector;

#[cfg(test)]
#[cfg(target_os = "linux")]
mod tests;
