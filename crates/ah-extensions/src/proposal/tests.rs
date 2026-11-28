// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for approval proposals. They run on the real filesystem (temporary
//! directories), the real manifest schema and the real org-context resolver;
//! nothing is mocked. The proposals' effect on an external connector is
//! exercised end to end by the REST server's and the CLI's tests against a
//! local stub MCP server; here nothing is ever sent anywhere.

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

/// Each test's own log (`test-logs/extension-proposals/` under the Cargo
/// target directory, as `AGENTS.md` "Test writing guidelines" requires): what
/// the test held and whether it passed. Its path is printed only on failure.
struct TestLog {
    file: std::fs::File,
    path: std::path::PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let target = std::env::var_os("CARGO_TARGET_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target")
            });
        let directory = target.join("test-logs/extension-proposals");
        std::fs::create_dir_all(&directory).expect("create the test-log directory");
        let (file, path) = tempfile::Builder::new()
            .prefix(&format!("{name}-"))
            .suffix(".log")
            .tempfile_in(&directory)
            .expect("create a unique test log")
            .keep()
            .expect("keep the test log");
        let log = Self { file, path };
        log.record(format_args!("test: {name}"));
        log
    }

    fn record(&self, args: std::fmt::Arguments<'_>) {
        use std::io::Write as _;
        let mut file = &self.file;
        file.write_fmt(args).expect("write the test log");
        file.write_all(b"\n").expect("write the test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        use std::io::Write as _;
        let failed = std::thread::panicking();
        let mut file = &self.file;
        let _ = writeln!(file, "{}", if failed { "FAILED" } else { "PASS" });
        if failed {
            // The runner's bounded failure report, not an application log.
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

struct Fixture {
    log: TestLog,
    workspace: tempfile::TempDir,
}

/// A workspace on the real filesystem; `test` names the test's log.
fn fixture(test: &str) -> Fixture {
    let fx = Fixture {
        log: TestLog::new(test),
        workspace: tempfile::tempdir().unwrap(),
    };
    fx.log.record(format_args!("workspace: {}", fx.workspace.path().display()));
    fx
}

fn hold(
    fx: &Fixture,
    org: &OrgContext,
    manifest: &str,
    tool: &str,
    arguments: Value,
) -> Result<HeldProposal, ProposalError> {
    let policy = connector_policy(manifest);
    fx.log.record(format_args!("hold {tool} {arguments}"));
    let held = hold_write_gated_call(
        HoldRequest {
            extension: "stripe-finance",
            policy: &policy,
            tool,
            arguments,
            session_id: Some("session-1"),
            supporting_documents: vec!["departments/finance/inbox/stripe/ch_123.json".to_string()],
            workspace_root: fx.workspace.path(),
        },
        &HoldContext { org, now: now() },
    );
    fx.log.record(format_args!("held: {held:#?}"));
    held
}

#[test]
fn proposal_ids_are_ulids_and_are_validated_before_use_in_a_path() {
    let _log = TestLog::new("proposal_ids_are_ulids_and_are_validated_before_use_in_a_path");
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
    let _log = TestLog::new("the_amount_is_taken_strictly_from_a_json_number");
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
    let _log = TestLog::new("a_spend_is_routed_to_the_first_level_whose_envelope_covers_it");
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
    let _log = TestLog::new("a_category_without_a_chain_routes_to_the_grant_holders");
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
    let _log =
        TestLog::new("an_exhausted_chain_routes_nowhere_and_a_solo_workspace_is_unrestricted");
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
    let fx = fixture("only_the_chain_or_a_grant_holder_may_decide_and_the_envelope_gates_approval");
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
    let fx = fixture("an_amount_over_the_approvers_envelope_is_refused_and_escalated_not_approved");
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
    let fx = fixture(
        "a_write_gated_call_writes_the_artifact_records_the_proposal_and_notifies_the_chain",
    );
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

    // The record survives the JSON round trip the proposal store keeps it in.
    let stored = serde_json::to_string(record).unwrap();
    assert_eq!(
        &serde_json::from_str::<ProposalRecord>(&stored).unwrap(),
        record
    );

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
    let fx = fixture(
        "a_person_without_an_account_is_notified_by_role_and_a_solo_workspace_by_the_fixed_role",
    );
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
    let fx = fixture("a_call_the_policy_does_not_gate_is_not_held");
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
}

#[test]
fn a_missing_or_malformed_amount_fails_closed_and_leaves_nothing() {
    let fx = fixture("a_missing_or_malformed_amount_fails_closed_and_leaves_nothing");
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
}

#[test]
fn a_tool_with_no_amount_field_is_not_envelope_checked() {
    let fx = fixture("a_tool_with_no_amount_field_is_not_envelope_checked");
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
    let fx = fixture("the_artifact_cannot_be_steered_outside_the_workspace");
    // The symlink target; the symlink case below is Unix-only.
    #[cfg(unix)]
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
            now: now(),
        },
    )
    .expect_err("unsafe citation");
    assert!(matches!(err, ProposalError::UnsafePath(_)), "{err}");
}

/// A held proposal the caller could not record is abandoned: its artifact is
/// removed, so nothing is left half-written (the REST server does this when
/// the proposal store refuses the record).
#[test]
fn an_abandoned_proposal_leaves_no_artifact_behind() {
    let fx = fixture("an_abandoned_proposal_leaves_no_artifact_behind");
    let held = hold(
        &fx,
        &org(),
        CMS_PUBLISHER_TOML,
        "cms.publish_post",
        json!({}),
    )
    .expect("held");
    let artifact = fx.workspace.path().join(&held.record.artifact_path);
    assert!(artifact.is_file(), "the hold wrote the artifact");
    held.abandon();
    assert!(!artifact.exists());
    let outbox = fx.workspace.path().join("departments/marketing/outbox/posts");
    let leftovers: Vec<_> = std::fs::read_dir(&outbox).map(|d| d.collect()).unwrap_or_default();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    // Abandoning twice is harmless.
    held.abandon();
}

/// The lease every test claim asks for: the shortest one.
const LEASE: i64 = EXECUTION_CLAIM_LEASE_SECONDS;

fn performed(id: &str) -> ExecutionReceipt {
    ExecutionReceipt {
        outcome: "effect_performed".into(),
        idempotency_key: id.to_string(),
        status: Some(200),
        response: json!({ "ok": true }),
        at: rfc3339(now()),
        attempts: 1,
    }
}

#[test]
fn a_decision_is_once_and_approval_claims_the_effect_once() {
    let fx = fixture("a_decision_is_once_and_approval_claims_the_effect_once");
    let held = hold(
        &fx,
        &org(),
        STRIPE_FINANCE_TOML,
        "stripe.refunds.create",
        json!({ "amount_usd": 150 }),
    )
    .unwrap();
    let id = held.record.id.clone();

    // The first decision wins; every later one finds the proposal decided.
    // (The proposal store applies each transition as a compare-and-swap, so
    // concurrent approvals reduce to this sequence: the REST server's
    // `connector_proposal_store` tests race them on both database backends.)
    let mut record = held.record.clone();
    let outcomes: Vec<_> = (0..8)
        .map(|n| {
            record
                .decide(
                    &approver("ana"),
                    Verdict::Approve,
                    Some(&format!("n{n}")),
                    now(),
                    LEASE,
                )
                .is_ok()
        })
        .collect();
    assert_eq!(
        outcomes,
        [true, false, false, false, false, false, false, false],
        "exactly one approval wins"
    );

    assert_eq!(record.status, ProposalStatus::Approved);
    assert!(matches!(
        record.execution,
        ExecutionState::Executing { attempts: 1, .. }
    ));
    let first_claim = record.execution_claim().expect("claimed").to_string();
    assert_eq!(first_claim.len(), 32, "a random claim token");
    assert!(record.decision.as_ref().unwrap().note.is_some());

    // A decision cannot be changed.
    let mut again = record.clone();
    assert!(matches!(
        again.decide(&approver("zed"), Verdict::Reject, Some("no"), now(), LEASE),
        Err(DecisionError::AlreadyDecided {
            status: "approved",
            ..
        })
    ));

    // A live claim is not taken over; a lapsed one is, under the same key
    // and with a new claim token.
    let mut claim = record.clone();
    assert_eq!(
        claim.begin_execution(now(), LEASE),
        Err(ExecutionClaimError::InProgress(id.clone()))
    );
    let later = now() + chrono::Duration::seconds(LEASE + 1);
    claim.begin_execution(later, LEASE).unwrap();
    assert!(matches!(
        claim.execution,
        ExecutionState::Executing { attempts: 2, .. }
    ));
    assert_ne!(claim.execution_claim(), Some(first_claim.as_str()));

    // Once executed, a replay is refused.
    let receipt = performed(&id);
    let mut done = record.clone();
    done.record_execution(
        &first_claim,
        ExecutionState::Executed {
            receipt: receipt.clone(),
        },
    )
    .unwrap();
    assert_eq!(
        done.begin_execution(later, LEASE),
        Err(ExecutionClaimError::AlreadyExecuted(id.clone()))
    );
    assert_eq!(done.receipt(), Some(&receipt));

    // A send that never left is retryable; a refused one is not; an unknown
    // outcome can be resumed (the caller then re-sends only if it is safe).
    let mut failed = record.clone();
    failed
        .record_execution(
            &first_claim,
            ExecutionState::Failed {
                receipt: ExecutionReceipt {
                    outcome: "dispatch_failed".into(),
                    ..receipt.clone()
                },
                retryable: true,
            },
        )
        .unwrap();
    failed.begin_execution(now(), LEASE).unwrap();
    let mut refused = record.clone();
    refused
        .record_execution(
            &first_claim,
            ExecutionState::Failed {
                receipt: ExecutionReceipt {
                    outcome: "execution_failed".into(),
                    status: Some(402),
                    ..receipt
                },
                retryable: false,
            },
        )
        .unwrap();
    assert_eq!(
        refused.begin_execution(now(), LEASE),
        Err(ExecutionClaimError::FailedPermanently(id.clone()))
    );
    let mut unknown = record;
    unknown
        .record_execution(
            &first_claim,
            ExecutionState::Ambiguous {
                since: rfc3339(now()),
                reason: "timeout".into(),
                attempts: 1,
            },
        )
        .unwrap();
    unknown.begin_execution(now(), LEASE).unwrap();

    // A pending or rejected proposal has no effect to claim.
    let mut pending = held.record.clone();
    assert!(matches!(
        pending.begin_execution(now(), LEASE),
        Err(ExecutionClaimError::NotApproved {
            status: "pending",
            ..
        })
    ));
    pending
        .decide(
            &approver("ana"),
            Verdict::Reject,
            Some("duplicate"),
            now(),
            LEASE,
        )
        .unwrap();
    assert_eq!(pending.execution, ExecutionState::NotStarted);
    assert!(matches!(
        pending.begin_execution(now(), LEASE),
        Err(ExecutionClaimError::NotApproved {
            status: "rejected",
            ..
        })
    ));
}

/// An approved call the policy denies before it is sent is rejected by the
/// executor holding its live claim (APR-AREQ10, "Held steps"): the decision
/// becomes the policy's with its note, and nothing was sent. A lapsed claim,
/// a pending or a rejected proposal cannot be rejected this way.
#[test]
fn only_the_live_claim_rejects_an_approved_call_that_was_not_sent() {
    let fx = fixture("only_the_live_claim_rejects_an_approved_call_that_was_not_sent");
    let held = hold(
        &fx,
        &org(),
        STRIPE_FINANCE_TOML,
        "stripe.refunds.create",
        json!({ "amount_usd": 150 }),
    )
    .unwrap();
    let id = held.record.id.clone();
    let policy = Approver {
        subject: "policy:7@2".to_string(),
        person: None,
    };

    let mut pending = held.record.clone();
    assert!(matches!(
        pending.reject_unsent("any", &policy, "denied by policy, revision 2", now()),
        Err(ExecutionClaimError::NotApproved {
            status: "pending",
            ..
        })
    ));

    let mut record = held.record.clone();
    record.decide(&approver("ana"), Verdict::Approve, None, now(), LEASE).unwrap();
    let first_claim = record.execution_claim().expect("claimed").to_string();

    // A claim taken over by a later approval is not the live one.
    let mut taken_over = record.clone();
    taken_over
        .begin_execution(now() + chrono::Duration::seconds(LEASE + 1), LEASE)
        .unwrap();
    assert_eq!(
        taken_over.reject_unsent(&first_claim, &policy, "denied by policy, revision 2", now()),
        Err(ExecutionClaimError::StaleClaim(id.clone()))
    );
    assert_eq!(taken_over.status, ProposalStatus::Approved);

    record
        .reject_unsent(&first_claim, &policy, "denied by policy, revision 2", now())
        .unwrap();
    assert_eq!(record.status, ProposalStatus::Rejected);
    assert_eq!(record.execution, ExecutionState::NotStarted);
    let decision = record.decision.as_ref().expect("decided");
    assert_eq!(decision.subject, "policy:7@2");
    assert_eq!(decision.person, None);
    assert_eq!(
        decision.note.as_deref(),
        Some("denied by policy, revision 2")
    );
    assert!(matches!(
        record.reject_unsent(&first_claim, &policy, "again", now()),
        Err(ExecutionClaimError::NotApproved {
            status: "rejected",
            ..
        })
    ));
    assert!(matches!(
        record.begin_execution(now(), LEASE),
        Err(ExecutionClaimError::NotApproved {
            status: "rejected",
            ..
        })
    ));
}

/// An executor that outlives its claim's lease loses the claim to the next
/// approval, and its late result (even a success) cannot overwrite what the
/// newer claim recorded: the record keeps the newer claim's `executed`. (The
/// proposal store additionally makes the claim token a condition of the
/// database write: `ah_local_db`'s `connector_proposals` tests.)
#[test]
fn a_stale_executors_late_result_cannot_overwrite_a_newer_claim() {
    let fx = fixture("a_stale_executors_late_result_cannot_overwrite_a_newer_claim");
    let held = hold(
        &fx,
        &org(),
        STRIPE_FINANCE_TOML,
        "stripe.refunds.create",
        json!({ "amount_usd": 150 }),
    )
    .unwrap();
    let id = held.record.id.clone();
    let mut record = held.record.clone();

    // Executor A approves and claims, with a lease longer than the minimum.
    let lease = LEASE * 3;
    record.decide(&approver("ana"), Verdict::Approve, None, now(), lease).unwrap();
    let claim_a = record.execution_claim().unwrap().to_string();
    assert!(matches!(
        record.execution,
        ExecutionState::Executing { lease_seconds, .. } if lease_seconds == lease
    ));

    // Before A's own lease runs out, a retry cannot take the claim over even
    // though the minimum lease has passed.
    let within = now() + chrono::Duration::seconds(LEASE + 1);
    let mut retry = record.clone();
    assert_eq!(
        retry.begin_execution(within, LEASE),
        Err(ExecutionClaimError::InProgress(id.clone()))
    );
    assert_eq!(retry, record, "a refused claim changes nothing");

    // After it, executor B takes the claim over and records the effect.
    let lapsed = now() + chrono::Duration::seconds(lease + 1);
    record.begin_execution(lapsed, LEASE).unwrap();
    let claim_b = record.execution_claim().unwrap().to_string();
    assert_ne!(claim_a, claim_b);
    let b_receipt = ExecutionReceipt {
        attempts: 2,
        ..performed(&id)
    };
    record
        .record_execution(
            &claim_b,
            ExecutionState::Executed {
                receipt: b_receipt.clone(),
            },
        )
        .unwrap();

    // A's late answer arrives: refused, nothing written.
    let before = record.clone();
    for late in [
        ExecutionState::Failed {
            receipt: ExecutionReceipt {
                outcome: "execution_failed".into(),
                ..performed(&id)
            },
            retryable: false,
        },
        ExecutionState::Executed {
            receipt: performed(&id),
        },
    ] {
        assert_eq!(
            record.record_execution(&claim_a, late),
            Err(ExecutionClaimError::StaleClaim(id.clone()))
        );
    }
    assert_eq!(record, before, "the newer claim's record stands");
    assert_eq!(record.receipt(), Some(&b_receipt));
    assert_eq!(record.execution.as_str(), "executed");

    // Nor can anyone record against a proposal that is not claimed at all.
    let mut fresh = held.record;
    assert_eq!(
        fresh.record_execution(&claim_a, ExecutionState::NotStarted),
        Err(ExecutionClaimError::StaleClaim(id))
    );
}

#[test]
fn the_decision_and_the_receipt_are_appended_to_the_artifact_only() {
    let fx = fixture("the_decision_and_the_receipt_are_appended_to_the_artifact_only");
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
            LEASE,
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
    let fx = fixture("an_append_refuses_a_symlinked_or_foreign_artifact");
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

/// The agent replaces its artifact with a FIFO: appending neither blocks (a
/// blocking open or read of a FIFO with no writer would hang the approval
/// forever) nor writes; with a hard link to a file outside the outbox that
/// carries this proposal's marker, the append is refused and that file is
/// untouched.
#[cfg(unix)]
#[test]
fn an_append_neither_blocks_on_a_fifo_nor_writes_through_a_hard_link() {
    let fx = fixture("an_append_neither_blocks_on_a_fifo_nor_writes_through_a_hard_link");
    let record = hold(
        &fx,
        &org(),
        CMS_PUBLISHER_TOML,
        "cms.publish_post",
        json!({}),
    )
    .unwrap()
    .record;
    let path = fx.workspace.path().join(&record.artifact_path);
    let original = std::fs::read_to_string(&path).unwrap();

    std::fs::remove_file(&path).unwrap();
    let made = std::process::Command::new("mkfifo").arg(&path).status().expect("mkfifo runs");
    assert!(made.success(), "mkfifo {}", path.display());
    let (done, finished) = std::sync::mpsc::channel();
    let appending = record.clone();
    std::thread::spawn(move || {
        let _ = done.send(artifact::append_section(&appending, "\n## Decision\n"));
    });
    let outcome = finished
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("appending to a FIFO returned instead of blocking");
    assert!(outcome.is_err(), "a FIFO is not the artifact");

    // A hard link: the name now shares an inode with a file elsewhere that
    // carries the marker (the agent copied the artifact out first).
    std::fs::remove_file(&path).unwrap();
    let elsewhere = fx.workspace.path().join("elsewhere.md");
    std::fs::write(&elsewhere, &original).unwrap();
    std::fs::hard_link(&elsewhere, &path).unwrap();
    assert!(artifact::append_section(&record, "\n## Decision\n").is_err());
    assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), original);
}

/// The connector proposal directory is created by its owner and only opened
/// by everyone else: an open never creates it, and it refuses a directory that
/// is a symlink or that other users can reach. The approver credential exists
/// only once the owner initialized the directory, is owner-only, and is never
/// replaced.
#[cfg(unix)]
#[test]
fn only_the_owner_creates_the_proposal_directory_and_its_approver_credential() {
    let _log =
        TestLog::new("only_the_owner_creates_the_proposal_directory_and_its_approver_credential");
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("connector-proposals");

    // Opening a directory nobody initialized creates nothing.
    assert!(matches!(
        ApproverCredentialDir::open(&dir),
        Err(CredentialDirError::NotInitialized(_))
    ));
    assert!(!dir.exists());

    // Creating it makes the directory owner-only, without a credential.
    let created = ApproverCredentialDir::create(&dir).unwrap();
    assert_eq!(
        std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(created.approver_token().unwrap(), None);

    // Initializing adds the credential once, owner-only; again keeps it.
    let token = ApproverCredentialDir::initialize(&dir)
        .unwrap()
        .approver_token()
        .unwrap()
        .expect("a credential");
    assert_eq!(token.len(), 64);
    let token_path = dir.join(credential::APPROVER_TOKEN_FILE);
    assert_eq!(
        std::fs::metadata(&token_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        ApproverCredentialDir::initialize(&dir).unwrap().approver_token().unwrap(),
        Some(token.clone())
    );
    assert_eq!(
        ApproverCredentialDir::open(&dir).unwrap().approver_token().unwrap(),
        Some(token)
    );

    // A directory other users can reach is refused (and narrowed by its owner's
    // `create`).
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(
        ApproverCredentialDir::open(&dir),
        Err(CredentialDirError::Unsafe { .. })
    ));
    ApproverCredentialDir::create(&dir).unwrap();
    ApproverCredentialDir::open(&dir).unwrap();

    // A symlink in its place is refused, by open and by create.
    let real = root.path().join("planted");
    std::fs::create_dir(&real).unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
    let link = root.path().join("linked-proposals");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    for outcome in [
        ApproverCredentialDir::open(&link),
        ApproverCredentialDir::create(&link),
    ] {
        assert!(
            matches!(outcome, Err(CredentialDirError::Unsafe { .. })),
            "{outcome:?}"
        );
    }
    assert!(!real.join(credential::APPROVER_TOKEN_FILE).exists());
}
