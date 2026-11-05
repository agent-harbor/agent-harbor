// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `accounts.toml` stops carrying usage once the account limits store holds
//! it (`specs/Account-Limits-Dashboard.md` § What happens to the
//! `accounts.toml` snapshot; milestone AL9 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! A legacy registry file is written byte for byte as an older Agent Harbor
//! wrote it, loaded with `ah_credentials::storage`, imported into a real
//! SQLite daemon database through `ah_local_db::AccountLimitStore` exactly as
//! the daemon's import task does, and saved again.
//!
//! # Mocks
//!
//! None. The registry, the database and the store are real; the accounts
//! and readings are invented fixtures. The "other writer" of the lock test is
//! the test itself, taking the same real advisory lock file every registry
//! writer takes.

use ah_account_limits::{LimitSource, WindowKind};
use ah_credentials::account_limits::{
    LimitSnapshotSource, StoreLimitSnapshots, clear_imported_snapshots, legacy_import,
};
use ah_credentials::config::CredentialsConfig;
use ah_credentials::storage::{load_registry, save_registry};
use ah_credentials::types::{AgentSoftware, VerifyResult};
use ah_local_db::{AccountLimitStore, DEFAULT_TENANT_ID, Database, PoolConfig};
use chrono::{DateTime, Utc};

const DEVICE: &str = "dev-al9-compat-fixture";

/// A registry as Agent Harbor wrote it before AL9: `work-a` carries a 5-hour
/// usage snapshot and every other telemetry field; `idle` has telemetry but
/// no snapshot.
const LEGACY_ACCOUNTS_TOML: &str = r#"
[[accounts]]
name = "work-a"
agent = "Claude"
aliases = []
encrypted = false
created = "2026-06-18T00:00:00Z"
last_used = "2026-06-18T00:00:00Z"
status = "active"

[accounts.telemetry]
last-verified = "2026-06-19T06:00:00Z"
last-verify-result = "success"
consecutive-failures = 2
next-verify-after = "2026-06-19T06:30:00Z"
expires-at = "2026-07-01T00:00:00Z"
plan-tier = "max"
verify-notes = "fixture note"

[accounts.telemetry.rate-limits]
requests-used = 45
requests-limit = 50
requests-remaining = 5
reset-at = "2026-06-19T12:00:00Z"
window-seconds = 18000
observed-at = "2026-06-19T07:00:00Z"
usage-percent = 90

[[accounts]]
name = "idle"
agent = "Codex"
aliases = []
encrypted = false
created = "2026-06-18T00:00:00Z"
last_used = "2026-06-18T00:00:00Z"
status = "active"

[accounts.telemetry]
consecutive-failures = 0
plan-tier = "plus"
"#;

fn at(value: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(value).expect("timestamp").into()
}

#[tokio::test]
async fn test_save_registry_drops_rate_limits_after_import() {
    let home = tempfile::tempdir().expect("tempdir");
    let config = CredentialsConfig {
        storage_path: Some(home.path().join("credentials")),
        ..Default::default()
    };
    let accounts_file = config.accounts_file().expect("accounts file");
    std::fs::create_dir_all(accounts_file.parent().expect("parent")).expect("dir");
    std::fs::write(&accounts_file, LEGACY_ACCOUNTS_TOML).expect("write legacy registry");

    // The legacy file still parses, snapshot included.
    let registry = load_registry(&config).await.expect("a legacy accounts.toml parses");
    let before = registry.find_account("work-a").expect("work-a").telemetry.clone();
    let snapshot = before.rate_limits.clone().expect("the legacy snapshot is readable");
    assert_eq!(snapshot.requests_remaining, Some(5));
    assert_eq!(snapshot.window_seconds, Some(18_000));

    // A save before the import keeps the snapshot: nothing is lost before
    // the store holds it.
    save_registry(&config, &registry).await.expect("save before import");
    let text = std::fs::read_to_string(&accounts_file).expect("read");
    assert!(text.contains("rate-limits"), "{text}");

    // The daemon's import: record into the store, then clear what it recorded.
    let database =
        Database::open_sqlite_path(&home.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("daemon database");
    let store = AccountLimitStore::new(database.pool());
    let import = legacy_import(&registry, DEVICE);
    assert_eq!(import.windows.len(), 1, "only work-a has a snapshot");
    store
        .record_import(
            DEFAULT_TENANT_ID,
            &import.windows,
            &import.facts,
            Utc::now().timestamp_millis(),
        )
        .await
        .expect("record the import");
    let cleared = clear_imported_snapshots(&config, &import).await.expect("clear");
    assert_eq!(cleared, 1);

    // One more save, as any later writer does.
    let reloaded = load_registry(&config).await.expect("reload");
    save_registry(&config, &reloaded).await.expect("save after import");
    let text = std::fs::read_to_string(&accounts_file).expect("read");
    assert!(
        !text.contains("rate-limits"),
        "no rate-limits table once imported: {text}"
    );
    assert!(!text.contains("requests-remaining"), "{text}");

    // Every other telemetry field is preserved.
    let after_registry = load_registry(&config).await.expect("reload");
    let after = &after_registry.find_account("work-a").expect("work-a").telemetry;
    assert_eq!(after.rate_limits, None);
    assert_eq!(after.last_verified, Some(at("2026-06-19T06:00:00Z")));
    assert_eq!(after.last_verify_result, Some(VerifyResult::Success));
    assert_eq!(after.consecutive_failures, 2);
    assert_eq!(after.next_verify_after, Some(at("2026-06-19T06:30:00Z")));
    assert_eq!(after.expires_at, Some(at("2026-07-01T00:00:00Z")));
    assert_eq!(after.plan_tier.as_deref(), Some("max"));
    assert_eq!(after.verify_notes.as_deref(), Some("fixture note"));
    assert_eq!(
        after,
        &ah_credentials::HealthTelemetry {
            rate_limits: None,
            ..before.clone()
        }
    );
    let idle = &after_registry.find_account("idle").expect("idle").telemetry;
    assert_eq!(idle.plan_tier.as_deref(), Some("plus"));

    // The store holds the snapshot, and the readers find it there.
    let source = StoreLimitSnapshots::load(&store, DEFAULT_TENANT_ID).await.expect("load");
    let window = source
        .window("claude:work-a", WindowKind::Rolling5h, "")
        .expect("the imported 5-hour window");
    assert_eq!(window.requests_used, Some(45));
    assert_eq!(window.requests_limit, Some(50));
    assert_eq!(window.requests_remaining, Some(5));
    assert_eq!(window.reset_at, Some(at("2026-06-19T12:00:00Z")));
    assert_eq!(window.observed_at, at("2026-06-19T07:00:00Z"));
    let rows = store
        .latest_windows(DEFAULT_TENANT_ID, Some("claude:work-a"))
        .await
        .expect("rows");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].values.source, LimitSource::LegacyAccountsToml);

    // A re-run of the import finds nothing left to import or clear.
    let rerun = legacy_import(&after_registry, DEVICE);
    assert!(rerun.windows.is_empty());
    assert_eq!(
        clear_imported_snapshots(&config, &rerun).await.expect("clear"),
        0
    );
    database.close().await;
}

/// A snapshot that changed after the import read the registry is not the
/// one recorded, so it is kept for the next import rather than lost.
#[tokio::test]
async fn test_clear_keeps_a_snapshot_the_import_did_not_record() {
    let home = tempfile::tempdir().expect("tempdir");
    let config = CredentialsConfig {
        storage_path: Some(home.path().join("credentials")),
        ..Default::default()
    };
    let accounts_file = config.accounts_file().expect("accounts file");
    std::fs::create_dir_all(accounts_file.parent().expect("parent")).expect("dir");
    std::fs::write(&accounts_file, LEGACY_ACCOUNTS_TOML).expect("write legacy registry");

    let registry = load_registry(&config).await.expect("load");
    let import = legacy_import(&registry, DEVICE);

    // Another writer replaced the snapshot after the import read it.
    let mut changed = registry.clone();
    let account = changed.accounts.iter_mut().find(|a| a.name == "work-a").expect("work-a");
    account.telemetry.rate_limits.as_mut().expect("snapshot").observed_at =
        at("2026-06-19T08:00:00Z");
    save_registry(&config, &changed).await.expect("save");

    assert_eq!(
        clear_imported_snapshots(&config, &import).await.expect("clear"),
        0
    );
    let kept = load_registry(&config).await.expect("reload");
    let account = kept.find_account("work-a").expect("work-a");
    assert_eq!(account.agent, AgentSoftware::Claude);
    assert_eq!(
        account.telemetry.rate_limits.as_ref().map(|snapshot| snapshot.observed_at),
        Some(at("2026-06-19T08:00:00Z"))
    );
}

/// The text of a registry whose `work-a` carries a snapshot, a comment and
/// fields this build does not know (as a newer Agent Harbor might write
/// them), split around the snapshot table so a test can name the exact
/// bytes the removal must leave.
const ANNOTATED_HEAD: &str = r#"# Operator note: keep this comment.
[[accounts]]
name = "work-a"
agent = "Claude"
aliases = []
encrypted = false
created = "2026-06-18T00:00:00Z"
last_used = "2026-06-18T00:00:00Z"
status = "active"
future-account-field = "kept by a newer writer"

[accounts.telemetry]
consecutive-failures = 0
plan-tier   =   "max"   # odd spacing is kept too
future-telemetry-field = 7
"#;
const ANNOTATED_SNAPSHOT: &str = r#"
[accounts.telemetry.rate-limits]
requests-used = 45
requests-limit = 50
requests-remaining = 5
reset-at = "2026-06-19T12:00:00Z"
window-seconds = 18000
observed-at = "2026-06-19T07:00:00Z"
usage-percent = 90
"#;
const ANNOTATED_TAIL: &str = r#"
[[accounts]]
name = "idle"
agent = "Codex"
aliases = []
encrypted = false
created = "2026-06-18T00:00:00Z"
last_used = "2026-06-18T00:00:00Z"
status = "active"

[accounts.telemetry]
consecutive-failures = 0
plan-tier = "plus"
"#;

/// A credentials config rooted in a fresh temporary home, with
/// `accounts.toml` holding `text`.
fn registry_with(text: &str) -> (tempfile::TempDir, CredentialsConfig, std::path::PathBuf) {
    let home = tempfile::tempdir().expect("tempdir");
    let config = CredentialsConfig {
        storage_path: Some(home.path().join("credentials")),
        ..Default::default()
    };
    let accounts_file = config.accounts_file().expect("accounts file");
    std::fs::create_dir_all(accounts_file.parent().expect("parent")).expect("dir");
    std::fs::write(&accounts_file, text).expect("write registry");
    (home, config, accounts_file)
}

/// The removal deletes the `rate-limits` table and nothing else: every other
/// byte of the file (comments, spacing, fields this build does not know)
/// is unchanged, and a second run with the same import changes nothing.
/// Falsified by a typed load-and-save, which reformats the file and drops
/// the unknown fields.
#[tokio::test]
async fn test_clear_removes_only_the_snapshot_bytes_and_is_idempotent() {
    let original = format!("{ANNOTATED_HEAD}{ANNOTATED_SNAPSHOT}{ANNOTATED_TAIL}");
    let (_home, config, accounts_file) = registry_with(&original);

    let registry = load_registry(&config).await.expect("the annotated registry parses");
    let import = legacy_import(&registry, DEVICE);
    assert_eq!(import.windows.len(), 1);

    assert_eq!(
        clear_imported_snapshots(&config, &import).await.expect("clear"),
        1
    );
    let after = std::fs::read_to_string(&accounts_file).expect("read");
    assert_eq!(after, format!("{ANNOTATED_HEAD}{ANNOTATED_TAIL}"));

    // Idempotent: the same import again finds nothing and writes nothing.
    let modified = std::fs::metadata(&accounts_file).expect("metadata").modified().ok();
    assert_eq!(
        clear_imported_snapshots(&config, &import).await.expect("clear again"),
        0
    );
    assert_eq!(
        std::fs::read_to_string(&accounts_file).expect("read"),
        after
    );
    assert_eq!(
        std::fs::metadata(&accounts_file).expect("metadata").modified().ok(),
        modified
    );

    // The result still loads, with the snapshot gone and the rest intact.
    let reloaded = load_registry(&config).await.expect("reload");
    let work_a = reloaded.find_account("work-a").expect("work-a");
    assert_eq!(work_a.telemetry.rate_limits, None);
    assert_eq!(work_a.telemetry.plan_tier.as_deref(), Some("max"));
}

/// The removal reads `accounts.toml` only once it holds the registry lock,
/// and publishes before releasing it, so another writer's save that lands
/// while the removal waits is kept rather than overwritten by a stale copy.
/// The other writer is simulated by holding the same advisory lock every
/// registry writer takes (`.accounts.toml.lock`, `fs2` exclusive) and
/// rewriting the file under it. Falsified by reading before locking (the
/// removal would publish `idle`'s old plan tier).
#[tokio::test]
async fn test_clear_holds_the_registry_lock_across_its_read_and_write() {
    use fs2::FileExt as _;

    let original = format!("{ANNOTATED_HEAD}{ANNOTATED_SNAPSHOT}{ANNOTATED_TAIL}");
    let (_home, config, accounts_file) = registry_with(&original);
    let registry = load_registry(&config).await.expect("load");
    let import = legacy_import(&registry, DEVICE);

    let lock_path = accounts_file.with_file_name(".accounts.toml.lock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .expect("lock file");
    lock.lock_exclusive().expect("hold the registry lock");

    let clearing = tokio::spawn({
        let config = config.clone();
        async move { clear_imported_snapshots(&config, &import).await }
    });
    // The removal is waiting for the lock (its deadline is far longer).
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        !clearing.is_finished(),
        "the removal must wait for the lock"
    );

    // Another writer saves under the lock: `idle` moves to another plan.
    let concurrent = original.replace(r#"plan-tier = "plus""#, r#"plan-tier = "pro""#);
    assert_ne!(concurrent, original);
    std::fs::write(&accounts_file, &concurrent).expect("concurrent save");
    fs2::FileExt::unlock(&lock).expect("release the registry lock");

    assert_eq!(clearing.await.expect("join").expect("clear"), 1);
    let after = std::fs::read_to_string(&accounts_file).expect("read");
    assert!(after.contains(r#"plan-tier = "pro""#), "{after}");
    assert!(!after.contains("rate-limits"), "{after}");
    assert_eq!(after, concurrent.replace(ANNOTATED_SNAPSHOT, ""));
}

/// One reading of `account`'s account-wide `kind` window, as stored by the
/// usage-API collector (`provider_api`) or, with `from_headers`, by the
/// proxy's header sink.
fn al52_reading(
    account: &str,
    kind: WindowKind,
    used_percent: f64,
    observed_at_ms: i64,
    from_headers: bool,
) -> ah_account_limits::WindowObservation {
    use ah_account_limits::{
        LimitProvider, ObservationId, ResetBasis, WindowObservation, WindowStatus, WindowValues,
    };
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
            reset_at_ms: Some(observed_at_ms + 3 * 3_600_000),
            window_seconds: Some(18_000),
            observed_at_ms,
            source: if from_headers {
                LimitSource::ProxyHeader
            } else {
                LimitSource::ProviderApi
            },
            source_detail: None,
            device_id: DEVICE.into(),
            observation_id: ObservationId::generate(observed_at_ms),
        },
        observed_at_raw_ms: observed_at_ms,
        reset_basis: ResetBasis::Absolute,
    }
}

/// The marker of `verdict` from `signal` for `account`, observed at `at_ms`.
fn al52_marker(
    account: &str,
    signal: ah_account_limits::FiveHourSignal,
    verdict: ah_account_limits::FiveHourVerdict,
    at_ms: i64,
) -> ah_account_limits::WindowObservation {
    ah_account_limits::five_hour_marker_observation(
        &ah_account_limits::ObservedAccount {
            account_id: format!("claude:{account}"),
            agent: "claude".into(),
            limit_provider: ah_account_limits::LimitProvider::Anthropic,
        },
        signal,
        verdict,
        LimitSource::ProviderApi,
        None,
        DEVICE,
        at_ms,
    )
}

/// AL52 (`specs/Credentials-Management.md` § AL48-SEL, clause 1): the store
/// source derives each account's 5-hour state from the stored markers and
/// its account-wide `rolling_5h` row with `five_hour_limit_state`, the
/// derivation the REST server serves. In a real SQLite daemon database: an
/// `absent` marker newer than a 5-hour row gives `absent`, and the
/// superseded row is then no held limit; a newer body reading of the 5-hour
/// window flips it to `present`, a newer header reading does not; a newer
/// page marker without the bar against an API that showed it gives
/// `unknown`; with no marker, a 5-hour window gives `present` and none gives
/// `unknown`. Falsified by `StoreLimitSnapshots` ignoring the markers.
#[tokio::test]
async fn test_al52_the_store_source_derives_the_five_hour_state() {
    use ah_account_limits::FiveHourLimitState::{Absent, Present, Unknown};
    use ah_account_limits::FiveHourSignal::{UsageApi, UsagePage};
    use ah_account_limits::FiveHourVerdict;
    use ah_credentials::types::Account;

    let home = tempfile::tempdir().expect("tempdir");
    let database =
        Database::open_sqlite_path(&home.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("daemon database");
    let store = AccountLimitStore::new(database.pool());
    let now = Utc::now().timestamp_millis();
    let hour = 3_600_000;
    let record = |observation: ah_account_limits::WindowObservation| {
        let store = &store;
        async move {
            store
                .record_observation(DEFAULT_TENANT_ID, &observation, None, now)
                .await
                .expect("record");
        }
    };
    let state_of = |source: &StoreLimitSnapshots, name: &str| {
        source.account_limits(&Account::new(name.into(), AgentSoftware::Claude))
    };

    // `verified`: a 5-hour row at 100 % (held), then an absent API marker.
    let mut held = al52_reading(
        "verified",
        WindowKind::Rolling5h,
        100.0,
        now - 3 * hour,
        false,
    );
    held.values.status = ah_account_limits::WindowStatus::Limited;
    record(held).await;
    record(al52_marker(
        "verified",
        UsageApi,
        FiveHourVerdict::Absent,
        now - 2 * hour,
    ))
    .await;
    // `disagree`: the API showed the limit, a newer page shows no bar.
    record(al52_marker(
        "disagree",
        UsageApi,
        FiveHourVerdict::Present,
        now - 2 * hour,
    ))
    .await;
    record(al52_marker(
        "disagree",
        UsagePage,
        FiveHourVerdict::Absent,
        now - hour,
    ))
    .await;
    // `windowed`: a 5-hour window and no marker; `blind`: a weekly window only.
    record(al52_reading(
        "windowed",
        WindowKind::Rolling5h,
        40.0,
        now - hour,
        false,
    ))
    .await;
    record(al52_reading(
        "blind",
        WindowKind::Weekly,
        20.0,
        now - hour,
        false,
    ))
    .await;

    let source = StoreLimitSnapshots::load(&store, DEFAULT_TENANT_ID).await.expect("load");
    let verified = state_of(&source, "verified");
    assert_eq!(verified.five_hour_limit, Absent);
    assert!(
        verified.rolling_5h.is_some(),
        "the superseded row stays in the store"
    );
    assert_eq!(verified.five_hour_window(), None);
    assert!(verified.limit_reached.is_some(), "the row itself is held");
    assert_eq!(
        verified.limited_until(Utc::now()),
        None,
        "a superseded held row holds nothing"
    );
    assert_eq!(state_of(&source, "disagree").five_hour_limit, Unknown);
    assert_eq!(state_of(&source, "windowed").five_hour_limit, Present);
    assert_eq!(state_of(&source, "blind").five_hour_limit, Unknown);
    assert_eq!(state_of(&source, "never-seen").five_hour_limit, Unknown);

    // A newer header reading that is not limited cannot flip it back.
    record(al52_reading(
        "verified",
        WindowKind::Rolling5h,
        10.0,
        now - hour,
        true,
    ))
    .await;
    let source = StoreLimitSnapshots::load(&store, DEFAULT_TENANT_ID).await.expect("load");
    assert_eq!(state_of(&source, "verified").five_hour_limit, Absent);

    // A newer body reading of the 5-hour window flips it to present.
    record(al52_reading(
        "verified",
        WindowKind::Rolling5h,
        12.0,
        now - 30 * 60_000,
        false,
    ))
    .await;
    let source = StoreLimitSnapshots::load(&store, DEFAULT_TENANT_ID).await.expect("load");
    let flipped = state_of(&source, "verified");
    assert_eq!(flipped.five_hour_limit, Present);
    assert_eq!(
        flipped.five_hour_window().and_then(|info| info.usage_percent),
        Some(12)
    );

    database.close().await;
}
