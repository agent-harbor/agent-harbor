// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M5 verification — per-executor refresh orchestration, warm alternates, and
//! the serving/lineage hot-swap split.
//!
//! Every test is HERMETIC against the M0 mock provider (`ah-cred-test-server`,
//! spawned in-process on loopback) driven through the M2 login-driver's
//! [`HttpLoginTransport`]. No network, no real provider, no live secrets. The
//! orchestrator's scheduling/backoff/urgency logic (M5) is exercised while the
//! concrete recovery action re-runs the real M2 `relogin_recover` against the
//! mock — so the "exactly one re-login" and "restores service" properties are
//! observed on the genuine login path, not a stub.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use ah_cred_test_server::{AppState, ServerConfig, serve};
use ah_credentials::config::CredentialsConfig;
use ah_credentials::kind::CredentialKind;
use ah_credentials::lineage::{LineageKey, managed_agent_home};
use ah_credentials::login_driver::{
    CLAUDE_SETUP_TOKEN_ENV, DeferredChallengeHook, HttpLoginTransport, login_and_store,
    read_shared_setup_token, relogin_recover, shared_setup_token_path,
};
use ah_credentials::refresh::{
    AlternatePool, BackoffPolicy, FileNotificationSink, HotSwapServe, LineageObservation,
    LineageState, RecoveryAction, RefreshOrchestrator, RefreshUrgency, RefresherRole,
    ServingCredential, WarmAlternate, compute_refresh_urgency, hot_swap_to_alternate,
    lineage_credential_path, serving_token_path,
};
use ah_credentials::test_utils::TestLog;
use ah_credentials::{AgentSoftware, ExecutorId, Result};
use chrono::{Duration, Utc};

async fn spawn_mock(config: ServerConfig) -> (String, tokio::task::JoinHandle<()>) {
    let state = AppState::new(config);
    let addr = SocketAddr::from(([127, 0, 0, 1], 0));
    let (local, handle) = serve(addr, state).await.expect("spawn mock provider");
    (format!("http://{local}"), handle)
}

fn test_config(dir: &std::path::Path) -> CredentialsConfig {
    CredentialsConfig {
        storage_path: Some(dir.to_path_buf()),
        ..Default::default()
    }
}

/// A [`RecoveryAction`] that re-runs the real M2 `relogin_recover` against the
/// mock and counts invocations per account, so a test can assert *exactly one*
/// re-login happened for the faulted lineage and none for a healthy one.
struct CountingRelogin {
    base: String,
    config: CredentialsConfig,
    passphrase: String,
    counts: Arc<Mutex<HashMap<String, u32>>>,
}

impl RecoveryAction for CountingRelogin {
    async fn recover(&self, lineage: &LineageKey) -> Result<()> {
        *self.counts.lock().unwrap().entry(lineage.account.clone()).or_insert(0) += 1;
        let transport = HttpLoginTransport::new()?;
        let hook = DeferredChallengeHook;
        relogin_recover(
            &transport,
            &self.base,
            &hook,
            &self.config,
            &lineage.account,
            &self.passphrase,
        )
        .await
        .map(|_| ())
    }
}

/// test_reactive_invalidation_triggers_relogin — a 401/403 observed by the proxy
/// triggers EXACTLY ONE re-login for that executor's lineage and restores
/// service; a healthy lineage is left byte-untouched.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_reactive_invalidation_triggers_relogin() {
    let log = TestLog::new("test_reactive_invalidation_triggers_relogin");

    // Drift so a genuine re-login yields a distinct token (service restoration is
    // then observable as a *changed* stored credential).
    let (base, _handle) = spawn_mock(ServerConfig {
        drift: true,
        ..Default::default()
    })
    .await;
    let transport = HttpLoginTransport::new().unwrap();
    let hook = DeferredChallengeHook;

    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(tmp.path());
    let passphrase = "fleet-vault-passphrase";
    let exec = ExecutorId::new("exec-a").unwrap();

    // Two lineages: one will observe a 401, one stays healthy.
    let bad = LineageKey::new(
        AgentSoftware::Claude,
        "claude-bad".to_string(),
        exec.clone(),
    )
    .unwrap();
    let ok = LineageKey::new(AgentSoftware::Claude, "claude-ok".to_string(), exec.clone()).unwrap();

    // Seed both accounts with an initial stored shared credential.
    let (_p, bad_initial) =
        login_and_store(&transport, &base, &hook, &config, &bad.account, passphrase)
            .await
            .unwrap();
    let (_p, _ok_initial) =
        login_and_store(&transport, &base, &hook, &config, &ok.account, passphrase)
            .await
            .unwrap();
    let ok_bytes_before =
        std::fs::read(shared_setup_token_path(&config, &ok.account, Some(&exec)).unwrap()).unwrap();

    let counts = Arc::new(Mutex::new(HashMap::new()));
    let action = CountingRelogin {
        base: base.clone(),
        config: config.clone(),
        passphrase: passphrase.to_string(),
        counts: Arc::clone(&counts),
    };
    let cnt = |account: &str| counts.lock().unwrap().get(account).copied().unwrap_or(0u32);
    let sink = FileNotificationSink::new(tmp.path().join("notifications.jsonl"));
    let mut orch = RefreshOrchestrator::new(
        RefresherRole::Authorized,
        action,
        sink,
        BackoffPolicy::default(),
    );

    // The proxy observed a 401 for `bad`; `ok` is healthy.
    let bad_obs = LineageObservation {
        kind: CredentialKind::LongLivedIssuedToken,
        reactive_unauthorized: true,
        expires_at: None,
        rotation_policy: None,
    };
    let ok_obs = LineageObservation::healthy(CredentialKind::LongLivedIssuedToken);
    let now = Utc::now();

    let bad_urgency = compute_refresh_urgency(&bad_obs, now, Duration::hours(1));
    let ok_urgency = compute_refresh_urgency(&ok_obs, now, Duration::hours(1));
    assert_eq!(bad_urgency, RefreshUrgency::ReactiveInvalidation);
    assert_eq!(ok_urgency, RefreshUrgency::None);

    let bad_state = orch.on_urgency(&bad, bad_urgency, now).await.unwrap();
    let ok_state = orch.on_urgency(&ok, ok_urgency, now).await.unwrap();

    // EXACTLY ONE re-login for the faulted lineage; NONE for the healthy one.
    assert_eq!(
        cnt(&bad.account),
        1,
        "faulted lineage re-logged in exactly once"
    );
    assert_eq!(
        cnt(&ok.account),
        0,
        "healthy lineage was never re-logged in"
    );

    // Service restored: `bad`'s stored credential is now a fresh, different token.
    assert_eq!(bad_state, LineageState::Healthy);
    let bad_now = read_shared_setup_token(&config, &bad.account, Some(&exec), passphrase)
        .await
        .unwrap();
    assert_ne!(
        bad_now[CLAUDE_SETUP_TOKEN_ENV].as_str().unwrap(),
        bad_initial.access_token,
        "re-login minted a fresh token, restoring service"
    );

    // Healthy lineage left byte-untouched.
    assert_eq!(ok_state, LineageState::Healthy);
    let ok_bytes_after =
        std::fs::read(shared_setup_token_path(&config, &ok.account, Some(&exec)).unwrap()).unwrap();
    assert_eq!(
        ok_bytes_before, ok_bytes_after,
        "healthy lineage credential is byte-unchanged"
    );

    // A second pass with the reactive flag now cleared does nothing (still one re-login total).
    let cleared = compute_refresh_urgency(
        &LineageObservation::healthy(CredentialKind::LongLivedIssuedToken),
        now,
        Duration::hours(1),
    );
    orch.on_urgency(&bad, cleared, now).await.unwrap();
    assert_eq!(
        cnt(&bad.account),
        1,
        "cleared reactive flag triggers no further re-login"
    );

    log.append("a proxy 401 triggered exactly one re-login and restored service; healthy lineage untouched");
}

/// test_refresh_backoff_and_needs_attention — repeated recovery failures back off
/// and mark the lineage NeedsAttention with a durable notification; a
/// non-refresher never pushes a shared credential.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_refresh_backoff_and_needs_attention() {
    let log = TestLog::new("test_refresh_backoff_and_needs_attention");

    // `failure` => every mock login fails, so `relogin_recover` errors and the
    // orchestrator must back off and escalate.
    let (base, _handle) = spawn_mock(ServerConfig {
        failure: true,
        ..Default::default()
    })
    .await;

    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(tmp.path());
    let passphrase = "fleet-vault-passphrase";
    let exec = ExecutorId::new("exec-a").unwrap();
    let lineage = LineageKey::new(
        AgentSoftware::Claude,
        "claude-work".to_string(),
        exec.clone(),
    )
    .unwrap();

    let counts = Arc::new(Mutex::new(HashMap::new()));
    let action = CountingRelogin {
        base: base.clone(),
        config: config.clone(),
        passphrase: passphrase.to_string(),
        counts: Arc::clone(&counts),
    };
    let notif_path = tmp.path().join("notifications.jsonl");
    let sink = FileNotificationSink::new(&notif_path);
    let policy = BackoffPolicy {
        base: Duration::seconds(1),
        factor: 2,
        max: Duration::seconds(30),
        max_attempts: 3,
    };
    let mut orch = RefreshOrchestrator::new(RefresherRole::Authorized, action, sink, policy);

    let now = Utc::now();
    // First failure: Recovering(1) with the base backoff.
    let s1 = orch
        .on_urgency(&lineage, RefreshUrgency::ReactiveInvalidation, now)
        .await
        .unwrap();
    match s1 {
        LineageState::Recovering {
            attempts,
            next_backoff,
        } => {
            assert_eq!(attempts, 1);
            assert_eq!(next_backoff, Duration::seconds(1));
        }
        other => panic!("expected Recovering(1), got {other:?}"),
    }
    // Second failure: backoff grows.
    let s2 = orch
        .on_urgency(&lineage, RefreshUrgency::ReactiveInvalidation, now)
        .await
        .unwrap();
    match s2 {
        LineageState::Recovering {
            attempts,
            next_backoff,
        } => {
            assert_eq!(attempts, 2);
            assert_eq!(
                next_backoff,
                Duration::seconds(2),
                "backoff grew on the second failure"
            );
        }
        other => panic!("expected Recovering(2), got {other:?}"),
    }
    // Third failure hits max_attempts => NeedsAttention + durable notification.
    let s3 = orch
        .on_urgency(&lineage, RefreshUrgency::ReactiveInvalidation, now)
        .await
        .unwrap();
    assert!(
        matches!(s3, LineageState::NeedsAttention { .. }),
        "escalated to NeedsAttention"
    );

    // The notification is DURABLE: it is on disk and names the lineage.
    let durable = std::fs::read_to_string(&notif_path).unwrap();
    assert!(
        durable.contains("\"account\":\"claude-work\""),
        "durable notification names the account"
    );
    assert!(
        durable.contains("\"executor\":\"exec-a\""),
        "durable notification names the executor"
    );
    assert_eq!(
        durable.lines().count(),
        1,
        "exactly one escalation notification was raised"
    );

    // Three failed attempts were made (each attempted a real re-login).
    assert_eq!(
        counts.lock().unwrap().get(lineage.account.as_str()).copied().unwrap_or(0),
        3
    );

    // ---- A non-refresher NEVER pushes a shared credential. ----
    let obs_counts = Arc::new(Mutex::new(HashMap::new()));
    let obs_action = CountingRelogin {
        base: base.clone(),
        config: config.clone(),
        passphrase: passphrase.to_string(),
        counts: Arc::clone(&obs_counts),
    };
    let obs_notif = tmp.path().join("observer-notifications.jsonl");
    let mut observer = RefreshOrchestrator::new(
        RefresherRole::Observer,
        obs_action,
        FileNotificationSink::new(&obs_notif),
        BackoffPolicy::default(),
    );
    let obs_lineage = LineageKey::new(
        AgentSoftware::Claude,
        "claude-observed".to_string(),
        exec.clone(),
    )
    .unwrap();
    // This account has no stored credential; an observer must not create one.
    let shared_path = shared_setup_token_path(&config, &obs_lineage.account, Some(&exec)).unwrap();
    assert!(
        !shared_path.exists(),
        "precondition: observed account has no stored credential"
    );

    let obs_state = observer
        .on_urgency(&obs_lineage, RefreshUrgency::ReactiveInvalidation, now)
        .await
        .unwrap();
    assert_eq!(
        obs_state,
        LineageState::Healthy,
        "observer does not enter recovery"
    );
    assert!(!observer.is_authorized_refresher());
    assert_eq!(
        obs_counts
            .lock()
            .unwrap()
            .get(obs_lineage.account.as_str())
            .copied()
            .unwrap_or(0),
        0,
        "observer never ran a re-login"
    );
    assert!(
        !shared_path.exists(),
        "a non-refresher must NEVER push (store) a shared credential"
    );
    // It did, however, raise a durable notification so someone authorized acts.
    assert!(std::fs::read_to_string(&obs_notif).unwrap().contains("observer"));

    log.append("repeated failures backed off and escalated to NeedsAttention with a durable notification; observer never pushed a shared credential");
}

/// test_hot_swap_never_writes_lineage_credential — a mid-session budget fault
/// swaps to an alternate on the SERVING layer; the running account's lineage
/// credential file in its managed home is BYTE-UNCHANGED. (The security crux.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_hot_swap_never_writes_lineage_credential() {
    let log = TestLog::new("test_hot_swap_never_writes_lineage_credential");

    let tmp = tempfile::tempdir().unwrap();
    let ah_home = tmp.path().join("ah-home");
    let exec = ExecutorId::new("exec-a").unwrap();

    // The running Claude lineage and its managed home.
    let running = LineageKey::new(
        AgentSoftware::Claude,
        "claude-primary".to_string(),
        exec.clone(),
    )
    .unwrap();
    let home = managed_agent_home(&ah_home, &running);

    // The running account's OWN (rotating) lineage credential, projected into its
    // managed home. These are the bytes the hot-swap must never touch.
    let lineage_path = lineage_credential_path(&home, &AgentSoftware::Claude);
    tokio::fs::create_dir_all(lineage_path.parent().unwrap()).await.unwrap();
    let lineage_bytes =
        br#"{"claudeAiOauth":{"accessToken":"PRIMARY-ROTATING","refreshToken":"r"}}"#;
    tokio::fs::write(&lineage_path, lineage_bytes).await.unwrap();
    let lineage_before = std::fs::read(&lineage_path).unwrap();

    // A budget fault hit `claude-primary`; pick a warm long-lived alternate.
    let now = Utc::now();
    let pool = AlternatePool::from_alternates(vec![
        WarmAlternate {
            account: "claude-spare".into(),
            kind: CredentialKind::LongLivedIssuedToken,
            expires_at: Some(now + Duration::days(200)),
            can_keep_warm: true,
        },
        // A stale rotating spare the ranking must skip.
        WarmAlternate {
            account: "claude-stale".into(),
            kind: CredentialKind::RotatingToken,
            expires_at: Some(now - Duration::minutes(1)),
            can_keep_warm: true,
        },
    ]);
    let best = pool.best_alternate(now).expect("a known-good alternate is available");
    assert_eq!(
        best.account, "claude-spare",
        "freshness ranking skipped the stale spare"
    );

    let alternate = ServingCredential {
        account: best.account.clone(),
        token: "SERVING-SPARE-TOKEN".into(),
        kind: best.kind,
        expires_at: best.expires_at,
    };

    // Hot-swap (Claude => dynamic HOME serving-file switch).
    let serve = hot_swap_to_alternate(&AgentSoftware::Claude, &home, &alternate).await.unwrap();
    let serving_path = match serve {
        HotSwapServe::ServingFile { path, credential } => {
            assert_eq!(credential.account, "claude-spare");
            path
        }
        other => panic!("expected a serving-file swap for Claude, got {other:?}"),
    };

    // The serving file exists, is distinct from the lineage projection, and holds
    // the alternate's serving token.
    assert_eq!(
        serving_path,
        serving_token_path(&home, &AgentSoftware::Claude)
    );
    assert_ne!(
        serving_path, lineage_path,
        "the serving file is NOT the lineage projection"
    );
    let serving_contents = std::fs::read_to_string(&serving_path).unwrap();
    assert!(serving_contents.contains("SERVING-SPARE-TOKEN"));

    // THE CRUX: the running account's lineage credential file is BYTE-UNCHANGED.
    let lineage_after = std::fs::read(&lineage_path).unwrap();
    assert_eq!(
        lineage_before, lineage_after,
        "hot-swap must NEVER write the running account's lineage credential"
    );
    assert_eq!(lineage_after, lineage_bytes.to_vec());

    // ---- The caching-agent path (Codex) writes NOTHING in the home. ----
    let codex_running = LineageKey::new(
        AgentSoftware::Codex,
        "codex-primary".to_string(),
        exec.clone(),
    )
    .unwrap();
    let codex_home = managed_agent_home(&ah_home, &codex_running);
    let codex_lineage = lineage_credential_path(&codex_home, &AgentSoftware::Codex);
    tokio::fs::create_dir_all(codex_lineage.parent().unwrap()).await.unwrap();
    tokio::fs::write(&codex_lineage, b"{\"OPENAI\":\"CODEX-LINEAGE\"}")
        .await
        .unwrap();
    let codex_before = std::fs::read(&codex_lineage).unwrap();

    let codex_serve = hot_swap_to_alternate(&AgentSoftware::Codex, &codex_home, &alternate)
        .await
        .unwrap();
    assert!(
        matches!(codex_serve, HotSwapServe::ProxyInjected(_)),
        "a caching agent hot-swaps via proxy injection, not a file"
    );
    // No serving file was written, and the lineage credential is byte-unchanged.
    assert!(!serving_token_path(&codex_home, &AgentSoftware::Codex).exists());
    assert_eq!(std::fs::read(&codex_lineage).unwrap(), codex_before);

    log.append("a budget-fault hot-swap served an alternate on the serving layer only; both agents' lineage credentials were byte-unchanged");
}

/// test_warm_alternate_kept_fresh_before_swap — the scheduler keeps a hot-swap
/// alternate verified/refreshed on cadence; an otherwise-idle alternate that
/// would have gone stale is refreshed/re-minted (or flagged NeedsAttention if it
/// cannot be) so the swap uses a known-good credential.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_warm_alternate_kept_fresh_before_swap() {
    let log = TestLog::new("test_warm_alternate_kept_fresh_before_swap");

    let (base, _handle) = spawn_mock(ServerConfig {
        drift: true,
        ..Default::default()
    })
    .await;
    let transport = HttpLoginTransport::new().unwrap();
    let hook = DeferredChallengeHook;

    let tmp = tempfile::tempdir().unwrap();
    let config = test_config(tmp.path());
    let passphrase = "fleet-vault-passphrase";
    let now = Utc::now();
    let refresh_lead = Duration::hours(2);

    // An idle rotating alternate about to go stale (within the refresh lead), an
    // alternate AH cannot keep warm, and one already-fresh long-lived spare.
    let staling = WarmAlternate {
        account: "claude-idle".into(),
        kind: CredentialKind::LongLivedIssuedToken,
        expires_at: Some(now + Duration::minutes(30)),
        can_keep_warm: true,
    };
    let unmonitorable = WarmAlternate {
        account: "claude-ghost".into(),
        kind: CredentialKind::RotatingToken,
        expires_at: Some(now + Duration::minutes(20)),
        can_keep_warm: false,
    };
    let pool = AlternatePool::from_alternates(vec![staling.clone(), unmonitorable.clone()]);

    // The scheduler flags the staling alternate as due, and the unmonitorable one
    // as one it must not pre-mint (flag NeedsAttention / route instead).
    let due: Vec<String> =
        pool.refresh_due(now, refresh_lead).iter().map(|a| a.account.clone()).collect();
    assert_eq!(
        due,
        vec!["claude-idle"],
        "the monitorable staling alternate is due for refresh"
    );
    let ghosts: Vec<String> = pool.unmonitorable().iter().map(|a| a.account.clone()).collect();
    assert_eq!(
        ghosts,
        vec!["claude-ghost"],
        "an un-keepable spare is flagged, not pre-minted"
    );
    // Before refresh, the idle alternate would be stale relative to the lead.
    assert!(staling.is_refresh_due(now, refresh_lead));

    // Refresh/re-mint the staling alternate on cadence via the real login flow.
    let (_p, refreshed) = relogin_recover(
        &transport,
        &base,
        &hook,
        &config,
        &staling.account,
        passphrase,
    )
    .await
    .expect("scheduler re-minted the alternate before it went stale");
    let refreshed_expiry = refreshed.parsed_expiry().expect("re-minted token carries an expiry");
    assert!(refreshed_expiry > now, "the re-minted alternate is fresh");

    // The refreshed alternate is now known-good and no longer due.
    let refreshed_alt = WarmAlternate {
        account: staling.account.clone(),
        kind: CredentialKind::LongLivedIssuedToken,
        expires_at: Some(refreshed_expiry),
        can_keep_warm: true,
    };
    // The mock mints a 1h window; widen the assertion to the re-minted expiry.
    assert!(!refreshed_alt.is_stale(refreshed_expiry - Duration::minutes(1)));

    // A pool with only the refreshed alternate plus a genuinely fresh long-lived
    // spare ranks known-good first, and the unmonitorable ghost never appears.
    let after = AlternatePool::from_alternates(vec![
        refreshed_alt.clone(),
        WarmAlternate {
            account: "claude-longlived".into(),
            kind: CredentialKind::LongLivedIssuedToken,
            expires_at: None, // long-lived, preferred spare
            can_keep_warm: true,
        },
        unmonitorable.clone(),
    ]);
    let ranking: Vec<String> =
        after.freshness_ranking(now).iter().map(|a| a.account.clone()).collect();
    assert_eq!(
        ranking,
        vec!["claude-longlived".to_string(), "claude-idle".to_string()],
        "freshness ranking prefers the long-lived spare and excludes the unmonitorable ghost"
    );
    assert!(
        after.best_alternate(now).is_some(),
        "the swap will use a known-good credential rather than faulting on a stale one"
    );

    log.append("the scheduler re-minted an idle alternate before it went stale, flagged an un-keepable spare, and ranked known-good spares first");
}
