// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The prepared surface of an approval request: APR-AREQ3 and APR-AREQ5 of
//! `specs/Interactive-Login-Requests.md`, milestone AQ4 of
//! `milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org`.
//!
//! An approval request for a step only a person performs (paying, entering
//! identity or address details, accepting a transfer token) carries a live
//! browser page prepared up to that step. This crate holds what decides what
//! Agent Harbor may do on that page:
//!
//! - [`field`]: which form controls are payment, identity or address fields;
//! - [`driver`] and [`cdp`]: the page, and a driver for a real Chromium over
//!   the DevTools Protocol on the browser's debugging pipe;
//! - [`browser`]: the surface browser's command line and its debugging pipe,
//!   never a debugging port (APR-AREQ6);
//! - [`nodump`]: the server and the surface browser are non-dumpable on Linux,
//!   so another process of the user can neither attach to them nor read their
//!   `/proc` entries (APR-AREQ6);
//! - [`guard`]: [`guard::GuardedSurface`], the only way an agent's action
//!   reaches the page. It never types into a sensitive field, and, given a
//!   [`guard::PaymentAuthority`] (built after the session's payment grant was
//!   checked), fills the payment fields from a vault
//!   [`payment::PaymentMethod`] without the details ever being returned;
//! - [`completion`]: the URL a confirmation Agent Harbor can verify is
//!   recognised by.
//!
//! The REST resource, the grants, the audit and the vault store are in
//! `ah-rest-server`; the window identity that keeps the surface out of every
//! recording is in `ah-screen-activity`.

// Unsafe code is refused everywhere but the functions of [`browser`] that
// place the debugging pipe on a child's file descriptors and of [`nodump`] that
// make a process non-dumpable and prepare the browser's preload.
#![deny(unsafe_code)]
#![warn(missing_docs)]

pub mod browser;
pub mod cdp;
pub mod completion;
pub mod driver;
pub mod field;
pub mod guard;
pub mod nodump;
pub mod payment;
#[cfg(feature = "test-support")]
pub mod testkit;

pub use browser::{BrowserError, SurfaceBrowser, SurfaceBrowserLaunch};
pub use cdp::{CdpConnection, CdpPageDriver};
pub use driver::{ClickTarget, DriverError, PageDriver};
pub use field::{FieldClass, FieldDescriptor, PaymentField, classify};
pub use guard::{
    FieldView, FillReport, GuardedSurface, PaymentAuthority, PaymentRefusal, SurfaceError,
    looks_like_payment_data,
};
pub use payment::{PaymentDetails, PaymentMethod, PaymentMethodSummary};
