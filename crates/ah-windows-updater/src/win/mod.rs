// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Windows half: WinHTTP, Windows Installer, WinVerifyTrust, the
//! private directory, process detection, and starting `msiexec` and the
//! app. Type-checked on Linux with `--target x86_64-pc-windows-msvc` and
//! `aarch64-pc-windows-msvc`; exercised by `tests/windows-msi-update-e2e/`.

pub mod app;
pub mod files;
pub mod http;
pub mod launch;
pub mod log;
pub mod msi;
pub mod procs;
pub mod registry;
pub mod rm;
pub mod trust;
pub mod util;
