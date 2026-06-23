// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Platform **M16** — local hosted-cell harness + adversarial-agent penetration
//! tests.
//!
//! This crate implements the M16 deliverables as a reusable LIBRARY (the binary
//! `src/main.rs` is the in-VM driver for the NixOS hosted-cell test):
//!
//!   * [`catalog`] — the structured ATTACK-BRIEF CATALOG, one brief per security
//!     guarantee (cross-tenant data planes, privilege escalation, admin-plane
//!     reachability, billing replay/reorder, machine-identity exfiltration,
//!     `.dev`→`.com` session, RLS bypass). Each brief is a concrete, executable
//!     probe.
//!
//!   * [`cell`] — the live HOSTED CELL the probes attack, booted through the
//!     PRODUCTION hosted-cell path against a forced-RLS PostgreSQL (reusing the
//!     M0 hosted-cell composition, extended for full hosted mode).
//!
//!   * [`fixtures`] — two-tenant seeding so a genuine cross-tenant leak has real
//!     rows to leak.
//!
//!   * [`attacks`] — the executable probes, each driving REAL production security
//!     code (M1 forced-RLS + acting-org, M6 ah-billing monotonic projection +
//!     replay protection, M10 per-session isolation, M12 admin plane / operator
//!     audience / two-person approval), never a reimplementation.
//!
//!   * [`runner`] — the red-team RUNNER + the INDEPENDENT VERIFIER (the two-agent
//!     pattern): the runner executes every brief; a confirmed result is FILED as
//!     a finding only after a second, independent verifier reproduces it.
//!
//!   * [`gate`] — the RELEASE GATE: block on any open confirmed critical/high
//!     cross-tenant or privilege-escalation finding; filed findings convert into
//!     regression tests.
//!
//! The deterministic cross-tenant attack matrix is the FLOOR; the runner/verifier
//! are deterministic processes (no live LLM is required) that execute the briefs
//! against the real services.

pub mod attacks;
pub mod catalog;
pub mod cell;
pub mod fixtures;
pub mod gate;
pub mod runner;
