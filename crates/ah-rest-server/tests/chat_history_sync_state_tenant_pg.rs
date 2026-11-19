// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! FSA12 (`milestones/2026-10-21-Fleet-Session-Archive.milestones.org`,
//! verification `chat_history_sync_state_tenant_pg`): the chat history's sync
//! state is tenant-scoped and member-scoped on hosted PostgreSQL.
//!
//! The design is `specs/Encrypted-Chat-History-Database.md`, Planned Changes
//! "Tenant-scoped history (FSA12)" ("Visibility", "Sync state"), and
//! `specs/Hosted-Tenant-Isolation.md`, "Planned: tenant-scoped history
//! (FSA12)": the seven sync-state relations carry `org_id` and
//! `owner_user_id` as the first two columns of every key, a CHECK that the
//! owner is never `''`, the forced tenant floor, and the RESTRICTIVE owner
//! policy `owner_user_id = current_user_id()` for the request role.
//!
//! One database is prepared by the production one-shot migrator
//! (`ah_migrate::run_migration`, `full-current`), and every statement under
//! test runs through the real request login, in transactions signed by the
//! production adapter (`ah_rest_server::dependencies::platform_tenant_transaction_context`)
//! through `Database::begin_tenant_member_tx`. Three members take part: two
//! of organization A and one of organization B. Proved:
//!
//! - the catalog posture of each relation: forced row-level security, exactly
//!   the tenant floor, the gated maintenance read and the RESTRICTIVE owner
//!   policy scoped to the request role, and the request role's four table
//!   privileges;
//! - each member writes its own row of every relation, with the same natural
//!   key as the other members' (the keys lead with the tenant and the owner);
//! - each member reads back exactly its own rows; a transaction signed for
//!   the organization alone, and an unsigned one, read none;
//! - a write naming another tenant or member, a row copied from another
//!   member's transaction, a row moved to another member or tenant by an
//!   UPDATE, and a row owned by `''` are all refused; an unfiltered UPDATE or
//!   DELETE reaches the member's own row only.
//!
//! The boot posture check of the same relations (the real hosted server
//! refusing a drifted catalog) is proved by
//! `hosted_rls_boot::hosted_server_refuses_drifted_signed_request_tenant_relation`
//! and `hosted_rls_boot::hosted_server_boots_against_forced_rls_postgres`.
//!
//! There are no mocks: real PostgreSQL (mandatory; the test panics without
//! `DATABASE_URL` rather than pass vacuously), the production migrator, the
//! production signer adapter and the platform's real signed-context
//! functions. The organization and member ids are invented.

#[path = "common/failure_log.rs"]
mod failure_log;

use ah_local_db::{Database, PoolConfig};
use ah_migrate::{MigrationConfig, MigrationPhase, run_migration};
use ah_platform_api::schema::PgNames;
use ah_platform_api::test_support::{self, HostedFixture};
use failure_log::FailureLog;
use sqlx::any::AnyPoolOptions;

/// The seven sync-state relations, in an order that writes a listing's
/// conversation before the listing (its foreign key).
const RELATIONS: [&str; 7] = [
    "chat_backfill_cursors",
    "chat_sync_conversations",
    "chat_sync_listings",
    "chat_sync_accounts",
    "chat_sync_account_throttle",
    "chat_accounts",
    "chat_session_aliases",
];

/// An invented ChatGPT account (`specs/Chat-History-Sync-State.md` §4.1.2).
const ACCOUNT_ID: &str = "user-Ex4mpleAcc0untIdFsa12000a";

/// One member of one organization.
#[derive(Clone, Debug)]
struct Member {
    label: &'static str,
    org: String,
    user: String,
}

/// The row of `relation` that `member` owns, as an INSERT naming the tenant
/// `org` and the owner `owner`. Every member's row has the same natural key,
/// so only the leading tenant and owner keep the rows apart. The values are
/// constants and invented ids; nothing here is user input.
fn insert_row(relation: &str, org: &str, owner: &str) -> String {
    let key = format!("id:{ACCOUNT_ID}");
    match relation {
        "chat_backfill_cursors" => format!(
            "INSERT INTO chat_backfill_cursors (provider, profile_name, last_account_key, \
             org_id, owner_user_id) VALUES ('chatgpt', 'profile-fsa12', '{key}', '{org}', \
             '{owner}')"
        ),
        "chat_sync_conversations" => format!(
            "INSERT INTO chat_sync_conversations (provider, account_key, \
             provider_conversation_id, body_state, session_id, org_id, owner_user_id) \
             VALUES ('chatgpt', '{key}', 'conv-fsa12', 'discovered', 'chatgpt:conv-fsa12', \
             '{org}', '{owner}')"
        ),
        "chat_sync_listings" => format!(
            "INSERT INTO chat_sync_listings (provider, account_key, provider_conversation_id, \
             profile_name, account_context, context_rank, last_listed_at, org_id, \
             owner_user_id) VALUES ('chatgpt', '{key}', 'conv-fsa12', 'profile-fsa12', \
             'personal', 0, '2026-11-17T00:00:00Z', '{org}', '{owner}')"
        ),
        "chat_sync_accounts" => format!(
            "INSERT INTO chat_sync_accounts (provider, account_key, account_context, watermark, \
             org_id, owner_user_id) VALUES ('chatgpt', '{key}', 'personal', \
             '2026-11-17T00:00:00Z', '{org}', '{owner}')"
        ),
        "chat_sync_account_throttle" => format!(
            "INSERT INTO chat_sync_account_throttle (provider, account_key, throttled_until, \
             updated_at, org_id, owner_user_id) VALUES ('chatgpt', '{key}', \
             '2026-11-17T01:00:00Z', '2026-11-17T00:00:00Z', '{org}', '{owner}')"
        ),
        "chat_accounts" => format!(
            "INSERT INTO chat_accounts (provider, account_key, provider_account_id, email, \
             first_seen_at, org_id, owner_user_id) VALUES ('chatgpt', '{key}', '{ACCOUNT_ID}', \
             'avery.example@example.test', '2026-11-17T00:00:00Z', '{org}', '{owner}')"
        ),
        "chat_session_aliases" => format!(
            "INSERT INTO chat_session_aliases (old_session_id, session_id, merged_at, org_id, \
             owner_user_id) VALUES ('chatgpt:profile-old:conv-fsa12', 'chatgpt:conv-fsa12', \
             '2026-11-17T00:00:00Z', '{org}', '{owner}')"
        ),
        other => panic!("no fixture row for {other}"),
    }
}

/// How a statement ended, for the assertions and the log.
fn outcome(result: Result<sqlx::any::AnyQueryResult, sqlx::Error>) -> String {
    match result {
        Ok(done) => format!("ok:{}", done.rows_affected()),
        Err(error) => {
            let message = error.to_string();
            if message.contains("row-level security") {
                "rls-refused".to_string()
            } else if message.contains("check constraint") {
                "check-refused".to_string()
            } else if message.contains("permission denied") {
                "permission-denied".to_string()
            } else {
                format!("error:{message}")
            }
        }
    }
}

/// `(org_id, owner_user_id)` of every row of `relation` the transaction sees.
async fn visible_owners(
    tx: &mut sqlx::Transaction<'_, sqlx::Any>,
    relation: &str,
) -> Vec<(String, String)> {
    sqlx::query_as::<_, (String, String)>(&format!(
        "SELECT org_id, owner_user_id FROM {relation} ORDER BY org_id, owner_user_id"
    ))
    .fetch_all(&mut **tx)
    .await
    .unwrap_or_else(|error| panic!("read {relation}: {error}"))
}

/// Run `statement` in a fresh transaction signed for `member`, and roll it
/// back: a refused statement aborts its transaction, and an accepted probe
/// must not change what the later checks see.
async fn probe(db: &Database, member: &Member, statement: &str) -> String {
    let mut tx = db
        .begin_tenant_member_tx(&member.org, &member.user)
        .await
        .unwrap_or_else(|error| panic!("sign a transaction for {}: {error}", member.label));
    let result = sqlx::query(statement).execute(&mut *tx).await;
    let _ = tx.rollback().await;
    outcome(result)
}

#[tokio::test]
async fn sync_state_is_scoped_to_the_tenant_and_the_member_under_the_request_login() {
    let mut log = FailureLog::new(
        "chat-history-sync-state-tenant-pg",
        "sync-state-tenant-and-member-scope",
    );
    sqlx::any::install_default_drivers();
    let admin_url = std::env::var("DATABASE_URL")
        .ok()
        .filter(|url| url.starts_with("postgres://") || url.starts_with("postgresql://"))
        .unwrap_or_else(|| {
            panic!(
                "DATABASE_URL must name the real ephemeral PostgreSQL (`just \
                 test-rust-package-focused ah-rest-server --test \
                 chat_history_sync_state_tenant_pg` provisions one); refusing a vacuous pass"
            )
        });
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let database = format!("ahfsa12_sync_{suffix}");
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
    let mut fixture = HostedFixture::with_database(
        std::path::Path::new("target/test-logs/ah-rest-server/chat-history-sync-state-tenant-pg"),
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

    // The catalog posture of each relation.
    let request_role = names.request.clone();
    for relation in RELATIONS {
        let (rls, forced): (bool, bool) = sqlx::query_as(
            "SELECT relrowsecurity, relforcerowsecurity FROM pg_catalog.pg_class \
             WHERE oid = to_regclass('public.' || $1)",
        )
        .bind(relation)
        .fetch_one(&owner)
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
        .fetch_all(&owner)
        .await
        .unwrap_or_else(|error| panic!("read the policies of {relation}: {error}"))
        .into_iter()
        // A text `org_id` deparses without its no-op `::text` cast.
        .map(|policy: String| policy.replace("org_id::text=", "org_id="))
        .collect();
        let sec = &names.sec_schema;
        let owner_expr = format!("owner_user_id={sec}.current_user_id");
        let tenant_expr = format!("org_id={sec}.current_org_id");
        let maintenance_expr = "current_setting'ah.maintenance'::text,true='on'::text";
        let mut expected = vec![
            format!("ah_history_owner|*|restrictive|{request_role}|{owner_expr}|{owner_expr}"),
            format!(
                "ah_maintenance_read|r|permissive|{}|{maintenance_expr}|-",
                names.maintenance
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
        .fetch_all(&owner)
        .await
        .unwrap_or_else(|error| panic!("read the request privileges on {relation}: {error}"));
        assert_eq!(
            privileges,
            ["DELETE", "INSERT", "SELECT", "UPDATE"],
            "{relation}: the request role's privileges"
        );
    }
    log.record(format_args!(
        "posture of the seven relations is the converged one"
    ));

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
    let identity: String = sqlx::query_scalar("SELECT session_user::text")
        .fetch_one(db.pool())
        .await
        .expect("read the serving identity");
    assert_eq!(
        identity, names.request,
        "the statements run as the request login"
    );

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

    // The member transaction re-checks membership (FSA12, manager decision
    // 2026-11-17): every member holds an active membership of its active
    // organization, written as the migration owner into the platform catalog.
    for org in [&org_a, &org_b] {
        sqlx::query(&format!(
            "INSERT INTO {}.orgs (id, name, slug, status, plan) \
             VALUES ($1::uuid, $2, $3, 'active', 'team')",
            names.schema
        ))
        .bind(org)
        .bind(format!("fsa12-org-{org}"))
        .bind(format!("fsa12-{org}"))
        .execute(&owner)
        .await
        .expect("create an invented organization");
    }
    for member in &members {
        seed_active_member(&owner, &names.schema, member).await;
    }

    // Each member writes its row of every relation, with the same natural key.
    for member in &members {
        let mut tx = db
            .begin_tenant_member_tx(&member.org, &member.user)
            .await
            .expect("sign a member transaction");
        for relation in RELATIONS {
            sqlx::query(&insert_row(relation, &member.org, &member.user))
                .execute(&mut *tx)
                .await
                .unwrap_or_else(|error| {
                    panic!("{} writes its own {relation} row: {error}", member.label)
                });
        }
        tx.commit().await.expect("commit the member's rows");
    }
    log.record(format_args!("three members wrote one row of each relation"));

    // Each member reads exactly its own rows.
    for member in &members {
        let mut tx = db
            .begin_tenant_member_tx(&member.org, &member.user)
            .await
            .expect("sign a member transaction");
        for relation in RELATIONS {
            assert_eq!(
                visible_owners(&mut tx, relation).await,
                [(member.org.clone(), member.user.clone())],
                "{} sees only its own {relation} row",
                member.label
            );
        }
        let _ = tx.rollback().await;
    }

    // Signed for the organization alone, or not signed: nothing.
    for (label, tx) in [
        (
            "organization-only",
            db.begin_tenant_tx(&org_a).await.expect("sign for org A"),
        ),
        (
            "unsigned",
            db.pool().begin().await.expect("an unsigned transaction"),
        ),
    ] {
        let mut tx = tx;
        for relation in RELATIONS {
            assert_eq!(
                visible_owners(&mut tx, relation).await,
                Vec::<(String, String)>::new(),
                "a {label} transaction sees no {relation} row"
            );
        }
        let _ = tx.rollback().await;
    }

    // Refusals.
    for relation in RELATIONS {
        // Another tenant, or another member, named by the member's own write.
        // PostgreSQL applies the policies' WITH CHECK to a new row before it
        // inserts it into any index, so the refusal is the policies' even
        // where the row's key already exists.
        let observed = [
            (
                "a1 writes a row of org B",
                probe(&db, &a1, &insert_row(relation, &org_b, &a1.user)).await,
            ),
            (
                "a1 writes a row of a2",
                probe(&db, &a1, &insert_row(relation, &org_a, &a2.user)).await,
            ),
            (
                "a1 writes a row of b1",
                probe(&db, &a1, &insert_row(relation, &org_b, &b1.user)).await,
            ),
            // A row copied out of a1's transaction, unchanged.
            (
                "a1's row copied into a2's transaction",
                probe(&db, &a2, &insert_row(relation, &org_a, &a1.user)).await,
            ),
            (
                "a1's row copied into b1's transaction",
                probe(&db, &b1, &insert_row(relation, &org_a, &a1.user)).await,
            ),
            // Moving a row to another member or tenant.
            (
                "a1 gives its row to a2",
                probe(
                    &db,
                    &a1,
                    &format!("UPDATE {relation} SET owner_user_id = '{}'", a2.user),
                )
                .await,
            ),
            (
                "a1 moves its row to org B",
                probe(
                    &db,
                    &a1,
                    &format!("UPDATE {relation} SET org_id = '{org_b}'"),
                )
                .await,
            ),
        ];
        for (case, result) in &observed {
            log.record(format_args!("{relation}: {case}: {result}"));
            assert_eq!(
                result, "rls-refused",
                "{relation}: {case} is refused by the policies"
            );
        }
        // A row owned by `''` (tenant-wide) is refused, by the owner policy or
        // the CHECK, whichever PostgreSQL evaluates first.
        let tenant_wide = probe(&db, &a1, &insert_row(relation, &org_a, "")).await;
        log.record(format_args!(
            "{relation}: a1 writes a tenant-wide row: {tenant_wide}"
        ));
        assert!(
            tenant_wide == "rls-refused" || tenant_wide == "check-refused",
            "{relation}: a row owned by '' is refused: {tenant_wide}"
        );
        // An unfiltered UPDATE and DELETE reach the member's own row only.
        assert_eq!(
            probe(&db, &a1, &format!("UPDATE {relation} SET org_id = org_id")).await,
            "ok:1",
            "{relation}: a1's UPDATE reaches its own row only"
        );
        assert_eq!(
            probe(&db, &a1, &format!("DELETE FROM {relation}")).await,
            "ok:1",
            "{relation}: a1's DELETE reaches its own row only"
        );
    }

    // Nothing above changed another member's rows.
    for member in &members {
        let mut tx = db
            .begin_tenant_member_tx(&member.org, &member.user)
            .await
            .expect("sign a member transaction");
        for relation in RELATIONS {
            assert_eq!(
                visible_owners(&mut tx, relation).await.len(),
                1,
                "{} still has its {relation} row",
                member.label
            );
        }
        let _ = tx.rollback().await;
    }
    log.record(format_args!(
        "every cross-tenant and cross-member write was refused; own rows only"
    ));

    // A removed membership ends access at once: the next member transaction
    // is refused, while another member of the same organization keeps it.
    sqlx::query(&format!(
        "UPDATE {}.org_members SET status = 'removed' WHERE user_id = $1",
        names.schema
    ))
    .bind(&a2.user)
    .execute(&owner)
    .await
    .expect("remove a2's membership");
    match db.begin_tenant_member_tx(&a2.org, &a2.user).await {
        Err(ah_local_db::Error::MembershipInactive) => {}
        Err(other) => panic!("a removed member got another error: {other}"),
        Ok(_) => panic!("a removed member opened a member transaction"),
    }
    db.begin_tenant_member_tx(&a1.org, &a1.user)
        .await
        .expect("a1 keeps its membership")
        .rollback()
        .await
        .expect("roll back");
    log.record(format_args!(
        "a removed membership refuses the member transaction; others are unaffected"
    ));

    db.pool().close().await;
    owner.close().await;
    fixture.release().await;
}

/// A user and its active membership of `member.org`, as the migration owner.
/// `users.email_verified` is a boolean or an integer depending on the
/// prepared storage, as in `hosted_boot_pg`.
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
    .bind(format!("{}@fsa12.example.test", member.label))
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
