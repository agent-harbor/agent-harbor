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
    ChatAeadCipher, ChatConversationPayload, ChatHistoryFilter, ChatModelFacetCache, ChatOrigin,
    ChatOriginFilter, ChatOriginKind, ChatRole, ChatSearchHit, ChatSearchQuery, ChatSurface,
    ChatTurn, CodingSessionIndexInput, DecryptedChatSession, EncryptedChatHistoryStore,
    HistoryScope, SessionKind, SessionKindFilter, UpsertChatSessionRequest,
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
use sqlx::{ConnectOptions as _, Connection as _};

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
/// and its sync state are SQLite's alone, see `PgContentStore`).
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
