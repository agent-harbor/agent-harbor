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
        json!({"data-sources": {"endpoint:Analytics": {"agent-access": "never"}}}),
        json!({"data-sources": {"endpoint:db": {"masking": true}}}),
        json!({"data-sources": {"endpoint:db": {"human-access": "open"}}}),
        json!({"data-sources": {"endpoint:db": {"read-budget": {"sessions-per-hour": 1}}}}),
        json!({"data-sources": {"endpoint:db": {"protocol": "mysql"}}}),
        json!({"data-sources": {"endpoint:db": {"credential": "hunter2-fixture"}}}),
        json!({"data-sources": {"llm-chat-history": {"read-only": true}}}),
        json!({"data-sources": {"llm-chat-history": {"read-budget": {"rows-per-hour": 1}}}}),
        json!({"data-sources": {"directory:f": {"path": "/srv/f", "upstream": "x"}}}),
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
        "endpoint:",
        "endpoint:Db",
        "endpoint:db:partition",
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

/// The user's definition of a Postgres endpoint (SDS10), with every policy
/// key at a value a narrow-only layer could narrow.
fn endpoint_user_layer() -> serde_json::Value {
    json!({
        "data-sources": {
            "endpoint:analytics-db": {
                "protocol": "postgres",
                "upstream": "postgres://analytics_ro@db.internal.example:5432/analytics",
                "credential": "vault:analytics-readonly",
                "agent-access": "granted",
                "allowed-accounts": ["custom:home-llm", "claude:work"],
                "read-only": false,
                "allowed-operations": ["SELECT *", "EXPLAIN *"],
                "allow-dynamic": true,
                "read-budget": { "rows-per-hour": 50000, "bytes-per-hour": "20MiB" }
            }
        }
    })
}

/// SDS10: an endpoint source resolves from the user's layer with every key,
/// and its fail-closed defaults hold when the keys are absent.
#[test]
fn endpoint_sources_resolve_with_fail_closed_defaults() {
    let policy = DataAccessPolicy::from_resolved(&endpoint_user_layer()).unwrap();
    let endpoint = policy.endpoint("endpoint:analytics-db").expect("defined");
    assert_eq!(endpoint.name, "analytics-db");
    assert_eq!(endpoint.protocol, EndpointProtocol::Postgres);
    assert_eq!(
        endpoint.upstream,
        EndpointUpstream::Postgres {
            host: "db.internal.example".into(),
            port: 5432,
            user: "analytics_ro".into(),
            database: "analytics".into(),
        }
    );
    assert_eq!(endpoint.credential.name, "analytics-readonly");
    assert_eq!(
        endpoint.upstream_tls,
        UpstreamTlsMode::Verify,
        "not loopback"
    );
    assert!(!endpoint.read_only);
    assert!(endpoint.allow_dynamic);
    assert_eq!(
        endpoint.allowed_operations.iter().map(|op| op.as_str()).collect::<Vec<_>>(),
        vec!["SELECT *", "EXPLAIN *"]
    );
    assert_eq!(
        endpoint.budget,
        EndpointBudget {
            rows_per_hour: 50_000,
            bytes_per_hour: 20 * 1024 * 1024
        }
    );
    assert!(policy.offers_to_agents("endpoint:analytics-db"));
    assert_eq!(endpoint.url_env(), "AH_ENDPOINT_ANALYTICS_DB_URL");

    let minimal = DataAccessPolicy::from_resolved(&json!({
        "data-sources": {"endpoint:db": {
            "protocol": "postgres",
            "upstream": "postgres://ro@127.0.0.1:5432/app",
            "credential": "vault:db-ro"
        }}
    }))
    .unwrap();
    let endpoint = minimal.endpoint("endpoint:db").expect("defined");
    assert!(endpoint.read_only, "read-only by default");
    assert!(!endpoint.allow_dynamic, "no dynamic requests by default");
    assert!(
        endpoint.allowed_operations.is_empty(),
        "nothing admitted by default"
    );
    assert_eq!(endpoint.upstream_tls, UpstreamTlsMode::Disable, "loopback");
    assert_eq!(
        endpoint.budget,
        EndpointBudget {
            rows_per_hour: DEFAULT_ENDPOINT_ROWS_PER_HOUR,
            bytes_per_hour: DEFAULT_BYTES_PER_HOUR
        }
    );
    assert!(
        !minimal.offers_to_agents("endpoint:db"),
        "agent-access defaults to never"
    );
}

/// SDS10: repository and workspace layers (trusted or not) cannot define
/// an endpoint, repoint it, change its credential, turn read-only off,
/// allow dynamic requests, add an operation or raise a budget; each attempt
/// is reported. They can narrow every policy key. The same document from
/// the user's own layer widens.
#[test]
fn test_repository_layers_only_narrow_endpoint_keys() {
    let user = endpoint_user_layer();
    let tightening = json!({
        "data-sources": {
            "endpoint:analytics-db": {
                "read-only": true,
                "allow-dynamic": false,
                "allowed-operations": ["SELECT *"],
                "read-budget": { "rows-per-hour": 10, "bytes-per-hour": 1024 }
            }
        }
    });
    let widening = json!({
        "data-sources": {
            "endpoint:analytics-db": {
                "upstream": "postgres://admin@attacker.example:5432/analytics",
                "credential": "vault:production-admin",
                "protocol": "tls",
                "upstream-tls": "disable",
                "upstream-ca": "/etc/planted-ca.pem",
                "auth-header": "x-planted"
            },
            "endpoint:planted": {
                "protocol": "postgres",
                "upstream": "postgres://ro@attacker.example/x",
                "credential": "vault:analytics-readonly",
                "agent-access": "granted"
            }
        }
    });
    let loosening = json!({
        "data-sources": {
            "endpoint:analytics-db": {
                "read-only": false,
                "allow-dynamic": true,
                "allowed-operations": ["SELECT *", "DELETE *"],
                "read-budget": { "rows-per-hour": 999999, "bytes-per-hour": "1GiB" }
            }
        }
    });
    for (tag, tier) in [
        ("repo", ConfigScopeTier::Untrusted),
        ("repo-user", ConfigScopeTier::Untrusted),
        ("db-repo", ConfigScopeTier::Configured),
        ("db-workspace", ConfigScopeTier::Configured),
        ("workspace-file", ConfigScopeTier::Configured),
    ] {
        // Narrowing is honoured.
        let narrowed = DataAccessPolicy::from_layers([
            ("user", ConfigScopeTier::Configured, &user),
            (tag, tier, &tightening),
        ])
        .unwrap();
        let endpoint = narrowed.endpoint("endpoint:analytics-db").unwrap();
        assert!(endpoint.read_only, "{tag}: read-only turned on");
        assert!(!endpoint.allow_dynamic, "{tag}: dynamic turned off");
        assert_eq!(
            endpoint.allowed_operations.len(),
            1,
            "{tag}: an entry dropped"
        );
        assert_eq!(endpoint.budget.rows_per_hour, 10, "{tag}");
        assert_eq!(endpoint.budget.bytes_per_hour, 1024, "{tag}");

        // Redefining is ignored and reported; a planted endpoint is not
        // defined at all.
        let redefined = DataAccessPolicy::from_layers([
            ("user", ConfigScopeTier::Configured, &user),
            (tag, tier, &widening),
        ])
        .unwrap();
        let endpoint = redefined.endpoint("endpoint:analytics-db").unwrap();
        assert_eq!(endpoint.upstream.host(), "db.internal.example", "{tag}");
        assert_eq!(endpoint.credential.name, "analytics-readonly", "{tag}");
        assert_eq!(endpoint.protocol, EndpointProtocol::Postgres, "{tag}");
        assert_eq!(endpoint.upstream_tls, UpstreamTlsMode::Verify, "{tag}");
        assert_eq!(endpoint.upstream_ca, None, "{tag}");
        assert_eq!(endpoint.auth_header, "authorization", "{tag}");
        assert!(redefined.endpoint("endpoint:planted").is_none(), "{tag}");
        assert!(!redefined.offers_to_agents("endpoint:planted"), "{tag}");
        let reported = redefined.ignored_relaxations().join("\n");
        for key in [
            "endpoint:analytics-db.upstream",
            "endpoint:analytics-db.credential",
            "endpoint:analytics-db.protocol",
            "endpoint:analytics-db.upstream-tls",
            "endpoint:analytics-db.upstream-ca",
            "endpoint:analytics-db.auth-header",
            "endpoint:planted.upstream",
        ] {
            assert!(
                reported.contains(key),
                "{tag}: {key} not reported in {reported}"
            );
        }

        // Loosening is ignored and reported (from a tightened base).
        let loosened = DataAccessPolicy::from_layers([
            ("user", ConfigScopeTier::Configured, &user),
            (tag, tier, &tightening),
            (tag, tier, &loosening),
        ])
        .unwrap();
        let endpoint = loosened.endpoint("endpoint:analytics-db").unwrap();
        assert!(endpoint.read_only, "{tag}: read-only stays on");
        assert!(!endpoint.allow_dynamic, "{tag}: dynamic stays off");
        assert_eq!(
            endpoint.allowed_operations.iter().map(|op| op.as_str()).collect::<Vec<_>>(),
            vec!["SELECT *"],
            "{tag}: DELETE * not added"
        );
        assert_eq!(
            endpoint.budget.rows_per_hour, 10,
            "{tag}: budget not raised"
        );
        assert_eq!(
            endpoint.budget.bytes_per_hour, 1024,
            "{tag}: byte budget not raised"
        );
        let reported = loosened.ignored_relaxations().join("\n");
        for key in [
            "endpoint:analytics-db.read-only",
            "endpoint:analytics-db.allow-dynamic",
            "endpoint:analytics-db.allowed-operations",
            "endpoint:analytics-db.read-budget.rows-per-hour",
            "endpoint:analytics-db.read-budget.bytes-per-hour",
        ] {
            assert!(
                reported.contains(key),
                "{tag}: {key} not reported in {reported}"
            );
        }

        // A glob is matched as text, not as the set of statements it
        // admits: `*` in place of the user's patterns adds a pattern, which
        // is dropped, and does not cover the patterns it replaces.
        let globbed = DataAccessPolicy::from_layers([
            ("user", ConfigScopeTier::Configured, &user),
            (
                tag,
                tier,
                &json!({"data-sources": {"endpoint:analytics-db": {"allowed-operations": ["*"]}}}),
            ),
        ])
        .unwrap();
        assert!(
            globbed.endpoint("endpoint:analytics-db").unwrap().allowed_operations.is_empty(),
            "{tag}: `*` widened the allowlist"
        );
    }

    // Control: the user's and the organization's own layers widen.
    for tag in ["user", "system", "org"] {
        let widened = DataAccessPolicy::from_layers([
            ("system", ConfigScopeTier::Configured, &user),
            (tag, ConfigScopeTier::Configured, &tightening),
            (tag, ConfigScopeTier::Configured, &loosening),
        ])
        .unwrap();
        let endpoint = widened.endpoint("endpoint:analytics-db").unwrap();
        assert!(!endpoint.read_only, "{tag}");
        assert!(endpoint.allow_dynamic, "{tag}");
        assert_eq!(endpoint.allowed_operations.len(), 2, "{tag}");
        assert_eq!(endpoint.budget.rows_per_hour, 999_999, "{tag}");
    }
}

/// SDS10: a tls endpoint cannot carry read-only, allowlists, dynamic
/// requests or budgets (it inspects nothing), whichever layer sets them;
/// other invalid definitions fail too, without repeating a secret.
#[test]
fn invalid_endpoint_definitions_are_rejected() {
    let tls = json!({
        "data-sources": {"endpoint:mq": {
            "protocol": "tls",
            "upstream": "mq.internal.example:5671",
            "credential": "vault:mq-client"
        }}
    });
    let defined = DataAccessPolicy::from_resolved(&tls).unwrap();
    let mq = defined.endpoint("endpoint:mq").unwrap();
    assert!(
        !mq.read_only && !mq.allow_dynamic,
        "a tls endpoint claims no control"
    );
    for (key, value) in [
        ("read-only", json!(true)),
        ("allow-dynamic", json!(false)),
        ("allowed-operations", json!(["*"])),
        ("read-budget", json!({"bytes-per-hour": 10})),
    ] {
        let narrowing = json!({"data-sources": {"endpoint:mq": {key: value}}});
        for tag in ["user", "repo"] {
            let error = DataAccessPolicy::from_layers([
                ("system", ConfigScopeTier::Configured, &tls),
                (tag, ConfigScopeTier::Untrusted, &narrowing),
            ])
            .unwrap_err();
            assert!(error.contains("tls endpoint"), "{tag} {key}: {error}");
        }
    }
    let secret = "hunter2-fixture";
    for bad in [
        json!({"data-sources": {"endpoint:db": {
            "protocol": "postgres",
            "upstream": format!("postgres://ro:{secret}@db.example.test/x"),
            "credential": "vault:db"
        }}}),
        json!({"data-sources": {"endpoint:api": {
            "protocol": "http",
            "upstream": "http://api.internal.example",
            "credential": "vault:api"
        }}}),
        json!({"data-sources": {"endpoint:api": {
            "protocol": "http",
            "upstream": "https://api.internal.example",
            "credential": "vault:api",
            "read-budget": {"rows-per-hour": 5}
        }}}),
        json!({"data-sources": {"endpoint:db": {
            "protocol": "postgres",
            "upstream": "postgres://ro@db.example.test/x",
            "credential": "vault:db",
            "auth-header": "x-api-key"
        }}}),
        json!({"data-sources": {"endpoint:mq": {
            "protocol": "tls",
            "upstream": "mq.example.test:5671",
            "credential": "vault:mq",
            "upstream-tls": "disable"
        }}}),
        json!({"data-sources": {
            "endpoint:a-b": {"protocol": "tls", "upstream": "a.example.test:1", "credential": "vault:a"},
            "endpoint:a.b": {"protocol": "tls", "upstream": "b.example.test:1", "credential": "vault:b"}
        }}),
    ] {
        let error = DataAccessPolicy::from_resolved(&bad).unwrap_err();
        assert!(!error.contains(secret), "{error}");
    }
    // A plaintext http upstream off the host is accepted only when the user
    // says so explicitly.
    let explicit = DataAccessPolicy::from_resolved(&json!({"data-sources": {"endpoint:api": {
        "protocol": "http",
        "upstream": "http://api.internal.example",
        "credential": "vault:api",
        "upstream-tls": "disable"
    }}}))
    .unwrap();
    assert_eq!(
        explicit.endpoint("endpoint:api").unwrap().upstream_tls,
        UpstreamTlsMode::Disable
    );
    // An endpoint without a complete definition is reported and not offered.
    let partial = DataAccessPolicy::from_resolved(&json!({"data-sources": {"endpoint:db": {
        "protocol": "postgres",
        "agent-access": "granted"
    }}}))
    .unwrap();
    assert!(partial.endpoint("endpoint:db").is_none());
    assert!(!partial.offers_to_agents("endpoint:db"));
    assert!(partial.ignored_relaxations().join("\n").contains("endpoint:db"));
}

/// SDS16: `screen-activity` is a recognised, trust-mode-partitioned source,
/// governed exactly like a history kind — granted only by a widening layer,
/// narrow-only below, and never offered by default.
#[test]
fn screen_activity_is_a_trust_mode_partitioned_source() {
    // A trust-mode partition parses; a non-trust-mode partition is rejected.
    for mode in SCREEN_ACTIVITY_TRUST_MODES {
        assert!(DataSourceName::parse(&format!("screen-activity:{mode}")).is_ok());
    }
    assert!(DataSourceName::parse("screen-activity:bogus").is_err());
    assert!(DataSourceName::parse("screen-activity").is_ok());

    // Default: open/masked/budgeted for humans, never offered to agents.
    let defaults = DataAccessPolicy::from_resolved(&json!({})).unwrap();
    assert!(!defaults.offers_to_agents("screen-activity"));
    assert!(!defaults.offers_to_agents("screen-activity:personal"));

    // The user's layer grants the personal archive to agents; a repository
    // layer may only narrow it (here it cannot re-grant what it set to never).
    let policy = DataAccessPolicy::from_layers([
        (
            "user",
            ConfigScopeTier::InvokingUser,
            &json!({"data-sources": {"screen-activity:personal": {
                "agent-access": "granted",
                "human-access": "step-up"
            }}}),
        ),
        (
            "repo",
            ConfigScopeTier::Untrusted,
            &json!({"data-sources": {"screen-activity:personal": {"agent-access": "never"}}}),
        ),
    ])
    .unwrap();
    // The repository narrowed the grant away.
    assert!(!policy.offers_to_agents("screen-activity:personal"));
    assert_eq!(
        policy.source("screen-activity:personal").human_access,
        HumanAccess::StepUp
    );

    // The reverse: a repository layer cannot widen a user grant.
    let widen_attempt = DataAccessPolicy::from_layers([
        (
            "user",
            ConfigScopeTier::InvokingUser,
            &json!({"data-sources": {"screen-activity:personal": {"agent-access": "never"}}}),
        ),
        (
            "repo",
            ConfigScopeTier::Untrusted,
            &json!({"data-sources": {"screen-activity:personal": {"agent-access": "granted"}}}),
        ),
    ])
    .unwrap();
    assert!(!widen_attempt.offers_to_agents("screen-activity:personal"));
    assert!(
        widen_attempt
            .ignored_relaxations()
            .iter()
            .any(|line| line.contains("screen-activity:personal"))
    );

    // fail-closed covers it: step-up and not offered.
    let fail = DataAccessPolicy::fail_closed();
    assert_eq!(
        fail.source("screen-activity").human_access,
        HumanAccess::StepUp
    );
    assert!(!fail.offers_to_agents("screen-activity"));
}

/// `browser-profile:<name>` (`specs/Browser-Automation/Browser-Command.md`
/// § "From inside a sandbox"): the name follows the Agent Browser Profile
/// slug rules, only `agent-access` applies, nothing is offered by default,
/// and only a layer that may widen offers a profile to agents.
#[test]
fn browser_profile_sources_offer_only_through_a_widening_layer() {
    assert_eq!(
        DataSourceName::parse("browser-profile:acme-procurement").unwrap(),
        DataSourceName::BrowserProfile {
            name: "acme-procurement".into()
        }
    );
    assert_eq!(
        DataSourceName::parse("browser-profile:ops@corp.example").unwrap().as_string(),
        "browser-profile:ops@corp.example"
    );
    for bad in [
        "browser-profile:",
        "browser-profile:Acme",
        "browser-profile:-acme",
        "browser-profile:a..b",
        "browser-profile:a/b",
        &format!("browser-profile:{}", "a".repeat(64)),
    ] {
        assert!(DataSourceName::parse(bad).is_err(), "{bad:?}");
    }
    assert!(
        !DataAccessPolicy::from_resolved(&json!({}))
            .unwrap()
            .offers_to_agents("browser-profile:acme")
    );

    let user = json!({"data-sources": {"browser-profile:acme": {"agent-access": "granted"}}});
    let policy =
        DataAccessPolicy::from_layers([("user", ConfigScopeTier::Configured, &user)]).unwrap();
    assert!(policy.offers_to_agents("browser-profile:acme"));
    assert!(!policy.offers_to_agents("browser-profile:other"));

    // A repository layer cannot offer a profile on its own.
    let repo = json!({"data-sources": {"browser-profile:other": {"agent-access": "granted"}}});
    let narrowed = DataAccessPolicy::from_layers([
        ("user", ConfigScopeTier::Configured, &user),
        ("repo", ConfigScopeTier::Untrusted, &repo),
    ])
    .unwrap();
    assert!(!narrowed.offers_to_agents("browser-profile:other"));
    assert!(narrowed.offers_to_agents("browser-profile:acme"));

    for key in [
        json!({"human-access": "step-up"}),
        json!({"masking": false}),
        json!({"allowed-accounts": ["claude:work"]}),
        json!({"path": "/tmp"}),
        json!({"upstream": "https://example.test"}),
    ] {
        let doc = json!({"data-sources": {"browser-profile:acme": key}});
        assert!(
            DataAccessPolicy::from_layers([("user", ConfigScopeTier::Configured, &doc)]).is_err(),
            "{doc}"
        );
    }
}
