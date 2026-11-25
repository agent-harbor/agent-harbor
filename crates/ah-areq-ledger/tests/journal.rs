// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah agent areq track`'s journal entry passes the Manager Journal schema
//! `ah lint` enforces (`ah-lib/specs/manager-journal.schema.toml`, through
//! the same `ah_domain_types::manager_journal` validator), so tracking never
//! leaves an entry the lint rejects. No mocks: the shipped schema file.

use ah_areq_ledger::journal::{Tracking, render};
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
