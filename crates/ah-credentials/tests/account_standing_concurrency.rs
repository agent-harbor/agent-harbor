// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The standing record's writes are locked read-modify-writes of
//! `accounts.toml` (`specs/Account-Onboarding.md` § "`ah accounts disable`
//! and `ah accounts enable`", the standing record): `set_standing`,
//! `clear_standing` and the merge of the hub's answer in `share_standings`
//! never lose a concurrent registry writer's update, and never have theirs
//! lost. A refusal or a no-op leaves the file byte-for-byte unchanged, and a
//! write keeps every byte of the file it does not change. `enable_standing`
//! (the operator's `ah accounts enable`) decides its refusal over a live
//! automatic read under the lock it writes under, so an automatic write that
//! lands after a caller looked is never overridden without `force`.
//!
//! What is real: the registries (`accounts.toml` on temp roots, written by
//! `ah_credentials::storage::save_registry` and the standing API), the
//! cross-process registry lock, and real concurrency (a multi-threaded
//! runtime; `set_standing` and `share_standings` on spawned tasks). The
//! interleaving test of `enable_standing` takes the registry lock itself
//! (the same `.accounts.toml.lock` advisory lock, through `fs2`, as any
//! other registry writer does) to order an automatic write after the
//! enable started and before it may read; that is a real writer, not a
//! fake.
//!
//! # Mocks
//!
//! - **`StandingHub`**: an in-process fake answers the exchange. The hub's
//!   HTTP transport and database are not what these tests are about (ASC-T-5
//!   in `account_standing_record.rs` covers them for real); what matters is
//!   *when* the exchange happens relative to the registry reads and writes,
//!   and only a fake lets the exchange itself perform a registry write, at
//!   the exact point between `share_standings`' read of the records and its
//!   merge of the answer, deterministically. It also proves the registry
//!   lock is not held across the exchange: a write from inside it would
//!   otherwise wait on the lock until it times out.

#![allow(clippy::disallowed_methods)]

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use ah_credentials::standing::{
    AccountStanding, AccountStandingRecord, AccountStandingsExchange, HubUnavailable,
    LIVE_AUTOMATIC_READ_WINDOW, LiveAutomaticRead, STANDING_CHANGED_EVENT, Sharing, StandingChange,
    StandingChangedEvent, StandingHub, StandingSource, StandingState, account_events_path,
    clear_standing, enable_standing, set_standing, share_standings, standing_of,
};
use ah_credentials::storage::{load_registry, save_registry};
use ah_credentials::test_utils::TestLog;
use ah_credentials::types::AccountRegistry;
use ah_credentials::{Account, AccountStatus, AgentSoftware, CredentialsConfig, Error};

const AGENT: AgentSoftware = AgentSoftware::Claude;
const T0: i64 = 1_763_200_000_000;

/// A registry of `names` (Claude accounts) on a temp root.
async fn registry_with(names: &[&str]) -> (tempfile::TempDir, CredentialsConfig) {
    let dir = tempfile::tempdir().expect("tempdir");
    let credentials = dir.path().join("credentials");
    std::fs::create_dir_all(&credentials).expect("credentials dir");
    let config = CredentialsConfig {
        storage_path: Some(credentials),
        ..CredentialsConfig::default()
    };
    let mut registry = AccountRegistry::new();
    for name in names {
        registry.add_account(Account::new((*name).to_string(), AGENT));
    }
    save_registry(&config, &registry).await.expect("save registry");
    (dir, config)
}

fn operator(state: StandingState, detail: &str) -> StandingChange {
    StandingChange {
        state,
        detail: detail.to_string(),
        source: StandingSource::Operator,
        actor: "test-host/tester".to_string(),
    }
}

async fn standing(config: &CredentialsConfig, name: &str) -> AccountStanding {
    let registry = load_registry(config).await.expect("load registry");
    let account = registry.find_account_by_name_and_agent(name, &AGENT).expect("account listed");
    standing_of(account)
}

/// One writer owning one account: `rounds` alternating disable/enable
/// writes, each checked against the writer's own previous write. The writer
/// is the account's only writer, so a `previous` that is not its own last
/// `current` means another writer's stale save overwrote it (a lost
/// update). Returns the violations, and the last record written.
async fn own_account_writer(
    config: CredentialsConfig,
    name: String,
    rounds: usize,
) -> (Vec<String>, AccountStanding) {
    let mut violations = Vec::new();
    let mut expected_previous = AccountStanding::default();
    for round in 0..rounds {
        let detail = format!("{name} round {round}");
        let write = if round % 2 == 0 {
            set_standing(
                &config,
                &name,
                AGENT,
                operator(StandingState::Disabled, &detail),
                T0 + round as i64,
            )
            .await
        } else {
            clear_standing(
                &config,
                &name,
                AGENT,
                StandingSource::Operator,
                "test-host/tester".to_string(),
                T0 + round as i64,
            )
            .await
        }
        .unwrap_or_else(|error| panic!("{name} round {round}: {error}"));
        assert!(write.changed, "{name} round {round} changes the state");
        if write.previous != expected_previous {
            violations.push(format!(
                "{name} round {round}: the write replaced {:?}, not its own previous {:?}",
                write.previous, expected_previous
            ));
        }
        expected_previous = write.current;
    }
    (violations, expected_previous)
}

/// Concurrent `set_standing`/`clear_standing` on different accounts of one
/// registry: every write survives. Under an unlocked load-then-save, two
/// writers read the same registry and the later save drops the earlier one's
/// record.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_standing_writes_to_different_accounts_all_survive() {
    let log = TestLog::new("standing_concurrent_writes");
    const ACCOUNTS: usize = 8;
    const ROUNDS: usize = 12;
    let names: Vec<String> = (0..ACCOUNTS).map(|index| format!("acct{index}")).collect();
    let name_refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let (_dir, config) = registry_with(&name_refs).await;

    let writers: Vec<_> = names
        .iter()
        .map(|name| tokio::spawn(own_account_writer(config.clone(), name.clone(), ROUNDS)))
        .collect();
    let mut violations = Vec::new();
    let mut last = Vec::new();
    for (name, writer) in names.iter().zip(writers) {
        let (found, current) = writer.await.expect("writer task");
        violations.extend(found);
        last.push((name.clone(), current));
    }
    for violation in &violations {
        log.append(violation);
    }
    assert!(
        violations.is_empty(),
        "{} lost update(s) (first: {}); see {}",
        violations.len(),
        violations[0],
        log.path().display()
    );
    for (name, current) in last {
        assert_eq!(
            standing(&config, &name).await,
            current,
            "{name}'s last write is on disk"
        );
    }
}

/// A fake hub (see the module header) that answers fixed records and, from
/// inside the exchange, performs `during`: a registry write by another
/// writer, after `share_standings` read the records and before it merges.
struct WritingHub {
    config: CredentialsConfig,
    answer: Vec<AccountStandingRecord>,
}

#[async_trait::async_trait]
impl StandingHub for WritingHub {
    async fn exchange(
        &self,
        _outgoing: &AccountStandingsExchange,
    ) -> Result<AccountStandingsExchange, HubUnavailable> {
        // Another writer changes a different account mid-exchange. This
        // waits on the registry lock if `share_standings` holds it.
        set_standing(
            &self.config,
            "other",
            AGENT,
            operator(StandingState::PaymentExpired, "card expired"),
            T0,
        )
        .await
        .map_err(|error| HubUnavailable(format!("the mid-exchange write failed: {error}")))?;
        Ok(AccountStandingsExchange {
            records: self.answer.clone(),
        })
    }
}

/// A registry write made by another writer while the exchange runs is kept
/// when the hub's answer is merged, and the exchange runs without the
/// registry lock (the write from inside it does not wait for it).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_made_during_the_exchange_survives_the_merge() {
    let log = TestLog::new("standing_write_during_exchange");
    let (_dir, config) = registry_with(&["work", "other"]).await;
    let from_hub = AccountStanding {
        state: StandingState::Suspended,
        detail: "suspended by the provider".to_string(),
        since_ms: T0 + 1,
        source: Some(StandingSource::Fault403),
        actor: String::new(),
    };
    let hub = WritingHub {
        config: config.clone(),
        answer: vec![AccountStandingRecord {
            account_id: "claude:work".to_string(),
            standing: from_hub.clone(),
        }],
    };
    let started = std::time::Instant::now();
    let sharing = share_standings(&config, &hub).await.expect("share");
    log.append(format!("{sharing:?} in {:?}", started.elapsed()));
    assert_eq!(
        sharing,
        Sharing::Shared {
            updated: vec!["claude:work".to_string()]
        }
    );
    assert_eq!(
        standing(&config, "work").await,
        from_hub,
        "the hub's record"
    );
    let other = standing(&config, "other").await;
    assert_eq!(
        (other.state, other.detail.as_str()),
        (StandingState::PaymentExpired, "card expired"),
        "the write made during the exchange is kept"
    );
}

/// A hub whose answer moves `hubbed`'s record forward on every exchange, so
/// every `share_standings` writes the registry.
struct AdvancingHub {
    since: AtomicI64,
}

#[async_trait::async_trait]
impl StandingHub for AdvancingHub {
    async fn exchange(
        &self,
        _outgoing: &AccountStandingsExchange,
    ) -> Result<AccountStandingsExchange, HubUnavailable> {
        let since = self.since.fetch_add(1, Ordering::SeqCst) + 1;
        let state = if since % 2 == 0 {
            StandingState::Suspended
        } else {
            StandingState::Active
        };
        Ok(AccountStandingsExchange {
            records: vec![AccountStandingRecord {
                account_id: "claude:hubbed".to_string(),
                standing: AccountStanding {
                    state,
                    detail: String::new(),
                    since_ms: since,
                    source: Some(StandingSource::SecondChannel),
                    actor: String::new(),
                },
            }],
        })
    }
}

/// `share_standings` merging the hub's answers while other writers change
/// other accounts: neither side loses an update. Under an unlocked
/// reload-then-save merge, a write landing between the merge's reload and
/// its save is overwritten.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sharing_concurrently_with_standing_writes_loses_nothing() {
    let log = TestLog::new("standing_share_concurrent_writes");
    const WRITERS: usize = 4;
    const ROUNDS: usize = 12;
    const SHARES: usize = 24;
    let names: Vec<String> = (0..WRITERS).map(|index| format!("acct{index}")).collect();
    let mut all: Vec<&str> = names.iter().map(String::as_str).collect();
    all.push("hubbed");
    let (_dir, config) = registry_with(&all).await;
    let hub = Arc::new(AdvancingHub {
        since: AtomicI64::new(T0),
    });

    let sharer = {
        let config = config.clone();
        let hub = Arc::clone(&hub);
        tokio::spawn(async move {
            for share in 0..SHARES {
                let sharing = share_standings(&config, hub.as_ref())
                    .await
                    .unwrap_or_else(|error| panic!("share {share}: {error}"));
                assert_eq!(
                    sharing,
                    Sharing::Shared {
                        updated: vec!["claude:hubbed".to_string()]
                    },
                    "share {share} moves `hubbed` forward"
                );
            }
        })
    };
    let writers: Vec<_> = names
        .iter()
        .map(|name| tokio::spawn(own_account_writer(config.clone(), name.clone(), ROUNDS)))
        .collect();
    sharer.await.expect("sharer task");
    let mut violations = Vec::new();
    for (name, writer) in names.iter().zip(writers) {
        let (found, current) = writer.await.expect("writer task");
        violations.extend(found);
        if standing(&config, name).await != current {
            violations.push(format!("{name}: the last write is not on disk"));
        }
    }
    let hubbed = standing(&config, "hubbed").await;
    if hubbed.since_ms != T0 + SHARES as i64 {
        violations.push(format!(
            "hubbed: the last merged record is not on disk ({hubbed:?})"
        ));
    }
    for violation in &violations {
        log.append(violation);
    }
    assert!(
        violations.is_empty(),
        "{} lost update(s) (first: {}); see {}",
        violations.len(),
        violations[0],
        log.path().display()
    );
}

/// A refusal (unknown account, retired account, bad detail) and a no-op
/// leave `accounts.toml` byte-for-byte unchanged; a write changes only the
/// account's `standing` table and keeps the rest of the file, comments
/// included.
#[tokio::test]
async fn refusals_and_no_ops_write_nothing_and_a_write_keeps_the_rest() {
    let log = TestLog::new("standing_refusals_byte_unchanged");
    let (_dir, config) = registry_with(&["work", "gone"]).await;
    let mut registry = load_registry(&config).await.expect("load");
    for account in &mut registry.accounts {
        if account.name == "gone" {
            account.status = AccountStatus::Retired;
        }
    }
    save_registry(&config, &registry).await.expect("save");
    let path = config.accounts_file().expect("accounts file");
    let commented = format!(
        "# kept by every standing write\n{}",
        std::fs::read_to_string(&path).expect("read")
    );
    std::fs::write(&path, &commented).expect("write the comment");

    let refusals = [
        set_standing(
            &config,
            "nobody",
            AGENT,
            operator(StandingState::Disabled, ""),
            T0,
        )
        .await,
        set_standing(
            &config,
            "gone",
            AGENT,
            operator(StandingState::Disabled, ""),
            T0,
        )
        .await,
        set_standing(
            &config,
            "work",
            AGENT,
            operator(StandingState::Disabled, "two\nlines"),
            T0,
        )
        .await,
    ];
    for refusal in &refusals {
        log.append(format!("{refusal:?}"));
    }
    assert!(matches!(refusals[0], Err(Error::AccountNotFound(_))));
    assert!(matches!(refusals[1], Err(Error::Validation(_))));
    assert!(matches!(refusals[2], Err(Error::Validation(_))));
    assert_eq!(
        std::fs::read_to_string(&path).expect("read"),
        commented,
        "a refusal writes nothing"
    );

    // An active account cleared again is a no-op.
    let no_op = clear_standing(
        &config,
        "work",
        AGENT,
        StandingSource::Operator,
        String::new(),
        T0,
    )
    .await
    .expect("clear");
    assert!(!no_op.changed);
    assert_eq!(
        std::fs::read_to_string(&path).expect("read"),
        commented,
        "a no-op writes nothing"
    );

    let write = set_standing(
        &config,
        "work",
        AGENT,
        operator(StandingState::Disabled, "paused by the owner"),
        T0,
    )
    .await
    .expect("disable");
    assert!(write.changed);
    let written = std::fs::read_to_string(&path).expect("read");
    log.append(&written);
    assert!(written.starts_with("# kept by every standing write\n"));
    assert_eq!(standing(&config, "work").await, write.current);

    // Writing the same again is a no-op and writes nothing.
    let again = set_standing(
        &config,
        "work",
        AGENT,
        operator(StandingState::Disabled, "paused by the owner"),
        T0 + 5,
    )
    .await
    .expect("disable again");
    assert!(!again.changed);
    assert_eq!(std::fs::read_to_string(&path).expect("read"), written);
}

/// `set_standing` and `share_standings` edit the file without
/// `load_registry`, so they apply its rules themselves: an account its
/// stale-account cleanup drops is absent (a record written to it could
/// never be read back through `standing_of`), and a registry its schema
/// check refuses is refused. Both leave the file byte-for-byte unchanged.
#[tokio::test]
async fn an_account_load_registry_drops_or_refuses_gets_no_standing() {
    let log = TestLog::new("standing_stale_and_invalid_registry");
    let (_dir, config) = registry_with(&["work", "stale"]).await;
    let mut registry = load_registry(&config).await.expect("load");
    for account in &mut registry.accounts {
        if account.name == "stale" {
            account.status = AccountStatus::Error;
            account.created = chrono::Utc::now() - chrono::Duration::days(200);
            account.last_used = chrono::Utc::now() - chrono::Duration::days(100);
        }
    }
    save_registry(&config, &registry).await.expect("save");
    let path = config.accounts_file().expect("accounts file");
    let before = std::fs::read_to_string(&path).expect("read");
    assert!(
        load_registry(&config)
            .await
            .expect("load")
            .find_account_by_name_and_agent("stale", &AGENT)
            .is_none(),
        "precondition: load_registry drops the stale account"
    );

    let refused = set_standing(
        &config,
        "stale",
        AGENT,
        operator(StandingState::Disabled, ""),
        T0,
    )
    .await;
    log.append(format!("stale account: {refused:?}"));
    assert!(
        matches!(refused, Err(Error::AccountNotFound(_))),
        "{refused:?}"
    );
    assert_eq!(std::fs::read_to_string(&path).expect("read"), before);

    // The hub answering a record for the stale account changes nothing.
    let hub = AnsweringHub {
        answer: vec![AccountStandingRecord {
            account_id: "claude:stale".to_string(),
            standing: AccountStanding {
                state: StandingState::Suspended,
                detail: String::new(),
                since_ms: T0 + 10,
                source: Some(StandingSource::Fault403),
                actor: String::new(),
            },
        }],
    };
    let sharing = share_standings(&config, &hub).await.expect("share");
    log.append(format!("stale account shared: {sharing:?}"));
    assert_eq!(
        sharing,
        Sharing::Shared {
            updated: Vec::new()
        }
    );
    assert_eq!(std::fs::read_to_string(&path).expect("read"), before);

    // A registry the schema check refuses (`last_used` before `created`).
    for account in &mut registry.accounts {
        if account.name == "work" {
            account.last_used = account.created - chrono::Duration::days(1);
        }
    }
    save_registry(&config, &registry).await.expect("save");
    let invalid = std::fs::read_to_string(&path).expect("read");
    assert!(
        load_registry(&config).await.is_err(),
        "precondition: load_registry refuses it"
    );
    let refused = set_standing(
        &config,
        "work",
        AGENT,
        operator(StandingState::Disabled, ""),
        T0,
    )
    .await;
    log.append(format!("invalid registry: {refused:?}"));
    assert!(matches!(refused, Err(Error::Validation(_))), "{refused:?}");
    assert_eq!(std::fs::read_to_string(&path).expect("read"), invalid);
}

/// A fake hub (see the module header) that only answers fixed records.
struct AnsweringHub {
    answer: Vec<AccountStandingRecord>,
}

#[async_trait::async_trait]
impl StandingHub for AnsweringHub {
    async fn exchange(
        &self,
        _outgoing: &AccountStandingsExchange,
    ) -> Result<AccountStandingsExchange, HubUnavailable> {
        Ok(AccountStandingsExchange {
            records: self.answer.clone(),
        })
    }
}

// ---------------------------------------------------------------------------
// `enable_standing`: the refusal over a live automatic read
// ---------------------------------------------------------------------------

const ACTOR: &str = "test-host/tester";
const SUSPENDED_DETAIL: &str = "billing: subscription suspended";

/// What an automatic source of the provider writes (MRP16's `fault_403`).
fn automatic_suspended() -> StandingChange {
    StandingChange {
        state: StandingState::Suspended,
        detail: SUSPENDED_DETAIL.to_string(),
        source: StandingSource::Fault403,
        actor: String::new(),
    }
}

/// The events of the account event log, in order (none when it does not
/// exist yet).
fn events(config: &CredentialsConfig) -> Vec<StandingChangedEvent> {
    let path = account_events_path(config).expect("event log path");
    match std::fs::read_to_string(&path) {
        Ok(text) => text
            .lines()
            .map(|line| serde_json::from_str(line).expect("an event line"))
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("read the event log: {error}"),
    }
}

/// Over a live automatic read, `enable_standing` without `force` refuses
/// with the typed error naming the read, and writes nothing (the registry
/// byte-for-byte, no event); with `force` it enables and records `forced
/// over <state>` and one event. An active account is a no-op either way, and
/// a read older than the window is cleared without `force` and with no
/// detail.
#[tokio::test]
async fn standing_enable_refuses_over_a_live_automatic_read_and_force_is_recorded() {
    let log = TestLog::new("standing_enable_live_automatic_read");
    let (_dir, config) = registry_with(&["work"]).await;
    let path = config.accounts_file().expect("accounts file");
    set_standing(
        &config,
        "work",
        AGENT,
        operator(StandingState::Disabled, "paused by the owner"),
        T0,
    )
    .await
    .expect("operator disable");
    let automatic = set_standing(&config, "work", AGENT, automatic_suspended(), T0 + 1_000)
        .await
        .expect("automatic read");
    assert!(automatic.changed);
    let before = std::fs::read_to_string(&path).expect("read");
    let events_before = events(&config);
    assert_eq!(events_before.len(), 2, "{events_before:?}");

    let refused =
        enable_standing(&config, "work", AGENT, ACTOR.to_string(), false, T0 + 2_000).await;
    log.append(format!("enable without force: {refused:?}"));
    match refused {
        Err(Error::LiveAutomaticRead(live)) => assert_eq!(
            live,
            LiveAutomaticRead {
                state: StandingState::Suspended,
                source: StandingSource::Fault403,
                since_ms: T0 + 1_000,
            }
        ),
        other => panic!("expected the live-read refusal, got {other:?}"),
    }
    assert_eq!(
        std::fs::read_to_string(&path).expect("read"),
        before,
        "the refusal writes nothing"
    );
    assert_eq!(events(&config), events_before, "and appends no event");
    assert_eq!(standing(&config, "work").await, automatic.current);

    let forced = enable_standing(&config, "work", AGENT, ACTOR.to_string(), true, T0 + 3_000)
        .await
        .expect("forced enable");
    log.append(format!("forced: {forced:?}"));
    assert!(forced.changed);
    assert_eq!(forced.previous, automatic.current);
    assert_eq!(
        forced.current,
        AccountStanding {
            state: StandingState::Active,
            detail: "forced over suspended".to_string(),
            since_ms: T0 + 3_000,
            source: Some(StandingSource::Operator),
            actor: ACTOR.to_string(),
        }
    );
    assert_eq!(standing(&config, "work").await, forced.current);
    let logged = events(&config);
    assert_eq!(logged.len(), 3, "{logged:?}");
    let event = &logged[2];
    assert_eq!(event.event, STANDING_CHANGED_EVENT);
    assert_eq!(event.account, "claude:work");
    assert_eq!(
        (event.from, event.to),
        (StandingState::Suspended, StandingState::Active)
    );
    assert_eq!(event.source, Some(StandingSource::Operator));
    assert_eq!(event.actor, ACTOR);

    // Active already: a no-op with or without force, the forced detail kept.
    let after_force = std::fs::read_to_string(&path).expect("read");
    for force in [false, true] {
        let again = enable_standing(&config, "work", AGENT, ACTOR.to_string(), force, T0 + 4_000)
            .await
            .expect("enable an active account");
        assert!(!again.changed, "force = {force}");
        assert_eq!(again.current, forced.current);
    }
    assert_eq!(std::fs::read_to_string(&path).expect("read"), after_force);
    assert_eq!(events(&config).len(), 3);

    // A read older than one window no longer stands for the provider: no
    // force needed, and no `forced over` detail.
    let stale_at = T0 + 5_000;
    set_standing(&config, "work", AGENT, automatic_suspended(), stale_at)
        .await
        .expect("automatic read");
    let window_ms = i64::try_from(LIVE_AUTOMATIC_READ_WINDOW.as_millis()).expect("window");
    let enabled = enable_standing(
        &config,
        "work",
        AGENT,
        ACTOR.to_string(),
        false,
        stale_at + window_ms + 1,
    )
    .await
    .expect("enable over a stale read");
    assert!(enabled.changed);
    assert!(enabled.current.is_active());
    assert_eq!(enabled.current.detail, "");

    // A fresh automatic `unknown` is not a read that says the account may not
    // be used (the source could not say why): enable proceeds without force
    // and records no `forced over` detail.
    let unknown_at = stale_at + window_ms + 2;
    let unknown = set_standing(
        &config,
        "work",
        AGENT,
        StandingChange {
            state: StandingState::Unknown,
            ..automatic_suspended()
        },
        unknown_at,
    )
    .await
    .expect("automatic unknown");
    assert!(unknown.changed);
    let enabled = enable_standing(
        &config,
        "work",
        AGENT,
        ACTOR.to_string(),
        false,
        unknown_at + 1,
    )
    .await
    .expect("enable over a fresh automatic unknown needs no force");
    log.append(format!("enable over unknown: {enabled:?}"));
    assert!(enabled.changed);
    assert_eq!(enabled.previous.state, StandingState::Unknown);
    assert!(enabled.current.is_active());
    assert_eq!(enabled.current.detail, "");
}

/// The race the refusal must close: an automatic source writes its read
/// after `ah accounts enable` started and before it may read the record.
/// The test holds the registry lock, starts `enable_standing` (no `force`)
/// and waits until the enable is waiting on that lock (it holds its own
/// descriptor of the lock file, which it opens only to wait). Only then does
/// the automatic read land, as a writer under the lock lands it, and the lock
/// is released. The enable must see the read and refuse, leaving the
/// automatic record byte-for-byte.
///
/// A decision taken on a read made before the lock (the shape `enable` had:
/// the CLI checked a record it loaded, then wrote under the lock) reads the
/// operator's `disabled`, finds no live read, and overrides `suspended`: this
/// test fails on it. The wait is on an observable state, not on time, so the
/// interleaving is the same on every run. It reads the process's open
/// descriptors from `/proc/self/fd`, which is why it runs on Linux only; the
/// refusal itself is tested on every platform above.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn standing_enable_decides_on_the_record_written_while_it_waited_for_the_lock() {
    use std::path::{Path, PathBuf};

    /// How many of this process's descriptors are open on `path`.
    fn open_descriptors(path: &Path) -> usize {
        std::fs::read_dir("/proc/self/fd")
            .expect("list /proc/self/fd")
            .filter_map(|entry| std::fs::read_link(entry.ok()?.path()).ok())
            .filter(|target| target == path)
            .count()
    }

    let log = TestLog::new("standing_enable_lock_interleaving");
    let (_dir, config) = registry_with(&["work"]).await;
    set_standing(
        &config,
        "work",
        AGENT,
        operator(StandingState::Disabled, "paused by the owner"),
        T0,
    )
    .await
    .expect("operator disable");
    let path = config.accounts_file().expect("accounts file");
    let operator_bytes = std::fs::read_to_string(&path).expect("read");

    // The file as the automatic source's write leaves it, prepared on a copy
    // of the registry: under the lock below the write must not take it again.
    let (_scratch_dir, scratch) = registry_with(&[]).await;
    std::fs::write(
        scratch.accounts_file().expect("scratch file"),
        &operator_bytes,
    )
    .expect("copy the registry");
    set_standing(&scratch, "work", AGENT, automatic_suspended(), T0 + 1_000)
        .await
        .expect("automatic read on the copy");
    let automatic_bytes =
        std::fs::read_to_string(scratch.accounts_file().expect("scratch file")).expect("read");
    assert_ne!(automatic_bytes, operator_bytes);

    // The registry lock (`storage::lock_credential_file`'s sibling lock file).
    let lock_path: PathBuf = std::fs::canonicalize(path.parent().expect("credentials dir"))
        .expect("canonical credentials dir")
        .join(".accounts.toml.lock");
    let held = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .expect("open the lock file");
    fs2::FileExt::lock_exclusive(&held).expect("take the registry lock");

    let enabling = tokio::spawn({
        let config = config.clone();
        async move {
            enable_standing(&config, "work", AGENT, ACTOR.to_string(), false, T0 + 2_000).await
        }
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while open_descriptors(&lock_path) < 2 {
        assert!(
            !enabling.is_finished(),
            "the enable finished without waiting on the registry lock"
        );
        assert!(
            std::time::Instant::now() < deadline,
            "the enable never waited on the registry lock"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    log.append("the enable waits on the registry lock; the automatic read lands");
    std::fs::write(&path, &automatic_bytes).expect("the automatic write");
    fs2::FileExt::unlock(&held).expect("release the registry lock");

    let outcome = enabling.await.expect("the enable task");
    log.append(format!("enable: {outcome:?}"));
    assert!(
        matches!(
            outcome,
            Err(Error::LiveAutomaticRead(LiveAutomaticRead {
                state: StandingState::Suspended,
                source: StandingSource::Fault403,
                ..
            }))
        ),
        "the enable must refuse over the read that landed while it waited: {outcome:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&path).expect("read"),
        automatic_bytes,
        "the automatic record is left byte-for-byte"
    );
}
