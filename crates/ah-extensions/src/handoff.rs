// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The rules every **hand-off** applies before it starts a task's session
//! somewhere else.
//!
//! A hand-off is a launch that does not start the agent here but sends the
//! task to another place that does: the REST server's remote REST hand-off
//! (`dispatch_remote_rest_task`, which the local VM and devcontainer image
//! launchers reach) and `ah agent start` against a server (`--api-base-url` /
//! `--server`, with or without `--executor`). The governing text is the
//! platform's `specs/Third-Party-Web-Integration.md` § "Department SaaS
//! connector hosts through the out-of-uid broker", rule 11, and its decisions
//! 13, 18 and 20 (the product's `specs/Department-SaaS-Connectors.md`, M8
//! item 8, and decisions D2 and D4 of the M8 milestone):
//!
//! - a hand-off delivers the task's Extension selection to the place that
//!   starts the agent, or refuses the task; it never starts it without the
//!   selection (decision 13);
//! - the Extension bundle a hand-off delivers is at most
//!   [`HANDOFF_EXTENSION_BUNDLE_MAX_BYTES`] as sent, and a larger one refuses
//!   the task before anything is sent, naming the selection and the cap
//!   ([`refuse_oversized_handoff_bundle`]; decision 20);
//! - a session under a third-party grant is not handed off to a remote REST
//!   target: the hand-off refuses it before anything is sent, naming the grant
//!   ([`refuse_remote_rest_handoff_under_third_party_grant`]; decision 18).
//!
//! The checks live here, in one place, so the REST server's hand-off and the
//! CLI's cannot disagree on the cap or on what counts as a grant.

use ah_config_types::session_trust::ThirdPartyGrantPresence;
use ah_rest_api_contract::ExtensionsRequest;

/// The largest Extension bundle a hand-off delivers, in bytes as sent:
/// 1 MiB (platform TPWI decision 20, product M8 decision D4).
pub const HANDOFF_EXTENSION_BUNDLE_MAX_BYTES: usize = 1_048_576;

/// A hand-off refused before anything was sent to its target.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HandoffRefusal {
    /// The session runs under a third-party grant, and a remote REST target
    /// could not tell its trust class from a trusted session's.
    #[error(
        "refusing to hand the task off to the remote REST target {target}: the session runs \
         under a third-party grant (AH_THIRD_PARTY_GRANT), and a session under a third-party \
         grant is not handed off to a remote REST target (Third-Party-Web-Integration.md \
         § \"Department SaaS connector hosts through the out-of-uid broker\", rule 11, \
         decision 18). The target cannot authenticate the sender's claim of the grant, so it \
         could not tell this session from a trusted one; run it locally or on a hosted or \
         bring-your-own placement. Nothing was sent to the target"
    )]
    ThirdPartyGrant {
        /// The REST target the task was to be handed to.
        target: String,
    },
    /// The Extension bundle is larger than
    /// [`HANDOFF_EXTENSION_BUNDLE_MAX_BYTES`].
    #[error(
        "refusing to hand the task off to {target}: the Extension bundle that delivers its \
         selection ({selection}) is {size} bytes as sent, over the 1 MiB ({cap} bytes) cap on \
         a hand-off's Extension bundle (Third-Party-Web-Integration.md § \"Department SaaS \
         connector hosts through the out-of-uid broker\", rule 11, decision 20). Nothing was \
         sent to the target"
    )]
    OversizedBundle {
        /// Where the task was to be handed.
        target: String,
        /// The selection, as [`describe_selection`] names it.
        selection: String,
        /// The bundle's size as sent, in bytes.
        size: usize,
        /// The cap, [`HANDOFF_EXTENSION_BUNDLE_MAX_BYTES`].
        cap: usize,
    },
    /// The selection cannot be put into the form the hand-off sends.
    #[error(
        "refusing to hand the task off to {target}: its Extension selection ({selection}) \
         cannot be delivered ({reason}); the task is not started without it. Nothing was sent \
         to the target"
    )]
    Undeliverable {
        /// Where the task was to be handed.
        target: String,
        /// The selection, as given.
        selection: String,
        /// Why it cannot be delivered.
        reason: String,
    },
}

/// Refuse to hand a session off to the remote REST target `target` when it
/// runs under a third-party grant (decision 18).
///
/// `grant` is the launching process's grant marker
/// ([`ah_config_types::session_trust::third_party_grant_presence_from_env`]),
/// the same input every launch-time refusal of a third-party session reads, so
/// a session the launch treats as third-party is the session this refuses.
pub fn refuse_remote_rest_handoff_under_third_party_grant(
    grant: ThirdPartyGrantPresence,
    target: &str,
) -> Result<(), HandoffRefusal> {
    match grant {
        ThirdPartyGrantPresence::Absent => Ok(()),
        ThirdPartyGrantPresence::Present => Err(HandoffRefusal::ThirdPartyGrant {
            target: target.to_string(),
        }),
    }
}

/// Refuse a hand-off whose Extension bundle is `size` bytes as sent when that
/// is over [`HANDOFF_EXTENSION_BUNDLE_MAX_BYTES`] (decision 20). `selection`
/// names the selection the bundle delivers ([`describe_selection`]).
///
/// Each hand-off measures its own bundle in the form it puts on the wire, so
/// the bytes counted are the bytes sent.
pub fn refuse_oversized_handoff_bundle(
    target: &str,
    selection: &str,
    size: usize,
) -> Result<(), HandoffRefusal> {
    if size <= HANDOFF_EXTENSION_BUNDLE_MAX_BYTES {
        return Ok(());
    }
    Err(HandoffRefusal::OversizedBundle {
        target: target.to_string(),
        selection: selection.to_string(),
        size,
        cap: HANDOFF_EXTENSION_BUNDLE_MAX_BYTES,
    })
}

/// The selection a remote REST hand-off delivers as its target's `extensions`,
/// checked against the cap.
///
/// A remote REST hand-off delivers the selection unresolved, as the target
/// task's `extensions`, which the target server resolves at its own launch
/// (rule 11). Its bundle is that `extensions` object, measured as the JSON it
/// is serialized to in the target's request body. `None` (no selection) and
/// an empty request deliver nothing and pass.
pub fn remote_rest_handoff_extensions(
    target: &str,
    extras: Option<&ExtensionsRequest>,
) -> Result<Option<ExtensionsRequest>, HandoffRefusal> {
    let Some(extras) = extras.filter(|extras| **extras != ExtensionsRequest::default()) else {
        return Ok(None);
    };
    let selection = describe_selection(extras);
    let bytes = serde_json::to_vec(extras).map_err(|error| HandoffRefusal::Undeliverable {
        target: target.to_string(),
        selection: selection.clone(),
        reason: format!("it cannot be serialized: {error}"),
    })?;
    refuse_oversized_handoff_bundle(target, &selection, bytes.len())?;
    Ok(Some(extras.clone()))
}

/// Name a selection for a refusal: its `with` references, its `without`
/// names and each role's, e.g. `with stripe-finance, repo-stats@1.2.0;
/// without spec-review; role reviewer with gamma`. Option values are not
/// printed (one may be large, and a `secret-ref` value names a credential).
pub fn describe_selection(extras: &ExtensionsRequest) -> String {
    let mut parts = Vec::new();
    let with: Vec<String> = extras.with.iter().map(|entry| entry.reference()).collect();
    if !with.is_empty() {
        parts.push(format!("with {}", with.join(", ")));
    }
    if !extras.without.is_empty() {
        parts.push(format!("without {}", extras.without.join(", ")));
    }
    for (role, selection) in &extras.roles {
        let with: Vec<String> = selection.with.iter().map(|entry| entry.reference()).collect();
        let mut role_parts = Vec::new();
        if !with.is_empty() {
            role_parts.push(format!("with {}", with.join(", ")));
        }
        if !selection.without.is_empty() {
            role_parts.push(format!("without {}", selection.without.join(", ")));
        }
        if !role_parts.is_empty() {
            parts.push(format!("role {role} {}", role_parts.join(" ")));
        }
    }
    if parts.is_empty() {
        "no Extensions".to_string()
    } else {
        parts.join("; ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::{ExtensionsWithEntry, RoleExtensionsRequest};

    fn with_option_of(len: usize) -> ExtensionsRequest {
        let mut entry = ExtensionsWithEntry::name("repo-stats");
        entry.options = Some(std::iter::once(("blob".to_string(), "x".repeat(len))).collect());
        ExtensionsRequest {
            with: vec![entry],
            ..ExtensionsRequest::default()
        }
    }

    /// The cap is measured on the bytes the target's `extensions` serializes to:
    /// a bundle of exactly 1 MiB is delivered, one byte more is refused,
    /// naming the selection and the cap.
    #[test]
    fn the_remote_rest_bundle_is_capped_at_one_mib_as_sent() {
        let overhead = serde_json::to_vec(&with_option_of(0)).unwrap().len();
        let at_cap = with_option_of(HANDOFF_EXTENSION_BUNDLE_MAX_BYTES - overhead);
        assert_eq!(
            serde_json::to_vec(&at_cap).unwrap().len(),
            HANDOFF_EXTENSION_BUNDLE_MAX_BYTES
        );
        assert_eq!(
            remote_rest_handoff_extensions("http://target", Some(&at_cap)).unwrap(),
            Some(at_cap.clone())
        );

        let over = with_option_of(HANDOFF_EXTENSION_BUNDLE_MAX_BYTES - overhead + 1);
        let refused = remote_rest_handoff_extensions("http://target", Some(&over)).unwrap_err();
        assert_eq!(
            refused,
            HandoffRefusal::OversizedBundle {
                target: "http://target".to_string(),
                selection: "with repo-stats".to_string(),
                size: HANDOFF_EXTENSION_BUNDLE_MAX_BYTES + 1,
                cap: HANDOFF_EXTENSION_BUNDLE_MAX_BYTES,
            }
        );
        let message = refused.to_string();
        assert!(message.contains("repo-stats"), "{message}");
        assert!(message.contains("1048576"), "{message}");
        assert!(
            !message.contains("xxxx"),
            "an option value is not printed: {message}"
        );
    }

    /// No selection, and an empty one, deliver nothing.
    #[test]
    fn an_empty_selection_delivers_nothing() {
        assert_eq!(remote_rest_handoff_extensions("t", None).unwrap(), None);
        assert_eq!(
            remote_rest_handoff_extensions("t", Some(&ExtensionsRequest::default())).unwrap(),
            None
        );
    }

    #[test]
    fn a_third_party_grant_refuses_a_remote_rest_handoff_and_its_absence_does_not() {
        refuse_remote_rest_handoff_under_third_party_grant(
            ThirdPartyGrantPresence::Absent,
            "http://target",
        )
        .expect("a trusted session is handed off");
        let refused = refuse_remote_rest_handoff_under_third_party_grant(
            ThirdPartyGrantPresence::Present,
            "http://target",
        )
        .unwrap_err();
        let message = refused.to_string();
        assert!(message.contains("third-party grant"), "{message}");
        assert!(message.contains("decision 18"), "{message}");
        assert!(message.contains("http://target"), "{message}");
    }

    #[test]
    fn a_selection_is_named_with_its_removals_and_roles() {
        let extras = ExtensionsRequest {
            with: vec![
                ExtensionsWithEntry::name("stripe-finance"),
                ExtensionsWithEntry::from("repo-stats@1.2.0".to_string()),
            ],
            without: vec!["spec-review".to_string()],
            roles: std::iter::once((
                "reviewer".to_string(),
                RoleExtensionsRequest {
                    with: vec![ExtensionsWithEntry::name("gamma")],
                    without: Vec::new(),
                },
            ))
            .collect(),
        };
        assert_eq!(
            describe_selection(&extras),
            "with stripe-finance, repo-stats@1.2.0; without spec-review; role reviewer with gamma"
        );
    }
}
