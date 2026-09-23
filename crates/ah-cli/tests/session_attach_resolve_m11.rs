// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M11: one id, resolved wherever the session is.

use std::cell::Cell;

use ah_cli::session_attach_resolve::{
    AttachResolutionError, AttachRoute, ResolutionInputs, resolve_attach,
};

fn inputs(local: &[&str], server: Option<&str>) -> ResolutionInputs {
    ResolutionInputs {
        local_session_ids: local.iter().map(|s| s.to_string()).collect(),
        server: server.map(str::to_string),
        ..Default::default()
    }
}

/// Local first, then fleet, then share.
#[test]
fn test_attach_resolution_prefers_local_then_fleet_then_share() {
    // A local id attaches locally — and, crucially, WITHOUT asking the server.
    // Someone offline must still be able to attach to what they are running,
    // so the callback recording proves no round trip was made.
    let asked = Cell::new(false);
    let route = resolve_attach(
        "s-local",
        &inputs(&["s-local"], Some("https://ah.test")),
        |_| {
            asked.set(true);
            true
        },
    )
    .expect("local resolves");
    assert_eq!(
        route,
        AttachRoute::Local {
            session_id: "s-local".to_string()
        }
    );
    assert!(!asked.get(), "a local hit must not cost a network call");

    // An id that is not local but is in the fleet routes to the server.
    let route = resolve_attach(
        "s-remote",
        &inputs(&["s-local"], Some("https://ah.test")),
        |id| id == "s-remote",
    )
    .expect("fleet resolves");
    assert_eq!(
        route,
        AttachRoute::Fleet {
            session_id: "s-remote".to_string(),
            server: "https://ah.test".to_string()
        }
    );

    // A permalink routes to the share path, carrying its own origin and token.
    let route = resolve_attach(
        "agent-harbor://shared/s-shared?st=tok-123&host=https://other.test",
        &inputs(&[], None),
        |_| false,
    )
    .expect("share resolves");
    assert_eq!(
        route,
        AttachRoute::Share {
            session_id: "s-shared".to_string(),
            token: "tok-123".to_string(),
            base_url: Some("https://other.test".to_string()),
        }
    );
}

/// A share link never shadows a session the caller can already reach.
#[test]
fn a_stale_token_does_not_shadow_the_ordinary_path() {
    // The same id is BOTH local and accompanied by a token. Local wins: the
    // caller's own identity is the stronger claim, and preferring the token
    // would let a stale one silently redirect them somewhere else.
    let mut with_token = inputs(&["s-1"], Some("https://ah.test"));
    with_token.token = Some("tok-stale".to_string());

    let route = resolve_attach("s-1", &with_token, |_| true).expect("resolves");
    assert_eq!(
        route,
        AttachRoute::Local {
            session_id: "s-1".to_string()
        }
    );

    // With no local or fleet match, the token IS used — it is a fallback, not
    // a thing to be ignored.
    let route = resolve_attach("s-2", &with_token, |_| false).expect("resolves");
    assert!(matches!(route, AttachRoute::Share { .. }));
}

/// An unknown id is not silently turned into a share attempt.
#[test]
fn an_unknown_id_without_a_token_is_an_error_not_a_guess() {
    let error = resolve_attach(
        "s-missing",
        &inputs(&["s-1"], Some("https://ah.test")),
        |_| false,
    )
    .expect_err("nothing to resolve to");
    assert_eq!(
        error,
        AttachResolutionError::NoSuchSessionAnywhere {
            session_id: "s-missing".to_string()
        }
    );
}

/// Each failure names its own cause and a next step.
#[test]
fn test_attach_error_messages_distinguish_causes() {
    let cases = [
        AttachResolutionError::NoSuchSessionAnywhere {
            session_id: "s-1".into(),
        },
        AttachResolutionError::SessionEnded {
            session_id: "s-1".into(),
        },
        AttachResolutionError::MachineOffline {
            session_id: "s-1".into(),
            device_name: "studio-mac".into(),
            last_seen_ms: Some(9_000),
        },
        AttachResolutionError::ReadOnlyOnly {
            session_id: "s-1".into(),
        },
    ];

    // Distinct codes and distinct messages: "attach failed" would send a user
    // looking in the wrong place, which is the failure these exist to prevent.
    let codes: Vec<&str> = cases.iter().map(|c| c.code()).collect();
    let mut unique = codes.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(
        unique.len(),
        codes.len(),
        "every cause needs its own code: {codes:?}"
    );

    let messages: Vec<String> = cases.iter().map(|c| c.message()).collect();
    let mut unique_messages = messages.clone();
    unique_messages.sort();
    unique_messages.dedup();
    assert_eq!(unique_messages.len(), messages.len(), "and its own message");

    // Each one names what would actually help.
    assert!(
        messages[0].contains("ah session list"),
        "unknown id: {}",
        messages[0]
    );
    assert!(
        messages[1].contains("ah session view"),
        "ended: {}",
        messages[1]
    );
    assert!(
        messages[2].contains("studio-mac"),
        "offline: names the machine"
    );
    assert!(
        messages[2].contains("9000"),
        "offline: and when it was last seen"
    );
    assert!(
        messages[3].contains("--read-only"),
        "permission: names the flag"
    );

    // None of them is the bare failure that started this.
    for message in &messages {
        assert!(
            !message.eq_ignore_ascii_case("attach failed"),
            "got {message}"
        );
        assert!(
            message.len() > 30,
            "a diagnostic must say something: {message}"
        );
    }
}
