// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision SS-9: the remote and attach-only strategies
//! (Amp, ACP, GUI and cloud) attach to an active authoritative id and refuse,
//! rather than create a new job, when the remote state is anything else
//! (`specs/Agent-Session-Supervision.md` §6).
//!
//! # Mocks
//!
//! The provider of the authoritative remote state is a scripted
//! [`RemoteStateQuery`]. Justification: the real providers are credentialed
//! remote services (Amp's thread servers, the Codex, Copilot, Cursor and
//! Jules clouds, a GUI application's backend) that a test cannot reach, and
//! the decision under test is pure: it reads only the entry, the recorded
//! identity and the provider's answer. The operator authorised proving the
//! never-duplicate rule by injected provider responses on 2026-11-15. The
//! registry entries are the production ones, read as production code reads
//! them.
//!
//! # Why the test cannot pass vacuously
//!
//! - The strategies are generated from the registry
//!   ([`is_remote_strategy`]), and the test requires every one of the four
//!   families (a server-thread identity, an ACP adapter, a GUI and a cloud
//!   entry) to be present.
//! - Every [`RemoteStateReport`] variant is scripted: [`every_report`]
//!   matches the enum exhaustively, so a new state fails to compile here
//!   until it has an expected outcome.
//! - [`RemoteAction`] is matched exhaustively, so a variant that creates a
//!   job cannot be added without failing to compile here; and
//!   [`RemoteStateQuery`] has no create method, so the scripted provider can
//!   record only queries, and each decision must have made exactly one, for
//!   the exact recorded identity.
//! - Each entry is also driven as a `Supported` copy, so the attach and
//!   continue paths are exercised with supervision promised, not only the
//!   refusals.

mod common;

use std::cell::RefCell;
use std::collections::BTreeSet;

use ah_domain_types::WakeBehavior;
use ah_recovery_capability::{
    Backend, IdentityKind, Operation, RecordedRemoteIdentity, RecoveryCapability, Refusal,
    RemoteAction, RemoteRecovery, RemoteStateQuery, RemoteStateReport, RemoteSupervision,
    TestDisposition, is_remote_strategy, recover_remote, registry,
};
use common::TestLog;

/// A provider that answers every query with one scripted report and records
/// each query it is asked. It has nothing else to record:
/// [`RemoteStateQuery`] has no operation that creates a thread, session or
/// job.
struct ScriptedProvider {
    report: RemoteStateReport,
    queries: RefCell<Vec<(String, RecordedRemoteIdentity)>>,
}

impl ScriptedProvider {
    fn new(report: RemoteStateReport) -> Self {
        Self {
            report,
            queries: RefCell::new(Vec::new()),
        }
    }
}

impl RemoteStateQuery for ScriptedProvider {
    fn query_state(
        &self,
        entry: &RecoveryCapability,
        identity: &RecordedRemoteIdentity,
    ) -> RemoteStateReport {
        self.queries.borrow_mut().push((entry.key.to_string(), identity.clone()));
        self.report.clone()
    }
}

/// What a decision must be, independently of the implementation.
#[derive(Debug, PartialEq, Eq)]
enum Expected {
    Recover(RemoteAction),
    Refused(&'static str),
}

/// One scripted state and its label.
struct Case {
    label: &'static str,
    report: RemoteStateReport,
}

/// Every [`RemoteStateReport`] variant, scripted for `recorded`, plus an
/// identity mismatch of each state that names an id. The exhaustive match
/// fails to compile when a variant is added without a case here.
fn every_report(recorded: &str) -> Vec<Case> {
    let other = format!("{recorded}-other");
    let template = RemoteStateReport::NotFound;
    // The match is the completeness check; its arms name every variant.
    match template {
        RemoteStateReport::Active { .. }
        | RemoteStateReport::AwaitingInput { .. }
        | RemoteStateReport::Terminal { .. }
        | RemoteStateReport::NotFound
        | RemoteStateReport::Ambiguous { .. }
        | RemoteStateReport::Unsupported { .. }
        | RemoteStateReport::QueryFailed { .. } => {}
    }
    vec![
        Case {
            label: "active",
            report: RemoteStateReport::Active {
                id: recorded.to_string(),
            },
        },
        Case {
            label: "awaiting_input",
            report: RemoteStateReport::AwaitingInput {
                id: recorded.to_string(),
            },
        },
        Case {
            label: "terminal",
            report: RemoteStateReport::Terminal {
                id: recorded.to_string(),
            },
        },
        Case {
            label: "not_found",
            report: RemoteStateReport::NotFound,
        },
        Case {
            label: "ambiguous",
            report: RemoteStateReport::Ambiguous {
                candidates: vec![recorded.to_string(), other.clone()],
            },
        },
        Case {
            label: "unsupported",
            report: RemoteStateReport::Unsupported {
                reason: "the provider has no status operation".to_string(),
            },
        },
        Case {
            label: "query_failed",
            report: RemoteStateReport::QueryFailed {
                reason: "connection reset".to_string(),
            },
        },
        Case {
            label: "active_other_id",
            report: RemoteStateReport::Active { id: other.clone() },
        },
        Case {
            label: "awaiting_input_other_id",
            report: RemoteStateReport::AwaitingInput { id: other.clone() },
        },
        Case {
            label: "terminal_other_id",
            report: RemoteStateReport::Terminal { id: other },
        },
    ]
}

/// The expected decision of `entry` for the case `label` (SS-9).
fn expected(entry: &RecoveryCapability, label: &str) -> Expected {
    let continues = entry.wake != WakeBehavior::AttachOnly
        && entry.supervision_promised()
        && matches!(
            entry.operations.resume,
            Operation::Launch { .. } | Operation::Protocol { .. }
        );
    match label {
        "active" => Expected::Recover(RemoteAction::Attach),
        "awaiting_input" if continues => Expected::Recover(RemoteAction::ContinueSame),
        "awaiting_input" => Expected::Refused("remote_continuation_unsupported"),
        "terminal" => Expected::Refused("remote_state_terminal"),
        "not_found" => Expected::Refused("remote_identity_not_found"),
        "ambiguous" | "active_other_id" | "awaiting_input_other_id" | "terminal_other_id" => {
            Expected::Refused("remote_state_ambiguous")
        }
        "unsupported" => Expected::Refused("remote_query_unsupported"),
        "query_failed" => Expected::Refused("remote_query_failed"),
        other => panic!("no expectation for case {other}"),
    }
}

fn refusal_tag(refusal: &Refusal) -> String {
    serde_json::to_value(refusal)
        .ok()
        .and_then(|value| value.get("refusal").and_then(|tag| tag.as_str().map(str::to_string)))
        .unwrap_or_else(|| format!("{refusal:?}"))
}

/// The family of a remote strategy, for the coverage check.
fn family(entry: &RecoveryCapability) -> &'static str {
    match entry.key.backend {
        Backend::AcpAdapter => "acp",
        Backend::Gui => "gui",
        Backend::Cloud => "cloud",
        Backend::NativeCli | Backend::AppServer => "server_thread",
    }
}

/// A recorded id that looks like the provider's own: distinct per entry, so
/// a decision that names another entry's id is caught.
fn recorded_id(entry: &RecoveryCapability) -> String {
    format!("{}#T-7f3a", entry.key)
}

/// Drive `entry` through every case and record failures.
fn drive(
    entry: &RecoveryCapability,
    label_prefix: &str,
    log: &TestLog,
    failures: &mut Vec<String>,
) {
    let key = format!("{label_prefix}{}", entry.key);
    let recorded = RecordedRemoteIdentity {
        kind: entry.identity.kind,
        id: recorded_id(entry),
    };
    for case in every_report(&recorded.id) {
        let provider = ScriptedProvider::new(case.report.clone());
        let decision = recover_remote(entry, &recorded, &provider);
        let queries = provider.queries.borrow();
        log.line(format!("{key} {}: {decision:?}", case.label));
        // Exactly one query, for the exact recorded identity of this entry.
        if queries.len() != 1 || queries[0].0 != entry.key.to_string() || queries[0].1 != recorded {
            failures.push(format!(
                "{key} {}: queries {queries:?}, expected one for {recorded:?}",
                case.label
            ));
        }
        let want = expected(entry, case.label);
        match (&decision, &want) {
            (Ok(recovery), Expected::Recover(action)) => {
                check_recovery(
                    entry, &key, case.label, recovery, *action, &recorded, failures,
                );
            }
            (Err(refusal), Expected::Refused(tag)) if refusal_tag(refusal) == *tag => {}
            _ => failures.push(format!(
                "{key} {}: decided {decision:?}, expected {want:?}",
                case.label
            )),
        }
    }
}

fn check_recovery(
    entry: &RecoveryCapability,
    key: &str,
    label: &str,
    recovery: &RemoteRecovery,
    action: RemoteAction,
    recorded: &RecordedRemoteIdentity,
    failures: &mut Vec<String>,
) {
    // Exhaustive: a variant that creates a new thread or job fails to
    // compile here before it can be returned.
    match recovery.action() {
        RemoteAction::Attach | RemoteAction::ContinueSame => {}
    }
    if recovery.action() != action {
        failures.push(format!(
            "{key} {label}: action {:?}, expected {action:?}",
            recovery.action()
        ));
    }
    if recovery.id() != recorded.id {
        failures.push(format!(
            "{key} {label}: recovered {:?}, not the recorded {:?}",
            recovery.id(),
            recorded.id
        ));
    }
    // SS-7: only a Supported entry promises supervision; an Unproven one
    // may name the correct action but never promises it.
    let promised = matches!(
        &entry.disposition,
        TestDisposition::Supported { evidence_test } if !evidence_test.trim().is_empty()
    );
    match (recovery.supervision(), promised) {
        (RemoteSupervision::Promised { evidence_test }, true)
            if matches!(&entry.disposition,
                TestDisposition::Supported { evidence_test: named } if named == evidence_test) => {}
        (RemoteSupervision::NotPromised { refusal }, false)
            if refusal_tag(refusal) == "not_supported" => {}
        (supervision, _) => failures.push(format!(
            "{key} {label}: supervision {supervision:?} for disposition {:?}",
            entry.disposition
        )),
    }
    if recovery.supervision_promised() != promised {
        failures.push(format!(
            "{key} {label}: supervision_promised() is {}",
            recovery.supervision_promised()
        ));
    }
}

#[test]
fn test_session_supervision_remote_recipe_never_duplicates_job() {
    let log = TestLog::new("test_session_supervision_remote_recipe_never_duplicates_job");
    let mut failures = Vec::new();

    let strategies: Vec<&RecoveryCapability> =
        registry().entries().iter().filter(|entry| is_remote_strategy(entry)).collect();
    let families: BTreeSet<&str> = strategies.iter().map(|entry| family(entry)).collect();
    log.line(format!(
        "strategies={} families={families:?}",
        strategies.len()
    ));
    for required in ["acp", "cloud", "gui", "server_thread"] {
        if !families.contains(required) {
            failures.push(format!("no {required} strategy in the registry"));
        }
    }
    // Amp is the server-thread strategy, and every cloud and GUI entry is
    // attach-only (operator decision, 2026-11-15).
    if !strategies.iter().any(|entry| {
        entry.key.software == ah_domain_types::AgentSoftware::Amp
            && entry.identity.kind == IdentityKind::ServerThread
    }) {
        failures.push("Amp's server-thread entry is no remote strategy".to_string());
    }
    for entry in &strategies {
        if matches!(entry.key.backend, Backend::Gui | Backend::Cloud)
            && entry.wake != WakeBehavior::AttachOnly
        {
            failures.push(format!("{} is not attach-only", entry.key));
        }
        // Today no remote strategy is proven, so none is Supported and every
        // one fails closed (operator decisions 1 and 3, 2026-11-15).
        if entry.supervision_promised() {
            failures.push(format!(
                "{} is Supported without a proven remote recovery",
                entry.key
            ));
        }
    }

    for entry in &strategies {
        drive(entry, "", &log, &mut failures);
        // The same entry as if a real scenario had proven it: attach and
        // (where it is no attach-only strategy) continue are then promised,
        // on the same recorded id, and still nothing is created.
        let mut proven = (*entry).clone();
        proven.disposition = TestDisposition::Supported {
            evidence_test: "test_session_supervision_remote_recipe_never_duplicates_job"
                .to_string(),
        };
        drive(&proven, "supported:", &log, &mut failures);
    }

    // An identity that cannot name the entry's remote state is refused
    // before anything is queried: another kind, or an empty id.
    for entry in &strategies {
        let wrong_kind = if entry.identity.kind == IdentityKind::RemoteJob {
            IdentityKind::ServerThread
        } else {
            IdentityKind::RemoteJob
        };
        for (label, identity, tag) in [
            (
                "wrong_kind",
                RecordedRemoteIdentity {
                    kind: wrong_kind,
                    id: recorded_id(entry),
                },
                "remote_identity_kind_mismatch",
            ),
            (
                "empty_id",
                RecordedRemoteIdentity {
                    kind: entry.identity.kind,
                    id: String::new(),
                },
                "record_incomplete",
            ),
        ] {
            let provider = ScriptedProvider::new(RemoteStateReport::Active {
                id: identity.id.clone(),
            });
            let decision = recover_remote(entry, &identity, &provider);
            log.line(format!("{} {label}: {decision:?}", entry.key));
            if !matches!(&decision, Err(refusal) if refusal_tag(refusal) == tag)
                || !provider.queries.borrow().is_empty()
            {
                failures.push(format!(
                    "{} {label}: decided {decision:?} after {} queries",
                    entry.key,
                    provider.queries.borrow().len()
                ));
            }
        }
    }

    // A local strategy is no remote one: it is refused and nothing is
    // queried.
    let local: Vec<_> = registry()
        .entries()
        .iter()
        .filter(|entry| entry.key.backend == Backend::NativeCli && !is_remote_strategy(entry))
        .collect();
    if local.is_empty() {
        failures.push("no local strategy to check the scope against".to_string());
    }
    for entry in local {
        let identity = RecordedRemoteIdentity {
            kind: entry.identity.kind,
            id: recorded_id(entry),
        };
        let provider = ScriptedProvider::new(RemoteStateReport::Active {
            id: identity.id.clone(),
        });
        let decision = recover_remote(entry, &identity, &provider);
        if !matches!(&decision, Err(refusal) if refusal_tag(refusal) == "not_remote_strategy")
            || !provider.queries.borrow().is_empty()
        {
            failures.push(format!("{} (local): decided {decision:?}", entry.key));
        }
    }

    log.finish(&failures);
}
