// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session list's filters by who a session is: `handle`, `manager` and
//! `parentSessionId` (`specs/REST-Service/API.md` § List Sessions).
//!
//! The database store evaluates them in SQL ([`store_filter`] fills
//! [`ah_local_db::SessionListFilter`]), so a filtered page costs its matches,
//! not the table. The same rules are kept here as a predicate on a listed
//! [`Session`] ([`passes_identity_filters`]) for the sources SQL does not
//! see: sessions the store holds only in memory, the connected servers'
//! sessions a workstation daemon lists, and stores without SQL. Both read the
//! handle the list *shows* (its own, current or superseded), so the two agree
//! on every session. A child session (`<parent>.<suffix>`) holds no handle of
//! its own: it matches no `handle` or `manager` filter, and `parentSessionId`
//! lists it.

use ah_domain_types::session_handle::{
    SessionName, SessionRef, qualifier_from_device_name, split_child_session_id,
};
use ah_local_db::SessionHandleFilter;
use ah_rest_api_contract::{FilterQuery, Session, SessionHandleView};

use crate::error::ServerError;

/// Read a `handle` filter: a full handle `<qualifier>:<name>`, or a name in
/// every scope, written `@<name>` or bare. Unlike a reference
/// ([`SessionRef::parse`]), a bare name need not hold an `@`: a filter is
/// never an id.
pub fn parse_handle_filter(value: &str) -> Result<SessionHandleFilter, String> {
    match SessionRef::parse(value) {
        // A host qualifier compares case-insensitively, folded as the
        // resolver folds a typed one.
        SessionRef::Full { qualifier, name } => Ok(SessionHandleFilter {
            qualifier: Some(qualifier_from_device_name(&qualifier)),
            name: name.as_str().to_string(),
        }),
        SessionRef::Short { name } => Ok(SessionHandleFilter {
            qualifier: None,
            name: name.as_str().to_string(),
        }),
        // A responsibility names a session through a binding, not a handle
        // a list can be filtered by (SH-AREQ9).
        SessionRef::Responsibility { .. } => Err(format!(
            "handle `{value}` is a responsibility, not a handle: resolve it with \
             `ah session show {value}`"
        )),
        SessionRef::NotAHandle => match SessionName::parse(value) {
            Ok(name) => Ok(SessionHandleFilter {
                qualifier: None,
                name: name.as_str().to_string(),
            }),
            Err(error) => Err(format!(
                "handle `{value}` is neither a handle <qualifier>:<name> nor a name: {error}"
            )),
        },
    }
}

/// Read a `manager` filter: the part of a fleet name after its `@`
/// (`specs/Session-Handles.md` D4), so a name of SH-AREQ2 that holds no `@`.
pub fn parse_manager_filter(value: &str) -> Result<String, String> {
    let manager = value.strip_prefix('@').unwrap_or(value);
    if manager.contains('@') {
        return Err(format!(
            "manager `{value}` holds an `@`: give the part of the name after it"
        ));
    }
    SessionName::parse(manager)
        .map(|name| name.as_str().to_string())
        .map_err(|error| format!("manager `{value}` is not a name: {error}"))
}

/// Refuse a list request whose `handle` or `manager` cannot match any name,
/// rather than answering an empty list for a typo.
pub fn validate(filters: &FilterQuery) -> Result<(), ServerError> {
    // One status or several separated by commas; a status this build does
    // not know is refused, never answered with an empty list (FES-AREQ9:
    // `status=running,queued` answered `total` 0 on a fleet of 25,000).
    if let Some(status) = filters.status.as_deref() {
        ah_rest_api_contract::parse_session_status_filter(status)
            .map_err(ServerError::BadRequest)?;
    }
    if let Some(handle) = filters.handle.as_deref() {
        parse_handle_filter(handle).map_err(ServerError::BadRequest)?;
    }
    if let Some(manager) = filters.manager.as_deref() {
        parse_manager_filter(manager).map_err(ServerError::BadRequest)?;
    }
    if filters.parent_session_id.as_deref().is_some_and(str::is_empty) {
        return Err(ServerError::BadRequest(
            "parentSessionId must name a session".to_string(),
        ));
    }
    Ok(())
}

/// The identity filters of `filters` in the store's terms. An unparsable
/// value (refused earlier by [`validate`]) matches nothing rather than
/// everything.
pub fn store_filter(filters: &FilterQuery, filter: &mut ah_local_db::SessionListFilter) {
    filter.handle = filters.handle.as_deref().map(|value| {
        parse_handle_filter(value).unwrap_or_else(|_| SessionHandleFilter {
            qualifier: Some(String::new()),
            name: String::new(),
        })
    });
    filter.manager = filters
        .manager
        .as_deref()
        .map(|value| parse_manager_filter(value).unwrap_or_default());
    filter.parent_session_id = filters.parent_session_id.clone();
}

/// The handle `session` holds itself, as the list shows it: `None` for a
/// session with none and for a child `<parent>.<suffix>` shown with its
/// parent's handle followed by `.<suffix>` (`specs/Session-Handles.md`
/// SH-AREQ1), which has no binding of its own and so matches no handle or
/// manager filter, in SQL or here.
fn own_handle(session: &Session) -> Option<&SessionHandleView> {
    let shown = session.handle.as_ref()?;
    match split_child_session_id(&session.id) {
        Some((_, suffix)) if shown.name.ends_with(&format!(".{suffix}")) => None,
        _ => Some(shown),
    }
}

/// Whether `session`, as the list shows it, passes the identity filters of
/// `filters`: its shown handle has the filtered name (and qualifier), its
/// name's manager part is the filtered manager, and its `parentSessionIds`
/// name the filtered parent.
#[must_use]
pub fn passes_identity_filters(session: &Session, filters: &FilterQuery) -> bool {
    if let Some(value) = filters.handle.as_deref() {
        let Ok(wanted) = parse_handle_filter(value) else {
            return false;
        };
        let Some(shown) = own_handle(session) else {
            return false;
        };
        if shown.name != wanted.name
            || wanted.qualifier.as_deref().is_some_and(|q| q != shown.qualifier)
        {
            return false;
        }
    }
    if let Some(value) = filters.manager.as_deref() {
        let Ok(manager) = parse_manager_filter(value) else {
            return false;
        };
        let manages = own_handle(session)
            .and_then(|shown| shown.name.rsplit_once('@'))
            .is_some_and(|(_, suffix)| suffix == manager);
        if !manages {
            return false;
        }
    }
    if let Some(parent) = filters.parent_session_id.as_deref() {
        if !session.parent_session_ids.iter().any(|id| id == parent) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FES-AREQ9: `status` takes one status or several separated by
    /// commas; a value that is not a status, or an empty entry, is a `400`
    /// naming it rather than an empty list.
    ///
    /// @tag front-end-surfaces
    /// @spec specs/REST-Service/API.md#list-sessions
    #[test]
    fn a_status_filter_takes_a_list_and_refuses_an_unknown_status() {
        for accepted in ["running", "running,queued", " running , paused_by_budget "] {
            let filters = FilterQuery {
                status: Some(accepted.to_string()),
                ..FilterQuery::default()
            };
            assert!(validate(&filters).is_ok(), "{accepted:?} refused");
        }
        for refused in ["active", "running,bogus", "running,", ""] {
            let filters = FilterQuery {
                status: Some(refused.to_string()),
                ..FilterQuery::default()
            };
            match validate(&filters) {
                Err(ServerError::BadRequest(message)) => {
                    assert!(
                        message.contains("unknown session status"),
                        "{refused:?}: {message}"
                    );
                }
                other => panic!("{refused:?} was not refused with 400: {other:?}"),
            }
        }
    }

    #[test]
    fn a_handle_filter_reads_full_short_and_bare_names() {
        assert_eq!(
            parse_handle_filter("host-a:term@mgr"),
            Ok(SessionHandleFilter {
                qualifier: Some("host-a".to_string()),
                name: "term@mgr".to_string()
            })
        );
        for short in ["@term@mgr", "term@mgr"] {
            assert_eq!(
                parse_handle_filter(short),
                Ok(SessionHandleFilter {
                    qualifier: None,
                    name: "term@mgr".to_string()
                }),
                "{short}"
            );
        }
        assert_eq!(
            parse_handle_filter("XPS-NixOS:term@mgr").map(|filter| filter.qualifier),
            Ok(Some("xps-nixos".to_string()))
        );
        assert_eq!(
            parse_handle_filter("solo"),
            Ok(SessionHandleFilter {
                qualifier: None,
                name: "solo".to_string()
            })
        );
        for refused in ["", "Foo", "a b", "host:", ":name", "@"] {
            assert!(parse_handle_filter(refused).is_err(), "{refused:?}");
        }
    }

    /// A session whose list row carries `handle`.
    fn shown_as(id: &str, qualifier: &str, name: &str) -> Session {
        let mut session: Session = serde_json::from_value(serde_json::json!({
            "id": id,
            "task": {"prompt": "", "attachments": {}, "labels": {}},
            "agent": {"agent": {"software": "claude", "version": "latest"}},
            "runtime": {"type": "local"},
            "workspace": {"snapshotProvider": "git", "mountPath": "/w"},
            "vcs": {"repoUrl": null, "branch": null, "commit": null},
            "status": "running",
            "createdAt": "2026-11-17T00:00:00Z",
            "updatedAt": "2026-11-17T00:00:00Z",
            "links": {"self": "", "events": "", "logs": ""},
        }))
        .expect("a minimal session");
        session.handle = Some(SessionHandleView {
            scope: ah_domain_types::session_handle::HandleScopeKind::Host,
            qualifier: qualifier.to_string(),
            name: name.to_string(),
            display: format!("{qualifier}:{name}"),
            superseded: false,
        });
        session
    }

    #[test]
    fn a_child_shown_with_its_parents_handle_matches_no_handle_or_manager() {
        let filter = |handle: Option<&str>, manager: Option<&str>| FilterQuery {
            handle: handle.map(str::to_string),
            manager: manager.map(str::to_string),
            ..FilterQuery::default()
        };
        let parent = shown_as("s-run", "host-a", "review@mgr");
        let child = shown_as("s-run.corner", "host-a", "review@mgr.corner");
        let dotted = shown_as("foo.bar", "host-a", "imported@mgr");
        for (wanted, session, expected) in [
            (filter(Some("review@mgr"), None), &parent, true),
            (filter(None, Some("mgr")), &parent, true),
            (filter(Some("review@mgr.corner"), None), &child, false),
            (
                filter(Some("host-a:review@mgr.corner"), None),
                &child,
                false,
            ),
            (filter(None, Some("mgr.corner")), &child, false),
            (filter(None, Some("mgr")), &child, false),
            // A dotted id holding its own handle is matched by it.
            (filter(Some("imported@mgr"), None), &dotted, true),
            (filter(None, Some("mgr")), &dotted, true),
        ] {
            assert_eq!(
                passes_identity_filters(session, &wanted),
                expected,
                "{} under {wanted:?}",
                session.id
            );
        }
    }

    #[test]
    fn a_manager_filter_is_the_part_after_the_at() {
        assert_eq!(
            parse_manager_filter("agent-upgrades"),
            Ok("agent-upgrades".to_string())
        );
        assert_eq!(
            parse_manager_filter("@agent-upgrades"),
            Ok("agent-upgrades".to_string())
        );
        for refused in ["", "a@b", "Agent", "a b", "x:y"] {
            assert!(parse_manager_filter(refused).is_err(), "{refused:?}");
        }
    }
}
