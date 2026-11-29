// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Archiving a session after it was landed (CLD-AREQ11; spec
//! `specs/3rd-Party-Agents/Claude-Code-Web.md` § "Archiving after landing
//! (CLD-AREQ11)").
//!
//! The archive endpoint (`POST /v1/code/sessions/{id}/archive` `{}`) was read
//! from the 2.1.322 binary and has **not been called live**. So archiving sits
//! behind [`SessionArchiver`], and [`archive_after_land`] archives only while
//! the [`ArchiveGate`] says the endpoint is verified. The production gate
//! ([`ArchiveGate::current`]) reads [`ARCHIVE_ENDPOINT_VERIFIED`], which the
//! CLD-M2 live check on the operator-cleared account flips. Until then every
//! call answers [`ArchiveOutcome::Unavailable`] and nothing is archived. The
//! landing step (CLD-M5) calls [`archive_after_land`] after a successful
//! `land`.

use std::future::Future;
use std::pin::Pin;

use crate::client::CloudClient;
use crate::error::CloudError;
use crate::state::CloudState;

/// Whether `POST …/archive` was verified live. `false` until the CLD-M2 live
/// check on a cleared account records it in the spec's verified-surface
/// table.
pub const ARCHIVE_ENDPOINT_VERIFIED: bool = false;

/// Archives one session.
pub trait SessionArchiver: Send + Sync {
    /// Archives `session_id`.
    fn archive<'a>(
        &'a self,
        session_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), CloudError>> + Send + 'a>>;
}

impl SessionArchiver for CloudClient {
    fn archive<'a>(
        &'a self,
        session_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), CloudError>> + Send + 'a>> {
        Box::pin(self.archive_session(session_id))
    }
}

/// Whether archiving may be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveGate {
    pub endpoint_verified: bool,
}

impl ArchiveGate {
    /// The production gate: [`ARCHIVE_ENDPOINT_VERIFIED`].
    pub const fn current() -> Self {
        Self {
            endpoint_verified: ARCHIVE_ENDPOINT_VERIFIED,
        }
    }
}

/// What [`archive_after_land`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArchiveOutcome {
    /// The session was archived.
    Archived,
    /// Nothing was archived: the endpoint is not verified.
    Unavailable { reason: String },
    /// Nothing was archived: the session may not be archived now.
    Skipped { reason: String },
}

/// Archives `session_id` after its landing: only when `landed` (the land step
/// succeeded), the session is `finished`, and `gate` allows archiving. A
/// failed archive call is returned as the error; nothing is retried here.
pub async fn archive_after_land(
    session_id: &str,
    state: CloudState,
    landed: bool,
    archiver: &dyn SessionArchiver,
    gate: ArchiveGate,
) -> Result<ArchiveOutcome, CloudError> {
    if !landed {
        return Ok(ArchiveOutcome::Skipped {
            reason: "the session was not landed".to_owned(),
        });
    }
    if state != CloudState::Finished {
        return Ok(ArchiveOutcome::Skipped {
            reason: format!("the session is {state}, not finished"),
        });
    }
    if !gate.endpoint_verified {
        return Ok(ArchiveOutcome::Unavailable {
            reason: "the archive endpoint is not verified live (CLD-M2 live check pending)"
                .to_owned(),
        });
    }
    archiver.archive(session_id).await?;
    Ok(ArchiveOutcome::Archived)
}
