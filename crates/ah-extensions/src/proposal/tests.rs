// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for approval proposals. They run on the real filesystem (temporary
//! directories), the real manifest schema and the real org-context resolver;
//! nothing is mocked. The proposals' effect on an external connector is
//! exercised end to end by the REST server's and the CLI's tests against a
//! local stub MCP server; here nothing is ever sent anywhere.

use std::sync::Arc;

use ah_org_context::{OrgContext, parse_lenient};
use serde_json::json;

use super::*;
use crate::test_support::{
    CMS_PUBLISHER_TOML, LEGAL_ESIGN_TOML, STRIPE_FINANCE_TOML, connector_policy,
};

const ORG: &str = r#"
schema = "ah.org-context.v1"

[[roles]]
id = "founder"
grants = ["*"]

[[roles]]
id = "finance_lead"
grants = ["spend.approve", "task.create"]

[[roles]]
id = "marketing_lead"
grants = ["publication.approve"]

[[roles]]
id = "counsel"
grants = ["legal.approve"]

[[roles]]
id = "auditor"
grants = ["spend.approve"]

[[roles]]
id = "intern"
grants = ["task.create"]

[[people]]
id = "ana"
roles = ["finance_lead"]
ah_user_ids = ["acct-ana"]

[[people]]
id = "zed"
roles = ["founder"]
ah_user_ids = ["acct-zed"]

[[people]]
id = "mia"
roles = ["marketing_lead"]

[[people]]
id = "lex"
roles = ["counsel"]

[[people]]
id = "ian"
roles = ["intern"]

[[people]]
id = "ava"
roles = ["auditor"]

[escalation]
"spend.approve" = ["finance_lead", "founder"]
"publication.approve" = ["marketing_lead", "founder"]
"legal.approve" = ["counsel", "founder"]
default = ["founder"]

[spend]
finance_lead = { monthly_usd = 200 }
founder = { monthly_usd = "unlimited" }
"#;

fn org() -> OrgContext {
    parse_lenient(ORG).expect("test org parses")
}

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-11-05T10:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn approver(person: &str) -> Approver {
    Approver {
        subject: format!("acct-{person}"),
        person: Some(person.to_string()),
    }
}

struct Fixture {
    workspace: tempfile::TempDir,
    _ledger_dir: tempfile::TempDir,
    ledger: ProposalLedger,
}

fn fixture() -> Fixture {
    let workspace = tempfile::tempdir().unwrap();
    let ledger_dir = tempfile::tempdir().unwrap();
    let ledger = ProposalLedger::open(ledger_dir.path().join("proposals")).unwrap();
    Fixture {
        workspace,
        _ledger_dir: ledger_dir,
        ledger,
    }
}

fn hold(
    fx: &Fixture,
    org: &OrgContext,
    manifest: &str,
    tool: &str,
    arguments: Value,
) -> Result<HeldProposal, ProposalError> {
    let policy = connector_policy(manifest);
    hold_write_gated_call(
        HoldRequest {
            extension: "stripe-finance",
            policy: &policy,
            tool,
            arguments,
            session_id: Some("session-1"),
            supporting_documents: vec!["departments/finance/inbox/stripe/ch_123.json".to_string()],
            workspace_root: fx.workspace.path(),
        },
        &HoldContext {
            org,
            ledger: &fx.ledger,
            now: now(),
        },
    )
}

#[test]
fn proposal_ids_are_ulids_and_are_validated_before_use_in_a_path() {
    let id = new_proposal_id(now());
    assert!(is_proposal_id(&id), "{id}");
    assert_eq!(id.len(), 31);
    assert_ne!(id, new_proposal_id(now()), "random part differs");
    // ids sort by creation time
    let later = new_proposal_id(now() + chrono::Duration::seconds(5));
    assert!(id < later);
    for bad in [
        "",
        "prop_",
        "prop_../../etc/passwd",
        "prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B7",
        "prop_01jd3z5q8r9t0v1w2x3y4z5a6b",
        "prop_81JD3Z5Q8R9T0V1W2X3Y4Z5A6B",
        "prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6I",
        "../prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B",
        "01JD3Z5Q8R9T0V1W2X3Y4Z5A6B",
    ] {
        assert!(!is_proposal_id(bad), "{bad:?}");
    }
}

#[test]
fn the_amount_is_taken_strictly_from_a_json_number() {
    let args = json!({ "amount_usd": 150.5, "invoice": { "total_usd": 12 } });
    assert_eq!(extract_amount(&args, "$.amount_usd"), Ok(150.5));
    assert_eq!(extract_amount(&args, "$.invoice.total_usd"), Ok(12.0));
    assert_eq!(
        extract_amount(&json!({ "amount_usd": 0 }), "$.amount_usd"),
        Ok(0.0)
    );
    let missing = |args: Value| extract_amount(&args, "$.amount_usd");
    assert!(matches!(missing(json!({})), Err(AmountError::Missing(_))));
    assert!(matches!(
        missing(json!({ "amount": 1 })),
        Err(AmountError::Missing(_))
    ));
    assert!(matches!(
        missing(json!({ "amount_usd": null })),
        Err(AmountError::NotANumber(_))
    ));
    assert!(matches!(
        missing(json!({ "amount_usd": "150" })),
        Err(AmountError::NotANumber(_))
    ));
    assert!(matches!(
        missing(json!({ "amount_usd": true })),
        Err(AmountError::NotANumber(_))
    ));
    assert!(matches!(
        missing(json!({ "amount_usd": [150] })),
        Err(AmountError::NotANumber(_))
    ));
    assert!(matches!(
        missing(json!({ "amount_usd": -1 })),
        Err(AmountError::OutOfRange(_))
    ));
    assert!(matches!(
        missing(json!({ "amount_usd": 1e300 })),
        Err(AmountError::OutOfRange(_))
    ));
    assert!(matches!(
        extract_amount(&json!({ "invoice": 5 }), "$.invoice.total_usd"),
        Err(AmountError::Missing(_))
    ));
}

#[test]
fn a_spend_is_routed_to_the_first_level_whose_envelope_covers_it() {
    let org = org();
    let small = compute_routing(&org, RequestCategory::SpendApprove, Some(150.0));
    assert_eq!(small.chain, ["finance_lead", "founder"]);
    assert_eq!(small.outcome, RoutingOutcome::Routed);
    assert_eq!(small.notify_level, Some(0), "within ana's $200");
    assert_eq!(small.levels[0].covering, ["ana"]);

    let large = compute_routing(&org, RequestCategory::SpendApprove, Some(5000.0));
    assert_eq!(
        large.notify_level,
        Some(1),
        "over ana's envelope: escalated to the founder level"
    );
    assert!(large.levels[0].covering.is_empty());
    assert_eq!(large.levels[0].people, ["ana"]);
    assert_eq!(large.levels[1].covering, ["zed"]);

    // No amount: no envelope check, the first level.
    let none = compute_routing(&org, RequestCategory::PublicationApprove, None);
    assert_eq!(none.notify_level, Some(0));
    assert_eq!(none.levels[0].role, "marketing_lead");
}

#[test]
fn a_category_without_a_chain_routes_to_the_grant_holders() {
    // `legal.approve` has a chain here; strip it to leave only `default`...
    let mut org = org();
    org.escalation = None;
    let routing = compute_routing(&org, RequestCategory::SpendApprove, Some(150.0));
    assert!(routing.chain.is_empty());
    assert_eq!(routing.levels.len(), 1);
    assert_eq!(routing.levels[0].role, GRANT_HOLDERS_LEVEL);
    // founder (wildcard) holds it and covers; ana (finance_lead) and ava (auditor,
    // no envelope) hold it too.
    assert!(routing.levels[0].people.contains(&"zed".to_string()));
    assert!(routing.levels[0].people.contains(&"ana".to_string()));
    assert!(routing.levels[0].covering.contains(&"ana".to_string()));
    assert!(
        !routing.levels[0].covering.contains(&"ava".to_string()),
        "no envelope, no authority"
    );
    assert_eq!(routing.outcome, RoutingOutcome::Routed);
}

#[test]
fn an_exhausted_chain_routes_nowhere_and_a_solo_workspace_is_unrestricted() {
    let mut org = org();
    // Everybody in the chain has a small envelope.
    org.spend = Some(
        parse_lenient(&ORG.replace("monthly_usd = \"unlimited\"", "monthly_usd = 300"))
            .unwrap()
            .spend
            .unwrap(),
    );
    let routing = compute_routing(&org, RequestCategory::SpendApprove, Some(5000.0));
    assert_eq!(routing.outcome, RoutingOutcome::EnvelopeExhausted);
    assert_eq!(routing.notify_level, None);

    let solo = compute_routing(
        &ah_org_context::solo(),
        RequestCategory::SpendApprove,
        Some(5000.0),
    );
    assert_eq!(solo.outcome, RoutingOutcome::Unrestricted);
    assert!(solo.levels.is_empty());
}

#[test]
fn only_the_chain_or_a_grant_holder_may_decide_and_the_envelope_gates_approval() {
    let fx = fixture();
    let org = org();
    let held = hold(
        &fx,
        &org,
        STRIPE_FINANCE_TOML,
        "stripe.refunds.create",
        json!({ "amount_usd": 150 }),
    )
    .unwrap();
    let record = &held.record;
    let ok = |person: &str, verdict| authorize_decision(&org, &approver(person), record, verdict);
    assert_eq!(
        ok("ana", Verdict::Approve),
        Ok(()),
        "chain level 0, within her envelope"
    );
    assert_eq!(
        ok("zed", Verdict::Approve),
        Ok(()),
        "chain level 1, unlimited"
    );
    // ava holds the grant but is in no chain level and has no envelope.
    assert!(matches!(
        ok("ava", Verdict::Approve),
        Err(DecisionError::SpendEnvelopeExceeded { .. })
    ));
    assert_eq!(
        ok("ava", Verdict::Reject),
        Ok(()),
        "rejecting a spend needs no envelope"
    );
    // ian holds neither the grant nor a chain role.
    assert!(matches!(
        ok("ian", Verdict::Approve),
        Err(DecisionError::NotAuthorized(_))
    ));
    assert!(matches!(
        ok("ian", Verdict::Reject),
        Err(DecisionError::NotAuthorized(_))
    ));
    // An identity bound to nobody decides nothing.
    let stranger = Approver {
        subject: "someone".into(),
        person: None,
    };
    assert!(matches!(
        authorize_decision(&org, &stranger, record, Verdict::Approve),
        Err(DecisionError::NotAuthorized(_))
    ));
    // A solo workspace is unrestricted: the one local user decides.
    assert_eq!(
        authorize_decision(&ah_org_context::solo(), &stranger, record, Verdict::Approve),
        Ok(())
    );
}

#[test]
fn an_amount_over_the_approvers_envelope_is_refused_and_escalated_not_approved() {
    let fx = fixture();
    let org = org();
    let held = hold(
        &fx,
        &org,
        STRIPE_FINANCE_TOML,
        "stripe.refunds.create",
        json!({ "amount_usd": 5000 }),
    )
    .unwrap();
    // Routed past ana straight to the founder level at hold time.
    assert_eq!(held.record.routing.notify_level, Some(1));
    assert_eq!(
        held.notices.iter().map(|n| n.recipient.clone()).collect::<Vec<_>>(),
        [NoticeRecipient::User("acct-zed".to_string())]
    );
    // ana tries anyway: refused, with the escalation named.
    let error = authorize_decision(&org, &approver("ana"), &held.record, Verdict::Approve)
        .expect_err("over her envelope");
    assert_eq!(
        error,
        DecisionError::SpendEnvelopeExceeded {
            amount_usd: 5000.0,
            category: "spend.approve".to_string(),
            escalate_to: Some("founder".to_string()),
        }
    );
    let (escalation, notices) = escalation_for(&org, &held.record, &approver("ana"), &error, now())
        .expect("an over-envelope refusal escalates");
    assert_eq!(escalation.to_role.as_deref(), Some("founder"));
    assert_eq!(escalation.from_person.as_deref(), Some("ana"));
    assert_eq!(notices.len(), 1);
    assert_eq!(
        notices[0].recipient,
        NoticeRecipient::User("acct-zed".to_string())
    );
    assert!(notices[0].title.starts_with("Escalated approval requested"));
    assert_eq!(notices[0].extras["escalated"], true);
    assert!(notices[0].idempotency_key.contains("escalation"));
    // zed can approve.
    assert_eq!(
        authorize_decision(&org, &approver("zed"), &held.record, Verdict::Approve),
        Ok(())
    );
    // A refusal that is not about the envelope escalates nothing.
    let not_authorized = DecisionError::NotAuthorized("no".into());
    assert!(escalation_for(&org, &held.record, &approver("ian"), &not_authorized, now()).is_none());
}

#[test]
fn a_write_gated_call_writes_the_artifact_records_the_proposal_and_notifies_the_chain() {
    let fx = fixture();
    let org = org();
    let held = hold(
        &fx,
        &org,
        STRIPE_FINANCE_TOML,
        "stripe.refunds.create",
        json!({ "amount_usd": 150, "charge": "ch_123", "note": "```evil\n# injected" }),
    )
    .unwrap();
    let record = &held.record;
    assert!(is_proposal_id(&record.id));
    assert_eq!(record.status, ProposalStatus::Pending);
    assert_eq!(record.amount_usd, Some(150.0));
    assert_eq!(record.department, "finance");
    assert_eq!(
        record.artifact_path,
        format!("departments/finance/outbox/refunds/{}.md", record.id)
    );
    // The structured answer the agent receives.
    let answer = held.agent_answer();
    assert_eq!(answer["status"], "proposal_queued");
    assert_eq!(answer["proposal_id"], record.id.as_str());
    assert_eq!(answer["artifact_path"], record.artifact_path.as_str());

    // The artifact exists inside the workspace and says what the spec lists.
    let text = std::fs::read_to_string(fx.workspace.path().join(&record.artifact_path)).unwrap();
    assert!(text.starts_with(&artifact::marker_line(&record.id)));
    assert!(text.contains("`stripe.refunds.create`") && text.contains("`spend.approve`"));
    assert!(text.contains("150.00") && text.contains("`$.amount_usd`"));
    assert!(text.contains("`session-1`"));
    assert!(text.contains("`departments/finance/inbox/stripe/ch_123.json`"));
    assert!(text.contains("\"charge\": \"ch_123\""));
    assert!(text.contains("`finance_lead` > `founder`"));
    assert!(text.contains("Routed to: `finance_lead` (`ana`)"));
    // A payload cannot break out of its fence into the page's structure: the
    // fence is longer than any backtick run the payload contains.
    let fence_line = text
        .lines()
        .find(|l| l.starts_with("````") && l.ends_with("json"))
        .expect("a 4+ backtick json fence");
    assert!(fence_line.len() >= 6, "{fence_line}");
    // Rendering is deterministic for a record.
    assert_eq!(artifact::render(record), text);

    // Recorded durably, and the ledger copy is the authority.
    assert_eq!(&fx.ledger.get(&record.id).unwrap(), record);

    // Notified: the finance lead's account, a DraftApproval-shaped notice.
    assert_eq!(held.notices.len(), 1);
    let notice = &held.notices[0];
    assert_eq!(
        notice.recipient,
        NoticeRecipient::User("acct-ana".to_string())
    );
    assert_eq!(notice.correlation_id, record.id);
    assert!(notice.title.contains("stripe.refunds.create") && notice.title.contains("150.00"));
    assert_eq!(notice.extras["approval_category"], "spend.approve");
    assert_eq!(
        notice.extras["escalation_chain"],
        json!(["finance_lead", "founder"])
    );
    assert_eq!(notice.extras["level"], "finance_lead");
}

#[test]
fn a_person_without_an_account_is_notified_by_role_and_a_solo_workspace_by_the_fixed_role() {
    let fx = fixture();
    let held = hold(
        &fx,
        &org(),
        CMS_PUBLISHER_TOML,
        "cms.publish_post",
        json!({ "slug": "hello" }),
    )
    .unwrap();
    assert_eq!(held.record.approval_category, "publication.approve");
    assert_eq!(held.record.amount_usd, None);
    assert_eq!(
        held.notices.iter().map(|n| n.recipient.clone()).collect::<Vec<_>>(),
        [NoticeRecipient::Role("marketing_lead".to_string())],
        "mia has no AH account: the role is notified"
    );
    assert!(held.record.artifact_path.starts_with("departments/marketing/outbox/posts/"));

    let solo = hold(
        &fx,
        &ah_org_context::solo(),
        CMS_PUBLISHER_TOML,
        "cms.publish_post",
        json!({}),
    )
    .unwrap();
    assert_eq!(solo.record.routing.outcome, RoutingOutcome::Unrestricted);
    assert_eq!(
        solo.notices.iter().map(|n| n.recipient.clone()).collect::<Vec<_>>(),
        [NoticeRecipient::Role(SOLO_APPROVER_ROLE.to_string())]
    );

    // legal.approve carries no envelope gate: counsel approves with no spend authority.
    let legal = hold(
        &fx,
        &org(),
        LEGAL_ESIGN_TOML,
        "esign.envelopes.send",
        json!({ "envelope": "msa-17" }),
    )
    .unwrap();
    assert_eq!(legal.record.routing.levels[0].role, "counsel");
    assert_eq!(
        authorize_decision(&org(), &approver("lex"), &legal.record, Verdict::Approve),
        Ok(())
    );
}

#[test]
fn a_call_the_policy_does_not_gate_is_not_held() {
    let fx = fixture();
    for (tool, fragment) in [
        ("stripe.balance.get", "read-only"),
        ("stripe.payouts.create", "forbidden"),
        ("stripe.unknown", "no tier"),
    ] {
        let err = hold(&fx, &org(), STRIPE_FINANCE_TOML, tool, json!({})).expect_err(tool);
        assert!(matches!(err, ProposalError::NotWriteGated { .. }), "{err}");
        assert!(err.to_string().contains(fragment), "{err}");
    }
    assert!(
        !fx.workspace.path().join("departments").exists(),
        "nothing was written"
    );
    assert!(fx.ledger.list().unwrap().is_empty());
}

#[test]
fn a_missing_or_malformed_amount_fails_closed_and_leaves_nothing() {
    let fx = fixture();
    for arguments in [
        json!({}),
        json!({ "amount_usd": "150" }),
        json!({ "amount_usd": null }),
        json!({ "amount_usd": -5 }),
        json!({ "amount_usd": 1e300 }),
    ] {
        let err = hold(
            &fx,
            &org(),
            STRIPE_FINANCE_TOML,
            "stripe.refunds.create",
            arguments.clone(),
        )
        .expect_err("no valid amount");
        assert!(
            matches!(err, ProposalError::Amount(_)),
            "{arguments}: {err}"
        );
    }
    // Not an object.
    let err = hold(
        &fx,
        &org(),
        STRIPE_FINANCE_TOML,
        "stripe.refunds.create",
        json!([1, 2]),
    )
    .expect_err("array");
    assert!(matches!(err, ProposalError::InvalidArguments(_)), "{err}");
    let huge = json!({ "amount_usd": 1, "blob": "x".repeat(MAX_ARGUMENT_BYTES) });
    let err = hold(
        &fx,
        &org(),
        STRIPE_FINANCE_TOML,
        "stripe.refunds.create",
        huge,
    )
    .expect_err("too large");
    assert!(matches!(err, ProposalError::InvalidArguments(_)), "{err}");
    assert!(!fx.workspace.path().join("departments").exists());
    assert!(fx.ledger.list().unwrap().is_empty());
}

#[test]
fn a_tool_with_no_amount_field_is_not_envelope_checked() {
    let fx = fixture();
    let held = hold(
        &fx,
        &org(),
        STRIPE_FINANCE_TOML,
        "stripe.disputes.submit_evidence",
        json!({ "dispute": "dp_1" }),
    )
    .unwrap();
    assert_eq!(held.record.amount_usd, None);
    assert_eq!(held.record.routing.notify_level, Some(0));
}

#[test]
fn the_artifact_cannot_be_steered_outside_the_workspace() {
    let fx = fixture();
    let outside = tempfile::tempdir().unwrap();
    // The outbox is a symlink an agent planted, pointing outside the workspace.
    std::fs::create_dir_all(fx.workspace.path().join("departments/finance")).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            outside.path(),
            fx.workspace.path().join("departments/finance/outbox"),
        )
        .unwrap();
        let err = hold(
            &fx,
            &org(),
            STRIPE_FINANCE_TOML,
            "stripe.refunds.create",
            json!({ "amount_usd": 1 }),
        )
        .expect_err("escaping symlink");
        assert!(matches!(err, ProposalError::UnsafePath(_)), "{err}");
        assert_eq!(
            std::fs::read_dir(outside.path()).unwrap().count(),
            0,
            "nothing was written outside"
        );
        assert!(fx.ledger.list().unwrap().is_empty());
    }
    // A policy whose artifact_dir is unsafe (a manifest that skipped validation).
    let mut policy = connector_policy(STRIPE_FINANCE_TOML);
    for dir in ["../escape", "/abs/dir", "a/../../b", "", "a//b", "a\\b"] {
        policy.write_gated_tools[0].artifact_dir = dir.to_string();
        let err = hold_write_gated_call(
            HoldRequest {
                extension: "stripe-finance",
                policy: &policy,
                tool: "stripe.refunds.create",
                arguments: json!({ "amount_usd": 1 }),
                session_id: None,
                supporting_documents: vec![],
                workspace_root: fx.workspace.path(),
            },
            &HoldContext {
                org: &org(),
                ledger: &fx.ledger,
                now: now(),
            },
        )
        .expect_err(dir);
        assert!(
            matches!(err, ProposalError::UnsafePath(_)),
            "{dir:?}: {err}"
        );
    }
    // Cited documents are workspace-relative too.
    let policy = connector_policy(STRIPE_FINANCE_TOML);
    let err = hold_write_gated_call(
        HoldRequest {
            extension: "stripe-finance",
            policy: &policy,
            tool: "stripe.refunds.create",
            arguments: json!({ "amount_usd": 1 }),
            session_id: None,
            supporting_documents: vec!["../../etc/passwd".to_string()],
            workspace_root: fx.workspace.path(),
        },
        &HoldContext {
            org: &org(),
            ledger: &fx.ledger,
            now: now(),
        },
    )
    .expect_err("unsafe citation");
    assert!(matches!(err, ProposalError::UnsafePath(_)), "{err}");
}

#[test]
fn a_ledger_failure_leaves_no_artifact_behind() {
    let fx = fixture();
    // Make the ledger directory unwritable by removing it.
    std::fs::remove_dir_all(fx.ledger.dir()).unwrap();
    let err = hold(
        &fx,
        &org(),
        CMS_PUBLISHER_TOML,
        "cms.publish_post",
        json!({}),
    )
    .expect_err("ledger gone");
    assert!(matches!(err, ProposalError::Ledger(_)), "{err}");
    let outbox = fx.workspace.path().join("departments/marketing/outbox/posts");
    let leftovers: Vec<_> = std::fs::read_dir(&outbox).map(|d| d.collect()).unwrap_or_default();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn a_decision_is_once_and_approval_claims_the_effect_once() {
    let fx = fixture();
    let held = hold(
        &fx,
        &org(),
        STRIPE_FINANCE_TOML,
        "stripe.refunds.create",
        json!({ "amount_usd": 150 }),
    )
    .unwrap();
    let id = held.record.id.clone();

    // Two approvals race on the ledger: exactly one decides.
    let ledger = Arc::new(fx.ledger.clone());
    let winners: Vec<_> = (0..8)
        .map(|n| {
            let ledger = Arc::clone(&ledger);
            let id = id.clone();
            std::thread::spawn(move || {
                ledger
                    .update(&id, |record| {
                        record.decide(
                            &approver("ana"),
                            Verdict::Approve,
                            Some(&format!("n{n}")),
                            now(),
                        )
                    })
                    .unwrap()
                    .is_ok()
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect();
    assert_eq!(
        winners.iter().filter(|won| **won).count(),
        1,
        "exactly one approval wins: {winners:?}"
    );

    let record = fx.ledger.get(&id).unwrap();
    assert_eq!(record.status, ProposalStatus::Approved);
    assert!(matches!(
        record.execution,
        ExecutionState::Executing { attempts: 1, .. }
    ));
    assert!(record.decision.as_ref().unwrap().note.is_some());

    // A decision cannot be changed.
    let mut again = record.clone();
    assert!(matches!(
        again.decide(&approver("zed"), Verdict::Reject, Some("no"), now()),
        Err(DecisionError::AlreadyDecided {
            status: "approved",
            ..
        })
    ));

    // A live claim is not taken over; a lapsed one is, under the same key.
    let mut claim = record.clone();
    assert_eq!(
        claim.begin_execution(now()),
        Err(ExecutionClaimError::InProgress(id.clone()))
    );
    let later = now() + chrono::Duration::seconds(EXECUTION_CLAIM_LEASE_SECONDS + 1);
    claim.begin_execution(later).unwrap();
    assert!(matches!(
        claim.execution,
        ExecutionState::Executing { attempts: 2, .. }
    ));

    // Once executed, a replay is refused.
    let receipt = ExecutionReceipt {
        outcome: "effect_performed".into(),
        idempotency_key: id.clone(),
        status: Some(200),
        response: json!({ "ok": true }),
        at: rfc3339(now()),
        attempts: 1,
    };
    let mut done = record.clone();
    done.record_execution(ExecutionState::Executed {
        receipt: receipt.clone(),
    });
    assert_eq!(
        done.begin_execution(later),
        Err(ExecutionClaimError::AlreadyExecuted(id.clone()))
    );
    assert_eq!(done.receipt(), Some(&receipt));

    // A send that never left is retryable; a refused one is not; an unknown
    // outcome can be resumed (the caller then re-sends only if it is safe).
    let mut failed = record.clone();
    failed.record_execution(ExecutionState::Failed {
        receipt: ExecutionReceipt {
            outcome: "dispatch_failed".into(),
            ..receipt.clone()
        },
        retryable: true,
    });
    failed.begin_execution(now()).unwrap();
    let mut refused = record.clone();
    refused.record_execution(ExecutionState::Failed {
        receipt: ExecutionReceipt {
            outcome: "execution_failed".into(),
            status: Some(402),
            ..receipt
        },
        retryable: false,
    });
    assert_eq!(
        refused.begin_execution(now()),
        Err(ExecutionClaimError::FailedPermanently(id.clone()))
    );
    let mut unknown = record;
    unknown.record_execution(ExecutionState::Ambiguous {
        since: rfc3339(now()),
        reason: "timeout".into(),
        attempts: 1,
    });
    unknown.begin_execution(now()).unwrap();

    // A pending or rejected proposal has no effect to claim.
    let mut pending = held.record.clone();
    assert!(matches!(
        pending.begin_execution(now()),
        Err(ExecutionClaimError::NotApproved {
            status: "pending",
            ..
        })
    ));
    pending
        .decide(&approver("ana"), Verdict::Reject, Some("duplicate"), now())
        .unwrap();
    assert_eq!(pending.execution, ExecutionState::NotStarted);
    assert!(matches!(
        pending.begin_execution(now()),
        Err(ExecutionClaimError::NotApproved {
            status: "rejected",
            ..
        })
    ));
}

#[test]
fn the_decision_and_the_receipt_are_appended_to_the_artifact_only() {
    let fx = fixture();
    let held = hold(
        &fx,
        &org(),
        STRIPE_FINANCE_TOML,
        "stripe.refunds.create",
        json!({ "amount_usd": 150 }),
    )
    .unwrap();
    let mut record = held.record;
    let path = fx.workspace.path().join(&record.artifact_path);
    let before = std::fs::read_to_string(&path).unwrap();

    record
        .decide(
            &approver("ana"),
            Verdict::Approve,
            Some("ok\n# Heading injected"),
            now(),
        )
        .unwrap();
    artifact::append_section(
        &record,
        &artifact::render_decision(&record, record.decision.as_ref().unwrap()),
    )
    .unwrap();
    let receipt = ExecutionReceipt {
        outcome: "effect_performed".into(),
        idempotency_key: record.id.clone(),
        status: Some(200),
        response: json!({ "result": { "content": [{ "type": "text", "text": "performed ```x" }] } }),
        at: rfc3339(now()),
        attempts: 1,
    };
    artifact::append_section(&record, &artifact::render_receipt(&receipt)).unwrap();

    let after = std::fs::read_to_string(&path).unwrap();
    assert!(
        after.starts_with(&before),
        "the original content is untouched; sections are appended"
    );
    assert!(after.contains("## Decision") && after.contains("**approved**"));
    assert!(after.contains("`ana` (account `acct-ana`)"));
    assert!(
        after.contains("> ok # Heading injected"),
        "a note is one quoted line, never a heading:\n{after}"
    );
    assert!(
        after.contains("## Execution receipt") && after.contains("- Outcome: `effect_performed`")
    );
    assert!(after.contains(&format!("- Idempotency key: `{}`", record.id)));
    assert!(after.contains("Receiver status: 200"));
}

#[cfg(unix)]
#[test]
fn an_append_refuses_a_symlinked_or_foreign_artifact() {
    let fx = fixture();
    let held = hold(
        &fx,
        &org(),
        CMS_PUBLISHER_TOML,
        "cms.publish_post",
        json!({}),
    )
    .unwrap();
    let record = held.record;
    let path = fx.workspace.path().join(&record.artifact_path);
    let target = fx.workspace.path().join("precious.txt");
    std::fs::write(&target, "do not touch\n").unwrap();

    // The agent replaces the artifact with a symlink to another file.
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&target, &path).unwrap();
    assert!(artifact::append_section(&record, "\n## Decision\n").is_err());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "do not touch\n");

    // ...or with a different regular file.
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, "# not a proposal\n").unwrap();
    assert!(artifact::append_section(&record, "\n## Decision\n").is_err());
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "# not a proposal\n"
    );
}

#[test]
fn the_ledger_refuses_bad_ids_duplicates_and_tampered_entries() {
    let fx = fixture();
    let held = hold(
        &fx,
        &org(),
        CMS_PUBLISHER_TOML,
        "cms.publish_post",
        json!({}),
    )
    .unwrap();
    assert!(matches!(
        fx.ledger.get("../x"),
        Err(LedgerError::InvalidId(_))
    ));
    assert!(matches!(
        fx.ledger.get("prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B"),
        Err(LedgerError::NotFound(_))
    ));
    assert!(matches!(
        fx.ledger.insert(&held.record),
        Err(LedgerError::Exists(_))
    ));
    assert!(matches!(
        fx.ledger.update("prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B", |_| Ok::<(), ()>(())),
        Err(LedgerError::NotFound(_))
    ));
    // An entry whose content names a different id is corrupt, not served.
    let other = new_proposal_id(now());
    std::fs::copy(
        fx.ledger.dir().join(format!("{}.json", held.record.id)),
        fx.ledger.dir().join(format!("{other}.json")),
    )
    .unwrap();
    assert!(matches!(
        fx.ledger.get(&other),
        Err(LedgerError::Corrupt { .. })
    ));
    let listed = fx.ledger.list().unwrap();
    assert_eq!(listed.len(), 2);
    assert!(
        listed.iter().any(Result::is_err),
        "a corrupt entry is reported, not skipped"
    );
    // A failing change writes nothing.
    let before = fx.ledger.get(&held.record.id).unwrap();
    let outcome: Result<Result<(), &str>, _> = fx.ledger.update(&held.record.id, |record| {
        record.summary = "changed".into();
        Err("refused")
    });
    assert_eq!(outcome.unwrap(), Err("refused"));
    assert_eq!(fx.ledger.get(&held.record.id).unwrap(), before);
}
