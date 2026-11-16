// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The standing record's writes are locked read-modify-writes of
//! `accounts.toml` (`specs/Account-Onboarding.md` § "`ah accounts disable`
//! and `ah accounts enable`", the standing record): `set_standing`,
//! `clear_standing` and the merge of the hub's answer in `share_standings`
//! never lose a concurrent registry writer's update, and never have theirs
//! lost. A refusal or a no-op leaves the file byte-for-byte unchanged, and a
//! write keeps every byte of the file it does not change.
//!
//! What is real: the registries (`accounts.toml` on temp roots, written by
//! `ah_credentials::storage::save_registry` and the standing API), the
//! cross-process registry lock, and real concurrency (a multi-threaded
//! runtime; `set_standing` and `share_standings` on spawned tasks).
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
    AccountStanding, AccountStandingRecord, AccountStandingsExchange, HubUnavailable, Sharing,
    StandingChange, StandingHub, StandingSource, StandingState, clear_standing, set_standing,
    share_standings, standing_of,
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
