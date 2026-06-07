// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-network adapter impls for the cross-network chat matrix test
//! harness.  Each module wires the per-network seed helpers + mock
//! client + dispatcher onto a [`super::ChatMatrixAdapter`] impl.
//!
//! Each per-adapter file's seed helpers were copy-pasted from the
//! per-network test files (`chat_rooms.rs`, `slack_m3.rs`,
//! `github_m1.rs`, `gitlab_m1.rs`, `linear_m1.rs`) to keep the matrix
//! tests' blast radius isolated from the per-network tests.  The
//! copies are clearly marked with a `// Copied from <test_file>` note
//! at the head of each helper.

pub mod email;
pub mod github;
pub mod gitlab;
pub mod irc;
pub mod linear;
pub mod matrix;
pub mod slack;
pub mod telegram;
pub mod whatsapp;
pub mod zulip;
