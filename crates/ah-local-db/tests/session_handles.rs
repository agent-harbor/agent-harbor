// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session handles in the store (`specs/Session-Handles.md` SH-AREQ1,
//! SH-AREQ3, SH-AREQ5; milestone M2 of
//! `milestones/2026-11-06-Session-Handles.milestones.org`).
//!
//! Every test runs against a real SQLite database file, migrated from
//! genesis, through the production write path (`SessionStore::insert`), so
//! the claim, the partial unique indexes and the transaction rollback are
//! the ones a daemon runs. Nothing is mocked.

#[path = "support/test_log.rs"]
mod test_log;

use ah_domain_types::session_handle::{HandleScopeKind, SessionName};
use ah_local_db::session_handles::{HandleRequest, NameConflict, ReleaseReason, SessionHandles};
use ah_local_db::{Database, Error, PoolConfig, SessionRecord, SessionStore, TenantContext};
use test_log::TestLog;

const HOST: &str = "fleet-host-1";
const ORG: &str = ah_local_db::DEFAULT_TENANT_ID;

fn fresh_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn name(text: &str) -> SessionName {
    SessionName::parse(text).expect("test names are valid")
}

/// The `runtime_config` a launch writes: the host its session names, and the
/// name and `--replace` it asked for.
fn config(requested: Option<&str>, replace: bool, conflict: Option<&str>) -> String {
    let mut map = serde_json::json!({ "workspace": { "host": HOST } });
    if let Some(requested) = requested {
        map["session_name"] = serde_json::json!(requested);
    }
    if replace {
        map["session_name_replace"] = serde_json::json!(true);
    }
    if let Some(conflict) = conflict {
        map["session_name_conflict"] = serde_json::json!(conflict);
    }
    map.to_string()
}

fn record(id: &str, status: &str, runtime_config: String) -> SessionRecord {
    let mut record = SessionRecord::new(id, status, "2026-11-06T08:00:00Z");
    record.runtime_config = Some(runtime_config);
    record
}

struct Fixture {
    _dir: tempfile::TempDir,
    db: Database,
    log: TestLog,
}

impl Fixture {
    async fn new(test: &str) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Database::open_sqlite_path(&dir.path().join("state.db"), &PoolConfig::default())
            .await
            .expect("open SQLite");
        Self {
            _dir: dir,
            db,
            log: TestLog::new(test),
        }
    }

    fn store(&self) -> SessionStore {
        SessionStore::new(self.db.pool(), &TenantContext::default())
    }

    async fn insert(&mut self, record: &SessionRecord) -> ah_local_db::Result<()> {
        let result = self.store().insert(record).await;
        self.log.record(format!(
            "insert {} -> {:?}",
            record.id,
            result.as_ref().err()
        ));
        result
    }

    async fn current(&self, id: &str) -> Option<ah_local_db::session_handles::HandleBinding> {
        let mut conn = self.db.pool().acquire().await.expect("connection");
        SessionHandles::current_for(&mut conn, ORG, id).await.expect("read the binding")
    }

    async fn current_name(&self, id: &str) -> Option<String> {
        self.current(id).await.map(|binding| binding.handle.name.to_string())
    }
}

#[tokio::test]
async fn sh_areq1_insert_claims_the_requested_name() {
    let mut fx = Fixture::new("sh_areq1_insert_claims_the_requested_name").await;
    let id = fresh_id();
    fx.insert(&record(
        &id,
        "running",
        config(Some("webui-term@agent-upgrades"), false, None),
    ))
    .await
    .expect("insert");
    let binding = fx.current(&id).await.expect("the session holds a handle");
    assert_eq!(binding.handle.scope, HandleScopeKind::Host);
    assert_eq!(
        binding.handle.full(),
        "fleet-host-1:webui-term@agent-upgrades"
    );
    assert!(binding.requested);
    assert!(binding.is_current());
}

#[tokio::test]
async fn sh_areq1_unnamed_insert_gets_a_generated_name() {
    let mut fx = Fixture::new("sh_areq1_unnamed_insert_gets_a_generated_name").await;
    let id = fresh_id();
    fx.insert(&record(&id, "running", config(None, false, None)))
        .await
        .expect("insert");
    let binding = fx.current(&id).await.expect("a generated handle");
    assert!(!binding.requested);
    assert_eq!(binding.handle.name.as_str().split('-').count(), 3);
    assert_eq!(binding.handle.qualifier, HOST);

    // A session with no runtime_config at all is named after this machine.
    let bare = fresh_id();
    fx.insert(&SessionRecord::new(
        &bare,
        "running",
        "2026-11-06T08:00:00Z",
    ))
    .await
    .expect("insert");
    let binding = fx.current(&bare).await.expect("a generated handle");
    assert!(!binding.handle.qualifier.is_empty());
}

#[tokio::test]
async fn sh_areq1_reinsert_keeps_the_handle() {
    let mut fx = Fixture::new("sh_areq1_reinsert_keeps_the_handle").await;
    let id = fresh_id();
    fx.insert(&record(&id, "running", config(None, false, None)))
        .await
        .expect("insert");
    let first = fx.current(&id).await.expect("handle");
    // A detached launch writes its row a second time, from the child.
    fx.insert(&record(&id, "running", config(None, false, None)))
        .await
        .expect("re-insert");
    let second = fx.current(&id).await.expect("handle");
    assert_eq!(first, second);
    let mut conn = fx.db.pool().acquire().await.unwrap();
    assert_eq!(
        SessionHandles::history(&mut conn, ORG, &id).await.unwrap().len(),
        1
    );
}

#[tokio::test]
async fn sh_areq1_child_session_has_no_handle_of_its_own() {
    let mut fx = Fixture::new("sh_areq1_child_session_has_no_handle_of_its_own").await;
    let parent = fresh_id();
    fx.insert(&record(
        &parent,
        "running",
        config(Some("review-2"), false, None),
    ))
    .await
    .expect("insert parent");
    let child = format!("{parent}.corner-cases");
    fx.insert(&record(
        &child,
        "running",
        config(Some("review-2"), false, None),
    ))
    .await
    .expect("a child never conflicts over a name");
    assert_eq!(fx.current(&child).await, None);
    assert_eq!(fx.current_name(&parent).await.as_deref(), Some("review-2"));
}

#[tokio::test]
async fn sh_areq3_generated_names_are_unique_in_scope() {
    let mut fx = Fixture::new("sh_areq3_generated_names_are_unique_in_scope").await;
    // Force collisions: an entropy source that repeats each value twice
    // makes every second draw hit the name the previous claim took.
    let mut names = std::collections::HashSet::new();
    let ids: Vec<String> = (0..40).map(|_| fresh_id()).collect();
    for id in &ids {
        fx.insert(&SessionRecord::new(id, "running", "2026-11-06T08:00:00Z"))
            .await
            .unwrap();
    }
    let mut conn = fx.db.pool().acquire().await.unwrap();
    let mut counter = 0u64;
    let mut repeating = move || {
        counter += 1;
        counter / 2
    };
    let request = HandleRequest {
        scope: HandleScopeKind::Host,
        qualifier: "collision-host".to_string(),
        name: None,
        replace: false,
        on_conflict: NameConflict::Refuse,
    };
    for id in &ids {
        // Release the default-host binding so the session can claim anew in
        // the test scope.
        sqlx::query("DELETE FROM session_handles WHERE session_id = ?")
            .bind(id)
            .execute(&mut *conn)
            .await
            .unwrap();
        let binding = SessionHandles::claim_on(&mut conn, ORG, id, &request, &mut repeating)
            .await
            .expect("claim")
            .expect("a top-level session gets a handle");
        assert!(
            names.insert(binding.handle.name.clone()),
            "{} twice",
            binding.handle.name
        );
    }
    fx.log.record(format!("{} distinct names", names.len()));
}

#[tokio::test]
async fn sh_areq5_live_duplicate_is_refused() {
    let mut fx = Fixture::new("sh_areq5_live_duplicate_is_refused").await;
    let holder = fresh_id();
    fx.insert(&record(
        &holder,
        "running",
        config(Some("tmux-buttons"), false, None),
    ))
    .await
    .unwrap();
    let second = fresh_id();
    let error = fx
        .insert(&record(
            &second,
            "running",
            config(Some("tmux-buttons"), false, None),
        ))
        .await
        .expect_err("a held name is refused");
    match error {
        Error::SessionNameHeld {
            name,
            holder_session_id,
        } => {
            assert_eq!(name, "tmux-buttons");
            assert_eq!(holder_session_id, holder);
        }
        other => panic!("expected SessionNameHeld, got {other:?}"),
    }
    // Nothing was written: no session row, no binding.
    assert!(fx.store().get(&second).await.unwrap().is_none());
    assert_eq!(fx.current(&second).await, None);

    // The pre-launch check names the same holder.
    let mut conn = fx.db.pool().acquire().await.unwrap();
    let request = HandleRequest::from_runtime_config(Some(&config(None, false, None)));
    assert_eq!(
        SessionHandles::live_holder(&mut conn, ORG, &second, &request, &name("tmux-buttons"))
            .await
            .unwrap(),
        Some(holder.clone())
    );
    // A server registering another machine's session gives it a generated
    // name instead of refusing.
    drop(conn);
    let registered = fresh_id();
    fx.insert(&record(
        &registered,
        "running",
        config(Some("tmux-buttons"), false, Some("generate")),
    ))
    .await
    .expect("a registration is never refused over a name");
    let binding = fx.current(&registered).await.expect("handle");
    assert_ne!(binding.handle.name.as_str(), "tmux-buttons");
    assert!(!binding.requested);
    assert_eq!(
        fx.current_name(&holder).await.as_deref(),
        Some("tmux-buttons")
    );
}

#[tokio::test]
async fn sh_areq5_replace_moves_the_handle_and_records_history() {
    let mut fx = Fixture::new("sh_areq5_replace_moves_the_handle_and_records_history").await;
    let old = fresh_id();
    fx.insert(&record(
        &old,
        "running",
        config(Some("m-dev@main-manager"), false, None),
    ))
    .await
    .unwrap();
    let new = fresh_id();
    fx.insert(&record(
        &new,
        "running",
        config(Some("m-dev@main-manager"), true, None),
    ))
    .await
    .expect("--replace takes the name over");
    assert_eq!(
        fx.current_name(&new).await.as_deref(),
        Some("m-dev@main-manager")
    );
    assert_eq!(fx.current(&old).await, None);

    let mut conn = fx.db.pool().acquire().await.unwrap();
    let old_history = SessionHandles::history(&mut conn, ORG, &old).await.unwrap();
    assert_eq!(old_history.len(), 1);
    assert_eq!(
        old_history[0].released.as_ref().map(|(_, reason)| *reason),
        Some(ReleaseReason::Replaced)
    );
    // The full handle names the new holder; the old session is superseded.
    let resolved = SessionHandles::resolve_full(&mut conn, ORG, HOST, &name("m-dev@main-manager"))
        .await
        .unwrap()
        .expect("resolves");
    assert_eq!(resolved.session_id, new);
    assert!(resolved.is_current());
}

#[tokio::test]
async fn sh_areq5_ended_holder_releases_its_name() {
    let mut fx = Fixture::new("sh_areq5_ended_holder_releases_its_name").await;
    let ended = fresh_id();
    fx.insert(&record(
        &ended,
        "running",
        config(Some("nightly"), false, None),
    ))
    .await
    .unwrap();
    // The session ends (an upsert of its row with a terminal status).
    fx.insert(&record(
        &ended,
        "completed",
        config(Some("nightly"), false, None),
    ))
    .await
    .unwrap();
    let mut conn = fx.db.pool().acquire().await.unwrap();
    // An ended holder resolves, superseded, until someone else takes the name.
    let before = SessionHandles::resolve_full(&mut conn, ORG, HOST, &name("nightly"))
        .await
        .unwrap()
        .expect("resolves");
    assert_eq!(before.session_id, ended);
    drop(conn);

    let next = fresh_id();
    fx.insert(&record(
        &next,
        "running",
        config(Some("nightly"), false, None),
    ))
    .await
    .expect("an ended holder does not keep its name");
    assert_eq!(fx.current_name(&next).await.as_deref(), Some("nightly"));
    let mut conn = fx.db.pool().acquire().await.unwrap();
    let history = SessionHandles::history(&mut conn, ORG, &ended).await.unwrap();
    assert_eq!(
        history[0].released.as_ref().map(|(_, reason)| *reason),
        Some(ReleaseReason::HolderEnded)
    );
    // A short handle held in two scopes is ambiguous.
    let other_host = fresh_id();
    drop(conn);
    let mut other =
        serde_json::from_str::<serde_json::Value>(&config(Some("nightly"), false, None)).unwrap();
    other["workspace"]["host"] = serde_json::json!("fleet-host-2");
    fx.insert(&record(&other_host, "running", other.to_string())).await.unwrap();
    let mut conn = fx.db.pool().acquire().await.unwrap();
    let short = SessionHandles::resolve_short(&mut conn, ORG, &name("nightly")).await.unwrap();
    let mut holders: Vec<String> = short.iter().map(|b| b.handle.full()).collect();
    holders.sort();
    assert_eq!(
        holders,
        vec!["fleet-host-1:nightly", "fleet-host-2:nightly"]
    );
}

#[tokio::test]
async fn sh_areq8_rename_moves_the_handle_in_the_store() {
    let mut fx = Fixture::new("sh_areq8_rename_moves_the_handle_in_the_store").await;
    let a = fresh_id();
    let b = fresh_id();
    fx.insert(&record(&a, "running", config(Some("alpha"), false, None)))
        .await
        .unwrap();
    fx.insert(&record(&b, "running", config(Some("beta"), false, None)))
        .await
        .unwrap();
    let mut conn = fx.db.pool().acquire().await.unwrap();
    let renamed = SessionHandles::rename_on(&mut conn, ORG, &a, &name("gamma"), false)
        .await
        .expect("rename");
    assert_eq!(renamed.handle.name.as_str(), "gamma");
    let error = SessionHandles::rename_on(&mut conn, ORG, &a, &name("beta"), false)
        .await
        .expect_err("a held name is refused");
    assert!(matches!(error, Error::SessionNameHeld { .. }), "{error:?}");
    drop(conn);
    // The refused rename changed nothing.
    assert_eq!(fx.current_name(&a).await.as_deref(), Some("gamma"));
    let mut conn = fx.db.pool().acquire().await.unwrap();
    let history = SessionHandles::history(&mut conn, ORG, &a).await.unwrap();
    let names: Vec<&str> = history.iter().map(|b| b.handle.name.as_str()).collect();
    assert_eq!(names, vec!["alpha", "gamma"]);
}

// Regressions found by the M1/M2 adversarial review.

#[tokio::test]
async fn sh_areq5_reupsert_of_a_superseded_session_neither_fails_nor_steals() {
    let mut fx =
        Fixture::new("sh_areq5_reupsert_of_a_superseded_session_neither_fails_nor_steals").await;
    let old = fresh_id();
    let new = fresh_id();
    // Both launches ask for the window's name with --replace, as `ai`
    // relaunching in the same tmux window does.
    fx.insert(&record(
        &old,
        "running",
        config(Some("win@mgr"), true, None),
    ))
    .await
    .unwrap();
    fx.insert(&record(
        &new,
        "running",
        config(Some("win@mgr"), true, None),
    ))
    .await
    .unwrap();
    // The old session's row is written again: it ends.
    fx.insert(&record(
        &old,
        "completed",
        config(Some("win@mgr"), true, None),
    ))
    .await
    .expect("a superseded session's row can still be written");
    assert_eq!(fx.current_name(&new).await.as_deref(), Some("win@mgr"));
    assert_eq!(fx.current(&old).await, None);
    // Without --replace, the old row's write is not refused either.
    fx.insert(&record(
        &old,
        "completed",
        config(Some("win@mgr"), false, None),
    ))
    .await
    .expect("no refusal on a re-write");
    let mut conn = fx.db.pool().acquire().await.unwrap();
    assert_eq!(
        SessionHandles::history(&mut conn, ORG, &old).await.unwrap().len(),
        1
    );
    assert_eq!(
        SessionHandles::history(&mut conn, ORG, &new).await.unwrap().len(),
        1
    );
}

#[tokio::test]
async fn sh_areq1_requested_name_upgrades_an_earlier_generated_one() {
    let mut fx = Fixture::new("sh_areq1_requested_name_upgrades_an_earlier_generated_one").await;
    let id = fresh_id();
    // A component that knows nothing of the launch writes the row first.
    fx.insert(&SessionRecord::new(&id, "running", "2026-11-06T08:00:00Z"))
        .await
        .unwrap();
    let generated = fx.current(&id).await.expect("a generated handle");
    assert!(!generated.requested);
    // Then the launch's own row, carrying --name.
    fx.insert(&record(
        &id,
        "running",
        config(Some("late-name"), false, None),
    ))
    .await
    .unwrap();
    let binding = fx.current(&id).await.expect("handle");
    assert_eq!(binding.handle.name.as_str(), "late-name");
    assert!(binding.requested);
    // A requested name is never replaced by a later write's request.
    fx.insert(&record(
        &id,
        "running",
        config(Some("other-name"), false, None),
    ))
    .await
    .unwrap();
    assert_eq!(fx.current_name(&id).await.as_deref(), Some("late-name"));
}

#[tokio::test]
async fn sh_areq7_short_handle_prefers_live_holders_and_flags_superseded() {
    let mut fx =
        Fixture::new("sh_areq7_short_handle_prefers_live_holders_and_flags_superseded").await;
    let with_host = |requested: &str, host: &str| {
        let mut value: serde_json::Value =
            serde_json::from_str(&config(Some(requested), false, None)).unwrap();
        value["workspace"]["host"] = serde_json::json!(host);
        value.to_string()
    };
    let live = fresh_id();
    let ended = fresh_id();
    fx.insert(&record(&live, "running", with_host("probe", "host-a")))
        .await
        .unwrap();
    fx.insert(&record(&ended, "running", with_host("probe", "host-b")))
        .await
        .unwrap();
    fx.insert(&record(&ended, "completed", with_host("probe", "host-b")))
        .await
        .unwrap();
    let mut conn = fx.db.pool().acquire().await.unwrap();
    let short = SessionHandles::resolve_short(&mut conn, ORG, &name("probe")).await.unwrap();
    assert_eq!(short.len(), 1, "only the live holder counts: {short:?}");
    assert_eq!(short[0].session_id, live);
    assert!(!short[0].is_superseded());
    // A full handle whose holder ended resolves to it, flagged superseded.
    let full = SessionHandles::resolve_full(&mut conn, ORG, "host-b", &name("probe"))
        .await
        .unwrap()
        .expect("resolves");
    assert_eq!(full.session_id, ended);
    assert!(full.is_superseded());
    // With no live holder anywhere, the short handle names the last holder.
    drop(conn);
    fx.insert(&record(&live, "completed", with_host("probe", "host-a")))
        .await
        .unwrap();
    let mut conn = fx.db.pool().acquire().await.unwrap();
    let short = SessionHandles::resolve_short(&mut conn, ORG, &name("probe")).await.unwrap();
    assert_eq!(short.len(), 1, "{short:?}");
    assert!(short[0].is_superseded());
    // Qualifiers match case-insensitively, as host names do.
    assert!(
        SessionHandles::resolve_full(&mut conn, ORG, "HOST-A", &name("probe"))
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn sh_areq1_dotted_id_without_a_parent_is_not_a_child() {
    let mut fx = Fixture::new("sh_areq1_dotted_id_without_a_parent_is_not_a_child").await;
    let id = "imported.session-1".to_string();
    fx.insert(&record(&id, "running", config(Some("dotted"), false, None)))
        .await
        .unwrap();
    assert_eq!(fx.current_name(&id).await.as_deref(), Some("dotted"));
}

#[tokio::test]
async fn sh_areq3_production_entropy_reaches_odd_numbers() {
    // The generator's number comes from the entropy's low bits; a source
    // with a fixed bit there (a UUID's version nibble) would halve the
    // name space.
    let numbers: std::collections::HashSet<u32> = (0..2_000)
        .map(|_| {
            let name = ah_domain_types::session_handle::generated_name(
                ah_local_db::session_handles::random_entropy(),
            );
            name.as_str().rsplit('-').next().unwrap().parse().unwrap()
        })
        .collect();
    assert!(
        numbers.iter().any(|n| n % 2 == 1),
        "only even numbers: {numbers:?}"
    );
    assert!(numbers.len() > 80, "{} distinct numbers", numbers.len());
}

#[tokio::test]
async fn sh_areq3_generated_names_avoid_names_with_history() {
    let mut fx = Fixture::new("sh_areq3_generated_names_avoid_names_with_history").await;
    let first = fresh_id();
    fx.insert(&SessionRecord::new(
        &first,
        "running",
        "2026-11-06T08:00:00Z",
    ))
    .await
    .unwrap();
    fx.insert(&SessionRecord::new(
        &first,
        "completed",
        "2026-11-06T08:00:00Z",
    ))
    .await
    .unwrap();
    let quoted = fx.current(&first).await.expect("handle").handle;
    // A draw that lands on the ended session's name moves on, so a name
    // already quoted in logs keeps naming the session it named.
    let target = fresh_id();
    fx.insert(&SessionRecord::new(
        &target,
        "running",
        "2026-11-06T08:00:00Z",
    ))
    .await
    .unwrap();
    let mut conn = fx.db.pool().acquire().await.unwrap();
    sqlx::query("DELETE FROM session_handles WHERE session_id = ?")
        .bind(&target)
        .execute(&mut *conn)
        .await
        .unwrap();
    let quoted_entropy = (0u64..)
        .find(|e| ah_domain_types::session_handle::generated_name(*e) == quoted.name)
        .expect("every generated name has an entropy");
    let mut draws = vec![quoted_entropy + 1, quoted_entropy].into_iter();
    let mut entropy = move || draws.next_back().unwrap_or(7);
    let request = HandleRequest {
        scope: HandleScopeKind::Host,
        qualifier: quoted.qualifier.clone(),
        name: None,
        replace: false,
        on_conflict: NameConflict::Refuse,
    };
    let binding = SessionHandles::claim_on(&mut conn, ORG, &target, &request, &mut entropy)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(binding.handle.name, quoted.name);
}

#[tokio::test]
async fn sh_areq8_rename_of_a_superseded_live_session_claims_a_name() {
    let mut fx = Fixture::new("sh_areq8_rename_of_a_superseded_live_session_claims_a_name").await;
    let old = fresh_id();
    let new = fresh_id();
    fx.insert(&record(
        &old,
        "running",
        config(Some("shared"), false, None),
    ))
    .await
    .unwrap();
    fx.insert(&record(&new, "running", config(Some("shared"), true, None)))
        .await
        .unwrap();
    let mut conn = fx.db.pool().acquire().await.unwrap();
    let renamed = SessionHandles::rename_on(&mut conn, ORG, &old, &name("fresh"), false)
        .await
        .expect("a live session without a handle can take a new name");
    assert_eq!(renamed.handle.name.as_str(), "fresh");
    assert_eq!(renamed.handle.qualifier, HOST);
    // An ended session cannot be renamed.
    drop(conn);
    fx.insert(&record(
        &old,
        "completed",
        config(Some("shared"), false, None),
    ))
    .await
    .unwrap();
    let mut conn = fx.db.pool().acquire().await.unwrap();
    let error = SessionHandles::rename_on(&mut conn, ORG, &old, &name("again"), false)
        .await
        .expect_err("ended sessions are not renamed");
    assert!(matches!(error, Error::Conflict(_)), "{error:?}");
}
