// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore swbn webbundle iwa

//! `browser_iwa_operator_private` — the **verifiable-client** browser executor
//! (TPWI **M24**).
//!
//! # What this mode claims, and what the default mode may not
//!
//! The default browser executor is `browser_dns_trusted_ah_runtime`, and it
//! **must not** claim operator-non-exfiltration: a DNS origin is whatever the
//! party holding DNS and TLS says it is, so the operator can serve different
//! bytes tomorrow at the same origin and the browser will treat them as the same
//! principal — same origin-bound PRF, same IndexedDB. This crate builds the one
//! path that may claim it.
//!
//! # The trap, which is the reason this crate is not just a packaging step
//!
//! An Isolated Web App does **not** clear the bar on its own. Chromium
//! auto-updates an IWA on the **developer's signature alone**, and a
//! validly-signed update preserves the `isolated-app://` origin — so it inherits
//! the origin-bound PRF and the IndexedDB state of the release the user pinned,
//! and can exfiltrate. The signature answers *who built this*; it does not
//! answer *did anybody agree to run it*.
//!
//! So the chain is split in two and only the second half is this milestone's
//! contribution:
//!
//! | layer | module | what it establishes |
//! |---|---|---|
//! | the origin is the key | [`swbn`] | `isolated-app://base32(key‖suffix)`, Ed25519, `verify_strict` |
//! | the bundle is canonical | [`bundle`], [`cbor`] | a byte-identical rebuild is possible at all |
//! | the locator is immutable | [`distribution`] | `sha256(canonical .swbn)` and the CID↔bytes relationship |
//! | an INDEPENDENT monitor agreed | [`monitor`] | the M23 native verifier, off AH's update path, consumed by value |
//! | and it is not a downgrade | [`downgrade`] | four local checks, no AH-server-controlled decision point |
//! | or an equivalent verifier did | [`equivalence`] | the normative bar a non-IWA verifier must meet |
//!
//! # The shape, because a sequence of statements is not an ordering
//!
//! This campaign has shipped a correct mechanism that nothing called **seven**
//! times, and has shipped "X happens before Y" as a comment above two adjacent
//! lines more often than that. So the four downgrade-resistance checks are not
//! four `if`s in a function. Each stage produces a value the next consumes **by
//! value**, every one of those types has private fields, a private unit field, no
//! `Default`, no `Deserialize` and exactly one producer:
//!
//! ```text
//!   .swbn bytes
//!        │  swbn::verify                 (a) IWA identity: the origin IS the key
//!        ▼
//!   VerifiedSignedBundle
//!        │  distribution::verify_distribution
//!        ▼                                (c) the reproducible-build measurement
//!   VerifiedDistribution                       and the CID↔bytes relationship
//!        │  monitor::ReferenceMonitor::attest
//!        ▼                                (b) log inclusion, against the PINNED
//!   MonitorVerdict                             checkpoint, by an INDEPENDENT monitor
//!        │  downgrade::PinnedIwaRelease::release
//!        ▼                                (d) the user-pinned hash
//!   ReleasedCredentialMaterial
//! ```
//!
//! There is no argument to the bottom row that skips a row above it, and no row
//! whose output can be forged. *"Before any DEK or credential material is
//! unwrapped, the client-side verifier independently checks (a)…(d)"* is
//! therefore a statement about what a caller can **hold**, which is the only
//! shape a census reorder cannot defeat.
//!
//! # Every digest and every signature has an external arbiter
//!
//! The campaign has already shipped a SHA-1 multi-block loop checked against
//! **itself** inside a test whose doc comment promised an arbiter. So nothing in
//! this crate is validated by its own output:
//!
//! | subject | arbiter |
//! |---|---|
//! | SHA-256, SHA-512 | FIPS 180-4 / RFC 6234 vectors, including multi-block and one-million-`a` ([`digest`]) |
//! | CBOR | RFC 8949 Appendix A, 22 vectors, in both directions ([`cbor`]) |
//! | base32 | RFC 4648 section 10, seven vectors, both directions ([`base32`]) |
//! | Ed25519 | RFC 8032 section 7.1, three vectors ([`swbn`]) |
//! | the CID | a **published** CIDv1 string, plus `sha256sum` + GNU coreutils `base32` as an independent second implementation ([`distribution`]) |
//! | the `b2` bundle header | the reference implementation's own byte constants, and Chromium ([`bundle`]) |
//! | the integrity-block magic | the shipped Chromium binary, against a calibrated control ([`swbn`]) |
//!
//! # What is NOT claimed here
//!
//! * **A browser actually installing the bundle is a separate, qualified
//!   claim.** `tests/tpwi_m24_chromium_iwa.rs` attempts it with the dev shell's
//!   Chromium and records what happened; see that file's header for the result,
//!   stated as evidence rather than as browser behaviour this crate asserts.
//! * **This crate does not own the monitor.** [`monitor`] consumes
//!   `ah-native-root`'s pinned verifier. A monitor implemented here would be on
//!   AH's release path, which is the one thing the deliverable forbids.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod base32;
pub mod bundle;
pub mod cbor;
pub mod digest;
pub mod distribution;
pub mod downgrade;
pub mod equivalence;
pub mod monitor;
pub mod swbn;

/// Fixtures for driving the release chain. **Not in a default build** — the
/// same treatment `ah-native-root`'s `test_support` gets, for the same reason:
/// a fixture that can mint a release is a `pub` route to the thing the chain
/// exists to gate.
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
