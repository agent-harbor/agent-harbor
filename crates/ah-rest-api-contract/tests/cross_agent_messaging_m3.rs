// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-Agent and Human Messaging (Session-Sharing **M3**) directory-resolution
//! and policy verification.
//!
//! @tag session-sharing
//! @tag cross-agent-messaging
//! @spec specs/Public/Cross-Agent-Messaging.md

use std::collections::BTreeMap;

use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
};
use ah_rest_api_contract::ParticipantTrust;
use ah_rest_api_contract::cross_agent_messaging::{
    ApprovalRoute, CapabilityAgent, Directory, HoldReason, MessagePolicyInput, OrgMember,
    PolicyDecision, RecipientClass, RejectReason, ResolvedTarget, StandingAgent,
    evaluate_message_policy, parse_recipient,
};

fn feature(name: &str) -> FeatureDescriptor {
    FeatureDescriptor {
        name: FeatureName::new(name).unwrap(),
        version: "1.0.0".to_string(),
        attributes: BTreeMap::new(),
        scope: FeatureScope::SystemWide,
        health: FeatureHealth::Available,
    }
}

fn sample_directory() -> Directory {
    Directory {
        capability_agents: vec![
            CapabilityAgent {
                session_id: "win-builder-1".to_string(),
                display_name: "Windows Builder 1".to_string(),
                features: vec![feature("os.windows")],
                reachable: true,
            },
            CapabilityAgent {
                // A second Windows builder — the directory returns the set.
                session_id: "win-builder-2".to_string(),
                display_name: "Windows Builder 2".to_string(),
                features: vec![feature("os.windows")],
                reachable: true,
            },
            CapabilityAgent {
                // Unreachable: must be absent from resolution.
                session_id: "win-builder-3".to_string(),
                display_name: "Windows Builder 3 (offline)".to_string(),
                features: vec![feature("os.windows")],
                reachable: false,
            },
            CapabilityAgent {
                session_id: "linux-builder".to_string(),
                display_name: "Linux Builder".to_string(),
                features: vec![feature("os.linux")],
                reachable: true,
            },
        ],
        standing_agents: vec![StandingAgent {
            session_id: "staging-owner".to_string(),
            display_name: "Staging Deploy Owner".to_string(),
            responsibility: "staging-deploy".to_string(),
            production: true,
            reachable: true,
        }],
        org_members: vec![OrgMember {
            ah_user_id: "u-dana".to_string(),
            display_name: "Dana".to_string(),
            roles: vec!["sre".to_string()],
            responsibilities: vec!["on-call".to_string()],
            channel: Some("slack".to_string()),
            reachable: true,
        }],
        ..Directory::default()
    }
}

/// test_recipient_resolved_by_capability_and_responsibility
///
/// `os=windows` resolves to agents on executors advertising that feature (and
/// only the reachable ones); a responsibility label resolves to the owning
/// standing agent; unreachable or non-matching recipients are absent.
#[test]
fn test_recipient_resolved_by_capability_and_responsibility() {
    let dir = sample_directory();

    // by_capability: os=windows → the two reachable Windows builders, not the
    // offline one and not the Linux builder.
    let windows = dir.resolve(&parse_recipient("os=windows").unwrap());
    let mut resolved_sessions: Vec<String> = windows
        .iter()
        .map(|r| match &r.target {
            ResolvedTarget::AgentSession { session_id, .. } => session_id.clone(),
            other => panic!("expected agent session, got {other:?}"),
        })
        .collect();
    resolved_sessions.sort();
    assert_eq!(resolved_sessions, ["win-builder-1", "win-builder-2"]);

    // by_responsibility: staging-deploy → the owning standing agent, flagged
    // production so policy defaults it to the approval gate.
    let staging = dir.resolve(&parse_recipient("staging-deploy").unwrap());
    assert_eq!(staging.len(), 1);
    assert_eq!(
        staging[0].recipient_class(),
        RecipientClass::ProductionOwnerAgent
    );

    // by_role: role:sre → the person, reached via Notification Routing.
    let sre = dir.resolve(&parse_recipient("role:sre").unwrap());
    assert_eq!(sre.len(), 1);
    assert!(sre[0].is_human());
    match &sre[0].target {
        ResolvedTarget::Human {
            ah_user_id,
            channel,
            ..
        } => {
            assert_eq!(ah_user_id, "u-dana");
            assert_eq!(channel.as_deref(), Some("slack"));
        }
        other => panic!("expected human, got {other:?}"),
    }

    // Unreachable / unmatched: no match at all is an empty set (never an error).
    assert!(dir.resolve(&parse_recipient("os=freebsd").unwrap()).is_empty());
    assert!(dir.resolve(&parse_recipient("role:cfo").unwrap()).is_empty());
}

/// test_message_policy_and_approval_gate_enforced
///
/// An under-granted category send is held and routed to the Manager; a human /
/// production recipient's message enters the approval queue; budget/loop caps
/// reject runaway chains. A properly-granted resource-agent send delivers.
#[test]
fn test_message_policy_and_approval_gate_enforced() {
    let base = MessagePolicyInput {
        category: None,
        granted_categories: vec!["build.run".to_string()],
        recipient_class: RecipientClass::ResourceAgent,
        advisory: false,
        budget_remaining: 8,
        depth: 0,
        max_depth: 4,
        fanout: 0,
        max_fanout: 4,
        cross_trust_boundary: false,
    };

    // Granted resource-agent send → deliver trusted.
    assert_eq!(
        evaluate_message_policy(&MessagePolicyInput {
            category: Some("build.run".to_string()),
            ..base.clone()
        }),
        PolicyDecision::Deliver {
            trust: ParticipantTrust::Trusted
        }
    );

    // Under-granted category → held, routed to the Manager (not silently sent).
    assert_eq!(
        evaluate_message_policy(&MessagePolicyInput {
            category: Some("spend.approve".to_string()),
            ..base.clone()
        }),
        PolicyDecision::HoldForApproval {
            route: ApprovalRoute::Manager,
            reason: HoldReason::UnderGranted
        }
    );

    // Human recipient → approval gate (an approver), even with no category.
    assert_eq!(
        evaluate_message_policy(&MessagePolicyInput {
            recipient_class: RecipientClass::Human,
            ..base.clone()
        }),
        PolicyDecision::HoldForApproval {
            route: ApprovalRoute::Approver,
            reason: HoldReason::HumanRecipient
        }
    );

    // Production-owning agent → approval gate.
    assert_eq!(
        evaluate_message_policy(&MessagePolicyInput {
            recipient_class: RecipientClass::ProductionOwnerAgent,
            ..base.clone()
        }),
        PolicyDecision::HoldForApproval {
            route: ApprovalRoute::Approver,
            reason: HoldReason::ProductionRecipient
        }
    );

    // --advisory forces the gate for an otherwise-deliverable resource agent.
    assert_eq!(
        evaluate_message_policy(&MessagePolicyInput {
            advisory: true,
            ..base.clone()
        }),
        PolicyDecision::HoldForApproval {
            route: ApprovalRoute::Approver,
            reason: HoldReason::Advisory
        }
    );

    // Budget exhausted and loop caps reject runaway chains — before any gate.
    assert_eq!(
        evaluate_message_policy(&MessagePolicyInput {
            budget_remaining: 0,
            ..base.clone()
        }),
        PolicyDecision::Reject {
            reason: RejectReason::BudgetExhausted
        }
    );
    assert_eq!(
        evaluate_message_policy(&MessagePolicyInput {
            depth: 4,
            ..base.clone()
        }),
        PolicyDecision::Reject {
            reason: RejectReason::DepthCapExceeded
        }
    );
    assert_eq!(
        evaluate_message_policy(&MessagePolicyInput { fanout: 4, ..base }),
        PolicyDecision::Reject {
            reason: RejectReason::FanoutCapExceeded
        }
    );

    // Cross-trust-boundary delivery is framed untrusted.
    assert_eq!(
        evaluate_message_policy(&MessagePolicyInput {
            category: None,
            granted_categories: vec![],
            recipient_class: RecipientClass::ResourceAgent,
            advisory: false,
            budget_remaining: 8,
            depth: 0,
            max_depth: 4,
            fanout: 0,
            max_fanout: 4,
            cross_trust_boundary: true,
        }),
        PolicyDecision::Deliver {
            trust: ParticipantTrust::Untrusted
        }
    );
}
