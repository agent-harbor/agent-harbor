// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The fixture environment is spelled out variable by variable, as the other
// launch harnesses do.
#![cfg(unix)]
#![allow(clippy::disallowed_methods)]

//! `ah accounts rotate` reads an absent 5-hour limit (milestone AL52 of
//! `milestones/2026-11-04-Account-Limits-Dashboard-Hub-and-Later.milestones.org`;
//! rule AL48-SEL of `specs/Credentials-Management.md`).
//!
//! A verified account (its usage API said it has no 5-hour limit, after a
//! 93 % 5-hour reading taken before verification) and a Max account at 40 %
//! of its 5-hour window share the same light weekly window. The real `ah`
//! binary runs `ah accounts rotate --dry-run` against an invented registry
//! and a real SQLite daemon database: it must choose the verified account,
//! print `no 5h cap` for it rather than the superseded share, and say the
//! same in `--json` (`fiveHour` null, `fiveHourLimit` `absent`).
//!
//! # Mocks
//!
//! None. The registry, the credential store, the daemon database and its
//! account-limits store are real, written as the daemon and
//! `ah accounts add` write them; the readings are recorded through
//! `AccountLimitStore::record_observation`, the store's own write path, so
//! no provider is called. `--dry-run` writes nothing into the fixture
//! configuration directory. Every account name, token and device id is an
//! invented fixture.

use std::path::{Path, PathBuf};
use std::process::Output;

use ah_account_limits::{
    FiveHourSignal, FiveHourVerdict, LimitProvider, LimitSource, ObservationId, ObservedAccount,
    ResetBasis, WindowKind, WindowObservation, WindowStatus, WindowValues,
    five_hour_marker_observation,
};
use ah_credentials::{Account, AgentSoftware, CredentialsConfig, types::AccountRegistry};
use ah_local_db::{AccountLimitStore, DEFAULT_TENANT_ID, Database, PoolConfig};
use serde_json::{Value, json};

/// The verified account: no 5-hour limit, a stale 93 % 5-hour row.
const VERIFIED: &str = "al52-verified-fixture";
/// A Max account at 40 % of its 5-hour window.
const MAX: &str = "al52-max-fixture";
const DEVICE: &str = "dev-al52-fixture";

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

/// Write both accounts, with invented claude.ai logins, into the registry
/// under `ah_home`.
async fn store_fixture_accounts(ah_home: &Path) {
    let config = CredentialsConfig {
        ah_home_override: Some(ah_home.to_path_buf()),
        ..CredentialsConfig::default()
    };
    let now = chrono::Utc::now();
    let mut registry = AccountRegistry::new();
    let mut accounts = Vec::new();
    for name in [VERIFIED, MAX] {
        let mut account = Account::new(name.to_string(), AgentSoftware::Claude);
        account.last_used = now - chrono::Duration::hours(1);
        account.created = now - chrono::Duration::days(30);
        registry.add_account(account.clone());
        accounts.push(account);
    }
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("write the fixture registry");
    for account in accounts {
        let token = format!("invented-oauth-access-{}", account.name);
        ah_credentials::storage::write_account_credentials(
            &config,
            &account,
            &json!({ "claudeAiOauth": {
                "accessToken": token,
                "refreshToken": format!("{token}-refresh"),
                "expiresAt": now.timestamp_millis() + 6 * HOUR_MS,
                "scopes": ["user:inference", "user:profile"],
                "subscriptionType": "max"
            }}),
            None,
            None,
        )
        .await
        .expect("write the fixture credential");
    }
}

/// One usage-API reading of `account`'s account-wide `kind` window.
fn reading(
    account: &str,
    kind: WindowKind,
    used_percent: f64,
    window_seconds: i64,
    reset_at_ms: i64,
    observed_at_ms: i64,
) -> WindowObservation {
    WindowObservation {
        values: WindowValues {
            account_id: format!("claude:{account}"),
            agent: "claude".into(),
            limit_provider: LimitProvider::Anthropic,
            window_kind: kind,
            scope: String::new(),
            label: None,
            used_percent: Some(used_percent),
            used: None,
            limit_value: None,
            unit: None,
            status: WindowStatus::Ok,
            reset_at_ms: Some(reset_at_ms),
            window_seconds: Some(window_seconds),
            observed_at_ms,
            source: LimitSource::ProviderApi,
            source_detail: Some("api/oauth/usage".into()),
            device_id: DEVICE.into(),
            observation_id: ObservationId::generate(observed_at_ms),
        },
        observed_at_raw_ms: observed_at_ms,
        reset_basis: ResetBasis::Absolute,
    }
}

/// The daemon database at `path`, migrated, with both accounts' readings and
/// the verified account's `absent` marker, newer than its 5-hour row.
async fn record_fixture_readings(path: &Path) {
    let database = Database::open_sqlite_path(path, &PoolConfig::default())
        .await
        .expect("the daemon database");
    let store = AccountLimitStore::new(database.pool());
    let now = chrono::Utc::now().timestamp_millis();
    let five_hour_reset = now + 3 * HOUR_MS;
    let weekly_reset = now + 4 * DAY_MS;
    let observations = vec![
        // Taken before verification: 93 % of a 5-hour window.
        reading(
            VERIFIED,
            WindowKind::Rolling5h,
            93.0,
            18_000,
            five_hour_reset,
            now - 2 * HOUR_MS,
        ),
        reading(
            VERIFIED,
            WindowKind::Weekly,
            10.0,
            604_800,
            weekly_reset,
            now - 10 * MINUTE_MS,
        ),
        five_hour_marker_observation(
            &ObservedAccount {
                account_id: format!("claude:{VERIFIED}"),
                agent: "claude".into(),
                limit_provider: LimitProvider::Anthropic,
            },
            FiveHourSignal::UsageApi,
            FiveHourVerdict::Absent,
            LimitSource::ProviderApi,
            Some("api/oauth/usage".into()),
            DEVICE,
            now - 10 * MINUTE_MS,
        ),
        reading(
            MAX,
            WindowKind::Rolling5h,
            40.0,
            18_000,
            five_hour_reset,
            now - 10 * MINUTE_MS,
        ),
        reading(
            MAX,
            WindowKind::Weekly,
            10.0,
            604_800,
            weekly_reset,
            now - 10 * MINUTE_MS,
        ),
    ];
    for observation in &observations {
        store
            .record_observation(DEFAULT_TENANT_ID, observation, None, now)
            .await
            .expect("record a fixture reading");
    }
    database.close().await;
}

/// A fixture host: a home, an `AH_HOME` with the registry and the daemon
/// database, and the Claude configuration directory to rotate.
struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let fixture = Self { dir };
        for path in [fixture.home(), fixture.ah_home(), fixture.claude_home()] {
            std::fs::create_dir_all(&path).expect("create a fixture directory");
        }
        store_fixture_accounts(&fixture.ah_home()).await;
        record_fixture_readings(&fixture.ah_home().join("daemon.sqlite")).await;
        fixture
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    fn ah_home(&self) -> PathBuf {
        self.dir.path().join("ah-home")
    }

    fn claude_home(&self) -> PathBuf {
        self.dir.path().join("claude-config")
    }

    /// `ah accounts rotate --home <claude-config> --dry-run` and `extra`,
    /// with only the fixture's environment.
    async fn rotate(&self, extra: &[&str]) -> Output {
        let home = self.home();
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"));
        for (name, _) in std::env::vars_os() {
            let Some(name) = name.to_str() else {
                continue;
            };
            let ambient = ["AH_", "_AH_", "ANTHROPIC_", "CLAUDE", "XDG_"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
                || name.to_ascii_lowercase().ends_with("_proxy");
            if ambient && name != "AH_DEV_MODE" {
                command.env_remove(name);
            }
        }
        command
            .args(["accounts", "rotate", "--home"])
            .arg(self.claude_home())
            .arg("--dry-run")
            .args(extra)
            .env("HOME", &home)
            .env(ah_core::AH_TEST_HOME_ENV, &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("XDG_RUNTIME_DIR", home.join(".run"))
            .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
            .env("AH_HOME", self.ah_home())
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        let output = tokio::time::timeout(std::time::Duration::from_secs(120), command.output())
            .await
            .expect("ah accounts rotate finishes")
            .expect("run ah accounts rotate");
        assert!(
            output.status.success(),
            "ah accounts rotate failed: {}\nstdout: {}\nstderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }
}

/// AL52: `ah accounts rotate --dry-run` chooses the verified account on its
/// weekly window and prints `no 5h cap` for it, never the superseded 93 %;
/// `--json` reports `fiveHour` null and `fiveHourLimit` `absent` for it, and
/// the Max account's 40 % as before. Falsified by the output printing the
/// superseded share.
#[tokio::test]
async fn e2e_al52_accounts_rotate_prints_no_5h_cap() {
    let fixture = Fixture::new().await;

    let text = fixture.rotate(&[]).await;
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(
        stdout.contains(&format!(
            "selected '{VERIFIED}' (no 5h cap, weekly 10% used)"
        )),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("behind it: {MAX} (5h 40% used)")),
        "{stdout}"
    );
    assert!(
        !stdout.contains("93%"),
        "the superseded share printed: {stdout}"
    );
    assert!(stdout.contains("--dry-run: nothing written"), "{stdout}");

    let json = fixture.rotate(&["--json"]).await;
    let view: Value = serde_json::from_slice(&json.stdout).unwrap_or_else(|error| {
        panic!(
            "--json printed no JSON object ({error}): {}",
            String::from_utf8_lossy(&json.stdout)
        )
    });
    let chosen = &view["chosen"];
    assert_eq!(chosen["account"], VERIFIED, "{view}");
    assert_eq!(chosen["fiveHour"], Value::Null, "{view}");
    assert_eq!(chosen["fiveHourUsedPercent"], Value::Null, "{view}");
    assert_eq!(chosen["fiveHourLimit"], "absent", "{view}");
    assert_eq!(chosen["weekly"], "10%", "{view}");
    let runner = &view["runnersUp"][0];
    assert_eq!(runner["account"], MAX, "{view}");
    assert_eq!(runner["fiveHour"], "40%", "{view}");
    assert_eq!(runner["fiveHourLimit"], "present", "{view}");
    assert_eq!(view["wroteTo"], "none", "{view}");
    assert!(
        !json.stdout.windows(3).any(|bytes| bytes == b"93%"),
        "{view}"
    );

    // `--dry-run` wrote nothing into the directory it was given.
    assert!(
        std::fs::read_dir(fixture.claude_home())
            .expect("the directory")
            .next()
            .is_none(),
        "--dry-run wrote into the configuration directory"
    );
}
