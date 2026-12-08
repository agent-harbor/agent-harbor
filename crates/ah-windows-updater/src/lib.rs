// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Harbor's Windows updater: `ah-update-helper.exe` and the logic the
//! package guard (`ah_msi_guard.dll`, `msi-guard/`) shares with it.
//!
//! specs/Packaging.md, "Windows Updates" is the design. The installed app
//! checks `windows/latest/SHA256SUMS` on channel 3, offers a newer version,
//! and on the user's request downloads it, verifies it exactly as
//! `install/install.ps1` does (plus the package's UpgradeCode and
//! ProductVersion), waits until nothing runs from the installation
//! directory, runs `msiexec` in the installation's scope, and relaunches
//! the app. It never force-closes anything.
//!
//! Every decision lives in the platform-neutral modules below and is
//! unit-tested on every platform; `win` (Windows only) makes the system
//! calls.

pub mod acl;
pub mod cli;
pub mod constants;
pub mod decision;
pub mod disable;
pub mod feed;
pub mod guard;
pub mod msiexec;
pub mod paths;
pub mod result;
pub mod status;
pub mod sums;
pub mod verdict;
pub mod version;

#[cfg(windows)]
pub mod win;
