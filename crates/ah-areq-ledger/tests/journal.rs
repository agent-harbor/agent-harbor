// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah agent areq track`'s journal entry passes the Manager Journal schema
//! `ah lint` enforces (`ah-lib/specs/manager-journal.schema.toml`, through
//! the same `ah_domain_types::manager_journal` validator), so tracking never
//! leaves an entry the lint rejects. No mocks: the shipped schema file.

use ah_areq_ledger::journal::{Entry, Tracking, render};
use ah_domain_types::manager_journal::{load_schema, validate_journal_entry};

#[test]
fn a_tracking_entry_passes_the_manager_journal_schema() {
    let schema_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../ah-lib/specs/manager-journal.schema.toml"
    );
    let schema = load_schema(&std::fs::read_to_string(schema_path).unwrap()).unwrap();
    for tracking in [
        Tracking {
            key: "agent-harbor:FM-AREQ39".into(),
            milestones: vec![
                "milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org (FM15)".into(),
            ],
            sessions: vec!["ux-ledger".into(), "fm-mgr".into()],
            entry: String::new(),
        },
        // Everything removed: only the AREQ itself is referenced.
        Tracking {
            key: "agent-harbor:FM-AREQ39".into(),
            ..Tracking::default()
        },
    ] {
        let text = render(&tracking, "agent-harbor");
        let report = validate_journal_entry(&text, &schema).unwrap();
        assert!(
            report.validation.is_valid(),
            "{text}\n{:?}",
            report.validation
        );
        let entry = report.entry.unwrap();
        assert_eq!(entry.scope, "repo");
        assert_eq!(entry.repos, vec!["agent-harbor"]);
        assert_eq!(entry.refs[0], "agent-harbor:FM-AREQ39");
    }
}

#[test]
fn a_general_entry_passes_the_manager_journal_schema() {
    let schema_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../ah-lib/specs/manager-journal.schema.toml"
    );
    let schema = load_schema(&std::fs::read_to_string(schema_path).unwrap()).unwrap();
    let entry = Entry {
        title: "Conversation summary: AREQ ledger in the TUI".into(),
        scope: "fleet".into(),
        campaign: None,
        repos: vec![],
        refs: vec!["conversation:conv_01ab".into()],
        body: vec![
            "conv_01ab settled and is about to be hidden; its summary is stored with it (FM-AREQ48).".into(),
            "Read it in GET /api/v1/manager/conversations/conv_01ab (summary).".into(),
        ],
    };
    let report = validate_journal_entry(&entry.render(), &schema).unwrap();
    assert!(
        report.validation.is_valid(),
        "{}\n{:?}",
        entry.render(),
        report.validation
    );
    assert_eq!(report.entry.unwrap().refs, vec!["conversation:conv_01ab"]);
}

#[test]
fn an_areq_writes_journal_entry_passes_the_schema_and_names_the_policy() {
    use ah_areq_ledger::spec_edit::EditKind;
    use ah_areq_ledger::writes::Prepared;
    let schema_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../ah-lib/specs/manager-journal.schema.toml"
    );
    let schema = load_schema(&std::fs::read_to_string(schema_path).unwrap()).unwrap();
    let prepared = Prepared {
        kind: EditKind::Propose,
        repo: "agent-harbor".into(),
        id: "FM-AREQ51".into(),
        branch: "areq/propose-fm-areq51".into(),
        commit: "0".repeat(40),
        target: "agents".into(),
        what: "A Manager proposed FM-AREQ51 under the approval policy `judgement`; it waits for the operator.".into(),
    };
    let text = prepared.journal_entry().render();
    let report = validate_journal_entry(&text, &schema).unwrap();
    assert!(
        report.validation.is_valid(),
        "{text}\n{:?}",
        report.validation
    );
    assert!(text.starts_with("* AREQ propose: agent-harbor:FM-AREQ51"));
    assert!(text.contains("`judgement`"));
    assert_eq!(
        report.entry.unwrap().refs,
        vec!["agent-harbor:FM-AREQ51", "branch:areq/propose-fm-areq51"]
    );
}
