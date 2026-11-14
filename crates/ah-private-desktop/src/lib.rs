// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Private headless desktops for code that captures screens, and for its
//! tests.
//!
//! Screen capture code must never reach the operator's own display, session
//! bus, accessibility bus or runtime directory while it is being measured or
//! tested. Three pieces make that checkable, shared by the SDS14 capture
//! benchmark (`ah-screen-capture-bench`) and the SDS15 capture building block
//! tests (`ah-screen-activity`):
//!
//! - [`isolation`]: re-execute the current program without the operator's
//!   desktop variables, with a fixture `HOME` and a private
//!   `XDG_RUNTIME_DIR`, so nothing it starts inherits them;
//! - [`session`] (Linux): a GuiAssert `headless` session (`linux-xvfb`: a
//!   private Xvfb, D-Bus and AT-SPI bus) that refuses to be used unless it
//!   reports isolated pixels, with fixture applications launched into it;
//! - [`fake_desktop`] (Linux): the test side, a fake operator desktop of
//!   listening sockets and sentinel directories, and a scan of the
//!   environment of every process a run starts, which fails if any of them
//!   carries the fake desktop;
//! - [`scene`] (Linux): the SDS15 fixture scene, GTK 4 windows of the kinds
//!   the capture tests need, in a private session;
//! - [`harness`] (Linux): a test's scene run in an isolated re-execution of
//!   the test binary, with the fake desktop and the scan applied from
//!   outside.
//!
//! Spec: `specs/Screen-Activity-Archive.md` § "Capture cost (SDS14)"
//! (Isolation) and § "Capture building blocks as implemented (SDS15)".

pub mod isolation;

#[cfg(target_os = "linux")]
pub mod fake_desktop;
#[cfg(target_os = "linux")]
pub mod harness;
#[cfg(target_os = "linux")]
pub mod scene;
#[cfg(target_os = "linux")]
pub mod session;
