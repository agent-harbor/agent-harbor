// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests of the data-source and step-up resolution. Pure functions over
//! JSON documents; nothing to mock.

use super::*;
use serde_json::json;

#[test]
fn defaults_are_open_masked_budgeted_and_never_offered_to_agents() {
    let policy = DataAccessPolicy::from_resolved(&json!({})).unwrap();
    let history = policy.source(LLM_CHAT_HISTORY_SOURCE);
    assert_eq!(history, SourceAccessPolicy::default());
    assert!(history.masking);
    assert_eq!(history.human_access, HumanAccess::Open);
    assert_eq!(policy.step_up().lifetime, Duration::from_secs(900));
    assert_eq!(policy.step_up().methods, StepUpMethod::ALL.to_vec());
    for source in HISTORY_KINDS {
        assert!(
            !policy.offers_to_agents(source),
            "{source} offered by default"
        );
    }
    assert!(!policy.offers_to_agents("directory:finance"));
    assert_eq!(policy.directories().count(), 0);
}

#[test]
fn parses_every_key_and_combines_strictest() {
    let policy = DataAccessPolicy::from_resolved(&json!({
        "data-sources": {
            "llm-chat-history": {
                "human-access": "step-up",
                "read-budget": { "sessions-per-hour": 2, "bytes-per-hour": "2MiB" }
            },
            "session-history": {
                "masking": false,
                "read-budget": { "snippets-per-hour": 7, "bytes-per-hour": 4096 }
            }
        },
        "step-up": { "methods": ["history-passphrase", "passkey"], "lifetime": "5m" }
    }))
    .unwrap();
    let chat = policy.source(LLM_CHAT_HISTORY_SOURCE);
    assert_eq!(chat.human_access, HumanAccess::StepUp);
    assert_eq!(chat.read_budget.sessions_per_hour, 2);
    assert_eq!(chat.read_budget.bytes_per_hour, 2 * 1024 * 1024);
    assert_eq!(
        chat.read_budget.snippets_per_hour,
        DEFAULT_SNIPPETS_PER_HOUR
    );
    let both = policy.combined(&[LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE]);
    assert_eq!(both.human_access, HumanAccess::StepUp);
    assert!(both.masking, "masking stays on when either source masks");
    assert_eq!(
        both.read_budget,
        ReadBudget {
            sessions_per_hour: 2,
            snippets_per_hour: 7,
            bytes_per_hour: 4096
        }
    );
    assert_eq!(
        policy.step_up().methods,
        vec![StepUpMethod::Passkey, StepUpMethod::HistoryPassphrase],
        "deduplicated, in canonical order"
    );
    assert_eq!(policy.step_up().lifetime, Duration::from_secs(300));
}

#[test]
fn rejects_unknown_sources_keys_and_bad_values() {
    for bad in [
        json!({"data-sources": {"mail": {"masking": true}}}),
        json!({"data-sources": {"endpoint:analytics": {"agent-access": "never"}}}),
        json!({"data-sources": {"llm-chat-history:": {"agent-access": "never"}}}),
        json!({"data-sources": {"directory:Finance": {"path": "/srv/f"}}}),
        json!({"data-sources": {"directory:f:x": {"path": "/srv/f"}}}),
        json!({"data-sources": {"directory:f": {"path": "relative/dir"}}}),
        json!({"data-sources": {"directory:f": {"path": "/srv/../etc"}}}),
        json!({"data-sources": {"directory:f": {"path": "/srv/f", "masking": true}}}),
        json!({"data-sources": {"directory:f": {"path": "/srv/f", "human-access": "open"}}}),
        json!({"data-sources": {"llm-chat-history": {"writable": true}}}),
        json!({"data-sources": {"llm-chat-history": {"path": "/tmp"}}}),
        json!({"data-sources": {"llm-chat-history": {"agent-access": "sometimes"}}}),
        json!({"data-sources": {"llm-chat-history": {"allowed-accounts": ["a b"]}}}),
        json!({"data-sources": {"llm-chat-history": {"allowed-providers": [""]}}}),
        json!({"data-sources": {"llm-chat-history": {"retention": "1d"}}}),
        json!({"data-sources": {"llm-chat-history": {"human-access": "maybe"}}}),
        json!({"data-sources": {"llm-chat-history": {"read-budget": {"bytes-per-hour": "2 MiB"}}}}),
        json!({"data-sources": {"llm-chat-history": {"read-budget": {"bytes-per-hour": "1.5MiB"}}}}),
        json!({"data-sources": {"llm-chat-history": {"read-budget": {"hours": 1}}}}),
        json!({"step-up": {"methods": ["retina"]}}),
        json!({"step-up": {"lifetime": "30s"}}),
        json!({"step-up": {"lifetime": "13h"}}),
        json!({"step-up": {"lifetime": "soon"}}),
    ] {
        assert!(
            DataAccessPolicy::from_resolved(&bad).is_err(),
            "accepted {bad}"
        );
    }
}

#[test]
fn source_names_parse_strictly() {
    assert_eq!(
        DataSourceName::parse("email:alice@corp.example").unwrap(),
        DataSourceName::History {
            kind: EMAIL_SOURCE,
            partition: Some("alice@corp.example".into())
        }
    );
    assert_eq!(
        DataSourceName::parse("llm-chat-history:gemini:a@corp.example")
            .unwrap()
            .base()
            .as_deref(),
        Some(LLM_CHAT_HISTORY_SOURCE)
    );
    assert_eq!(
        DataSourceName::parse("directory:finance").unwrap().as_string(),
        "directory:finance"
    );
    for bad in [
        "",
        "directory:",
        "directory:-x",
        "llm-chat-history: x",
        "llm-chat-history\n",
        "endpoint:db",
    ] {
        assert!(DataSourceName::parse(bad).is_err(), "{bad:?}");
    }
    assert!(DataSourceName::parse(&"x".repeat(MAX_SOURCE_NAME_LEN + 1)).is_err());
}

/// The narrow-only rule, for the human keys SDS6 introduced: an untrusted
/// repository layer tightens but never relaxes.
#[test]
fn an_untrusted_layer_narrows_but_never_relaxes() {
    let user = json!({
        "data-sources": {"llm-chat-history": {
            "human-access": "step-up",
            "read-budget": {"sessions-per-hour": 10}
        }},
        "step-up": {"methods": ["passkey", "history-passphrase"], "lifetime": "10m"}
    });
    let repo = json!({
        "data-sources": {
            "llm-chat-history": {
                "human-access": "open",
                "masking": false,
                "read-budget": {"sessions-per-hour": 1000, "snippets-per-hour": 3}
            },
            "session-history": {"human-access": "locked"}
        },
        "step-up": {"methods": ["os-user-presence", "passkey"], "lifetime": "12h"}
    });
    let policy = DataAccessPolicy::from_layers([
        ("user", ConfigScopeTier::Configured, &user),
        ("repo", ConfigScopeTier::Untrusted, &repo),
    ])
    .unwrap();
    let chat = policy.source(LLM_CHAT_HISTORY_SOURCE);
    assert_eq!(
        chat.human_access,
        HumanAccess::StepUp,
        "not relaxed to open"
    );
    assert!(chat.masking, "masking not turned off");
    assert_eq!(chat.read_budget.sessions_per_hour, 10, "budget not raised");
    assert_eq!(chat.read_budget.snippets_per_hour, 3, "budget lowered");
    assert_eq!(
        policy.source(SESSION_HISTORY_SOURCE).human_access,
        HumanAccess::Locked,
        "tightened"
    );
    assert_eq!(
        policy.step_up().methods,
        vec![StepUpMethod::Passkey],
        "os-user-presence not added back, history-passphrase dropped"
    );
    assert_eq!(policy.step_up().lifetime, Duration::from_secs(600));
    let ignored = policy.ignored_relaxations().join("\n");
    for key in [
        "data-sources.llm-chat-history.human-access",
        "data-sources.llm-chat-history.masking",
        "data-sources.llm-chat-history.read-budget.sessions-per-hour",
        "step-up.methods",
        "step-up.lifetime",
    ] {
        assert!(ignored.contains(key), "{key} not reported in {ignored}");
    }
    assert!(ignored.starts_with("repo: "));

    // The same document from the user's own layer relaxes.
    let trusted = DataAccessPolicy::from_layers([
        ("system", ConfigScopeTier::Configured, &user),
        ("user", ConfigScopeTier::Configured, &repo),
    ])
    .unwrap();
    let chat = trusted.source(LLM_CHAT_HISTORY_SOURCE);
    assert_eq!(chat.human_access, HumanAccess::Open);
    assert!(!chat.masking);
    assert_eq!(chat.read_budget.sessions_per_hour, 1000);
    assert!(trusted.ignored_relaxations().is_empty());
}

/// SDS7: repository **and workspace** layers may only narrow, even at the
/// trusted tier (a database repository layer, an enrolled workspace file).
/// Only the user's and the organization's layers may offer a source to
/// agents or widen its governance.
#[test]
fn test_repository_and_workspace_layers_only_narrow_data_source_keys() {
    let user = json!({
        "data-sources": {
            "llm-chat-history": {
                "agent-access": "granted",
                "allowed-providers": ["anthropic", "custom:home-llm"],
                "allowed-accounts": ["personal", "claude:work"]
            },
            "directory:finance": {
                "path": "/srv/fixture/finance",
                "agent-access": "granted",
                "allowed-accounts": ["custom:home-llm"]
            }
        }
    });
    let widening = json!({
        "data-sources": {
            "llm-chat-history": {
                "allowed-providers": ["anthropic", "openai"],
                "allowed-accounts": ["personal", "company-a"]
            },
            "email": {"agent-access": "granted"},
            "directory:finance": {"path": "/srv/fixture/elsewhere", "writable": true},
            "directory:notes": {"path": "/srv/fixture/notes", "agent-access": "granted"}
        }
    });
    for (tag, tier) in [
        ("repo", ConfigScopeTier::Untrusted),
        ("repo-user", ConfigScopeTier::Untrusted),
        ("db-repo", ConfigScopeTier::Configured),
        ("db-workspace", ConfigScopeTier::Configured),
        ("workspace-file", ConfigScopeTier::Configured),
        ("workspace-file", ConfigScopeTier::Untrusted),
    ] {
        let policy = DataAccessPolicy::from_layers([
            ("user", ConfigScopeTier::Configured, &user),
            (tag, tier, &widening),
        ])
        .unwrap();
        let chat = policy.agent_policy(LLM_CHAT_HISTORY_SOURCE);
        assert_eq!(
            chat.allowed_providers.as_deref(),
            Some(&["anthropic".to_string()][..]),
            "{tag}/{tier}: openai added"
        );
        assert_eq!(
            chat.allowed_accounts.as_deref(),
            Some(&["personal".to_string()][..]),
            "{tag}/{tier}: company-a added"
        );
        assert!(
            !policy.offers_to_agents(EMAIL_SOURCE),
            "{tag}/{tier} offered email to agents"
        );
        let finance = policy.directory("directory:finance").expect("finance");
        assert_eq!(
            finance.path,
            PathBuf::from("/srv/fixture/finance"),
            "{tag}/{tier} moved a directory"
        );
        assert!(!finance.writable, "{tag}/{tier} made a directory writable");
        assert!(
            policy.directory("directory:notes").is_none(),
            "{tag}/{tier} defined a directory"
        );
        let ignored = policy.ignored_relaxations().join("\n");
        for key in [
            "data-sources.llm-chat-history.allowed-providers",
            "data-sources.llm-chat-history.allowed-accounts",
            "data-sources.email.agent-access",
            "data-sources.directory:finance.path",
            "data-sources.directory:finance.writable",
            "data-sources.directory:notes.path",
        ] {
            assert!(
                ignored.contains(key),
                "{tag}/{tier}: {key} not reported in {ignored}"
            );
        }
    }

    // Negative control: the same document from the user's own layer (or the
    // organization's) widens the policy it does not intersect.
    for tag in ["user", "db-org", "environment"] {
        let tier = if tag == "environment" {
            ConfigScopeTier::InvokingUser
        } else {
            ConfigScopeTier::Configured
        };
        let policy = DataAccessPolicy::from_layers([
            ("system", ConfigScopeTier::Configured, &user),
            (tag, tier, &widening),
        ])
        .unwrap();
        assert!(policy.offers_to_agents(EMAIL_SOURCE), "{tag}");
        let finance = policy.directory("directory:finance").expect("finance");
        assert_eq!(finance.path, PathBuf::from("/srv/fixture/elsewhere"));
        assert!(finance.writable);
        assert!(policy.directory("directory:notes").is_some());
        // Provider and account lists intersect from every layer, as
        // `repo.llm-policy` does: nobody widens an earlier restriction.
        assert_eq!(
            policy.agent_policy(LLM_CHAT_HISTORY_SOURCE).allowed_accounts.as_deref(),
            Some(&["personal".to_string()][..])
        );
    }
}

#[test]
fn a_partition_inherits_its_source_and_only_narrows() {
    let user = json!({
        "data-sources": {
            "llm-chat-history": {
                "agent-access": "granted",
                "allowed-accounts": ["personal", "corp"],
                "read-budget": {"sessions-per-hour": 20}
            },
            "llm-chat-history:gemini:alice@corp.example": {
                "allowed-accounts": ["corp", "other"],
                "read-budget": {"sessions-per-hour": 50}
            },
            "email:bob@home.example": {"agent-access": "granted"}
        }
    });
    let policy = DataAccessPolicy::from_resolved(&user).unwrap();
    let partition = policy.agent_policy("llm-chat-history:gemini:alice@corp.example");
    assert_eq!(partition.agent_access, AgentAccess::Granted, "inherited");
    assert_eq!(
        partition.allowed_accounts.as_deref(),
        Some(&["corp".to_string()][..]),
        "narrowed, `other` not added"
    );
    assert_eq!(
        policy
            .source("llm-chat-history:gemini:alice@corp.example")
            .read_budget
            .sessions_per_hour,
        20,
        "a partition cannot raise its source's budget, even from the user's layer"
    );
    assert!(
        !policy.offers_to_agents("email:bob@home.example"),
        "a partition cannot offer a source its kind does not"
    );
    // A read of the source is judged by the source and all its partitions.
    let read = policy.read_policy(LLM_CHAT_HISTORY_SOURCE);
    assert_eq!(
        read.allowed_accounts.as_deref(),
        Some(&["corp".to_string()][..])
    );
    assert_eq!(read.agent_access, AgentAccess::Granted);
    assert_eq!(
        policy.combined(&[LLM_CHAT_HISTORY_SOURCE]).read_budget.sessions_per_hour,
        20
    );
}

#[test]
fn directory_sources_need_a_trusted_path_and_expand_home() {
    let policy = DataAccessPolicy::from_layers([(
        "user",
        ConfigScopeTier::Configured,
        &json!({"data-sources": {
            "directory:finance": {"path": "~/Documents/Finance", "agent-access": "granted"},
            "directory:no-path": {"agent-access": "granted"}
        }}),
    )])
    .unwrap();
    let finance = policy.directory("directory:finance").expect("defined");
    assert!(finance.path.is_absolute());
    assert!(finance.path.ends_with("Documents/Finance"));
    assert!(!finance.writable);
    assert!(policy.offers_to_agents("directory:finance"));
    assert!(policy.directory("directory:no-path").is_none());
    assert!(!policy.offers_to_agents("directory:no-path"));
    assert!(
        policy
            .ignored_relaxations()
            .iter()
            .any(|line| line.contains("directory:no-path")),
        "{:?}",
        policy.ignored_relaxations()
    );
}

#[test]
fn byte_counts_parse_strictly() {
    assert_eq!(ByteCount::Text("2MiB".into()).bytes(), Ok(2 * 1024 * 1024));
    assert_eq!(ByteCount::Text("512KiB".into()).bytes(), Ok(512 * 1024));
    assert_eq!(ByteCount::Text("1GiB".into()).bytes(), Ok(1 << 30));
    assert_eq!(ByteCount::Text("100B".into()).bytes(), Ok(100));
    assert_eq!(ByteCount::Text("100".into()).bytes(), Ok(100));
    assert_eq!(ByteCount::Bytes(7).bytes(), Ok(7));
    for bad in ["", "MiB", "2mb", "2 MiB", "-1", "99999999999999999999GiB"] {
        assert!(ByteCount::Text(bad.into()).bytes().is_err(), "{bad}");
    }
}

#[test]
fn method_spellings_round_trip() {
    for method in StepUpMethod::ALL {
        assert_eq!(StepUpMethod::parse(method.as_str()), Some(*method));
        let json = serde_json::to_value(method).unwrap();
        assert_eq!(json, json!(method.as_str()));
    }
    assert_eq!(StepUpMethod::parse("pin"), None);
}

#[test]
fn fail_closed_steps_up_and_offers_nothing() {
    let policy = DataAccessPolicy::fail_closed();
    for source in KNOWN_SOURCES {
        assert_eq!(policy.source(source).human_access, HumanAccess::StepUp);
        assert!(!policy.offers_to_agents(source));
    }
}
