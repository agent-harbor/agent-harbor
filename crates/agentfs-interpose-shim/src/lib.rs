#![cfg_attr(
    not(any(target_os = "macos", target_os = "linux", target_os = "windows")),
    allow(dead_code)
)]
// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub mod unix;

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use unix::*;

#[cfg(target_os = "windows")]
pub mod windows;

#[cfg(target_os = "windows")]
pub use windows::init;

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
mod non_macos;

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
pub use non_macos::*;
