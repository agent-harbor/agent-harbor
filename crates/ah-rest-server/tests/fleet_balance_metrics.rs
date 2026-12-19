// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The fleet balance's Prometheus metrics (`specs/Fleet-Balance/Balance-Model.md`,
//! Interfaces, Metrics, and its choices of 2026-12-13; FBAL-M4), read from
//! the hub registry's own text rendering, the body `--metrics-listen`
//! serves.
//!
//! The registry is process-global; nextest runs each test in its own
//! process, so the tests do not see each other's series. Snapshots are the
//! shared fixtures (`fixtures/fleet-balance/snapshots/`); the quota counter
//! reads waste events and credential facts the tests store in the real
//! in-memory database of [`MockServerDependencies`], whose mocks are not
//! reached.

use ah_account_limits::{CredentialFacts, LimitSource, ObservationId, SignedInState};
use ah_hub_metrics::hub;
use ah_local_db::{AccountLimitStore, DEFAULT_TENANT_ID, FleetBalanceHistory, WasteRow};
use ah_rest_api_contract::fleet_balance::FleetBalanceSnapshot;
use ah_rest_server::config::{AcpConfig, DeploymentMode, ServerConfig};
use ah_rest_server::fleet_balance::metrics::{export_quota_expired, export_snapshot};
use ah_rest_server::mock_dependencies::MockServerDependencies;
use ah_rest_server::state::AppState;

const ORG: &str = DEFAULT_TENANT_ID;

fn fixture(name: &str) -> FleetBalanceSnapshot {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/fleet-balance/snapshots")
        .join(name);
    serde_json::from_str(&std::fs::read_to_string(path).expect("read fixture")).expect("snapshot")
}

/// The rendered lines of the fleet balance families.
fn balance_lines() -> Vec<String> {
    hub()
        .render()
        .lines()
        .filter(|line| line.starts_with("ah_fleet_"))
        .map(str::to_string)
        .collect()
}

/// A snapshot sets each pool's supplies, binding flags and waiting work
/// (the sum of the five kinds, each non-zero in `any`); the next snapshot,
/// without the macOS pool, removes its series from all three families
/// (the choice of 2026-12-16, reversing 2026-12-13's 0), while `any` keeps
/// its values.
#[test]
fn test_a_pool_that_vanishes_has_no_balance_series() {
    let mut snapshot = fixture("backlog-binding.json");
    let waiting = &mut snapshot.pools[0].waiting_on_operator;
    (waiting.initiatives, waiting.issues) = (4, 5);
    snapshot.pools[1].waiting_on_operator.inbox = 2;
    assert!(export_snapshot(DeploymentMode::SingleUser, &snapshot));
    let lines = balance_lines();
    for expected in [
        r#"ah_fleet_balance_sessions{pool="any",resource="compute"} 14"#,
        r#"ah_fleet_balance_sessions{pool="any",resource="inference"} 22"#,
        r#"ah_fleet_balance_sessions{pool="any",resource="backlog"} 6"#,
        r#"ah_fleet_balance_sessions{pool="any",resource="operator"} 14"#,
        r#"ah_fleet_balance_binding{pool="any",resource="backlog"} 1"#,
        r#"ah_fleet_balance_binding{pool="any",resource="compute"} 0"#,
        r#"ah_fleet_balance_binding{pool="macos-arm64",resource="compute"} 1"#,
        r#"ah_fleet_balance_waiting_on_operator{pool="any"} 15"#,
        r#"ah_fleet_balance_waiting_on_operator{pool="macos-arm64"} 2"#,
        r#"ah_fleet_balance_sessions{pool="macos-arm64",resource="compute"} 2"#,
    ] {
        assert!(
            lines.iter().any(|line| line == expected),
            "{expected} in {lines:#?}"
        );
    }
    // The macOS pool's series, in each family, before it vanishes: without
    // them the absence below would hold vacuously.
    let families = [
        "ah_fleet_balance_sessions{",
        "ah_fleet_balance_binding{",
        "ah_fleet_balance_waiting_on_operator{",
    ];
    let mac_series = |lines: &[String], family: &str| -> Vec<String> {
        lines
            .iter()
            .filter(|line| line.starts_with(family) && line.contains(r#"pool="macos-arm64""#))
            .cloned()
            .collect()
    };
    for family in families {
        assert!(
            !mac_series(&lines, family).is_empty(),
            "{family} in {lines:#?}"
        );
    }

    let mut without_mac = snapshot.clone();
    without_mac.pools.retain(|pool| pool.pool == "any");
    assert!(export_snapshot(DeploymentMode::SingleUser, &without_mac));
    let lines = balance_lines();
    for family in families {
        assert!(
            mac_series(&lines, family).is_empty(),
            "{family} in {lines:#?}"
        );
    }
    for expected in [
        r#"ah_fleet_balance_sessions{pool="any",resource="compute"} 14"#,
        r#"ah_fleet_balance_sessions{pool="any",resource="inference"} 22"#,
        r#"ah_fleet_balance_sessions{pool="any",resource="backlog"} 6"#,
        r#"ah_fleet_balance_sessions{pool="any",resource="operator"} 14"#,
        r#"ah_fleet_balance_binding{pool="any",resource="backlog"} 1"#,
        r#"ah_fleet_balance_binding{pool="any",resource="compute"} 0"#,
        r#"ah_fleet_balance_waiting_on_operator{pool="any"} 15"#,
    ] {
        assert!(
            lines.iter().any(|line| line == expected),
            "{expected} in {lines:#?}"
        );
    }
}

/// Absent = unknown (the choice of 2026-12-15): a supply known in one
/// snapshot and unknown in the next has no series in the second scrape,
/// rather than reading 0; the pool's known supplies and the other pool keep
/// theirs, and a supply known again comes back.
#[test]
fn test_a_supply_that_becomes_unknown_has_no_series() {
    let snapshot = fixture("backlog-binding.json");
    assert!(export_snapshot(DeploymentMode::SingleUser, &snapshot));
    let backlog = r#"ah_fleet_balance_sessions{pool="any",resource="backlog"}"#;
    let operator = r#"ah_fleet_balance_sessions{pool="any",resource="operator"}"#;
    let series = |lines: &[String], name: &str| -> Vec<String> {
        lines
            .iter()
            .filter(|line| line.starts_with(&format!("{name} ")))
            .cloned()
            .collect()
    };
    let lines = balance_lines();
    assert_eq!(series(&lines, backlog), vec![format!("{backlog} 6")]);
    assert_eq!(series(&lines, operator), vec![format!("{operator} 14")]);

    let mut unknown = snapshot.clone();
    unknown.pools[0].backlog = None;
    unknown.pools[0].operator = None;
    assert!(export_snapshot(DeploymentMode::SingleUser, &unknown));
    let lines = balance_lines();
    assert!(series(&lines, backlog).is_empty(), "{lines:#?}");
    assert!(series(&lines, operator).is_empty(), "{lines:#?}");
    for expected in [
        r#"ah_fleet_balance_sessions{pool="any",resource="compute"} 14"#,
        r#"ah_fleet_balance_sessions{pool="macos-arm64",resource="backlog"} 5"#,
        r#"ah_fleet_balance_binding{pool="any",resource="backlog"} 1"#,
    ] {
        assert!(
            lines.iter().any(|line| line == expected),
            "{expected} in {lines:#?}"
        );
    }

    assert!(export_snapshot(DeploymentMode::SingleUser, &snapshot));
    assert_eq!(
        series(&balance_lines(), backlog),
        vec![format!("{backlog} 6")]
    );
}

/// A multi-tenant hub exports none of them: its organizations' pools would
/// share series.
#[test]
fn test_a_multi_tenant_server_exports_no_balance_metrics() {
    assert!(!export_snapshot(
        DeploymentMode::MultiTenant,
        &fixture("backlog-binding.json")
    ));
    assert!(balance_lines().is_empty(), "{:#?}", balance_lines());
}

async fn state() -> AppState {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("ACP bind addr"),
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    };
    Box::pin(async { MockServerDependencies::new(config).await.expect("mock deps").into_state() })
        .await
}

fn quota_expired(account: &str, key: &str, amount: f64) -> WasteRow {
    WasteRow {
        kind: "quota_expired".to_string(),
        dedupe_key: key.to_string(),
        at: "2026-12-11T10:00:00.000000Z".to_string(),
        subject: account.to_string(),
        amount,
        tag: None,
    }
}

/// The quota counter sums the stored `quota_expired` events by the
/// account's agent and plan tier, `unknown` without one; the hour kinds
/// do not count; and a multi-tenant hub exports nothing.
#[tokio::test]
async fn test_quota_expired_counts_by_provider_and_plan() {
    let state = state().await;
    let now = chrono::Utc::now().timestamp_millis();
    AccountLimitStore::for_database(&state.db)
        .upsert_credential_facts(
            ORG,
            &CredentialFacts {
                account_id: "claude:work-a".into(),
                device_id: "proxy:fbal-m4-test".into(),
                signed_in: SignedInState::SignedIn,
                credential_kind: None,
                access_expires_at_ms: None,
                refresh_expires_at_ms: None,
                issued_token_expires_at_ms: None,
                session_expires_at_ms: None,
                plan_tier: Some("max".into()),
                last_verified_at_ms: Some(now),
                last_verify_result: None,
                refresh_urgency: None,
                factors: Vec::new(),
                observed_at_ms: now,
                source: LimitSource::CredentialMetadata,
                observation_id: ObservationId::generate(now),
            },
            now,
        )
        .await
        .expect("record the plan tier");
    {
        let mut tx = state.db.begin_tenant_tx(ORG).await.expect("tx");
        for event in [
            quota_expired("claude:work-a", "a1", 6.0),
            quota_expired("claude:work-a", "a2", 1.5),
            quota_expired("codex:work-b", "b1", 2.0),
            WasteRow {
                kind: "backlog_starved".to_string(),
                subject: "any".to_string(),
                ..quota_expired("any", "h1", 9.0)
            },
        ] {
            FleetBalanceHistory::record_waste(tx.as_mut(), ORG, &event)
                .await
                .expect("record waste");
        }
        tx.commit().await.expect("commit");
    }

    assert!(
        !export_quota_expired(DeploymentMode::MultiTenant, &state.db, ORG)
            .await
            .expect("export")
    );
    assert!(balance_lines().is_empty());
    assert!(
        export_quota_expired(DeploymentMode::SingleUser, &state.db, ORG)
            .await
            .expect("export")
    );
    let lines = balance_lines();
    assert_eq!(
        lines,
        vec![
            r#"ah_fleet_quota_expired_session_hours_total{provider="claude",plan="max"} 7.5"#
                .to_string(),
            r#"ah_fleet_quota_expired_session_hours_total{provider="codex",plan="unknown"} 2"#
                .to_string(),
        ]
    );
}
