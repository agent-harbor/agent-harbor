// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Contracts of `ah_config_types::data_sources` (with its submodules
//! `endpoints` and `history_accounts`): the read budget a source gets when no
//! layer sets one (`specs/Sensitive-Data-Sources.md` § "Read budgets" and
//! § "Step-up, budgets, masking and audit as implemented (SDS6)"), and the
//! builder through which embedders add directory sources to a policy
//! (§ "Directory sources"; the doc comment of
//! `DataAccessPolicy::with_directory`).

use std::path::PathBuf;

use ah_config_types::data_sources::{
    DataAccessPolicy, DirectorySource, LLM_CHAT_HISTORY_SOURCE, ReadBudget, SESSION_HISTORY_SOURCE,
    SourceAgentPolicy,
};

/// Resolves the text of one trusted configuration file, as the daemon resolves
/// its merged configuration (`DataAccessPolicy::from_resolved`).
fn resolve_toml(text: &str) -> DataAccessPolicy {
    let table: toml::Value = toml::from_str(text).expect("the fixture is valid TOML");
    let document = serde_json::to_value(table).expect("TOML converts to JSON");
    DataAccessPolicy::from_resolved(&document).expect("the configuration resolves")
}

/// A history source whose `read-budget` no layer sets may be read, per
/// principal and sliding hour, up to the documented defaults: 30 session
/// transcripts, 1000 snippets and 4 MiB of content. This holds both for a
/// source whose table sets other keys and for a source no layer names
/// (`specs/Sensitive-Data-Sources.md` § "Step-up, budgets, masking and audit
/// as implemented (SDS6)": `read-budget = { sessions-per-hour = 30,
/// snippets-per-hour = 1000, bytes-per-hour = "4MiB" }`, and "The values above
/// are the defaults").
#[test]
fn a_source_without_a_read_budget_gets_the_documented_defaults() {
    let mut log =
        crate::TestLog::new("a_source_without_a_read_budget_gets_the_documented_defaults");
    let policy = resolve_toml(
        r#"
[data-sources.llm-chat-history]
human-access = "step-up"
masking = true
"#,
    );
    let documented = ReadBudget {
        sessions_per_hour: 30,
        snippets_per_hour: 1000,
        bytes_per_hour: 4 * 1024 * 1024,
    };
    // `llm-chat-history` is configured without a budget; `session-history`
    // is not configured at all.
    for source in [LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE] {
        let budget = policy.source(source).read_budget;
        log.record(source, budget);
        assert_eq!(
            budget, documented,
            "{source}: an unset read budget is 30 sessions, 1000 snippets and 4 MiB an hour"
        );
    }
}

/// `DataAccessPolicy::with_directory` adds a directory source to the policy,
/// keeping the ones added before it, or replaces the one of the same name; the
/// policy then serves the directory as it serves a configured one: by name, in
/// `directories()`, and to agents as the directory's own agent policy says.
/// Its doc comment: "Add or replace a directory source (tests and
/// embedders)"; `specs/Sensitive-Data-Sources.md` § "Directory sources".
#[test]
fn with_directory_adds_or_replaces_a_directory_source() {
    let mut log = crate::TestLog::new("with_directory_adds_or_replaces_a_directory_source");
    let finance = DirectorySource {
        source: "directory:finance".to_string(),
        path: PathBuf::from("/srv/fixture/finance"),
        writable: false,
        agent: SourceAgentPolicy::granted(),
    };
    let notes = DirectorySource {
        source: "directory:notes".to_string(),
        path: PathBuf::from("/srv/fixture/notes"),
        writable: false,
        agent: SourceAgentPolicy::default(),
    };
    let policy = DataAccessPolicy::default()
        .with_directory(finance.clone())
        .with_directory(notes.clone());
    let served: Vec<&DirectorySource> = policy.directories().collect();
    log.record("directories after adding finance and notes", &served);
    assert_eq!(
        served,
        [&finance, &notes],
        "both added directories are served, in name order"
    );
    let finance_offered = policy.offers_to_agents("directory:finance");
    let notes_offered = policy.offers_to_agents("directory:notes");
    log.record("directory:finance offered to agents", finance_offered);
    log.record("directory:notes offered to agents", notes_offered);
    assert!(
        finance_offered,
        "an added directory whose agent policy grants it is offered to agents"
    );
    assert!(
        !notes_offered,
        "an added directory whose agent policy is `never` is not offered to agents"
    );

    let writable_finance = DirectorySource {
        writable: true,
        ..finance
    };
    let replaced = policy.with_directory(writable_finance.clone());
    let finance_now = replaced.directory("directory:finance");
    let count = replaced.directories().count();
    log.record("directory:finance after adding it again", finance_now);
    log.record("directories after adding directory:finance again", count);
    assert_eq!(
        finance_now,
        Some(&writable_finance),
        "a second directory of the same name replaces the first"
    );
    assert_eq!(count, 2, "replacing a directory adds none");
}
