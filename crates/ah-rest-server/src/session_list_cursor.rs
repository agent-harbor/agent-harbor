// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session list's keyset cursor (`GET /api/v1/sessions?after=`, Hub
//! Hot-Path Performance L4; `specs/REST-Service/API.md` § List Sessions).
//!
//! The list is ordered newest first: `startedAt` descending, then `id`
//! descending (`crate::models::sort_sessions_newest_first`). A cursor names a
//! session's place in that order, and a page after it holds the sessions
//! strictly after that place. The database reads them from the index from the
//! cursor on (`ah_local_db::SessionListFilter::after`), so a page costs the
//! same wherever it is in the list, and the sources the database does not
//! hold (sessions only in memory, recordings without a row, a workstation's
//! connected servers) are cut at the same place ([`Cursor::precedes`]).
//!
//! A cursor comes from a client and is opaque to it: unpadded base64url of
//! `1`, the `startedAt` (RFC 3339, empty when the session has none) and the
//! id, separated by newlines. It narrows the list within the caller's scope
//! only: the organization and team scope stays in every statement, and a
//! cursor naming a session the caller cannot see is simply a place in the
//! order. Anything else is refused with `400`, never read as no cursor.

use std::cmp::Ordering;

use ah_rest_api_contract::Session;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};

use crate::error::ServerError;

const VERSION: &str = "1";
/// A cursor longer than this is refused before it is decoded.
const MAX_ENCODED_LEN: usize = 1024;

/// A place in the session list's order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    started_at: Option<DateTime<Utc>>,
    id: String,
}

impl Cursor {
    /// The place of `session`: the next page starts after it.
    #[must_use]
    pub fn of(session: &Session) -> Self {
        Self {
            started_at: session.started_at,
            id: session.id.clone(),
        }
    }

    #[must_use]
    pub fn encode(&self) -> String {
        let started_at = self.started_at.map(|at| at.to_rfc3339()).unwrap_or_default();
        URL_SAFE_NO_PAD.encode(format!("{VERSION}\n{started_at}\n{}", self.id))
    }

    /// The cursor `text` encodes, or `400` when it is not one.
    pub fn decode(text: &str) -> Result<Self, ServerError> {
        let refuse = || ServerError::BadRequest("after is not a session list cursor".to_string());
        if text.is_empty() || text.len() > MAX_ENCODED_LEN {
            return Err(refuse());
        }
        let bytes = URL_SAFE_NO_PAD.decode(text).map_err(|_| refuse())?;
        let text = String::from_utf8(bytes).map_err(|_| refuse())?;
        let mut parts = text.splitn(3, '\n');
        let (Some(VERSION), Some(started_at), Some(id)) =
            (parts.next(), parts.next(), parts.next())
        else {
            return Err(refuse());
        };
        if id.is_empty() || id.contains('\n') {
            return Err(refuse());
        }
        let started_at = if started_at.is_empty() {
            None
        } else {
            Some(
                DateTime::parse_from_rfc3339(started_at)
                    .map_err(|_| refuse())?
                    .with_timezone(&Utc),
            )
        };
        Ok(Self {
            started_at,
            id: id.to_string(),
        })
    }

    /// Whether `session` is after this place in the list: on the page that
    /// starts here or a later one.
    #[must_use]
    pub fn precedes(&self, session: &Session) -> bool {
        (session.started_at, session.id.as_str()).cmp(&(self.started_at, self.id.as_str()))
            == Ordering::Less
    }

    /// The place as the database compares it. Rows are written with
    /// `startedAt` as `to_rfc3339()` text, which is what this produces, so
    /// the text order and the instants' order agree. Every row has a
    /// `startedAt`, so all of them precede a cursor without one; its key
    /// (an empty text) matches no row.
    #[must_use]
    pub fn store_key(&self) -> ah_local_db::SessionListKey {
        match self.started_at {
            Some(started_at) => ah_local_db::SessionListKey {
                started_at: started_at.to_rfc3339(),
                id: self.id.clone(),
            },
            None => ah_local_db::SessionListKey {
                started_at: String::new(),
                id: String::new(),
            },
        }
    }
}

/// The cursor of a list request, validated against the other paging
/// parameters: `400` for a malformed cursor, or one given with `page`,
/// `offset` or `perPage=0`.
pub fn requested(
    filters: &ah_rest_api_contract::FilterQuery,
) -> Result<Option<Cursor>, ServerError> {
    let Some(after) = filters.after.as_deref() else {
        return Ok(None);
    };
    if filters.page.is_some() || filters.offset.is_some() {
        return Err(ServerError::BadRequest(
            "after pages the list in place of page and offset".to_string(),
        ));
    }
    if filters.per_page == Some(0) {
        return Err(ServerError::BadRequest(
            "after pages the list: perPage must be at least 1".to_string(),
        ));
    }
    Cursor::decode(after).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::FilterQuery;

    fn session(id: &str, started_at: Option<&str>) -> Session {
        let mut session: Session = serde_json::from_value(serde_json::json!({
            "id": id,
            "task": {"prompt": "", "attachments": {}, "labels": {}},
            "agent": {"agent": {"software": "claude", "version": "latest"}},
            "runtime": {"type": "local"},
            "workspace": {"snapshotProvider": "git", "mountPath": "/w"},
            "vcs": {"repoUrl": null, "branch": null, "commit": null},
            "status": "completed",
            "createdAt": "2026-11-26T00:00:00Z",
            "updatedAt": "2026-11-26T00:00:00Z",
            "links": {"self": "", "events": "", "logs": ""},
        }))
        .expect("a minimal session");
        session.started_at =
            started_at.map(|at| DateTime::parse_from_rfc3339(at).unwrap().with_timezone(&Utc));
        session
    }

    #[test]
    fn a_cursor_round_trips_and_orders_newest_first() {
        let at = Some("2026-11-26T10:00:00.123456789+00:00");
        let cursor = Cursor::of(&session("s-5", at));
        assert_eq!(Cursor::decode(&cursor.encode()).unwrap(), cursor);
        assert!(
            cursor.precedes(&session("s-4", at)),
            "same instant, smaller id"
        );
        assert!(
            !cursor.precedes(&session("s-5", at)),
            "not the session itself"
        );
        assert!(!cursor.precedes(&session("s-6", at)));
        assert!(cursor.precedes(&session("s-9", Some("2026-11-26T09:59:59+00:00"))));
        assert!(!cursor.precedes(&session("s-0", Some("2026-11-26T10:00:01+00:00"))));
        assert!(
            cursor.precedes(&session("s-9", None)),
            "no start sorts last"
        );
        assert_eq!(
            cursor.store_key(),
            ah_local_db::SessionListKey {
                started_at: "2026-11-26T10:00:00.123456789+00:00".to_string(),
                id: "s-5".to_string(),
            }
        );
        let undated = Cursor::of(&session("s-5", None));
        assert_eq!(Cursor::decode(&undated.encode()).unwrap(), undated);
        assert!(undated.precedes(&session("s-4", None)));
        assert!(!undated.precedes(&session("s-4", at)));
    }

    #[test]
    fn anything_but_a_cursor_is_refused() {
        let valid = Cursor::of(&session("s-5", Some("2026-11-26T10:00:00+00:00"))).encode();
        for bad in [
            String::new(),
            "not base64!".to_string(),
            URL_SAFE_NO_PAD.encode("2\n2026-11-26T10:00:00+00:00\ns-5"),
            URL_SAFE_NO_PAD.encode("1\nyesterday\ns-5"),
            URL_SAFE_NO_PAD.encode("1\n2026-11-26T10:00:00+00:00\n"),
            URL_SAFE_NO_PAD.encode("1\n2026-11-26T10:00:00+00:00"),
            URL_SAFE_NO_PAD.encode([0xff, 0xfe]),
            "A".repeat(MAX_ENCODED_LEN + 1),
        ] {
            let filters = FilterQuery {
                after: Some(bad.clone()),
                ..FilterQuery::default()
            };
            assert!(
                matches!(requested(&filters), Err(ServerError::BadRequest(_))),
                "{bad:?} is refused"
            );
        }
        for with in [
            FilterQuery {
                page: Some(2),
                ..FilterQuery::default()
            },
            FilterQuery {
                offset: Some(0),
                ..FilterQuery::default()
            },
            FilterQuery {
                per_page: Some(0),
                ..FilterQuery::default()
            },
        ] {
            let filters = FilterQuery {
                after: Some(valid.clone()),
                ..with
            };
            assert!(matches!(
                requested(&filters),
                Err(ServerError::BadRequest(_))
            ));
        }
        let filters = FilterQuery {
            after: Some(valid),
            ..FilterQuery::default()
        };
        assert!(requested(&filters).unwrap().is_some());
    }
}
