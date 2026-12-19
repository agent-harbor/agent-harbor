// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's inbound agent policy service (`ah_core::inbound_policy`;
//! `specs/Inbound-Agent-Policies.md` § "Built-in policies", "The built-ins'
//! values"; milestone Inbound-Agent-Policies M0, verification
//! `inbound_policy_builtin_seed_and_protect`).
//!
//! What it proves, on each database backend:
//!
//! - a fresh organization's first read finds the five built-ins, at version
//!   1 with the values the spec gives, and a second read writes none again;
//! - deleting `quarantine` (or any built-in) fails and leaves it, while an
//!   organization's own policy is deleted (the negative control: delete does
//!   work);
//! - strengthening `quarantine` succeeds and bumps its version; weakening it,
//!   changing its match or priority, or editing a stale version fails and
//!   changes nothing;
//! - a policy's left-out fields take the organization's `quarantine`, so a
//!   starting point inherited into its `"none"` workspace is refused, and
//!   `install_grant` outside a voice policy is refused;
//! - a non-protected built-in is edited freely.
//!
//! # Mocks
//!
//! None: the real migrated schema, on a SQLite file and on PostgreSQL.
//! PostgreSQL is mandatory (`DATABASE_URL`, from the ephemeral cluster of
//! `scripts/with-ephemeral-postgres.sh`): its absence fails the test rather
//! than skipping half of it. A fresh organization id per run keeps runs apart.

use ah_config_types::inbound_policy::{
    DeliveryRights, InboundPolicyEntry, InboundPolicyMatch, InboundPolicyTemplate, built_in,
    built_in_policies, parse_template,
};
use ah_core::inbound_policy::{BUILT_IN_AUTHOR, InboundPolicies, InboundPolicyError};
use ah_local_db::{Database, PoolConfig, PostgresConfig, SslMode};
use serde_json::json;

fn template(value: serde_json::Value) -> InboundPolicyTemplate {
    parse_template(&value).unwrap_or_else(|e| panic!("{value}: {e}"))
}

async fn seed_and_protect(db: &Database) {
    let policies = InboundPolicies::for_database(db);
    let org = format!("org-{}", uuid::Uuid::new_v4().simple());
    let other = format!("org-{}", uuid::Uuid::new_v4().simple());

    // A fresh organization's first read writes the built-ins.
    let listed = policies.list(&org).await.unwrap();
    let mut names: Vec<&str> = listed.iter().map(|p| p.name.as_str()).collect();
    names.sort_unstable();
    let mut expected: Vec<String> = built_in_policies().into_iter().map(|p| p.name).collect();
    expected.sort_unstable();
    assert_eq!(names, expected);
    for shipped in built_in_policies() {
        let stored = listed.iter().find(|p| p.name == shipped.name).unwrap();
        assert!(stored.built_in && stored.version == 1, "{}", shipped.name);
        assert_eq!(stored.created_by, BUILT_IN_AUTHOR);
        assert_eq!(
            (stored.matching.clone(), stored.priority),
            (shipped.matching.clone(), shipped.priority)
        );
        assert_eq!(
            stored.template, shipped.template,
            "{} as the spec gives it",
            shipped.name
        );
    }
    assert_eq!(
        policies.ensure_built_ins(&org).await.unwrap(),
        0,
        "a second read writes none"
    );
    assert_eq!(policies.list(&org).await.unwrap().len(), 5);
    assert!(
        policies.get(&other, &listed[0].id).await.unwrap().is_none(),
        "another organization does not see them"
    );

    let quarantine = policies.get_by_name(&org, built_in::QUARANTINE).await.unwrap().unwrap();

    // Deleting a built-in fails and leaves it.
    for name in [
        built_in::QUARANTINE,
        built_in::VOICE_AMBIENT,
        built_in::TRUSTED_TASK,
    ] {
        let policy = policies.get_by_name(&org, name).await.unwrap().unwrap();
        let error = policies.delete(&org, &policy.id).await.expect_err(name);
        assert!(
            matches!(&error, InboundPolicyError::BuiltInNotDeletable(n) if n == name),
            "{error}"
        );
        assert!(
            policies.get(&org, &policy.id).await.unwrap().is_some(),
            "{name} stays"
        );
    }
    // Negative control: an organization's own policy is deleted.
    let own = policies
        .create(
            &org,
            "admin",
            &InboundPolicyEntry {
                name: "support-email".to_string(),
                priority: 10,
                matching: InboundPolicyMatch {
                    channel_type: Some("email".to_string()),
                    ..Default::default()
                },
                template: template(json!({"delivery_rights": "report"})),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        (own.version, own.built_in, own.created_by.as_str()),
        (1, false, "admin")
    );
    assert!(matches!(
        policies
            .create(
                &org,
                "admin",
                &InboundPolicyEntry {
                    name: "support-email".into(),
                    ..entry_named("x")
                }
            )
            .await,
        Err(InboundPolicyError::NameTaken(_))
    ));
    policies.delete(&org, &own.id).await.expect("an ordinary policy is deleted");
    assert!(policies.get(&org, &own.id).await.unwrap().is_none());

    // Strengthening quarantine succeeds and bumps its version.
    let mut stronger = quarantine.template.clone();
    stronger.caps.as_mut().unwrap().max_wall_clock_minutes = Some(5);
    let edited = policies
        .update(
            &org,
            &quarantine.id,
            1,
            &quarantine.matching,
            quarantine.priority,
            &stronger,
        )
        .await
        .expect("strengthening quarantine");
    assert_eq!(edited.version, 2);
    assert_eq!(
        edited.template.caps.unwrap().max_wall_clock_minutes,
        Some(5)
    );

    // Weakening it, moving its match or priority, or a stale edit fails.
    let mut weaker = stronger.clone();
    weaker.delivery_rights = Some(DeliveryRights::Push);
    let error = policies
        .update(
            &org,
            &quarantine.id,
            2,
            &quarantine.matching,
            quarantine.priority,
            &weaker,
        )
        .await
        .expect_err("weakening quarantine");
    assert!(
        matches!(&error, InboundPolicyError::Refused(r) if r.field == "delivery_rights"),
        "{error}"
    );
    let wider = InboundPolicyMatch::default();
    let error = policies
        .update(
            &org,
            &quarantine.id,
            2,
            &wider,
            quarantine.priority,
            &stronger,
        )
        .await
        .expect_err("moving quarantine's match");
    assert!(
        matches!(
            error,
            InboundPolicyError::BuiltInFixed { field: "match", .. }
        ),
        "{error}"
    );
    let error = policies
        .update(&org, &quarantine.id, 2, &quarantine.matching, 9, &stronger)
        .await
        .expect_err("moving quarantine's priority");
    assert!(
        matches!(
            error,
            InboundPolicyError::BuiltInFixed {
                field: "priority",
                ..
            }
        ),
        "{error}"
    );
    let error = policies
        .update(
            &org,
            &quarantine.id,
            1,
            &quarantine.matching,
            quarantine.priority,
            &stronger,
        )
        .await
        .expect_err("a stale edit");
    assert!(
        matches!(error, InboundPolicyError::Stale { expected: 1 }),
        "{error}"
    );
    let now = policies.get(&org, &quarantine.id).await.unwrap().unwrap();
    assert_eq!(
        (now.version, now.template.delivery_rights),
        (2, Some(DeliveryRights::ReplyOnly))
    );

    // A left-out field takes the organization's quarantine.
    let error = policies
        .create(
            &org,
            "admin",
            &InboundPolicyEntry {
                template: template(json!({"starting_point": "main"})),
                ..entry_named("sp")
            },
        )
        .await
        .expect_err("a starting point inherited into workspace none");
    assert!(
        matches!(&error, InboundPolicyError::Refused(r) if r.field == "starting_point"),
        "{error}"
    );
    policies
        .create(
            &org,
            "admin",
            &InboundPolicyEntry {
                template: template(json!({"workspace": "ws-1", "starting_point": "main"})),
                ..entry_named("sp")
            },
        )
        .await
        .expect("the twin with its own workspace");
    let error = policies
        .create(
            &org,
            "admin",
            &InboundPolicyEntry {
                template: template(json!({"credential_scope": "install_grant"})),
                ..entry_named("grant")
            },
        )
        .await
        .expect_err("install_grant outside voice");
    assert!(
        matches!(&error, InboundPolicyError::Refused(r) if r.field == "credential_scope"),
        "{error}"
    );

    // A non-protected built-in is edited freely, wider match included.
    let trusted = policies.get_by_name(&org, built_in::TRUSTED_TASK).await.unwrap().unwrap();
    let mut merge = trusted.template.clone();
    merge.delivery_rights = Some(DeliveryRights::Merge);
    let edited = policies
        .update(
            &org,
            &trusted.id,
            1,
            &InboundPolicyMatch::default(),
            3,
            &merge,
        )
        .await
        .expect("trusted-task may be widened");
    assert_eq!((edited.version, edited.priority), (2, 3));
}

fn entry_named(name: &str) -> InboundPolicyEntry {
    InboundPolicyEntry {
        name: name.to_string(),
        priority: 0,
        matching: InboundPolicyMatch::default(),
        template: InboundPolicyTemplate::default(),
    }
}

#[tokio::test]
async fn inbound_policy_builtin_seed_and_protect() {
    let dir = tempfile::tempdir().unwrap();
    let sqlite =
        Database::open_sqlite_path(&dir.path().join("local.sqlite"), &PoolConfig::default())
            .await
            .expect("open SQLite");
    seed_and_protect(&sqlite).await;

    let url = std::env::var("DATABASE_URL")
        .expect("DATABASE_URL must name the ephemeral PostgreSQL the test recipes provide; refusing a vacuous pass");
    assert!(
        url.starts_with("postgres"),
        "DATABASE_URL must be PostgreSQL, got {url}"
    );
    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 1,
            max_connections: 8,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };
    let postgres = Database::open_postgres(&url, &config)
        .await
        .expect("postgres opens and migrates");
    seed_and_protect(&postgres).await;
}
