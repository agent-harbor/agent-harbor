// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]

//! FHA-M3 (`milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org`,
//! verification `history_store_conformance_on_both_backends`): the history
//! store behind the `HistoryStore` seam gives the same answers on SQLite
//! (SDS3's `Fts5HistoryStore`, a SQLCipher `history.sqlite` with FTS5) and on
//! PostgreSQL (FSA12's `PgContentStore`, `tsvector` with a GIN index plus
//! `pg_trgm`), so a hub moved to PostgreSQL (`specs/Durable-Execution-State-and-HA.md`
//! § 10, FHA-AREQ3) serves the same history.
//!
//! Both stores receive the same sync pages, and every read of the seam is
//! compared:
//!
//! - **writes**: the cursor each page advances; a page written twice (the
//!   crash case the seam documents) changes nothing; a conversation written
//!   again with new content replaces the old content in listings and search;
//!   a reopened cursor;
//! - **pagination**: the listing under each filter (sources, partition,
//!   platform, participant, time windows), and every shorter page of it is a
//!   prefix of the full listing; the same for search results;
//! - **search**: the hits, their order, their snippets and matched messages,
//!   for word, prefix, phrase, substring (trigram) and multi-term queries,
//!   with and without filters, and under the candidate cap.
//!
//! **The stated tolerance.** For the same corpus the two backends return the
//! same hits, with the same snippets and matched messages, in the same order:
//! no tolerance there, except that two hits whose SQLite scores are within
//! [`SCORE_TOLERANCE`] (relative) of each other may appear in either order.
//! The score *values* are not compared. Both backends rank with FTS5's
//! `bm25`, but over different statistics: SQLite's chat-session seam ranks
//! from its corpus-wide segment index and its conversation seam over the
//! candidates its Porter-stemmed segment index admits, while PostgreSQL ranks
//! in memory over the candidates its unstemmed `simple` vector and `pg_trgm`
//! admit. A score is therefore only meaningful relative to the other scores
//! of the same answer, which is what the order check covers. (Measured on
//! this corpus, 2026-12-01: the order agreed everywhere; the scores of 20
//! conversation searches (`herons`, `go`, `14`) and of most chat searches
//! differed, by up to about 3.)
//!
//! HSS6 (`milestones/2026-11-23-Hub-Synced-Session-Search.milestones.org`;
//! `specs/Encrypted-Chat-History-Database.md`, "A single-owner hub on
//! PostgreSQL serves them") adds the backfill's sync state and bundle import:
//! `backfill_sync_state_and_bundle_import_conform_on_both_backends` drives a
//! single-owner hub's content store and the SQLite store through the same
//! keyed writes, listing pages, reads, sync-state records, exports and
//! imports and compares every answer, every session and the sync state row
//! for row, and that the store of another organization or member sees none
//! of it; `a_multi_tenant_postgres_store_still_refuses_import_and_sync_state`
//! is the negative control.
//!
//! Conversation ids of adapter sources are minted by each store under its own
//! key (a keyed HMAC on SQLite, a fixed key on PostgreSQL), so the comparison
//! names conversations by their title, which is unique in the corpus.
//!
//! No mocks: PostgreSQL is the real ephemeral cluster
//! `scripts/with-ephemeral-postgres.sh` provides through `DATABASE_URL` (the
//! test refuses to pass without it), opened in the hub's single-owner mode
//! (`Database::open_single_owner_postgres`) as an ordinary owner role; SQLite
//! is a real SQLCipher file. Every text is invented.

use std::collections::BTreeMap;
use std::str::FromStr as _;

use ah_local_db::chat_history::{
    AccountSighting, BackfillOutcomeRecord, BackfillSweepState, BundleBuilder, BundleEntry,
    BundleError, BundleExportFilter, BundleHeader, BundleTrust, ChatAccountRow, ChatAeadCipher,
    ChatConversationPayload, ChatHistoryError, ChatHistoryFilter, ChatModelFacetCache, ChatOrigin,
    ChatOriginFilter, ChatOriginKind, ChatRole, ChatSearchHit, ChatSearchQuery, ChatSessionAccount,
    ChatSourceCapture, ChatSurface, ChatTurn, CodingSessionIndexInput, CompleteListing,
    DecryptedChatSession, EncryptedChatHistoryStore, EnvelopeInput, EnvelopePage, HistoryScope,
    ImportReport, ImportTarget, ParsedBundle, SessionKind, SessionKindFilter, SweepReason,
    SyncFailureKind, SyncQueueOptions, SyncReadFailure, SyncReadWrite, UpsertChatSessionRequest,
    VerifiedBundle, export_bundle_from, import_bundle_into,
};
use ah_local_db::history::conversation::{
    Conversation, ConversationTranscript, ConversationUnit, EMAIL_SOURCE, HistoryAuthorRole,
    HistoryMessage, InboundMessage, MESSAGES_SOURCE, SESSION_HISTORY_SOURCE, ThreadBounds,
};
use ah_local_db::history::query::HistoryQuery;
use ah_local_db::history::{
    ChatSessionStore, Fts5HistoryStore, HistoryFilter, HistoryStore, PgContentStore, SyncAccount,
    SyncPage, Unfiltered,
};
use ah_local_db::{Database, PoolConfig};
use ah_vault_crypto::SymmetricKey;
use chrono::{DateTime, Duration, TimeZone as _, Utc};
use sqlx::postgres::{PgConnectOptions, PgConnection};
use sqlx::{ConnectOptions as _, Connection as _, Row as _};

/// The relative difference under which two SQLite scores count as a tie, so
/// their hits may appear in either order on PostgreSQL (see the module
/// documentation).
const SCORE_TOLERANCE: f64 = 1e-6;

/// The corpus's clock origin; each conversation is active at its own hour
/// after it, so the listing order is decided by time alone.
fn origin() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 1, 0, 0, 0).single().expect("valid instant")
}

fn admin_url() -> String {
    std::env::var("DATABASE_URL")
        .ok()
        .filter(|url| url.starts_with("postgres://") || url.starts_with("postgresql://"))
        .unwrap_or_else(|| {
            panic!(
                "DATABASE_URL must name the real ephemeral PostgreSQL (`just \
                 test-rust-package-focused ah-local-db --test history_store_conformance` \
                 provides one); refusing a vacuous pass"
            )
        })
}

async fn admin() -> PgConnection {
    PgConnectOptions::from_str(&admin_url())
        .expect("parse DATABASE_URL")
        .connect()
        .await
        .expect("connect as the cluster superuser")
}

/// A database owned by a fresh ordinary role, as a hub's single-owner
/// PostgreSQL database is.
struct OwnedDatabase {
    name: String,
    url: String,
}

impl OwnedDatabase {
    async fn create() -> Self {
        let name = format!("fha_m3_{}", uuid::Uuid::new_v4().simple());
        let mut connection = admin().await;
        sqlx::query(&format!("CREATE ROLE {name} LOGIN NOSUPERUSER NOBYPASSRLS"))
            .execute(&mut connection)
            .await
            .expect("create the owner role");
        sqlx::query(&format!("CREATE DATABASE {name} OWNER {name}"))
            .execute(&mut connection)
            .await
            .expect("create the database");
        // The content store's migration installs `pg_trgm` and `unaccent`,
        // which an ordinary owner may create (trusted extensions); nothing
        // is installed for it here.
        connection.close().await.expect("close");
        let base = PgConnectOptions::from_str(&admin_url()).expect("parse DATABASE_URL");
        let url = format!(
            "postgres://{name}@{}:{}/{name}",
            base.get_host(),
            base.get_port()
        );
        Self { name, url }
    }

    async fn drop(self) {
        let mut connection = admin().await;
        let _ = sqlx::query(&format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            self.name
        ))
        .execute(&mut connection)
        .await;
        let _ = sqlx::query(&format!("DROP ROLE IF EXISTS {}", self.name))
            .execute(&mut connection)
            .await;
    }
}

fn slack(workspace: &str) -> SyncAccount {
    SyncAccount {
        platform: "slack".to_string(),
        account_id: format!("T0{workspace}.U0FIXTURE"),
        label: Some(format!("fixture-{workspace}")),
    }
}

fn gmail() -> SyncAccount {
    SyncAccount {
        platform: "gmail".to_string(),
        account_id: "fixture.ada@example.invalid".to_string(),
        label: Some("fixture.ada@example.invalid".to_string()),
    }
}

/// One invented conversation active during hour `hour` of the corpus.
fn conversation(
    source: &str,
    account: Option<&SyncAccount>,
    platform_id: &str,
    title: &str,
    participants: &[&str],
    bodies: &[&str],
    hour: i64,
) -> ConversationTranscript {
    let platform = account.map_or("claude-code", |account| account.platform.as_str());
    let start = origin() + Duration::hours(hour);
    let messages: Vec<HistoryMessage> = bodies
        .iter()
        .enumerate()
        .map(|(index, body)| HistoryMessage {
            message: InboundMessage {
                channel_type: "fixture".to_string(),
                platform_message_id: format!("{}.0", index + 1),
                platform_chat_id: platform_id.to_string(),
                platform_user_id: participants[index % participants.len()].to_string(),
                author_display: Some(participants[index % participants.len()].to_string()),
                body: (*body).to_string(),
                timestamp: start.timestamp() + i64::try_from(index).expect("small") * 60,
                thread_ref: None,
            },
            role: if index % 2 == 0 {
                HistoryAuthorRole::OtherHuman
            } else {
                HistoryAuthorRole::SelfUser
            },
            platform_time: None,
            edited_at: None,
            reply_to: None,
            reactions: Vec::new(),
            attachments: Vec::new(),
            model: None,
        })
        .collect();
    let at = |offset: Duration| (start + offset).format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    ConversationTranscript {
        conversation: Conversation {
            id: format!("{platform}:{platform_id}"),
            source: source.to_string(),
            partition: account.map(SyncAccount::partition),
            platform: platform.to_string(),
            platform_conversation_id: Some(platform_id.to_string()),
            unit: ConversationUnit::SlidingWindow,
            title: title.to_string(),
            participants: participants.iter().map(|p| (*p).to_string()).collect(),
            first_activity: Some(at(Duration::zero())),
            last_activity: Some(at(Duration::minutes(30))),
            message_count: u32::try_from(messages.len()).expect("small"),
            url: None,
        },
        messages,
    }
}

fn page(
    source: &str,
    account: Option<&SyncAccount>,
    conversations: Vec<ConversationTranscript>,
    position: Option<&str>,
    complete: bool,
) -> SyncPage {
    SyncPage {
        source: source.to_string(),
        partition: account.map(SyncAccount::partition),
        account: account.cloned(),
        conversations,
        position: position.map(str::to_string),
        complete,
    }
}

/// The shared corpus: two Slack workspaces, a Gmail account and coding
/// sessions. Term frequencies differ from one conversation to the next (the
/// word `heron` appears zero to four times, in titles and in bodies) so the
/// ranking has an order to agree on; accents, paths, addresses and numbers
/// exercise the folding and the substring search.
fn corpus() -> Vec<SyncPage> {
    let birds = slack("BIRDS");
    let ops = slack("OPS");
    let ada_ben = ["Fixture Ada", "Fixture Ben"];
    let slack_birds = |n: i64, title: &str, bodies: &[&str]| {
        conversation(
            MESSAGES_SOURCE,
            Some(&birds),
            &format!("C0BIRDS/2026-10-{:02}", n + 1),
            title,
            &ada_ben,
            bodies,
            n,
        )
    };
    let slack_ops = |n: i64, title: &str, participants: &[&str], bodies: &[&str]| {
        conversation(
            MESSAGES_SOURCE,
            Some(&ops),
            &format!("C0OPS/2026-10-{:02}", n + 1),
            title,
            participants,
            bodies,
            n,
        )
    };
    let mail = |n: i64, title: &str, participants: &[&str], bodies: &[&str]| {
        conversation(
            EMAIL_SOURCE,
            Some(&gmail()),
            &format!("thread-{n:04}"),
            title,
            participants,
            bodies,
            n,
        )
    };
    let coding = |n: i64, title: &str, bodies: &[&str]| {
        conversation(
            SESSION_HISTORY_SOURCE,
            None,
            &format!("coding-{n:04}"),
            title,
            &["self", "claude-code"],
            bodies,
            n,
        )
    };
    vec![
        page(
            MESSAGES_SOURCE,
            Some(&birds),
            vec![
                slack_birds(
                    0,
                    "heron wading notes",
                    &["the grey heron stalks a fish", "near the lantern pier"],
                ),
                slack_birds(3, "sparrow diary", &["a small sparrow near the heron pond"]),
                slack_birds(
                    6,
                    "lantern festival",
                    &[
                        "bright lanterns over the river",
                        "the festival ends at nine",
                    ],
                ),
                slack_birds(
                    9,
                    "heron heron census",
                    &[
                        "heron one, heron two",
                        "a third heron and a fourth heron",
                        "that makes four herons",
                    ],
                ),
                slack_birds(
                    12,
                    "pond survey",
                    &[
                        "the pond had a heron",
                        "and many frogs",
                        "frogs and more frogs",
                    ],
                ),
            ],
            Some("birds-p1"),
            false,
        ),
        page(
            MESSAGES_SOURCE,
            Some(&birds),
            vec![
                slack_birds(
                    15,
                    "café meeting",
                    &["we met at the café near example.com and go.dev"],
                ),
                slack_birds(
                    18,
                    "Ωmega résumé",
                    &["Zoë reviewed the naïve coöperation draft"],
                ),
                slack_birds(21, "quiet morning", &["nothing noteworthy happened at all"]),
            ],
            Some("birds-p2"),
            true,
        ),
        page(
            MESSAGES_SOURCE,
            Some(&ops),
            vec![
                slack_ops(
                    1,
                    "release notes",
                    &["Fixture Cy", "Fixture Dee"],
                    &[
                        "version 3.14 shipped",
                        "mail ada@example.invalid for grey-heron access",
                    ],
                ),
                slack_ops(
                    4,
                    "path notes",
                    &["Fixture Cy"],
                    &["the file lives at /srv/data/heron_log.txt"],
                ),
                slack_ops(
                    7,
                    "database migration plan",
                    &["Fixture Dee", "Fixture Ada"],
                    &[
                        "migrate the sqlite database tonight",
                        "the database migration needs a window",
                        "postgres replica lag stays low",
                    ],
                ),
                slack_ops(
                    10,
                    "on-call handover",
                    &["Fixture Cy", "Fixture Dee"],
                    &[
                        "the lantern dashboard paged twice",
                        "database failover drill on friday",
                    ],
                ),
            ],
            Some("ops-p1"),
            true,
        ),
        page(
            EMAIL_SOURCE,
            Some(&gmail()),
            vec![
                mail(
                    2,
                    "Quarterly heron census",
                    &["fixture.ada@example.invalid", "fixture.cy@example.invalid"],
                    &["please count the herons by friday", "counted eleven herons"],
                ),
                mail(
                    5,
                    "Database migration window",
                    &["fixture.ada@example.invalid"],
                    &["we migrate the sqlite database tonight"],
                ),
                mail(
                    8,
                    "Lantern parts invoice",
                    &["fixture.ada@example.invalid", "fixture.ben@example.invalid"],
                    &["invoice 2026-114 for lantern glass", "paid on receipt"],
                ),
                mail(
                    11,
                    "Pier repairs",
                    &["fixture.ben@example.invalid"],
                    &["the pier near the heron pond needs new boards"],
                ),
            ],
            Some("gmail-p1"),
            true,
        ),
        page(
            SESSION_HISTORY_SOURCE,
            None,
            vec![
                coding(
                    13,
                    "Fix the lantern renderer",
                    &["the lantern shader flickers on resize", "clamp the alpha"],
                ),
                coding(
                    16,
                    "Migrate the history database",
                    &[
                        "move the history store to postgres",
                        "keep the sqlite store for single hosts",
                        "the database migration copies every row",
                    ],
                ),
                coding(
                    19,
                    "Heron image classifier",
                    &["train the heron detector", "heron recall is 0.91"],
                ),
            ],
            None,
            true,
        ),
    ]
}

/// The pages that rewrite the corpus: one conversation loses the word
/// `heron` and gains `kingfisher`, a new one arrives.
fn rewrite() -> SyncPage {
    let birds = slack("BIRDS");
    page(
        MESSAGES_SOURCE,
        Some(&birds),
        vec![
            conversation(
                MESSAGES_SOURCE,
                Some(&birds),
                "C0BIRDS/2026-10-04",
                "sparrow diary",
                &["Fixture Ada", "Fixture Ben"],
                &["a small sparrow near the kingfisher pond"],
                3,
            ),
            conversation(
                MESSAGES_SOURCE,
                Some(&birds),
                "C0BIRDS/2026-10-24",
                "kingfisher sighting",
                &["Fixture Ben"],
                &["a kingfisher dived twice", "blue flash over the heron pond"],
                23,
            ),
        ],
        Some("birds-p3"),
        true,
    )
}

/// The two stores, and their names in failure messages.
struct Backends {
    _dir: tempfile::TempDir,
    sqlite: Fts5HistoryStore,
    postgres: PgContentStore,
}

impl Backends {
    fn both(&self) -> [(&'static str, &dyn HistoryStore); 2] {
        [("sqlite", &self.sqlite), ("postgres", &self.postgres)]
    }

    async fn write(&self, page: SyncPage) {
        let what = format!("{} {:?} {:?}", page.source, page.partition, page.position);
        let a = self.sqlite.write_sync_page(page.clone()).await.expect("SQLite write");
        let b = self.postgres.write_sync_page(page).await.expect("PostgreSQL write");
        assert_eq!(
            (
                &a.source,
                &a.partition,
                &a.position,
                a.complete,
                a.synced_conversations
            ),
            (
                &b.source,
                &b.partition,
                &b.position,
                b.complete,
                b.synced_conversations
            ),
            "{what}: both stores advance the cursor alike"
        );
    }

    /// The listing under `filter`, at most `limit`, as titles.
    async fn listing(&self, filter: &HistoryFilter, limit: usize) -> [Vec<String>; 2] {
        let mut out: [Vec<String>; 2] = Default::default();
        for (slot, (name, store)) in out.iter_mut().zip(self.both()) {
            *slot = store
                .conversations(filter, limit)
                .await
                .unwrap_or_else(|error| panic!("{name}: list: {error}"))
                .into_iter()
                .map(|conversation| conversation.title)
                .collect();
        }
        out
    }

    /// The search hits of `raw` under `filter`, at most `limit`.
    async fn search(&self, raw: &str, filter: &HistoryFilter, limit: usize) -> [Vec<Hit>; 2] {
        let query = HistoryQuery::parse(raw).unwrap_or_else(|error| panic!("{raw}: {error}"));
        let mut out: [Vec<Hit>; 2] = Default::default();
        for (slot, (name, store)) in out.iter_mut().zip(self.both()) {
            *slot = store
                .search(&query, filter, limit, &Unfiltered)
                .await
                .unwrap_or_else(|error| panic!("{name}: search {raw:?}: {error}"))
                .hits
                .into_iter()
                .map(|hit| Hit {
                    title: hit.conversation.title,
                    matched_message: hit.matched_message,
                    snippet: hit.snippet,
                    score: hit.score,
                })
                .collect();
        }
        out
    }

    /// Each store's id of every conversation, by title.
    async fn ids(&self, filter: &HistoryFilter) -> [BTreeMap<String, String>; 2] {
        let mut out: [BTreeMap<String, String>; 2] = Default::default();
        for (slot, (name, store)) in out.iter_mut().zip(self.both()) {
            *slot = store
                .conversations(filter, 1000)
                .await
                .unwrap_or_else(|error| panic!("{name}: list: {error}"))
                .into_iter()
                .map(|conversation| (conversation.title, conversation.id))
                .collect();
        }
        out
    }
}

#[derive(Debug, Clone)]
struct Hit {
    title: String,
    matched_message: Option<String>,
    snippet: String,
    score: f64,
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= SCORE_TOLERANCE * a.abs().max(b.abs()).max(1.0)
}

/// Divergences found by [`assert_same_hits`]; the test fails at its end with
/// all of them, so one run reports every query that differs.
static DIVERGENCES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

fn diverged(message: String) {
    DIVERGENCES.lock().expect("divergence log").push(message);
}

/// The two result lists agree within the stated tolerance (see the module
/// documentation); records each divergence and returns the largest score
/// difference seen.
fn assert_same_hits(what: &str, sqlite: &[Hit], postgres: &[Hit]) -> f64 {
    let titles = |hits: &[Hit]| hits.iter().map(|hit| hit.title.clone()).collect::<Vec<_>>();
    let by_title: BTreeMap<&str, &Hit> =
        postgres.iter().map(|hit| (hit.title.as_str(), hit)).collect();
    let mut sorted_a = titles(sqlite);
    let mut sorted_b = titles(postgres);
    sorted_a.sort();
    sorted_b.sort();
    if sorted_a != sorted_b {
        diverged(format!(
            "{what}: different conversations match\n  sqlite:   {:?}\n  postgres: {:?}",
            titles(sqlite),
            titles(postgres)
        ));
        return 0.0;
    }
    let mut largest = 0.0_f64;
    for hit in sqlite {
        let other = by_title[hit.title.as_str()];
        if (&hit.matched_message, &hit.snippet) != (&other.matched_message, &other.snippet) {
            diverged(format!(
                "{what}: {:?} has another snippet: {:?} / {:?}",
                hit.title,
                (&hit.matched_message, &hit.snippet),
                (&other.matched_message, &other.snippet)
            ));
        }
        // The score values are not compared (see the module documentation).
        largest = largest.max((hit.score - other.score).abs());
    }
    // The order is the same, except between hits whose scores are within
    // the tolerance of each other.
    let position: BTreeMap<&str, usize> = postgres
        .iter()
        .enumerate()
        .map(|(index, hit)| (hit.title.as_str(), index))
        .collect();
    for (i, first) in sqlite.iter().enumerate() {
        for second in &sqlite[i + 1..] {
            if position[first.title.as_str()] > position[second.title.as_str()]
                && !close(first.score, second.score)
            {
                diverged(format!(
                    "{what}: ORDER {:?} ranks above {:?} on SQLite and below it on PostgreSQL\n  \
                     sqlite:   {:?}\n  postgres: {:?}",
                    first.title,
                    second.title,
                    titles(sqlite),
                    titles(postgres)
                ));
            }
        }
    }
    largest
}

fn all() -> HistoryFilter {
    HistoryFilter::of_sources(&[MESSAGES_SOURCE, EMAIL_SOURCE, SESSION_HISTORY_SOURCE])
}

/// The listing filters the comparison runs under.
fn filters() -> Vec<(&'static str, HistoryFilter)> {
    let at = |hour: i64| origin() + Duration::hours(hour);
    vec![
        ("every source", all()),
        ("messages", HistoryFilter::of_sources(&[MESSAGES_SOURCE])),
        ("email", HistoryFilter::of_sources(&[EMAIL_SOURCE])),
        (
            "coding sessions",
            HistoryFilter::of_sources(&[SESSION_HISTORY_SOURCE]),
        ),
        (
            "the ops workspace",
            HistoryFilter {
                partition: Some(slack("OPS").partition()),
                ..all()
            },
        ),
        (
            "platform gmail",
            HistoryFilter {
                platform: Some("GMAIL".to_string()),
                ..all()
            },
        ),
        (
            "participant dee",
            HistoryFilter {
                participant: Some("dee".to_string()),
                ..all()
            },
        ),
        (
            "after hour 10",
            HistoryFilter {
                after: Some(at(10)),
                ..all()
            },
        ),
        (
            "before hour 6",
            HistoryFilter {
                before: Some(at(6)),
                ..all()
            },
        ),
        (
            "hours 5 to 14",
            HistoryFilter {
                after: Some(at(5)),
                before: Some(at(14)),
                ..all()
            },
        ),
        ("no source", HistoryFilter::default()),
    ]
}

/// The queries the comparison runs: words, prefixes, phrases, substrings
/// (FTS5's trigram table, `pg_trgm` on PostgreSQL), several terms, folded
/// accents and case, tokens inside addresses, paths and numbers, and misses.
const QUERIES: &[&str] = &[
    "heron",
    "herons",
    "lant*",
    "igrat",
    "database",
    "database migration",
    "\"database migration\"",
    "\"grey heron\"",
    "sparrow heron",
    "frogs",
    "pond",
    "cafe",
    "café",
    "example",
    "go",
    "dev",
    "invalid",
    "14",
    "2026-114",
    "heron_log",
    "srv data",
    "zoe",
    "naive",
    "Ωmega",
    "RÉSUMÉ",
    "postgres",
    "friday",
    "nothing*",
    "absent-word",
];

/// FHA-M3: the history store's conformance suite on SQLite and PostgreSQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_store_conformance_on_both_backends() {
    sqlx::any::install_default_drivers();
    let database = OwnedDatabase::create().await;
    let db = Database::open_single_owner_postgres(
        &database.url,
        &PoolConfig {
            max_connections: 4,
            ..PoolConfig::default()
        },
    )
    .await
    .expect("open the hub's PostgreSQL database in single-owner mode");
    let dir = tempfile::tempdir().expect("tempdir");
    let backends = Backends {
        sqlite: Fts5HistoryStore::open(
            &dir.path().join("history.sqlite"),
            SymmetricKey::from_bytes([0x4D; 32]),
        )
        .await
        .expect("open history.sqlite"),
        postgres: PgContentStore::new(db.clone(), HistoryScope::single_user())
            .expect("the PostgreSQL content store"),
        _dir: dir,
    };

    // --- Writes ---------------------------------------------------------
    for page in corpus() {
        backends.write(page).await;
    }
    let before_rewrite = backends.listing(&all(), 1000).await;
    assert_eq!(before_rewrite[0].len(), 19, "the whole corpus is listed");
    // A page written twice (a crash between the conversations and the
    // cursor) changes nothing.
    backends.write(corpus().remove(0)).await;
    for (name, listing) in ["sqlite", "postgres"].iter().zip(backends.listing(&all(), 1000).await) {
        assert_eq!(
            listing, before_rewrite[0],
            "{name}: a page written twice changes nothing"
        );
    }
    assert_eq!(
        before_rewrite[0], before_rewrite[1],
        "the listing after the writes"
    );

    let mut largest_score_delta = 0.0_f64;
    let mut checked_queries = 0usize;
    for round in ["corpus", "after the rewrite"] {
        if round == "after the rewrite" {
            backends.write(rewrite()).await;
        }

        // --- Sources ----------------------------------------------------
        let sources_a = backends.both()[0].1.sources(&all()).await.expect("SQLite sources");
        let sources_b = backends.both()[1].1.sources(&all()).await.expect("PostgreSQL sources");
        assert_eq!(sources_a, sources_b, "{round}: the sources summary");

        // --- Pagination of the listing ----------------------------------
        for (label, filter) in filters() {
            let [full_a, full_b] = backends.listing(&filter, 1000).await;
            assert_eq!(full_a, full_b, "{round}, listing {label}");
            for limit in 1..=full_a.len() {
                let [page_a, page_b] = backends.listing(&filter, limit).await;
                assert_eq!(
                    page_a,
                    full_a[..limit],
                    "{round}, {label}: SQLite page of {limit}"
                );
                assert_eq!(
                    page_b,
                    full_b[..limit],
                    "{round}, {label}: PostgreSQL page of {limit}"
                );
            }
        }

        // --- Search, and its pagination ---------------------------------
        for raw in QUERIES {
            for (label, filter) in [
                ("every source", all()),
                ("messages", HistoryFilter::of_sources(&[MESSAGES_SOURCE])),
                (
                    "the birds workspace",
                    HistoryFilter {
                        partition: Some(slack("BIRDS").partition()),
                        ..all()
                    },
                ),
            ] {
                let what = format!("{round}, search {raw:?} in {label}");
                let [a, b] = backends.search(raw, &filter, 50).await;
                largest_score_delta = largest_score_delta.max(assert_same_hits(&what, &a, &b));
                checked_queries += 1;
                for limit in 1..a.len() {
                    let [page_a, page_b] = backends.search(raw, &filter, limit).await;
                    largest_score_delta = largest_score_delta.max(assert_same_hits(
                        &format!("{what}, page of {limit}"),
                        &page_a,
                        &page_b,
                    ));
                }
            }
        }

        // --- Transcripts and threads -------------------------------------
        let [ids_a, ids_b] = backends.ids(&all()).await;
        assert_eq!(
            ids_a.keys().collect::<Vec<_>>(),
            ids_b.keys().collect::<Vec<_>>(),
            "{round}: the same conversations"
        );
        for (title, id_a) in &ids_a {
            let id_b = &ids_b[title];
            let a = backends.both()[0].1.transcript(id_a, &all()).await.expect("SQLite transcript");
            let b = backends.both()[1]
                .1
                .transcript(id_b, &all())
                .await
                .expect("PostgreSQL transcript");
            let (mut a, mut b) = (
                a.unwrap_or_else(|| panic!("{round}: SQLite has {title:?}")),
                b.unwrap_or_else(|| panic!("{round}: PostgreSQL has {title:?}")),
            );
            a.conversation.id.clear();
            b.conversation.id.clear();
            assert_eq!(a, b, "{round}: the transcript of {title:?}");
            // A filter that does not admit it hides it on both.
            for (name, store, id) in [
                ("sqlite", &backends.sqlite as &dyn HistoryStore, id_a),
                ("postgres", &backends.postgres as &dyn HistoryStore, id_b),
            ] {
                assert!(
                    store
                        .transcript(id, &HistoryFilter::default())
                        .await
                        .expect("transcript")
                        .is_none(),
                    "{round}, {name}: {title:?} is hidden from a filter without its source"
                );
            }
            let anchor = a.messages.last().map(|m| m.message.platform_message_id.clone());
            if let Some(anchor) = anchor {
                let bounds = ThreadBounds {
                    before: 1,
                    after: 0,
                };
                let ta = backends.both()[0]
                    .1
                    .thread(id_a, &anchor, bounds, &all())
                    .await
                    .expect("SQLite thread");
                let tb = backends.both()[1]
                    .1
                    .thread(id_b, &anchor, bounds, &all())
                    .await
                    .expect("PostgreSQL thread");
                let (mut ta, mut tb) = (ta.expect("SQLite thread"), tb.expect("PostgreSQL thread"));
                ta.conversation.id.clear();
                tb.conversation.id.clear();
                assert_eq!(ta, tb, "{round}: the thread of {title:?} around {anchor}");
            }
        }

        // --- Cursors ------------------------------------------------------
        for (source, account) in [
            (MESSAGES_SOURCE, Some(slack("BIRDS"))),
            (MESSAGES_SOURCE, Some(slack("OPS"))),
            (EMAIL_SOURCE, Some(gmail())),
            (SESSION_HISTORY_SOURCE, None),
            (MESSAGES_SOURCE, Some(slack("ABSENT"))),
        ] {
            let partition = account.as_ref().map(SyncAccount::partition);
            let mut cursors = Vec::new();
            for (name, store) in backends.both() {
                cursors.push(
                    store
                        .sync_cursor(source, partition.as_deref())
                        .await
                        .unwrap_or_else(|error| panic!("{name}: cursor: {error}"))
                        .map(|c| {
                            (
                                c.source,
                                c.partition,
                                c.position,
                                c.complete,
                                c.synced_conversations,
                            )
                        }),
                );
            }
            assert_eq!(
                cursors[0], cursors[1],
                "{round}: the cursor of {source} {partition:?}"
            );
        }
    }

    // The rewrite took effect alike: `heron` no longer finds the sparrow
    // diary, `kingfisher` finds it and the new conversation.
    let [heron, _] = backends.search("heron", &all(), 50).await;
    assert!(
        !heron.iter().any(|hit| hit.title == "sparrow diary"),
        "the rewritten conversation lost the word"
    );
    let [kingfisher, _] = backends.search("kingfisher", &all(), 50).await;
    let mut found: Vec<String> = kingfisher.into_iter().map(|hit| hit.title).collect();
    found.sort();
    assert_eq!(found, ["kingfisher sighting", "sparrow diary"]);

    // A reopened cursor keeps its position and is incomplete on both.
    for (name, store) in backends.both() {
        store
            .reopen_sync_cursor(EMAIL_SOURCE, Some(&gmail().partition()))
            .await
            .unwrap_or_else(|error| panic!("{name}: reopen: {error}"));
        store
            .reopen_sync_cursor(MESSAGES_SOURCE, Some(&slack("ABSENT").partition()))
            .await
            .unwrap_or_else(|error| panic!("{name}: reopen a missing cursor: {error}"));
    }
    let mut reopened = Vec::new();
    for (name, store) in backends.both() {
        let gmail_cursor = store
            .sync_cursor(EMAIL_SOURCE, Some(&gmail().partition()))
            .await
            .unwrap_or_else(|error| panic!("{name}: cursor: {error}"))
            .expect("the gmail cursor");
        let absent = store
            .sync_cursor(MESSAGES_SOURCE, Some(&slack("ABSENT").partition()))
            .await
            .unwrap_or_else(|error| panic!("{name}: cursor: {error}"));
        assert!(
            !gmail_cursor.complete,
            "{name}: a reopened cursor is incomplete"
        );
        assert!(absent.is_none(), "{name}: a missing cursor stays missing");
        reopened.push((gmail_cursor.position, gmail_cursor.synced_conversations));
    }
    assert_eq!(
        reopened[0], reopened[1],
        "a reopened cursor keeps its position"
    );

    // --- The candidate cap ------------------------------------------------
    // With at most four candidates per search, both stores take the same
    // four (the most recently active) and rank them alike.
    let capped = Backends {
        sqlite: backends.sqlite.clone().with_caps(4, 8),
        postgres: backends.postgres.clone().with_caps(4, 8),
        _dir: tempfile::tempdir().expect("tempdir"),
    };
    for raw in ["heron", "lant*", "database", "pond", "igrat"] {
        let [a, b] = capped.search(raw, &all(), 50).await;
        assert!(
            a.len() <= 4,
            "the cap bounds the SQLite candidates for {raw:?}"
        );
        largest_score_delta =
            largest_score_delta.max(assert_same_hits(&format!("capped search {raw:?}"), &a, &b));
    }

    let so_far = DIVERGENCES.lock().expect("divergence log").clone();
    eprintln!(
        "the conversation-model seam: {} divergences:\n{}",
        so_far.len(),
        so_far.join("\n")
    );
    // The chat-session seam on a database of its own, as its SQLite side is
    // a `history.sqlite` of its own: the coding sessions written above are
    // the tenant's and would be listed there too.
    let chat_database = OwnedDatabase::create().await;
    let chat_db = Database::open_single_owner_postgres(
        &chat_database.url,
        &PoolConfig {
            max_connections: 4,
            ..PoolConfig::default()
        },
    )
    .await
    .expect("open the chat seam's PostgreSQL database in single-owner mode");
    let chat_delta = chat_session_seam_conforms(&chat_db).await;
    chat_db.pool().close().await;
    chat_database.drop().await;

    eprintln!(
        "history_store_conformance_on_both_backends: {checked_queries} searches compared; \
         largest score difference (not compared) {largest_score_delta:e}, on the chat-session \
         seam {chat_delta:e}"
    );
    db.pool().close().await;
    database.drop().await;
    let divergences = std::mem::take(&mut *DIVERGENCES.lock().expect("divergence log"));
    assert!(
        divergences.is_empty(),
        "{} searches differ between SQLite and PostgreSQL:\n{}",
        divergences.len(),
        divergences.join("\n")
    );
}

// --- The chat-session seam (`/api/v1/chat-history/*`) ---------------------

fn turn(index: u32, role: ChatRole, content: &str) -> ChatTurn {
    ChatTurn {
        turn_index: index,
        role,
        content: content.to_string(),
        created_at: Some(format!("2026-11-0{}T10:0{index}:00+00:00", index % 9 + 1)),
        model: None,
        citations: Vec::new(),
    }
}

fn chat(
    session_id: &str,
    profile: &str,
    origin: ChatOrigin,
    title: &str,
    turns: Vec<ChatTurn>,
    day: u32,
) -> UpsertChatSessionRequest {
    UpsertChatSessionRequest {
        session_id: session_id.to_string(),
        provider: "local".to_string(),
        profile_name: profile.to_string(),
        provider_conversation_id: Some(format!("conv-{session_id}")),
        origin,
        cipher: ChatAeadCipher::Aes256Gcm,
        created_at: format!("2026-10-{day:02}T08:00:00Z"),
        updated_at: format!("2026-10-{day:02}T09:30:00.250+00:00"),
        payload: ChatConversationPayload {
            title: title.to_string(),
            provider_url: None,
            model: Some("fixture-model".to_string()),
            turns,
            extra_metadata: BTreeMap::new(),
        },
        source: None,
        account: None,
    }
}

/// The chats of the chat-session corpus: WebUI and CLI chats and agent
/// consultations (sessions without a provider account; the keyed backfill
/// and its sync state are compared by
/// `backfill_sync_state_and_bundle_import_conform_on_both_backends`).
fn chats() -> Vec<UpsertChatSessionRequest> {
    let webui = || ChatOrigin::Human {
        surface: ChatSurface::Webui,
    };
    let cli = || ChatOrigin::Human {
        surface: ChatSurface::Cli,
    };
    let ask = |path: &str| ChatOrigin::AgentAsk {
        in_agent_shell: true,
        incognito: true,
        ahr_session_id: Some("fixture-ahr-session".to_string()),
        ahr_path: Some(path.to_string()),
    };
    vec![
        chat(
            "webui-lifetimes",
            "default",
            webui(),
            "Rust lifetimes explained",
            vec![
                turn(0, ChatRole::User, "How do lifetimes work in Rust borrowck?"),
                turn(
                    1,
                    ChatRole::Assistant,
                    "Lifetimes describe how long references stay valid.",
                ),
            ],
            3,
        ),
        chat(
            "webui-hike",
            "default",
            webui(),
            "Weekend hiking plan",
            vec![turn(0, ChatRole::User, "Plan a hike near the fixture lake")],
            4,
        ),
        chat(
            "cli-shell",
            "laptop",
            cli(),
            "Shell scripting help",
            vec![
                turn(0, ChatRole::User, "Quote variables in bash scripts?"),
                turn(
                    1,
                    ChatRole::Assistant,
                    "Always quote: \"$var\" keeps spaces.",
                ),
            ],
            5,
        ),
        chat(
            "cli-bread",
            "laptop",
            cli(),
            "Sourdough hydration",
            vec![
                turn(0, ChatRole::User, "What hydration for a sourdough loaf?"),
                turn(
                    1,
                    ChatRole::Assistant,
                    "Around 75 percent with a stiff levain.",
                ),
            ],
            6,
        ),
        chat(
            "ask-parsers",
            "default",
            ask("/fixture/ask.ahr"),
            "Agent consultation about parsers",
            vec![
                turn(0, ChatRole::User, "Which parser combinator crate fits?"),
                turn(1, ChatRole::Assistant, "nom or winnow are common choices."),
            ],
            7,
        ),
        chat(
            "ask-tokio",
            "default",
            ask("/fixture/tokio.ahr"),
            "Consultation on tokio lifetimes",
            vec![turn(
                0,
                ChatRole::User,
                "Is tokio::select! cancellation safe with borrowed lifetimes?",
            )],
            8,
        ),
    ]
}

fn coding_session() -> CodingSessionIndexInput {
    CodingSessionIndexInput {
        session_id: "coding-lifetimes".to_string(),
        task_id: Some("task-fixture-1".to_string()),
        agent_name: "claude-code".to_string(),
        model: Some("fixture-coder".to_string()),
        title: "Fix the flaky lifetimes test".to_string(),
        working_dir: Some("/fixture/repo".to_string()),
        ahr_path: Some("/fixture/coding.ahr".to_string()),
        created_at: "2026-10-14T08:00:00Z".to_string(),
        updated_at: "2026-10-14T11:00:00Z".to_string(),
        turns: vec![
            turn(
                0,
                ChatRole::User,
                "Fix the flaky lifetimes test in borrowck",
            ),
            turn(1, ChatRole::Tool, "cargo test -p fixture -- lifetimes"),
        ],
    }
}

/// What a listed session must agree on: everything but the stored sizes of
/// the encrypted payload, which depend on the store's sealing (SQLite) or
/// its absence (PostgreSQL).
fn session_view(session: &DecryptedChatSession) -> String {
    format!(
        "{} {} {} {:?} {:?} {} {} {} {} {:?} {:?} {:?} {:?}",
        session.session_id,
        session.provider,
        session.profile_name,
        session.provider_conversation_id,
        session.origin,
        session.turn_count,
        session.uncompressed_bytes,
        session.created_at,
        session.updated_at,
        session.summary,
        session.payload,
        session.account_key,
        session.account_label,
    )
}

fn chat_hits(hits: &[ChatSearchHit]) -> Vec<Hit> {
    hits.iter()
        .map(|hit| Hit {
            title: format!("{} {}", hit.session_id, hit.title),
            matched_message: Some(format!(
                "{:?} {} {} {:?} {:?}",
                hit.matched_turn_index,
                hit.provider,
                hit.profile_name,
                hit.provider_conversation_id,
                hit.origin
            )),
            snippet: format!("{} @ {}", hit.snippet, hit.updated_at),
            score: hit.bm25_score,
        })
        .collect()
}

/// The chat-session seam gives the same answers on both backends: the
/// records, the listings under each filter and every shorter page of them,
/// the ranked searches, the structured listing and search, the facets and
/// the counts. Returns the largest score difference seen.
async fn chat_session_seam_conforms(db: &Database) -> f64 {
    let dir = tempfile::tempdir().expect("tempdir");
    let state =
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("the sync state's daemon.sqlite");
    let sync = EncryptedChatHistoryStore::open_with_master_key(
        state.pool().clone(),
        SymmetricKey::from_bytes([0x4E; 32]),
    )
    .await
    .expect("the sync state");
    let sqlite = Fts5HistoryStore::open(
        &dir.path().join("history.sqlite"),
        SymmetricKey::from_bytes([0x4F; 32]),
    )
    .await
    .expect("history.sqlite")
    .with_sync_state(sync)
    .await
    .expect("attach the sync state");
    let postgres = PgContentStore::new(db.clone(), HistoryScope::single_user())
        .expect("the PostgreSQL content store");
    let both: [(&str, &dyn ChatSessionStore); 2] = [("sqlite", &sqlite), ("postgres", &postgres)];

    // Writes: the same id from every write, and a rewrite replaces.
    let mut ids = Vec::new();
    for req in chats() {
        let mut stored = Vec::new();
        for (name, store) in both {
            stored.push(
                store
                    .upsert_session(&req)
                    .await
                    .unwrap_or_else(|error| panic!("{name}: upsert {}: {error}", req.session_id)),
            );
        }
        assert_eq!(
            stored[0], stored[1],
            "both stores keep {} under the same id",
            req.session_id
        );
        ids.push(stored.remove(0));
    }
    let mut rewritten = chats().remove(1);
    rewritten.payload.title = "Weekend hiking plan, revised".to_string();
    rewritten.payload.turns.push(turn(
        1,
        ChatRole::Assistant,
        "Take the ridge trail to the lake.",
    ));
    rewritten.updated_at = "2026-10-20T09:30:00.250+00:00".to_string();
    for (name, store) in both {
        store
            .upsert_session(&rewritten)
            .await
            .unwrap_or_else(|error| panic!("{name}: rewrite: {error}"));
        store
            .index_coding_session(&coding_session())
            .await
            .unwrap_or_else(|error| panic!("{name}: index the coding session: {error}"));
    }
    ids.push(coding_session().session_id);

    for id in ids.iter().map(String::as_str).chain(["unknown-session", ""]) {
        let mut views = Vec::new();
        for (name, store) in both {
            views.push(
                store
                    .get_session(id)
                    .await
                    .unwrap_or_else(|error| panic!("{name}: get {id}: {error}"))
                    .as_ref()
                    .map(session_view),
            );
        }
        assert_eq!(views[0], views[1], "get_session({id:?})");
    }

    // Listings and their pages.
    let kinds = [
        SessionKindFilter::All,
        SessionKindFilter::Chat,
        SessionKindFilter::Coding,
    ];
    let origins = [
        ChatOriginFilter::All,
        ChatOriginFilter::HumanOnly,
        ChatOriginFilter::AgentAskOnly,
    ];
    for kind in kinds {
        for origin in origins {
            for (provider, profile) in [
                (None, None),
                (Some("local"), None),
                (Some("claude-code"), None),
                (None, Some("laptop")),
                (Some("none"), None),
            ] {
                let mut full = Vec::new();
                for (name, store) in both {
                    full.push(
                        store
                            .list_sessions_filtered(kind, origin, provider, profile, 50)
                            .await
                            .unwrap_or_else(|error| panic!("{name}: list: {error}"))
                            .iter()
                            .map(session_view)
                            .collect::<Vec<_>>(),
                    );
                }
                let what = format!("list {kind:?} {origin:?} {provider:?} {profile:?}");
                assert_eq!(full[0], full[1], "{what}");
                for limit in 1..full[0].len() {
                    for (name, store) in both {
                        let page: Vec<String> = store
                            .list_sessions_filtered(kind, origin, provider, profile, limit)
                            .await
                            .unwrap_or_else(|error| panic!("{name}: list: {error}"))
                            .iter()
                            .map(session_view)
                            .collect();
                        assert_eq!(page, full[0][..limit], "{name}: {what}, page of {limit}");
                    }
                }
            }
        }
    }

    // Ranked searches.
    let mut largest = 0.0_f64;
    for query in [
        "lifetimes",
        "rust borrowck",
        "life",
        "sourdough",
        "parser",
        "tokio",
        "cancellation",
        "\"references stay\"",
        "75",
        "quote",
        "xyzzy",
    ] {
        for kind in kinds {
            for origin in origins {
                for limit in [1usize, 2, 20] {
                    let search = ChatSearchQuery {
                        query: query.to_string(),
                        origin_filter: origin,
                        provider: None,
                        profile_name: None,
                        limit,
                    };
                    let mut hits = Vec::new();
                    for (name, store) in both {
                        hits.push(chat_hits(
                            &store
                                .search_unified(&search, kind)
                                .await
                                .unwrap_or_else(|error| panic!("{name}: search {query}: {error}")),
                        ));
                    }
                    largest = largest.max(assert_same_hits(
                        &format!("chat search {query:?} {kind:?} {origin:?} limit {limit}"),
                        &hits[0],
                        &hits[1],
                    ));
                }
            }
        }
    }

    // The structured listing and search (the WebUI sidebar), the facets and
    // the counts.
    let filters = [
        ChatHistoryFilter::default(),
        ChatHistoryFilter {
            kinds: vec![SessionKind::Chat],
            ..ChatHistoryFilter::default()
        },
        ChatHistoryFilter {
            kinds: vec![SessionKind::Coding],
            ..ChatHistoryFilter::default()
        },
        ChatHistoryFilter {
            profiles: vec!["laptop".to_string()],
            ..ChatHistoryFilter::default()
        },
        ChatHistoryFilter {
            origins: vec![ChatOriginKind::AgentAsk],
            ..ChatHistoryFilter::default()
        },
    ];
    for filter in &filters {
        for limit in [1usize, 3, 50] {
            let mut listed = Vec::new();
            for (name, store) in both {
                listed.push(
                    store
                        .list_sessions_structured(filter, limit)
                        .await
                        .unwrap_or_else(|error| panic!("{name}: structured list: {error}"))
                        .iter()
                        .map(session_view)
                        .collect::<Vec<_>>(),
                );
            }
            assert_eq!(
                listed[0], listed[1],
                "structured list {filter:?} limit {limit}"
            );
            for text in ["lifetimes", "plan", "xyzzy"] {
                let mut hits = Vec::new();
                for (name, store) in both {
                    let found = store
                        .search_sessions_structured(text, filter, limit)
                        .await
                        .unwrap_or_else(|error| panic!("{name}: structured search: {error}"));
                    let views: Vec<String> =
                        found.iter().map(|hit| session_view(&hit.session)).collect();
                    let ranked: Vec<ChatSearchHit> = found.into_iter().map(|hit| hit.hit).collect();
                    hits.push((chat_hits(&ranked), views));
                }
                largest = largest.max(assert_same_hits(
                    &format!("structured search {text:?} {filter:?} limit {limit}"),
                    &hits[0].0,
                    &hits[1].0,
                ));
                let mut sorted = [hits[0].1.clone(), hits[1].1.clone()];
                for views in &mut sorted {
                    views.sort();
                }
                assert_eq!(
                    sorted[0], sorted[1],
                    "structured search {text:?}: the sessions"
                );
            }
        }
    }
    let mut facets = Vec::new();
    let mut counts = Vec::new();
    for (name, store) in both {
        facets.push(format!(
            "{:?}",
            store
                .facets(&ChatModelFacetCache::default())
                .await
                .unwrap_or_else(|error| panic!("{name}: facets: {error}"))
        ));
        counts.push(format!(
            "{:?} {}",
            store
                .chat_session_counts()
                .await
                .unwrap_or_else(|error| panic!("{name}: counts: {error}")),
            store
                .coding_session_count()
                .await
                .unwrap_or_else(|error| panic!("{name}: coding count: {error}"))
        ));
    }
    assert_eq!(facets[0], facets[1], "the facets");
    assert_eq!(counts[0], counts[1], "the session counts");
    largest
}

// --- HSS6: the backfill's sync state and bundle import ----------------------
//
// `specs/Encrypted-Chat-History-Database.md`, "A single-owner hub on
// PostgreSQL serves them": on a hub opened in the single-owner PostgreSQL
// mode the content store serves bundle import and the backfill's sync state
// with the same results as the SQLite store, every statement scoped to the
// tenant and the member; any other PostgreSQL database keeps refusing them.

/// Invented provider account ids, of each provider's id shape
/// (`specs/Chat-History-Sync-State.md` §4.1.2).
const ADA: &str = "user-FixtureAdaAccount0000001";
const CY: &str = "0e0e0e0e-1111-4222-8333-944444444444";
const GEM: &str = "123456789012345678901";

/// The fixed clock of the backfill cases: every time the state machine
/// stores comes from it, so both stores hold the same values.
fn sync_clock() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 20, 12, 0, 0).single().expect("valid instant")
}

/// A chat of a backfill provider, with its account (`id:<account id>`) and,
/// when given, the label its payload names.
#[allow(clippy::too_many_arguments)]
fn keyed_chat(
    session_id: &str,
    provider: &str,
    profile: &str,
    conversation: &str,
    origin: ChatOrigin,
    account_id: &str,
    label: Option<&str>,
    title: &str,
    turns: Vec<ChatTurn>,
    day: u32,
) -> UpsertChatSessionRequest {
    let mut req = chat(session_id, profile, origin, title, turns, day);
    req.provider = provider.to_string();
    req.provider_conversation_id = Some(conversation.to_string());
    req.payload.provider_url = Some(format!("https://example.invalid/c/{conversation}"));
    if let Some(label) = label {
        req.payload
            .extra_metadata
            .insert("account_email".to_string(), label.to_string());
    }
    req.account = Some(ChatSessionAccount {
        account_key: format!("id:{account_id}"),
        label: label.map(str::to_string),
    });
    req
}

fn backfilled() -> ChatOrigin {
    ChatOrigin::Human {
        surface: ChatSurface::Backfill,
    }
}

fn capture(provider: &str, conversation: &str) -> ChatSourceCapture {
    ChatSourceCapture {
        provider: provider.to_string(),
        schema: format!("{provider}.fixture.conversation/v1"),
        captured_at: "2026-11-02T00:00:00Z".to_string(),
        body: format!("{{\"id\":\"{conversation}\"}}"),
    }
}

/// The backfill corpus, in write order: chats of three providers' accounts,
/// one with a source capture; a rewrite of a ChatGPT conversation from
/// another profile (matched by its account, so it keeps the first id); a
/// Gemini conversation in both spellings of its id; an `ah ask`
/// consultation a later backfill write must not reclassify; and a WebUI
/// chat without an account.
fn backfill_corpus() -> Vec<UpsertChatSessionRequest> {
    let ada = Some("fixture.ada@example.invalid");
    let mut gpt = keyed_chat(
        "chat-gpt-1",
        "chatgpt",
        "default",
        "c-0001",
        backfilled(),
        ADA,
        ada,
        "Rust lifetimes explained",
        vec![
            turn(0, ChatRole::User, "How do lifetimes work in Rust borrowck?"),
            turn(
                1,
                ChatRole::Assistant,
                "They describe how long references stay valid.",
            ),
        ],
        10,
    );
    gpt.source = Some(capture("chatgpt", "c-0001"));
    let mut from_another_profile = keyed_chat(
        "chat-gpt-1-profile-2",
        "chatgpt",
        "Profile 2",
        "c-0001",
        backfilled(),
        ADA,
        ada,
        "Rust lifetimes explained",
        vec![
            turn(0, ChatRole::User, "How do lifetimes work in Rust borrowck?"),
            turn(
                1,
                ChatRole::Assistant,
                "They describe how long references stay valid.",
            ),
            turn(2, ChatRole::User, "And for async closures?"),
        ],
        11,
    );
    from_another_profile.source = Some(capture("chatgpt", "c-0001"));
    let ask = keyed_chat(
        "ask-gpt",
        "chatgpt",
        "default",
        "c-0003",
        ChatOrigin::AgentAsk {
            in_agent_shell: true,
            incognito: false,
            ahr_session_id: Some("fixture-ahr-session".to_string()),
            ahr_path: Some("/fixture/ask.ahr".to_string()),
        },
        ADA,
        ada,
        "Consultation about parsers",
        vec![turn(
            0,
            ChatRole::User,
            "Which parser combinator crate fits?",
        )],
        9,
    );
    let backfill_over_ask = keyed_chat(
        "chat-gpt-3",
        "chatgpt",
        "default",
        "c-0003",
        backfilled(),
        ADA,
        ada,
        "Consultation about parsers",
        vec![
            turn(0, ChatRole::User, "Which parser combinator crate fits?"),
            turn(1, ChatRole::Assistant, "nom or winnow are common choices."),
        ],
        12,
    );
    vec![
        gpt,
        from_another_profile,
        keyed_chat(
            "chat-claude-1",
            "claude",
            "default",
            "claude-conv-1",
            backfilled(),
            CY,
            Some("fixture.cy@example.invalid"),
            "Sourdough hydration",
            vec![turn(
                0,
                ChatRole::User,
                "What hydration for a sourdough loaf?",
            )],
            13,
        ),
        keyed_chat(
            "chat-gemini-1",
            "gemini",
            "default",
            "c_gem0001",
            backfilled(),
            GEM,
            None,
            "Weekend hiking plan",
            vec![turn(0, ChatRole::User, "Plan a hike near the fixture lake")],
            14,
        ),
        keyed_chat(
            "chat-gemini-1-bare",
            "gemini",
            "default",
            "gem0001",
            backfilled(),
            GEM,
            None,
            "Weekend hiking plan",
            vec![
                turn(0, ChatRole::User, "Plan a hike near the fixture lake"),
                turn(1, ChatRole::Assistant, "Take the ridge trail."),
            ],
            15,
        ),
        ask,
        backfill_over_ask,
        chat(
            "webui-shell",
            "laptop",
            ChatOrigin::Human {
                surface: ChatSurface::Webui,
            },
            "Shell scripting help",
            vec![turn(0, ChatRole::User, "Quote variables in bash scripts?")],
            16,
        ),
    ]
}

fn envelope(id: &str, updated_at: &str) -> EnvelopeInput {
    EnvelopeInput {
        id: id.to_string(),
        title: Some(format!("Listed {id}")),
        model: Some("fixture-model".to_string()),
        created_at: Some("2026-10-01T00:00:00.000Z".to_string()),
        updated_at: Some(updated_at.to_string()),
        archived: false,
        account_context: "personal".to_string(),
        context_rank: 0,
    }
}

/// The sync state one store keeps for `scope`, table by table, every column
/// as text, sorted: the seven relations of the spec's "Sync state" but for
/// the columns a store fills from its own clock (`chat_accounts`'
/// `first_seen_at` and `email_reported_at`) or seals with its own key (the
/// listing envelope, which `ChatSyncState::sync_envelope_title` compares
/// instead).
async fn sync_state_rows(
    pool: &sqlx::AnyPool,
    postgres: bool,
    scope: &HistoryScope,
) -> BTreeMap<&'static str, Vec<String>> {
    const TABLES: [(&str, &[&str]); 7] = [
        (
            "chat_accounts",
            &["provider", "account_key", "provider_account_id", "email"],
        ),
        (
            "chat_sync_conversations",
            &[
                "provider",
                "account_key",
                "provider_conversation_id",
                "remote_created_at",
                "remote_updated_at",
                "remote_archived",
                "first_listed_at",
                "last_listed_at",
                "body_state",
                "fetched_remote_updated_at",
                "fetched_at",
                "fetched_turn_count",
                "session_id",
                "attempts",
                "last_error_status",
                "last_error_kind",
                "next_attempt_at",
                "gone_at",
            ],
        ),
        (
            "chat_sync_listings",
            &[
                "provider",
                "account_key",
                "provider_conversation_id",
                "profile_name",
                "account_context",
                "context_rank",
                "last_listed_at",
            ],
        ),
        (
            "chat_sync_accounts",
            &[
                "provider",
                "account_key",
                "account_context",
                "watermark",
                "archived_watermark",
                "last_listing_started_at",
                "last_listing_completed_at",
                "last_complete_listing_count",
                "listing_trusted",
            ],
        ),
        (
            "chat_sync_account_throttle",
            &[
                "provider",
                "account_key",
                "throttled_until",
                "last_outcome",
                "deferred_count",
                "updated_at",
            ],
        ),
        (
            "chat_backfill_cursors",
            &[
                "provider",
                "profile_name",
                "throttled_until",
                "last_outcome",
                "deferred_count",
                "last_outcome_at",
                "last_reason",
                "last_error_detail",
                "last_success_at",
                "last_account_key",
            ],
        ),
        ("chat_session_aliases", &["old_session_id", "session_id"]),
    ];
    let (org, owner) = if postgres { ("$1", "$2") } else { ("?", "?") };
    let mut out = BTreeMap::new();
    for (table, columns) in TABLES {
        let select = columns
            .iter()
            .enumerate()
            .map(|(n, column)| format!("CAST({column} AS TEXT) AS c{n}"))
            .collect::<Vec<_>>()
            .join(", ");
        let rows = sqlx::query(&format!(
            "SELECT {select} FROM {table} WHERE org_id = {org} AND owner_user_id = {owner}"
        ))
        .bind(scope.org_id())
        .bind(scope.owner_user_id())
        .fetch_all(pool)
        .await
        .unwrap_or_else(|error| panic!("read {table}: {error}"));
        let mut lines: Vec<String> = rows
            .iter()
            .map(|row| {
                (0..columns.len())
                    .map(|n| {
                        row.try_get::<Option<String>, _>(n)
                            .expect("a text column")
                            .unwrap_or_else(|| "NULL".to_string())
                    })
                    .collect::<Vec<_>>()
                    .join("|")
            })
            .collect();
        lines.sort();
        out.insert(table, lines);
    }
    out
}

/// An account row but for the times a store takes from its own clock when
/// it creates the row (`first_seen_at`, `email_reported_at`).
fn account_view(account: &ChatAccountRow) -> String {
    format!(
        "{} {} {:?} {:?} archived {}",
        account.provider,
        account.account_key,
        account.provider_account_id,
        account.email,
        account.archived_at.is_some()
    )
}

/// One store of each backend under test, with what reads their sync state.
struct SyncPair {
    _dir: tempfile::TempDir,
    _state: Database,
    sqlite: Fts5HistoryStore,
    sqlite_state: sqlx::AnyPool,
    postgres: PgContentStore,
    postgres_pool: sqlx::AnyPool,
}

impl SyncPair {
    /// A fresh SQLite store with its sync state, and the PostgreSQL store of
    /// `scope` on `db`.
    async fn open(db: &Database, scope: HistoryScope) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let state =
            Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
                .await
                .expect("the sync state's daemon.sqlite");
        let sync = EncryptedChatHistoryStore::open_with_master_key(
            state.pool().clone(),
            SymmetricKey::from_bytes([0x51; 32]),
        )
        .await
        .expect("the sync state");
        let sqlite = Fts5HistoryStore::open(
            &dir.path().join("history.sqlite"),
            SymmetricKey::from_bytes([0x52; 32]),
        )
        .await
        .expect("history.sqlite")
        .with_sync_state(sync)
        .await
        .expect("attach the sync state");
        Self {
            sqlite_state: state.pool().clone(),
            _state: state,
            sqlite,
            postgres: PgContentStore::new(db.clone(), scope).expect("the PostgreSQL store"),
            postgres_pool: db.pool().clone(),
            _dir: dir,
        }
    }

    fn both(&self) -> [(&'static str, &dyn ChatSessionStore); 2] {
        [("sqlite", &self.sqlite), ("postgres", &self.postgres)]
    }

    /// The sync state of each store, which must be the same.
    async fn assert_same_state(&self, what: &str) -> BTreeMap<&'static str, Vec<String>> {
        let left = sync_state_rows(
            &self.sqlite_state,
            false,
            ChatSessionStore::scope(&self.sqlite),
        )
        .await;
        let right = sync_state_rows(
            &self.postgres_pool,
            true,
            ChatSessionStore::scope(&self.postgres),
        )
        .await;
        assert_eq!(left, right, "{what}: the sync state");
        left
    }

    /// Every read of the sync state and of `ids` answers the same.
    async fn assert_same_reads(&self, what: &str, ids: &[&str]) {
        let mut views = Vec::new();
        for (name, store) in self.both() {
            let state = store
                .sync_state()
                .unwrap_or_else(|error| panic!("{name}: {what}: sync state: {error}"));
            let mut view = Vec::new();
            for id in ids.iter().copied().chain(["c-0001", "unknown-session", ""]) {
                let session = store
                    .get_session(id)
                    .await
                    .unwrap_or_else(|error| panic!("{name}: get {id}: {error}"));
                view.push(format!(
                    "{id}: {:?} source {:?}",
                    session.as_ref().map(session_view),
                    store
                        .get_session_source(id)
                        .await
                        .unwrap_or_else(|error| panic!("{name}: source {id}: {error}"))
                ));
            }
            view.push(format!(
                "listed {:?}",
                store
                    .list_sessions_filtered(
                        SessionKindFilter::All,
                        ChatOriginFilter::All,
                        None,
                        None,
                        100,
                    )
                    .await
                    .unwrap_or_else(|error| panic!("{name}: list: {error}"))
                    .iter()
                    .map(session_view)
                    .collect::<Vec<_>>()
            ));
            view.push(format!(
                "status {:?}",
                state.sync_status().await.expect("status")
            ));
            view.push(format!(
                "accounts {:?} {:?}",
                state.list_sync_account_states().await.expect("account states"),
                state
                    .list_chat_accounts()
                    .await
                    .expect("accounts")
                    .iter()
                    .map(account_view)
                    .collect::<Vec<_>>()
            ));
            view.push(format!(
                "summaries {:?}",
                state.account_sync_summaries().await.expect("summaries")
            ));
            view.push(format!(
                "throttles {:?} {:?} {:?}",
                state.list_account_throttles().await.expect("throttles"),
                state.list_backfill_profile_statuses().await.expect("profiles"),
                state.list_backfill_cursors().await.expect("cursors")
            ));
            for (provider, key) in [
                ("chatgpt", format!("id:{ADA}")),
                ("claude", format!("id:{CY}")),
                ("gemini", format!("id:{GEM}")),
            ] {
                view.push(format!(
                    "{provider} queue {:?} account {:?} throttle {:?} last key {:?} sweep {:?} \
                     cursor {:?} context {:?}",
                    state
                        .sync_fetch_queue(
                            provider,
                            &key,
                            "default",
                            &SyncQueueOptions {
                                force: false,
                                retry_unreadable: false,
                                unversioned_refresh: Duration::days(7),
                                now: sync_clock(),
                            },
                        )
                        .await
                        .expect("queue"),
                    state
                        .get_chat_account(provider, &key)
                        .await
                        .expect("account")
                        .as_ref()
                        .map(account_view),
                    state.get_account_throttle(provider, &key).await.expect("throttle"),
                    state.backfill_last_account_key(provider, "default").await.expect("key"),
                    state.get_backfill_sweep_state(provider, "default").await.expect("sweep"),
                    state.get_backfill_cursor(provider, "default").await.expect("cursor"),
                    state
                        .get_sync_account_state(provider, &key, "personal")
                        .await
                        .expect("context"),
                ));
                for conversation in ["c-0001", "c-0002", "claude-conv-1", "gem0001"] {
                    view.push(format!(
                        "{provider} {conversation} envelope {:?}",
                        state
                            .sync_envelope_title(provider, &key, conversation)
                            .await
                            .expect("envelope title")
                    ));
                }
            }
            views.push(view);
        }
        let right = views.pop().expect("two views");
        let left = views.pop().expect("two views");
        for (l, r) in left.iter().zip(&right) {
            assert_eq!(l, r, "{what}");
        }
        assert_eq!(left.len(), right.len(), "{what}");
    }
}

/// A vault identity for the bundle cases: real X25519 and Ed25519 keypairs.
struct Identity {
    x25519: ah_vault_crypto::wrap::RecipientKeypair,
    ed25519: ah_vault_crypto::sign::ProvenanceSigner,
}

impl Identity {
    fn new() -> Self {
        Self {
            x25519: ah_vault_crypto::wrap::RecipientKeypair::generate(),
            ed25519: ah_vault_crypto::sign::ProvenanceSigner::generate(),
        }
    }

    fn header(&self) -> BundleHeader {
        BundleHeader {
            source_device: "device-fixture".to_string(),
            recipient_device: "device-fixture-b".to_string(),
            recipient_x25519_public: self.x25519.public().to_bytes(),
            signer_ed25519_public: self.ed25519.verifying_key().to_bytes(),
            created_at_ms: 1_790_000_000_000,
            session_count: 0,
        }
    }

    /// The bundle `store` exports under `filter`, and its entries.
    async fn export(
        &self,
        store: &dyn ChatSessionStore,
        filter: &BundleExportFilter,
    ) -> (Vec<u8>, Vec<BundleEntry>) {
        let bundle = export_bundle_from(store, filter, self.header(), |digest| {
            Ok(self.ed25519.sign_chat_history_bundle(digest))
        })
        .await
        .expect("export");
        let entries = self.open(&bundle.bytes, |verified| {
            (0..verified.len()).map(|i| verified.entry(i).expect("entry")).collect()
        });
        (bundle.bytes, entries)
    }

    fn open<T>(&self, bytes: &[u8], read: impl FnOnce(&VerifiedBundle<'_>) -> T) -> T {
        let trust = BundleTrust {
            x25519_public: self.x25519.public().to_bytes(),
            ed25519_public: self.ed25519.verifying_key().to_bytes(),
        };
        let verified = ParsedBundle::parse(bytes)
            .expect("parse")
            .verify(&trust, |wrapped| {
                ah_vault_crypto::wrap::unwrap_with_recipient(&self.x25519, wrapped)
                    .map_err(|e| e.to_string())
            })
            .expect("verify");
        read(&verified)
    }
}

/// Import `bytes` into both stores of `pair` (a dry run, then for real,
/// then again), and require the same report from each; the real import
/// must write `written` sessions (inserted, updated), and the last import
/// nothing.
async fn import_alike(
    pair: &SyncPair,
    identity: &Identity,
    bytes: &[u8],
    what: &str,
    written: (usize, usize),
) {
    let mut last = None;
    for (step, dry_run) in [("dry run", true), ("import", false), ("re-import", false)] {
        let mut reports = Vec::new();
        for (name, store) in pair.both() {
            let report = identity
                .open_async(bytes, store, dry_run)
                .await
                .unwrap_or_else(|error| panic!("{name}: {what}: {step}: {error}"));
            reports.push(report);
        }
        assert_eq!(reports[0], reports[1], "{what}: {step}: the import reports");
        if step == "import" {
            assert_eq!(
                (reports[0].inserted, reports[0].updated),
                written,
                "{what}: the sessions the import writes: {:?}",
                reports[0]
            );
        }
        last = Some(reports.remove(0));
    }
    let last = last.expect("three imports");
    assert_eq!(
        (last.inserted, last.updated),
        (0, 0),
        "{what}: a second import of the same bundle writes nothing: {last:?}"
    );
}

impl Identity {
    async fn open_async(
        &self,
        bytes: &[u8],
        store: &dyn ChatSessionStore,
        dry_run: bool,
    ) -> Result<ImportReport, BundleError> {
        let trust = BundleTrust {
            x25519_public: self.x25519.public().to_bytes(),
            ed25519_public: self.ed25519.verifying_key().to_bytes(),
        };
        let parsed = ParsedBundle::parse(bytes).expect("parse");
        let verified = parsed
            .verify(&trust, |wrapped| {
                ah_vault_crypto::wrap::unwrap_with_recipient(&self.x25519, wrapped)
                    .map_err(|e| e.to_string())
            })
            .expect("verify");
        import_bundle_into(store, &verified, dry_run).await
    }
}

/// The bundle filters the export cases compare.
fn bundle_filters() -> Vec<BundleExportFilter> {
    vec![
        BundleExportFilter::default(),
        BundleExportFilter {
            providers: Some(vec!["chatgpt".to_string()]),
            ..BundleExportFilter::default()
        },
        BundleExportFilter {
            profile: Some("fixture.ada.renamed@example.invalid".to_string()),
            ..BundleExportFilter::default()
        },
        BundleExportFilter {
            profile: Some("laptop".to_string()),
            ..BundleExportFilter::default()
        },
        BundleExportFilter {
            since: Some(Utc.with_ymd_and_hms(2026, 10, 13, 0, 0, 0).single().expect("instant")),
            ..BundleExportFilter::default()
        },
    ]
}

/// HSS6: a single-owner hub's PostgreSQL content store runs the backfill's
/// sync state machine and bundle import as the SQLite store does. Both
/// stores receive the same writes, listing pages, reads and sync-state
/// records; their answers, their sessions and their sync state, row for row,
/// must agree. A bundle exported from SQLite imports into both with the same
/// decisions (and again, changing nothing), into populated stores and into
/// empty ones of another tenant; `bundle_session_ids` agrees under every
/// filter.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backfill_sync_state_and_bundle_import_conform_on_both_backends() {
    sqlx::any::install_default_drivers();
    let database = OwnedDatabase::create().await;
    let db = Database::open_single_owner_postgres(&database.url, &PoolConfig::default())
        .await
        .expect("open the hub's PostgreSQL database in single-owner mode");
    let pair = SyncPair::open(&db, HistoryScope::single_user()).await;

    // Writes: every keyed write resolves to the same session, account row
    // and sync row.
    for req in backfill_corpus() {
        let mut stored = Vec::new();
        for (name, store) in pair.both() {
            stored.push(
                store
                    .upsert_session(&req)
                    .await
                    .unwrap_or_else(|error| panic!("{name}: upsert {}: {error}", req.session_id)),
            );
        }
        assert_eq!(stored[0], stored[1], "{}: the stored id", req.session_id);
    }
    let ids = [
        "chat-gpt-1",
        "chat-claude-1",
        "chat-gemini-1",
        "ask-gpt",
        "webui-shell",
    ];
    pair.assert_same_state("after the writes").await;
    pair.assert_same_reads("after the writes", &ids).await;

    // A listing page whose sighting relabels the account, over a seeded
    // conversation, a new one and a seeded consultation; then a page of
    // another account with a newer listed time.
    let ada = format!("id:{ADA}");
    let cy = format!("id:{CY}");
    let items = [
        envelope("c-0001", "2026-10-11T09:30:00.250Z"),
        envelope("c-0002", "2026-11-02T00:00:00.000Z"),
        envelope("c-0003", "2026-11-03T00:00:00.000Z"),
        envelope("c-0002", "2026-11-02T00:00:00.000Z"),
    ];
    let claude_items = [envelope("claude-conv-1", "2026-11-04T00:00:00.000Z")];
    let pages = [
        EnvelopePage {
            provider: "chatgpt",
            account_key: &ada,
            profile_name: "default",
            sighting: Some(AccountSighting {
                provider_account_id: ADA,
                email: Some("fixture.ada.renamed@example.invalid"),
            }),
            items: &items,
            listed_at: sync_clock(),
        },
        EnvelopePage {
            provider: "claude",
            account_key: &cy,
            profile_name: "default",
            sighting: None,
            items: &claude_items,
            listed_at: sync_clock(),
        },
    ];
    for page in &pages {
        let mut comparisons = Vec::new();
        for (name, store) in pair.both() {
            comparisons.push(
                store
                    .apply_envelope_page(page)
                    .await
                    .unwrap_or_else(|error| panic!("{name}: page of {}: {error}", page.provider)),
            );
        }
        assert_eq!(
            comparisons[0], comparisons[1],
            "the page of {}",
            page.provider
        );
    }
    pair.assert_same_state("after the listing pages").await;
    pair.assert_same_reads("after the listing pages", &ids).await;

    // Reads: a new conversation written, the same content again (an
    // unversioned refresh: unchanged), a page-scraped copy over the
    // captured session (kept, and counted as a failed attempt), and a read
    // over the consultation (it keeps its origin).
    let mut read_req = keyed_chat(
        "chat-gpt-2",
        "chatgpt",
        "default",
        "c-0002",
        backfilled(),
        ADA,
        None,
        "Listed c-0002",
        vec![turn(0, ChatRole::User, "a freshly read conversation body")],
        20,
    );
    read_req.source = Some(capture("chatgpt", "c-0002"));
    let mut scraped = read_req.clone();
    scraped.source = None;
    let consultation = keyed_chat(
        "chat-gpt-3",
        "chatgpt",
        "default",
        "c-0003",
        backfilled(),
        ADA,
        None,
        "Consultation about parsers",
        vec![
            turn(0, ChatRole::User, "Which parser combinator crate fits?"),
            turn(1, ChatRole::Assistant, "winnow, these days."),
        ],
        21,
    );
    let read = |conversation: &str, pre: Option<&str>, page_only: bool| SyncReadWrite {
        provider: "chatgpt".to_string(),
        account_key: ada.clone(),
        conversation_id: conversation.to_string(),
        pre_read_remote_updated_at: pre.map(str::to_string),
        read_at: sync_clock(),
        page_only: page_only.then_some(SyncReadFailure {
            status: 0,
            kind: SyncFailureKind::PageOnly,
        }),
    };
    for (req, read) in [
        (
            &read_req,
            read("c-0002", Some("2026-11-02T00:00:00.000Z"), false),
        ),
        (&read_req, read("c-0002", None, false)),
        (&scraped, read("c-0002", None, true)),
        (
            &consultation,
            read("c-0003", Some("2026-11-03T00:00:00.000Z"), false),
        ),
    ] {
        let mut stored = Vec::new();
        for (name, store) in pair.both() {
            stored.push(
                store
                    .store_sync_read(req, &read)
                    .await
                    .unwrap_or_else(|error| panic!("{name}: read {}: {error}", req.session_id)),
            );
        }
        assert_eq!(stored[0], stored[1], "the read of {}", req.session_id);
        pair.assert_same_state(&format!("after the read of {}", req.session_id)).await;
    }

    // The rest of the sync state machine through `sync_state()`: a listing
    // started, an order violation, watermarks, an empty read, failures (one
    // retryable, one final), a complete listing that marks a conversation
    // gone, and the throttle and sweep records.
    let now = sync_clock();
    let mut gone_outcomes = Vec::new();
    for (name, store) in pair.both() {
        let state = store.sync_state().unwrap_or_else(|error| panic!("{name}: {error}"));
        let fail = |status: u16, kind: SyncFailureKind| SyncReadFailure { status, kind };
        state
            .record_sync_listing_started("chatgpt", &ada, "personal", now)
            .await
            .expect("listing started");
        state
            .record_sync_listing_untrusted("claude", &cy, "personal")
            .await
            .expect("untrusted");
        state
            .record_sync_watermark(
                "chatgpt",
                &ada,
                "personal",
                false,
                "2026-11-03T00:00:00.000Z",
            )
            .await
            .expect("watermark");
        state
            .record_sync_watermark(
                "chatgpt",
                &ada,
                "personal",
                true,
                "2026-10-01T00:00:00.000Z",
            )
            .await
            .expect("archived watermark");
        state
            .record_sync_empty(
                "claude",
                &cy,
                "claude-conv-1",
                Some("2026-11-04T00:00:00.000Z"),
                now,
            )
            .await
            .expect("empty read");
        state
            .record_sync_failure(
                "chatgpt",
                &ada,
                "c-0001",
                &fail(503, SyncFailureKind::Server),
                now,
            )
            .await
            .expect("retryable failure");
        state
            .record_sync_failure(
                "chatgpt",
                &ada,
                "c-0003",
                &fail(404, SyncFailureKind::NotFound),
                now,
            )
            .await
            .expect("final failure");
        let gone = state
            .record_complete_listing(&CompleteListing {
                provider: "chatgpt",
                account_key: &ada,
                account_context: "personal",
                started_at: now + Duration::seconds(1),
                completed_at: now + Duration::seconds(2),
                count: 3,
                order_held: true,
                may_mark_gone: true,
            })
            .await
            .expect("complete listing");
        gone_outcomes.push(gone);
        state
            .record_account_throttle(
                "chatgpt",
                &ada,
                &BackfillSweepState {
                    throttled_until: Some("2026-11-20T13:00:00Z".to_string()),
                    last_outcome: Some("throttled".to_string()),
                    deferred_count: 4,
                },
                now,
            )
            .await
            .expect("account throttle");
        state
            .record_backfill_sweep_outcome(
                "chatgpt",
                "default",
                &BackfillSweepState {
                    throttled_until: None,
                    last_outcome: Some("partial".to_string()),
                    deferred_count: 2,
                },
            )
            .await
            .expect("sweep outcome");
        state
            .record_backfill_sweep_report(
                "chatgpt",
                "default",
                &BackfillOutcomeRecord {
                    outcome_at: now,
                    reason: Some(SweepReason::Incomplete),
                    timeout_secs: None,
                    error: Some("fixture: the listing stopped early\nsecond line".to_string()),
                    account_key: Some(ada.clone()),
                },
            )
            .await
            .expect("sweep report");
    }
    assert_eq!(
        gone_outcomes[0], gone_outcomes[1],
        "what the complete listing marked gone"
    );
    pair.assert_same_state("after the sync-state records").await;
    let mut read_ids = ids.to_vec();
    read_ids.push("chat-gpt-2");
    pair.assert_same_reads("after the sync-state records", &read_ids).await;

    // Bundles: the sessions export selects agree under every filter, and
    // so do the entries of the bundle each store writes.
    for filter in bundle_filters() {
        let mut selected = Vec::new();
        for (name, store) in pair.both() {
            selected.push(
                store
                    .bundle_session_ids(&filter)
                    .await
                    .unwrap_or_else(|error| panic!("{name}: bundle ids {filter:?}: {error}")),
            );
        }
        assert_eq!(selected[0], selected[1], "bundle_session_ids({filter:?})");
    }
    let identity = Identity::new();
    let (bytes, entries) = identity.export(&pair.sqlite, &BundleExportFilter::default()).await;
    let (_, postgres_entries) =
        identity.export(&pair.postgres, &BundleExportFilter::default()).await;
    assert!(
        entries.len() >= 5,
        "the bundle carries the chats: {}",
        entries.len()
    );
    assert_eq!(
        entries, postgres_entries,
        "both stores export the same entries"
    );

    // Imported into the stores it came from: unchanged, and idempotent.
    import_alike(&pair, &identity, &bytes, "into the source stores", (0, 0)).await;
    pair.assert_same_state("after importing into the source stores").await;

    // A bundle with one entry changed (newer, with new content) updates it
    // alike.
    let mut changed = entries.clone();
    let entry = changed.iter_mut().find(|e| e.session_id == "chat-claude-1").expect("claude");
    entry.updated_at = "2026-11-21T00:00:00Z".to_string();
    entry.payload.turns.push(turn(1, ChatRole::Assistant, "Around 75 percent."));
    let mut builder = BundleBuilder::new(&BundleHeader {
        session_count: u32::try_from(changed.len()).expect("small"),
        ..identity.header()
    })
    .expect("builder");
    for entry in &changed {
        builder.push(entry).expect("push");
    }
    let changed_bytes = builder
        .finish(|digest| Ok(identity.ed25519.sign_chat_history_bundle(digest)))
        .expect("finish");
    import_alike(&pair, &identity, &changed_bytes, "a changed bundle", (0, 1)).await;
    pair.assert_same_state("after importing a changed bundle").await;
    pair.assert_same_reads("after importing a changed bundle", &read_ids).await;
    let source_state = pair.assert_same_state("before the other tenant's import").await;

    // Scoping: the content store of another organization (with another
    // member, and with the same member id, so the tenant alone must
    // separate them), and of another member of the same one, on the same
    // database, sees nothing of the first member's history or sync state.
    for scope in [
        HistoryScope::new("11111111-1111-4111-8111-111111111111", "fixture-member-b")
            .expect("a scope"),
        HistoryScope::new(
            "22222222-2222-4222-8222-222222222222",
            ChatSessionStore::scope(&pair.postgres).owner_user_id(),
        )
        .expect("a scope"),
        HistoryScope::new(HistoryScope::single_user().org_id(), "fixture-member-c")
            .expect("a scope"),
    ] {
        let other = SyncPair::open(&db, scope.clone()).await;
        let what = format!("{}/{}", scope.org_id(), scope.owner_user_id());
        let store: &dyn ChatSessionStore = &other.postgres;
        assert_eq!(
            store.bundle_session_ids(&BundleExportFilter::default()).await.expect("ids"),
            Vec::<String>::new(),
            "{what}: no session of the first member is selected"
        );
        for id in ids {
            assert!(
                store.get_session(id).await.expect("get").is_none(),
                "{what}: {id}"
            );
        }
        let state = store.sync_state().expect("sync state");
        assert!(
            state.sync_status().await.expect("status").is_empty(),
            "{what}"
        );
        assert!(
            state.list_chat_accounts().await.expect("accounts").is_empty(),
            "{what}"
        );
        assert!(
            state.list_backfill_cursors().await.expect("cursors").is_empty(),
            "{what}"
        );
        for entry in &entries {
            assert_eq!(
                store.import_target(entry).await.expect("target"),
                ImportTarget::Missing,
                "{what}: {} has no target",
                entry.session_id
            );
        }
        // Imported into empty stores of the other scope: inserted alike,
        // then unchanged.
        import_alike(
            &other,
            &identity,
            &bytes,
            &format!("into {what}"),
            (entries.len(), 0),
        )
        .await;
        other.assert_same_state(&format!("{what}: after the import")).await;
        other.assert_same_reads(&format!("{what}: after the import"), &ids).await;
    }
    assert_eq!(
        pair.assert_same_state("after the other tenants' imports").await,
        source_state,
        "another scope's import changed nothing of the first member's sync state"
    );

    pair.postgres_pool.close().await;
    db.pool().close().await;
    database.drop().await;
}

/// HSS6's negative control: a PostgreSQL content store that is not a
/// single-owner hub's (a multi-tenant server's database, opened without the
/// single-owner mode) keeps refusing bundle import and the backfill's sync
/// state with `InvalidArgument`, before any statement runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_multi_tenant_postgres_store_still_refuses_import_and_sync_state() {
    sqlx::any::install_default_drivers();
    let database = OwnedDatabase::create().await;
    let db = Database::open(&database.url, &PoolConfig::default())
        .await
        .expect("open the PostgreSQL database as a multi-tenant server does");
    assert!(!db.is_single_owner_postgres());
    let store = PgContentStore::new(
        db.clone(),
        HistoryScope::new("11111111-1111-4111-8111-111111111111", "fixture-member-b")
            .expect("a scope"),
    )
    .expect("the PostgreSQL store");
    let store: &dyn ChatSessionStore = &store;
    let refused = |what: &str, error: &ChatHistoryError| {
        assert!(
            matches!(error, ChatHistoryError::InvalidArgument(_)),
            "{what}: {error:?}"
        );
    };
    let ada = format!("id:{ADA}");
    let items = [envelope("c-0001", "2026-11-01T00:00:00.000Z")];
    let page = EnvelopePage {
        provider: "chatgpt",
        account_key: &ada,
        profile_name: "default",
        sighting: None,
        items: &items,
        listed_at: sync_clock(),
    };
    let req = backfill_corpus().remove(0);
    let read = SyncReadWrite {
        provider: "chatgpt".to_string(),
        account_key: ada.clone(),
        conversation_id: "c-0001".to_string(),
        pre_read_remote_updated_at: None,
        read_at: sync_clock(),
        page_only: None,
    };
    let entry = BundleEntry {
        session_id: req.session_id.clone(),
        provider: req.provider.clone(),
        profile_name: req.profile_name.clone(),
        provider_conversation_id: req.provider_conversation_id.clone(),
        origin: req.origin.clone(),
        cipher: req.cipher,
        created_at: req.created_at.clone(),
        updated_at: req.updated_at.clone(),
        payload: req.payload.clone(),
        source: req.source.clone(),
        account_key: Some(ada.clone()),
        account_email: None,
        account_archived: false,
    };
    match store.sync_state() {
        Err(error) => refused("sync_state", &error),
        Ok(_) => panic!("sync_state was served"),
    }
    refused(
        "apply_envelope_page",
        &store.apply_envelope_page(&page).await.expect_err("refused"),
    );
    refused(
        "store_sync_read",
        &store.store_sync_read(&req, &read).await.expect_err("refused"),
    );
    refused(
        "import_target",
        &store.import_target(&entry).await.expect_err("refused"),
    );
    refused(
        "upsert_imported_session",
        &store.upsert_imported_session(&req).await.expect_err("refused"),
    );
    match store.bundle_session_ids(&BundleExportFilter::default()).await {
        Err(BundleError::Store(error)) => refused("bundle_session_ids", &error),
        other => panic!("bundle_session_ids: {other:?}"),
    }
    db.pool().close().await;
    database.drop().await;
}
