// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! FSA12 after SDS3 (`milestones/2026-10-21-Fleet-Session-Archive.milestones.org`,
//! verification `chat_history_tenant_scope_pg`): the history's PostgreSQL
//! content store is tenant-scoped and member-scoped on hosted PostgreSQL, and
//! its `tsquery` search finds what SDS3's FTS5 search finds.
//!
//! The design is `specs/Encrypted-Chat-History-Database.md`, Planned Changes
//! "Tenant-scoped history (FSA12)" ("Visibility", "Routes", "The PostgreSQL
//! content store"), and `specs/Hosted-Tenant-Isolation.md`, "Planned:
//! tenant-scoped history (FSA12)": `conversations` and `history_sync_cursors`
//! lead every key with `org_id` and `owner_user_id`, carry the forced tenant
//! floor and the RESTRICTIVE owner policy for the request role (on
//! `conversations` it also admits the tenant's coding sessions, owned by
//! `''`), and a CHECK keeps a member's row from becoming tenant-wide.
//!
//! One database is prepared by the production one-shot migrator
//! (`ah_migrate::run_migration`, `full-current`), and every statement under
//! test runs through the real request login, in transactions signed by the
//! production adapter (`ah_rest_server::dependencies::platform_tenant_transaction_context`).
//! Three members take part: two of organization A and one of organization B.
//! Proved, for the content store (`PgContentStore`) whose two seams serve
//! every route of `/api/v1/history/*` and `/api/v1/chat-history/*`:
//!
//! - the catalog posture of both relations: forced row-level security,
//!   exactly the tenant floor, the gated maintenance read and the
//!   RESTRICTIVE owner policy scoped to the request role, and the request
//!   role's four table privileges;
//! - each member's sources, listing, search, transcript and thread, and its
//!   chat-session reads (listing, record, structured listing and search,
//!   facets), hold its own chats and conversations and its tenant's coding
//!   sessions only, though every member wrote a chat under the same id;
//!   another tenant's ids and another member's answer as missing ones;
//! - a coding session is the tenant's, and its session-index entry is the
//!   same row (`PgSessionIndex`): written in the tenant's transaction, it is
//!   searched and excerpted for its tenant only, an append adds only the
//!   events it does not hold, a delete removes it from the history too, and
//!   the sealed index (`chat_sessions`, `chat_blind_index`,
//!   `chat_history_meta`) no longer exists on PostgreSQL; the team filter
//!   hides a coding session the reader's team may not see from every read;
//! - through raw statements in signed transactions: a member's write naming
//!   another member or tenant is refused, a tenant-wide row of a chat is
//!   refused, and a transaction signed for the organization alone sees the
//!   coding sessions and no member's row;
//! - a member whose membership was removed is refused (`ScopeRefused`, `403`
//!   at the routes).
//!
//! The second test is the `tsquery` and FTS5 equivalence: the same corpus is
//! written to the PostgreSQL store and to a real SQLCipher `history.sqlite`
//! (`Fts5HistoryStore`), and every query finds the same conversations in
//! both, including words FTS5 finds inside host names, paths, e-mail
//! addresses and numbers that PostgreSQL's parser keeps as one lexeme.
//!
//! # Mocks
//!
//! One, justified: the team filter is a fixed set of admitted session ids (`AdmitOnly`):
//!   the server's filter is the session store's `existing_session_ids_for_team`,
//!   which session search already uses and its own tests cover; here the
//!   point is that the content store consults the filter on every read.
//!
//! Everything else is real: PostgreSQL (mandatory; the tests panic without
//! `DATABASE_URL` rather than pass vacuously), the production migrator, the
//! production signer adapter, the platform's signed-context functions,
//! SQLCipher and FTS5. Organization ids, member ids and texts are invented.

#[path = "common/failure_log.rs"]
mod failure_log;

use std::collections::BTreeSet;
use std::sync::Arc;

use ah_local_db::history::conversation::{
    Conversation, ConversationTranscript, ConversationUnit, HistoryAuthorRole, HistoryMessage,
    InboundMessage, LLM_CHAT_HISTORY_SOURCE, MESSAGES_SOURCE, SESSION_HISTORY_SOURCE,
};
use ah_local_db::history::query::HistoryQuery;
use ah_local_db::history::{
    ChatSessionStore, CodingSessionGate, Fts5HistoryStore, HistoryFilter, HistoryStore,
    PgContentStore, PgSessionIndex, SessionIndexStore, SyncAccount, SyncPage, Unfiltered,
};
use ah_local_db::{
    ChatAeadCipher, ChatConversationPayload, ChatHistoryError, ChatHistoryFilter,
    ChatModelFacetCache, ChatOrigin, ChatOriginFilter, ChatRole, ChatSurface, ChatTurn, Database,
    HistoryScope, IndexedTurnKind, PoolConfig, SessionIndexAppend, SessionIndexAppendOutcome,
    SessionIndexDocument, SessionIndexEntry, SessionIndexMetadata, SessionIndexQuery,
    SessionKindFilter, SymmetricKey, UpsertChatSessionRequest,
};
use ah_migrate::{MigrationConfig, MigrationPhase, run_migration};
use ah_platform_api::schema::PgNames;
use ah_platform_api::test_support::{self, HostedFixture};
use failure_log::FailureLog;
use sqlx::any::AnyPoolOptions;

/// The content store's two relations.
const RELATIONS: [&str; 2] = ["conversations", "history_sync_cursors"];

/// A team filter admitting a fixed set of coding sessions (see "Mocks").
struct AdmitOnly(BTreeSet<String>);

#[async_trait::async_trait]
impl CodingSessionGate for AdmitOnly {
    async fn admitted(&self, session_ids: &[String]) -> Result<BTreeSet<String>, String> {
        Ok(session_ids.iter().filter(|id| self.0.contains(*id)).cloned().collect())
    }
}

/// One member of one organization.
#[derive(Clone, Debug)]
struct Member {
    label: &'static str,
    org: String,
    user: String,
}

/// A database prepared by the production migrator, with the request login
/// connected and signing through the production adapter.
struct Prepared {
    fixture: HostedFixture,
    owner: sqlx::AnyPool,
    db: Database,
    names: PgNames,
}

/// Prepare an isolated database (`label` names it in the logs).
async fn prepare(label: &str) -> Prepared {
    sqlx::any::install_default_drivers();
    let admin_url = std::env::var("DATABASE_URL")
        .ok()
        .filter(|url| url.starts_with("postgres://") || url.starts_with("postgresql://"))
        .unwrap_or_else(|| {
            panic!(
                "DATABASE_URL must name the real ephemeral PostgreSQL (`just \
                 test-rust-package-focused ah-rest-server --test chat_history_tenant_scope_pg` \
                 provisions one); refusing a vacuous pass"
            )
        });
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let database = format!("ahfsa12_content_{suffix}");
    let names = PgNames::with_suffix(&suffix);
    let mut database_url = url::Url::parse(&admin_url).expect("valid PostgreSQL admin URL");
    database_url.set_path(&format!("/{database}"));
    database_url.set_query(None);
    let database_url = database_url.to_string();

    let cluster_admin = AnyPoolOptions::new()
        .max_connections(1)
        .connect(&admin_url)
        .await
        .expect("connect the PostgreSQL cluster admin");
    sqlx::raw_sql(&format!("CREATE DATABASE {database}"))
        .execute(&cluster_admin)
        .await
        .expect("create the isolated database");
    cluster_admin.close().await;
    // RAII from here on: an abort must not leave this fixture's owner in the
    // cluster-global crypto executor (see `HostedFixture`).
    let fixture = HostedFixture::with_database(
        std::path::Path::new(&format!(
            "target/test-logs/ah-rest-server/chat-history-tenant-scope-pg/{label}"
        )),
        &admin_url,
        &database,
        &names,
    );

    run_migration(MigrationConfig {
        migration_database_url: database_url.clone(),
        org_context_key: test_support::org_context_key_for_tests(),
        hosted_migrator: test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("the one-shot product and platform migration");

    let owner = AnyPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await
        .expect("connect the migration identity");
    let request_url = test_support::prepare_request_login(&owner, &database_url, &names).await;
    // Product tables live in `public`, the platform catalog in the fixture's
    // schema, as in the hosted fixtures (`hosted_rls_boot`).
    sqlx::raw_sql(&format!(
        "ALTER ROLE {} SET search_path = {}, public",
        names.request, names.schema
    ))
    .execute(&owner)
    .await
    .expect("make the product catalog visible to the request login");
    let signer = test_support::org_context_signer_for_names(&names);
    let db = Database::connect_existing_postgres(&request_url, &PoolConfig::default())
        .await
        .expect("connect as the request login")
        .with_tenant_transaction_context(
            ah_rest_server::dependencies::platform_tenant_transaction_context(signer),
        );
    Prepared {
        fixture,
        owner,
        db,
        names,
    }
}

/// An active organization `org` and the active memberships of `members`.
async fn seed_orgs_and_members(prepared: &Prepared, orgs: &[&str], members: &[Member]) {
    for org in orgs {
        sqlx::query(&format!(
            "INSERT INTO {}.orgs (id, name, slug, status, plan) \
             VALUES ($1::uuid, $2, $3, 'active', 'team')",
            prepared.names.schema
        ))
        .bind(*org)
        .bind(format!("fsa12-content-org-{org}"))
        .bind(format!("fsa12-content-{org}"))
        .execute(&prepared.owner)
        .await
        .expect("create an invented organization");
    }
    for member in members {
        seed_active_member(&prepared.owner, &prepared.names.schema, member).await;
    }
}

/// A user and its active membership of `member.org`, as the migration owner.
/// `users.email_verified` is a boolean or an integer depending on the
/// prepared storage, as in `chat_history_sync_state_tenant_pg`.
async fn seed_active_member(owner: &sqlx::AnyPool, schema: &str, member: &Member) {
    let verified_type: String = sqlx::query_scalar(
        "SELECT data_type FROM information_schema.columns \
         WHERE table_schema = $1 AND table_name = 'users' AND column_name = 'email_verified'",
    )
    .bind(schema)
    .fetch_one(owner)
    .await
    .expect("inspect users storage");
    let verified = if verified_type == "boolean" {
        "true"
    } else {
        "1"
    };
    sqlx::query(&format!(
        "INSERT INTO {schema}.users (id, email, name, email_verified) VALUES ($1, $2, $3, {verified})"
    ))
    .bind(&member.user)
    .bind(format!("{}@fsa12-content.example.test", member.label))
    .bind(format!("FSA12 invented {}", member.label))
    .execute(owner)
    .await
    .expect("create an invented user");
    sqlx::query(&format!(
        "INSERT INTO {schema}.org_members (id, org_id, user_id, role) VALUES ($1, $2::uuid, $3, 'viewer')"
    ))
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(&member.org)
    .bind(&member.user)
    .execute(owner)
    .await
    .expect("add the invented membership");
}

/// The content store of `member`.
fn store_of(db: &Database, member: &Member) -> PgContentStore {
    PgContentStore::new(
        db.clone(),
        HistoryScope::new(member.org.clone(), member.user.clone()).expect("a member scope"),
    )
    .expect("the content store over PostgreSQL")
}

/// A chat of `member` under `session_id`, saying `text`.
fn chat_request(member: &Member, session_id: &str, text: &str) -> UpsertChatSessionRequest {
    UpsertChatSessionRequest {
        session_id: session_id.to_string(),
        provider: "local-llm".to_string(),
        profile_name: "default".to_string(),
        provider_conversation_id: None,
        origin: ChatOrigin::Human {
            surface: ChatSurface::Cli,
        },
        cipher: ChatAeadCipher::default(),
        created_at: "2026-11-19T08:00:00.000Z".to_string(),
        updated_at: "2026-11-19T09:00:00.000Z".to_string(),
        payload: ChatConversationPayload {
            title: format!("chat of {}", member.label),
            provider_url: None,
            model: Some(format!("model-{}", member.label)),
            turns: vec![ChatTurn {
                turn_index: 0,
                role: ChatRole::User,
                content: text.to_string(),
                created_at: Some("2026-11-19T08:00:00.000Z".to_string()),
                model: None,
                citations: Vec::new(),
            }],
            extra_metadata: Default::default(),
        },
        source: None,
        account: None,
    }
}

/// An invented Slack account of `label`.
fn slack_account(label: &str) -> SyncAccount {
    SyncAccount {
        platform: "slack".to_string(),
        account_id: format!("T0FSA12.{label}"),
        label: Some(format!("{label}@fsa12-content.example.test")),
    }
}

/// One invented Slack conversation of `account`, with one message.
fn slack_conversation(
    account: &SyncAccount,
    channel: &str,
    title: &str,
    body: &str,
) -> ConversationTranscript {
    ConversationTranscript {
        conversation: Conversation {
            id: format!("slack:{channel}"),
            source: MESSAGES_SOURCE.to_string(),
            partition: Some(account.partition()),
            platform: "slack".to_string(),
            platform_conversation_id: Some(channel.to_string()),
            unit: ConversationUnit::SlidingWindow,
            title: title.to_string(),
            participants: vec!["Fixture Ada".to_string()],
            // Identical activity across the corpus, so recency is uniform.
            first_activity: Some("2026-11-19T08:00:00.000Z".to_string()),
            last_activity: Some("2026-11-19T09:00:00.000Z".to_string()),
            message_count: 1,
            url: None,
        },
        messages: vec![HistoryMessage {
            message: InboundMessage {
                channel_type: "slack".to_string(),
                platform_message_id: "1.0".to_string(),
                platform_chat_id: channel.to_string(),
                platform_user_id: "U0ADA".to_string(),
                author_display: Some("Fixture Ada".to_string()),
                body: body.to_string(),
                timestamp: 1_795_000_000,
                thread_ref: None,
            },
            role: HistoryAuthorRole::OtherHuman,
            platform_time: None,
            edited_at: None,
            reply_to: None,
            reactions: Vec::new(),
            attachments: Vec::new(),
            model: None,
        }],
    }
}

/// A sync page of `account`'s `conversations`.
fn slack_page(account: &SyncAccount, conversations: Vec<ConversationTranscript>) -> SyncPage {
    SyncPage {
        source: MESSAGES_SOURCE.to_string(),
        partition: Some(account.partition()),
        account: Some(account.clone()),
        conversations,
        position: Some("p1".to_string()),
        complete: true,
    }
}

/// The index entry of the coding session `session_id` of `org`, saying
/// `text`.
fn coding_entry(org: &str, session_id: &str, text: &str) -> SessionIndexDocument {
    SessionIndexDocument {
        org_id: org.to_string(),
        session_id: session_id.to_string(),
        metadata: SessionIndexMetadata {
            title: format!("coding session {session_id}"),
            agent: "claude-code".to_string(),
            created_at: "2026-11-19T07:00:00.000Z".to_string(),
            updated_at: "2026-11-19T07:30:00.000Z".to_string(),
            ..SessionIndexMetadata::default()
        },
        entries: vec![SessionIndexEntry {
            event_idx: Some(1),
            kind: IndexedTurnKind::UserMessage,
            text: text.to_string(),
            created_at: Some("2026-11-19T07:10:00.000Z".to_string()),
        }],
        urls: Vec::new(),
        source_seq: 1,
    }
}

/// Every source of the conversation model.
fn every_source() -> HistoryFilter {
    HistoryFilter::of_sources(&[
        LLM_CHAT_HISTORY_SOURCE,
        SESSION_HISTORY_SOURCE,
        MESSAGES_SOURCE,
    ])
}

/// The titles of `conversations`, sorted.
fn titles(conversations: &[Conversation]) -> Vec<String> {
    let mut titles: Vec<String> = conversations.iter().map(|c| c.title.clone()).collect();
    titles.sort();
    titles
}

/// The titles a search of `raw` finds in `store`, sorted.
async fn search_titles(store: &dyn HistoryStore, raw: &str, filter: &HistoryFilter) -> Vec<String> {
    let query = HistoryQuery::parse(raw).unwrap_or_else(|error| panic!("parse {raw:?}: {error}"));
    let outcome = store
        .search(&query, filter, 100, &Unfiltered)
        .await
        .unwrap_or_else(|error| panic!("search {raw:?}: {error}"));
    let mut titles: Vec<String> =
        outcome.hits.iter().map(|hit| hit.conversation.title.clone()).collect();
    titles.sort();
    titles
}

/// How a raw statement ended.
fn outcome(result: Result<sqlx::any::AnyQueryResult, sqlx::Error>) -> String {
    match result {
        Ok(done) => format!("ok:{}", done.rows_affected()),
        Err(error) => {
            let message = error.to_string();
            if message.contains("row-level security") {
                "rls-refused".to_string()
            } else if message.contains("check constraint") {
                "check-refused".to_string()
            } else {
                format!("error:{message}")
            }
        }
    }
}

/// A raw conversation row of `org` owned by `owner`, from `source`.
fn insert_row(org: &str, owner: &str, id: &str, source: &str) -> String {
    format!(
        "INSERT INTO conversations (org_id, owner_user_id, id, source, platform, unit, title, \
         participants, activity, message_count, body, payload) VALUES ('{org}', '{owner}', \
         '{id}', '{source}', 'slack', 'bounded-thread', 'raw', '[]', \
         '2026-11-19T00:00:00.000Z', 0, 'raw', '\\x00'::bytea)"
    )
}

#[tokio::test]
async fn history_content_store_is_scoped_to_the_tenant_and_the_member() {
    let mut log = FailureLog::new(
        "chat-history-tenant-scope-pg",
        "content-store-tenant-and-member-scope",
    );
    let mut prepared = prepare("scope").await;

    // The catalog posture of each relation.
    let request_role = prepared.names.request.clone();
    let sec = prepared.names.sec_schema.clone();
    for relation in RELATIONS {
        let (rls, forced): (bool, bool) = sqlx::query_as(
            "SELECT relrowsecurity, relforcerowsecurity FROM pg_catalog.pg_class \
             WHERE oid = to_regclass('public.' || $1)",
        )
        .bind(relation)
        .fetch_one(&prepared.owner)
        .await
        .unwrap_or_else(|error| panic!("inspect {relation}: {error}"));
        assert!(
            rls && forced,
            "{relation}: row-level security is enabled and forced"
        );
        let policies: Vec<String> = sqlx::query_scalar(
            "SELECT policy.polname::text || '|' || policy.polcmd::text || '|' \
               || CASE WHEN policy.polpermissive THEN 'permissive' ELSE 'restrictive' END \
               || '|' || (SELECT string_agg(CASE WHEN role_oid = 0 THEN 'public' \
                                            ELSE pg_get_userbyid(role_oid)::text END, ';') \
                          FROM unnest(policy.polroles) role_oid) \
               || '|' || translate(COALESCE(pg_get_expr(policy.polqual, policy.polrelid), '-'), \
                                   ' ()', '') \
               || '|' || translate(COALESCE(pg_get_expr(policy.polwithcheck, policy.polrelid), \
                                            '-'), ' ()', '') \
             FROM pg_catalog.pg_policy policy \
             WHERE policy.polrelid = to_regclass('public.' || $1) ORDER BY 1",
        )
        .bind(relation)
        .fetch_all(&prepared.owner)
        .await
        .unwrap_or_else(|error| panic!("read the policies of {relation}: {error}"))
        .into_iter()
        .map(|policy: String| policy.replace("org_id::text=", "org_id="))
        .collect();
        let owner_expr = ah_local_db::hosted_history_owner_predicate_deparsed(relation, &sec)
            .expect("a history relation");
        let tenant_expr = format!("org_id={sec}.current_org_id");
        let maintenance_expr = "current_setting'ah.maintenance'::text,true='on'::text";
        let mut expected = vec![
            format!("ah_history_owner|*|restrictive|{request_role}|{owner_expr}|{owner_expr}"),
            format!(
                "ah_maintenance_read|r|permissive|{}|{maintenance_expr}|-",
                prepared.names.maintenance
            ),
            format!("ah_tenant_isolation|*|permissive|public|{tenant_expr}|{tenant_expr}"),
        ];
        expected.sort();
        assert_eq!(policies, expected, "{relation}: exactly its three policies");
        let privileges: Vec<String> = sqlx::query_scalar(
            "SELECT privilege FROM unnest(ARRAY['DELETE', 'INSERT', 'REFERENCES', 'SELECT', \
               'TRIGGER', 'TRUNCATE', 'UPDATE']) privilege \
             WHERE has_table_privilege($1, to_regclass('public.' || $2), privilege) \
             ORDER BY privilege",
        )
        .bind(&request_role)
        .bind(relation)
        .fetch_all(&prepared.owner)
        .await
        .unwrap_or_else(|error| panic!("read the request privileges on {relation}: {error}"));
        assert_eq!(
            privileges,
            ["DELETE", "INSERT", "SELECT", "UPDATE"],
            "{relation}: the request role's privileges"
        );
    }
    log.record(format_args!(
        "posture of the two relations is the converged one"
    ));

    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    let a1 = Member {
        label: "a1",
        org: org_a.clone(),
        user: uuid::Uuid::new_v4().to_string(),
    };
    let a2 = Member {
        label: "a2",
        org: org_a.clone(),
        user: uuid::Uuid::new_v4().to_string(),
    };
    let b1 = Member {
        label: "b1",
        org: org_b.clone(),
        user: uuid::Uuid::new_v4().to_string(),
    };
    let members = [a1.clone(), a2.clone(), b1.clone()];
    seed_orgs_and_members(&prepared, &[org_a.as_str(), org_b.as_str()], &members).await;
    let db = prepared.db.clone();

    // Each member writes a chat under the same id and one of its own, and a
    // Slack conversation through the sync seam.
    for member in &members {
        let store = store_of(&db, member);
        let label = member.label;
        ChatSessionStore::upsert_session(
            &store,
            &chat_request(member, "chat-shared", &format!("WOMBAT note of {label}")),
        )
        .await
        .unwrap_or_else(|error| panic!("{label} writes its shared-id chat: {error}"));
        ChatSessionStore::upsert_session(
            &store,
            &chat_request(
                member,
                &format!("chat-{label}"),
                &format!("QUOKKA of {label}"),
            ),
        )
        .await
        .unwrap_or_else(|error| panic!("{label} writes its own chat: {error}"));
        let account = slack_account(label);
        store
            .write_sync_page(slack_page(
                &account,
                vec![slack_conversation(
                    &account,
                    "C0SHARED",
                    &format!("slack of {label}"),
                    &format!("the heron of {label} wades"),
                )],
            ))
            .await
            .unwrap_or_else(|error| panic!("{label} syncs a Slack page: {error}"));
    }
    // Each tenant's coding sessions, written by the session index in the
    // tenant's transaction; organization A has one its team may not see.
    let session_index = PgSessionIndex::new();
    for (org, session_id) in [
        (&org_a, "coding-a"),
        (&org_a, "coding-a-hidden"),
        (&org_b, "coding-b"),
    ] {
        let mut tx = db.begin_tenant_tx(org).await.expect("sign for the tenant");
        session_index
            .replace_session_index(
                &mut tx,
                &coding_entry(org, session_id, &format!("CAPYBARA in {session_id}")),
            )
            .await
            .unwrap_or_else(|error| panic!("index {session_id}: {error}"));
        tx.commit().await.expect("commit the entry");
    }
    log.record(format_args!(
        "three members wrote their chats and conversations; three coding sessions indexed"
    ));

    // Every read of both seams, per member.
    let coding_of = |member: &Member| -> Vec<&'static str> {
        if member.org == org_a {
            vec!["coding-a", "coding-a-hidden"]
        } else {
            vec!["coding-b"]
        }
    };
    for member in &members {
        let label = member.label;
        let store = store_of(&db, member);
        let filter = every_source();

        let sources = store.sources(&filter).await.expect("sources");
        let count = |source: &str| {
            sources
                .sources
                .iter()
                .find(|summary| summary.source == source)
                .map_or(0, |summary| summary.conversations)
        };
        assert_eq!(count(LLM_CHAT_HISTORY_SOURCE), 2, "{label}: its two chats");
        assert_eq!(count(MESSAGES_SOURCE), 1, "{label}: its Slack conversation");
        assert_eq!(
            count(SESSION_HISTORY_SOURCE),
            coding_of(member).len() as u64,
            "{label}: its tenant's coding sessions"
        );

        let listed = store.conversations(&filter, 100).await.expect("list");
        let mut expected = vec![
            format!("chat of {label}"),
            format!("chat of {label}"),
            format!("slack of {label}"),
        ];
        expected.extend(coding_of(member).iter().map(|id| format!("coding session {id}")));
        expected.sort();
        assert_eq!(titles(&listed), expected, "{label}: the listing");

        assert_eq!(
            search_titles(&store, "WOMBAT", &filter).await,
            vec![format!("chat of {label}")],
            "{label}: a word of every member's chat finds its own"
        );
        assert_eq!(
            search_titles(&store, "heron", &filter).await,
            vec![format!("slack of {label}")],
            "{label}: its own Slack conversation"
        );
        let mut coding_titles: Vec<String> =
            coding_of(member).iter().map(|id| format!("coding session {id}")).collect();
        coding_titles.sort();
        assert_eq!(
            search_titles(&store, "capybara", &filter).await,
            coding_titles,
            "{label}: its tenant's coding sessions"
        );

        let shared = store
            .transcript("chat-shared", &filter)
            .await
            .expect("transcript")
            .expect("its shared-id chat");
        assert!(
            shared.messages[0].message.body.contains(&format!("of {label}")),
            "{label} reads its own chat under the shared id: {:?}",
            shared.messages[0].message.body
        );
        let thread = store
            .thread(
                "chat-shared",
                &shared.messages[0].message.platform_message_id,
                ah_local_db::history::conversation::ThreadBounds::clamped(Some(5), Some(5)),
                &filter,
            )
            .await
            .expect("thread")
            .expect("its thread");
        assert_eq!(thread.conversation.id, "chat-shared");
        for other in members.iter().filter(|other| other.label != label) {
            assert!(
                store
                    .transcript(&format!("chat-{}", other.label), &filter)
                    .await
                    .expect("transcript")
                    .is_none(),
                "{label} does not read {}'s chat",
                other.label
            );
        }
        let foreign_coding = if member.org == org_a {
            "coding-b"
        } else {
            "coding-a"
        };
        assert!(
            store.transcript(foreign_coding, &filter).await.expect("transcript").is_none(),
            "{label}: another tenant's coding session is missing"
        );

        // The chat-session seam.
        let sessions = ChatSessionStore::list_sessions(
            &store,
            SessionKindFilter::All,
            ChatOriginFilter::All,
            None,
            100,
        )
        .await
        .expect("list sessions");
        let mut ids: Vec<String> = sessions.iter().map(|s| s.session_id.clone()).collect();
        ids.sort();
        let mut expected_ids = vec!["chat-shared".to_string(), format!("chat-{label}")];
        expected_ids.extend(coding_of(member).iter().map(|id| (*id).to_string()));
        expected_ids.sort();
        assert_eq!(ids, expected_ids, "{label}: the chat-session listing");
        let record = ChatSessionStore::get_session(&store, "chat-shared")
            .await
            .expect("get")
            .expect("its record");
        assert!(record.payload.turns[0].content.contains(&format!("of {label}")));
        assert!(
            ChatSessionStore::get_session(&store, foreign_coding)
                .await
                .expect("get")
                .is_none(),
            "{label}: another tenant's coding session has no record"
        );
        let structured =
            ChatSessionStore::list_sessions_structured(&store, &ChatHistoryFilter::default(), 100)
                .await
                .expect("structured listing");
        assert_eq!(
            structured.len(),
            expected_ids.len(),
            "{label}: structured listing"
        );
        let found = ChatSessionStore::search_sessions_structured(
            &store,
            "QUOKKA",
            &ChatHistoryFilter::default(),
            100,
        )
        .await
        .expect("structured search");
        assert_eq!(
            found.iter().map(|hit| hit.session.session_id.clone()).collect::<Vec<_>>(),
            vec![format!("chat-{label}")],
            "{label}: the structured search finds its own chat only"
        );
        let facets = ChatSessionStore::facets(&store, &ChatModelFacetCache::new())
            .await
            .expect("facets");
        assert_eq!(
            facets.models.iter().map(|m| m.value.clone()).collect::<Vec<_>>(),
            vec![format!("model-{label}")],
            "{label}: the model facet holds its own chats' model only"
        );
        log.record(format_args!("{label}: every read holds its own rows"));
    }

    // The team filter hides a coding session from every read.
    let gated = store_of(&db, &a1).with_coding_session_gate(Arc::new(AdmitOnly(BTreeSet::from([
        "coding-a".to_string(),
    ]))));
    let filter = every_source();
    assert_eq!(
        search_titles(&gated, "capybara", &filter).await,
        vec!["coding session coding-a".to_string()],
        "the team filter hides coding-a-hidden from search"
    );
    assert!(
        !titles(&gated.conversations(&filter, 100).await.expect("list"))
            .contains(&"coding session coding-a-hidden".to_string()),
        "the team filter hides coding-a-hidden from the listing"
    );
    assert!(gated.transcript("coding-a-hidden", &filter).await.expect("read").is_none());
    assert!(
        ChatSessionStore::get_session(&gated, "coding-a-hidden")
            .await
            .expect("get")
            .is_none()
    );

    // Raw statements in signed transactions.
    let probe = |member: &Member, statement: String| {
        let db = db.clone();
        let member = member.clone();
        async move {
            let mut tx = db
                .begin_tenant_member_tx(&member.org, &member.user)
                .await
                .expect("sign a member transaction");
            let result = sqlx::query(&statement).execute(&mut *tx).await;
            let _ = tx.rollback().await;
            outcome(result)
        }
    };
    let observed = [
        (
            "a1 writes a row of a2",
            probe(&a1, insert_row(&org_a, &a2.user, "raw-1", MESSAGES_SOURCE)).await,
        ),
        (
            "a1 writes a row of org B",
            probe(&a1, insert_row(&org_b, &a1.user, "raw-2", MESSAGES_SOURCE)).await,
        ),
        (
            "a1 gives its rows to a2",
            probe(
                &a1,
                format!(
                    "UPDATE conversations SET owner_user_id = '{}' WHERE owner_user_id <> ''",
                    a2.user
                ),
            )
            .await,
        ),
        (
            "a1 moves its cursor to org B",
            probe(
                &a1,
                format!("UPDATE history_sync_cursors SET org_id = '{org_b}'"),
            )
            .await,
        ),
    ];
    for (case, result) in &observed {
        log.record(format_args!("{case}: {result}"));
        assert_eq!(result, "rls-refused", "{case} is refused by the policies");
    }
    let tenant_wide_chat = probe(
        &a1,
        insert_row(&org_a, "", "raw-3", LLM_CHAT_HISTORY_SOURCE),
    )
    .await;
    log.record(format_args!(
        "a1 writes a tenant-wide chat: {tenant_wide_chat}"
    ));
    assert_eq!(
        tenant_wide_chat, "check-refused",
        "a chat is never tenant-wide"
    );
    let tenant_wide_cursor = probe(
        &a1,
        format!(
            "INSERT INTO history_sync_cursors (org_id, owner_user_id, source, updated_at) \
             VALUES ('{org_a}', '', 'messages', '0')"
        ),
    )
    .await;
    assert!(
        tenant_wide_cursor == "rls-refused" || tenant_wide_cursor == "check-refused",
        "a cursor is never tenant-wide: {tenant_wide_cursor}"
    );
    {
        let mut tx = db.begin_tenant_tx(&org_a).await.expect("sign for org A");
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT owner_user_id, id FROM conversations ORDER BY owner_user_id, id",
        )
        .fetch_all(&mut *tx)
        .await
        .expect("read as the organization");
        let cursors: i64 = sqlx::query_scalar("SELECT count(*) FROM history_sync_cursors")
            .fetch_one(&mut *tx)
            .await
            .expect("count cursors as the organization");
        let _ = tx.rollback().await;
        assert_eq!(
            rows,
            vec![
                (String::new(), "coding-a".to_string()),
                (String::new(), "coding-a-hidden".to_string()),
            ],
            "the organization alone sees its coding sessions and no member's row"
        );
        assert_eq!(cursors, 0, "the organization alone sees no member's cursor");
    }

    // The session index lives on the same rows: its search and excerpt see
    // the tenant's entries only, an append adds only events it does not hold,
    // and deleting an entry removes the coding session from the history.
    let index_query = |query: &str| SessionIndexQuery {
        query: query.to_string(),
        agent: None,
        limit: 10,
    };
    for (org, own, foreign) in [
        (
            &org_a,
            "CAPYBARA in coding-a-hidden",
            "CAPYBARA in coding-b",
        ),
        (
            &org_b,
            "CAPYBARA in coding-b",
            "CAPYBARA in coding-a-hidden",
        ),
    ] {
        let mut tx = db.begin_tenant_tx(org).await.expect("sign for the tenant");
        let found = session_index
            .search_session_index(&mut tx, org, &index_query(own))
            .await
            .expect("search the index");
        let foreign_found = session_index
            .search_session_index(&mut tx, org, &index_query(foreign))
            .await
            .expect("search the index");
        let _ = tx.rollback().await;
        let own_id = own.trim_start_matches("CAPYBARA in ");
        assert_eq!(
            found.hits.iter().map(|hit| hit.session_id.clone()).collect::<Vec<_>>(),
            vec![own_id.to_string()],
            "{own}: the tenant's entry"
        );
        assert!(
            foreign_found.hits.is_empty(),
            "{foreign}: another tenant's entry is not searched"
        );
    }
    {
        let mut tx = db.begin_tenant_tx(&org_b).await.expect("sign for org B");
        assert!(
            session_index
                .session_index_excerpt(&mut tx, &org_b, "coding-a", "CAPYBARA", 1, 3)
                .await
                .expect("excerpt")
                .is_none(),
            "org B cannot excerpt org A's entry"
        );
        let _ = tx.rollback().await;
    }
    let appended = session_index
        .append_session_index_retrying(
            &db,
            &SessionIndexAppend {
                org_id: org_a.clone(),
                session_id: "coding-a".to_string(),
                metadata: SessionIndexMetadata::default(),
                entries: vec![
                    SessionIndexEntry {
                        event_idx: Some(1),
                        kind: IndexedTurnKind::UserMessage,
                        text: "DUPLICATE-SHOULD-NOT-APPEAR".to_string(),
                        created_at: None,
                    },
                    SessionIndexEntry {
                        event_idx: Some(2),
                        kind: IndexedTurnKind::AssistantMessage,
                        text: "APPENDED-WALRUS".to_string(),
                        created_at: None,
                    },
                ],
                urls: Vec::new(),
                source_seq: 2,
            },
            3,
        )
        .await
        .expect("append");
    assert_eq!(appended, SessionIndexAppendOutcome::Appended { added: 1 });
    {
        let mut tx = db.begin_tenant_tx(&org_a).await.expect("sign for org A");
        assert_eq!(
            session_index
                .session_index_source_seq(&mut tx, &org_a, "coding-a")
                .await
                .expect("source seq"),
            Some(2)
        );
        let excerpt = session_index
            .session_index_excerpt(&mut tx, &org_a, "coding-a", "APPENDED-WALRUS", 1, 3)
            .await
            .expect("excerpt")
            .expect("the entry");
        assert_eq!(excerpt.total_matches, 1, "the appended event is excerpted");
        let duplicate = session_index
            .search_session_index(&mut tx, &org_a, &index_query("DUPLICATE-SHOULD-NOT-APPEAR"))
            .await
            .expect("search");
        assert!(
            duplicate.hits.is_empty(),
            "an event already indexed was added again"
        );
        session_index
            .delete_session_index(&mut tx, &org_a, "coding-a-hidden")
            .await
            .expect("delete the entry");
        tx.commit().await.expect("commit");
    }
    let a1_store = store_of(&db, &a1);
    assert!(
        a1_store.transcript("coding-a-hidden", &filter).await.expect("read").is_none(),
        "the deleted entry's coding session is gone from the history"
    );
    assert_eq!(
        search_titles(&a1_store, "walrus", &filter).await,
        vec!["coding session coding-a".to_string()],
        "the history search finds the appended event"
    );
    // The sealed index of migration 20261028000100 stays on PostgreSQL for
    // earlier releases (docs/Database-Migrations.md rule 8), but this build
    // keeps nothing there: no entry, token or salt lives anywhere but on
    // `conversations`. The entries and tokens are tenant rows under the forced
    // floor, so they are counted in a transaction signed for org A, whose
    // sessions were just indexed; the salt table has no floor.
    {
        let mut tx = db.begin_tenant_tx(&org_a).await.expect("sign for org A");
        for table in ["chat_sessions", "chat_blind_index"] {
            let rows: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM public.{table}"))
                .fetch_one(&mut *tx)
                .await
                .expect("count the sealed index's rows");
            assert_eq!(rows, 0, "this build wrote to {table}");
        }
        tx.commit().await.expect("commit");
    }
    let salts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM public.chat_history_meta")
        .fetch_one(&prepared.owner)
        .await
        .expect("count the sealed index's salt");
    assert_eq!(salts, 0, "this build provisioned the sealed index's salt");
    log.record(format_args!(
        "the session index searches, appends, excerpts and deletes on the content store"
    ));

    // A removed membership ends access at once.
    sqlx::query(&format!(
        "UPDATE {}.org_members SET status = 'removed' WHERE user_id = $1",
        prepared.names.schema
    ))
    .bind(&a2.user)
    .execute(&prepared.owner)
    .await
    .expect("remove a2's membership");
    match store_of(&db, &a2).conversations(&filter, 10).await {
        Err(ah_local_db::history::HistoryError::Store(ChatHistoryError::ScopeRefused(_))) => {}
        other => panic!("a removed member was not refused: {other:?}"),
    }
    store_of(&db, &a1)
        .conversations(&filter, 10)
        .await
        .expect("a1 keeps its access");
    log.record(format_args!(
        "a removed member is refused; others keep access"
    ));

    prepared.db.pool().close().await;
    prepared.owner.close().await;
    prepared.fixture.release().await;
}

/// The corpus of the equivalence test: words, phrases, prefixes and
/// substrings, accents, and text PostgreSQL's parser keeps as one lexeme (a
/// host name, an e-mail address, a path, a version number).
fn equivalence_corpus(account: &SyncAccount) -> Vec<ConversationTranscript> {
    [
        ("C01", "heron wading notes", "the grey heron stalks a fish"),
        (
            "C02",
            "sparrow diary",
            "a small sparrow near the heron pond",
        ),
        ("C03", "lantern festival", "bright lanterns over the river"),
        (
            "C04",
            "database migration plan",
            "migrate the sqlite database tonight",
        ),
        ("C05", "quiet morning", "nothing noteworthy happened at all"),
        (
            "C06",
            "café meeting",
            "we met at the café near example.com and go.dev",
        ),
        (
            "C07",
            "release notes",
            "version 3.14 shipped; mail ada@example.invalid for grey-heron access",
        ),
        (
            "C08",
            "path notes",
            "the file lives at /srv/data/heron_log.txt",
        ),
        (
            "C09",
            "Ωmega résumé",
            "Zoë reviewed the naïve coöperation draft",
        ),
    ]
    .into_iter()
    .map(|(channel, title, body)| slack_conversation(account, channel, title, body))
    .collect()
}

#[tokio::test]
async fn tsquery_search_finds_what_fts5_finds() {
    let mut log = FailureLog::new("chat-history-tenant-scope-pg", "tsquery-fts5-equivalence");
    let mut prepared = prepare("equivalence").await;
    let org = uuid::Uuid::new_v4().to_string();
    let member = Member {
        label: "e1",
        org: org.clone(),
        user: uuid::Uuid::new_v4().to_string(),
    };
    seed_orgs_and_members(&prepared, &[org.as_str()], std::slice::from_ref(&member)).await;
    let db = prepared.db.clone();
    let postgres = store_of(&db, &member);
    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = Fts5HistoryStore::open(
        &dir.path().join("history.sqlite"),
        SymmetricKey::from_bytes([0x11; 32]),
    )
    .await
    .expect("open history.sqlite");
    let account = slack_account("e1");
    for store in [&postgres as &dyn HistoryStore, &sqlite as &dyn HistoryStore] {
        store
            .write_sync_page(slack_page(&account, equivalence_corpus(&account)))
            .await
            .expect("write the corpus");
    }

    let filter = HistoryFilter::of_sources(&[MESSAGES_SOURCE]);
    for raw in [
        "heron",
        "lant*",
        "igrat",
        "database",
        "sparrow heron",
        "\"grey heron\"",
        "\"wading notes\"",
        "cafe",
        "café",
        "example",
        "go",
        "dev",
        "invalid",
        "14",
        "heron_log",
        "srv data",
        "nothing*",
        "zoe",
        "naive",
        "Ωmega",
        "RÉSUMÉ",
        "notes heron",
        "absent-word",
    ] {
        let fts5 = search_titles(&sqlite, raw, &filter).await;
        let tsquery = search_titles(&postgres, raw, &filter).await;
        log.record(format_args!("{raw:?}: fts5={fts5:?} tsquery={tsquery:?}"));
        assert_eq!(
            tsquery, fts5,
            "query {raw:?}: the tsquery search must find what FTS5 finds"
        );
    }
    // The corpus exercises the cases: each of these finds something.
    for raw in [
        "heron",
        "lant*",
        "igrat",
        "cafe",
        "example",
        "go",
        "14",
        "heron_log",
    ] {
        assert!(
            !search_titles(&sqlite, raw, &filter).await.is_empty(),
            "query {raw:?} should match something"
        );
    }

    prepared.db.pool().close().await;
    prepared.owner.close().await;
    prepared.fixture.release().await;
}
