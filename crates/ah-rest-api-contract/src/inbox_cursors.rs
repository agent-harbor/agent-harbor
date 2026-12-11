// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The inbox cursors' wire shapes (`specs/REST-Service/API.md` § "Inbox
//! cursors", FES-AREQ11; milestone FES-M13).
//!
//! `POST /api/v1/inbox/cursors/{name}/next` and `…/prev` move a cursor of the
//! caller and answer [`InboxCursorMoveResponse`]. `GET /api/v1/inbox?cursor=<name>`
//! carries the cursor's [`InboxCursorPosition`] without moving it, and the
//! inbox stream announces every move with the same object in a `changed`
//! frame's `cursors` (reason `cursor`).
//!
//! [`InboxCursorAhead`] and the request's [`InboxCursorMoveRequest`] fields are
//! § "Fast Next and Prev", proposed and awaiting the operator's approval: a
//! front-end switches to `ahead`'s first id at once and posts the press
//! without waiting for the answer.

use serde::{Deserialize, Serialize};

use crate::InboxItem;

/// The name of the caller's one walk through the inbox, shared by all of the
/// caller's devices and front-ends.
pub const DEFAULT_INBOX_CURSOR: &str = "default";

/// How many presses ahead [`InboxCursorAhead`] lists in each direction.
pub const INBOX_CURSOR_AHEAD: usize = 3;

/// The most characters a cursor name has.
pub const INBOX_CURSOR_NAME_MAX: usize = 64;

/// Whether `name` names a cursor: `default`, or `[a-z0-9-]{1,64}`.
pub fn is_valid_inbox_cursor_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= INBOX_CURSOR_NAME_MAX
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// The optional body of a cursor move (proposed, § "Fast Next and Prev").
/// An empty body is a move by the server's rules alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InboxCursorMoveRequest {
    /// The `cursorVersion` the press was made against. In a burst of presses
    /// from one `ahead`, press *k* sends `ahead.basedOn + k - 1`, the version
    /// the earlier presses leave.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u64>,
    /// The item id the front-end already switched to. When `expectedVersion`
    /// is current and the item is listed, the cursor lands on it, so the
    /// server agrees with what the operator sees.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed_on: Option<String>,
}

/// The targets of the next presses, if nothing changes in between (proposed,
/// § "Fast Next and Prev").
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct InboxCursorAhead {
    /// The item ids the next presses of Next land on, at most
    /// [`INBOX_CURSOR_AHEAD`]; fewer when the walk has nowhere further to go.
    pub next: Vec<String>,
    /// The same for Prev.
    pub prev: Vec<String>,
    /// The `cursorVersion` these were computed at.
    pub based_on: u64,
}

/// Where a cursor is: on `GET /api/v1/inbox?cursor=<name>` and in a `changed`
/// frame's `cursors`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct InboxCursorPosition {
    /// The cursor's name.
    pub name: String,
    /// The item it is on, `null` when on none (never moved, or its item left
    /// the inbox).
    pub item_id: Option<String>,
    /// How many items its visited stack holds.
    pub visited_depth: u64,
    /// How many moves it has made.
    pub cursor_version: u64,
    pub ahead: InboxCursorAhead,
}

/// The answer to `POST /api/v1/inbox/cursors/{name}/next` and `…/prev`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct InboxCursorMoveResponse {
    /// The item landed on, as `GET /api/v1/inbox` lists it; `null` when there
    /// was nowhere to move, and then the cursor is unchanged.
    pub item: Option<InboxItem>,
    pub visited_depth: u64,
    pub cursor_version: u64,
    pub ahead: InboxCursorAhead,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_names_are_lowercase_digits_and_dashes_up_to_64() {
        assert!(is_valid_inbox_cursor_name(DEFAULT_INBOX_CURSOR));
        assert!(is_valid_inbox_cursor_name("codetracer-1"));
        assert!(is_valid_inbox_cursor_name(&"a".repeat(64)));
        assert!(!is_valid_inbox_cursor_name(""));
        assert!(!is_valid_inbox_cursor_name(&"a".repeat(65)));
        assert!(!is_valid_inbox_cursor_name("Default"));
        assert!(!is_valid_inbox_cursor_name("a_b"));
        assert!(!is_valid_inbox_cursor_name("a/b"));
    }

    #[test]
    fn the_move_request_is_camel_case_optional_and_strict() {
        let request: InboxCursorMoveRequest =
            serde_json::from_str(r#"{"expectedVersion":7,"landedOn":"s@1"}"#).expect("request");
        assert_eq!(
            request,
            InboxCursorMoveRequest {
                expected_version: Some(7),
                landed_on: Some("s@1".into())
            }
        );
        let empty: InboxCursorMoveRequest = serde_json::from_str("{}").expect("empty");
        assert_eq!(empty, InboxCursorMoveRequest::default());
        // A misspelled field is refused rather than ignored, so a client
        // that thinks it sends `landedOn` learns it does not.
        assert!(serde_json::from_str::<InboxCursorMoveRequest>(r#"{"landed_on":"s@1"}"#).is_err());
    }

    #[test]
    fn the_position_serializes_null_item_and_camel_case_ahead() {
        let position = InboxCursorPosition {
            name: "default".into(),
            item_id: None,
            visited_depth: 0,
            cursor_version: 0,
            ahead: InboxCursorAhead {
                next: vec!["a@1".into()],
                prev: vec![],
                based_on: 0,
            },
        };
        assert_eq!(
            serde_json::to_value(&position).expect("json"),
            serde_json::json!({
                "name": "default",
                "itemId": null,
                "visitedDepth": 0,
                "cursorVersion": 0,
                "ahead": {"next": ["a@1"], "prev": [], "basedOn": 0}
            })
        );
    }
}
