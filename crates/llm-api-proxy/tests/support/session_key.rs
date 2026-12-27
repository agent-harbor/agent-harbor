// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session keys for tests that prepare a session.

/// A new session key in the launcher's form (`sk-session-` and hexadecimal
/// digits). Two UUIDs give it more than the bits and distinct characters a
/// strong session key needs.
pub fn fresh_session_key() -> String {
    format!(
        "sk-session-{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}
