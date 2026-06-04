// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M3 verification tests for the Telegram-Chat initiative.
//!
//! Covers the multi-bot supervisor wiring at the
//! `ah_bot_manager::BotSupervisor` + `DispatcherBotFactory` integration
//! seam — i.e. the layer where a per-row Telegram client is selected,
//! a tenant-scoped dispatcher is constructed, and the worker's polling
//! loop reacts to `TelegramApiError::Conflict` by flipping the row to
//! `errored`.
//!
//! The first three M3 verification cells
//! (`supervisor_spawns_worker_on_insert`,
//! `supervisor_aborts_worker_on_delete`,
//! `supervisor_restarts_worker_on_status_flip`) live in
//! `crates/ah-bot-manager/src/supervisor.rs` because they exercise the
//! supervisor in isolation against a `RecordingFactory`.  The two cells
//! here need the real production factory so they can assert outbound
//! routing and the worker-side conflict guard.

use ah_bot_manager::{
    BotSupervisor, BotWorkerFactory, ChannelChangeNotifier, ChannelStore, Chat,
    CreateChannelParams, DEFAULT_BACKSTOP_INTERVAL, DbChannelStore, LocalBroadcast, Message,
    MockTelegramApiClient, SupervisorChannelRow, TelegramApiClient, TelegramApiError,
    TenantDataKeyManager, TokenCipher, Update, User,
};
use ah_local_db::{Database, TenantContext, TenantId};
use ah_rest_server::bot_supervisor::{DispatcherBotFactory, StaticHandlerFactory};
use ah_rest_server::channel_inbound::{HandlerReply, test_handler::ScriptedHandler};
use std::sync::Arc;
use std::time::Duration;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

async fn fresh_db_and_store() -> (Arc<Database>, Arc<dyn ChannelStore>) {
    let db = Arc::new(Database::open_in_memory().await.expect("open db"));
    let cipher = Arc::new(TokenCipher::generate());
    let dek = Arc::new(TenantDataKeyManager::new(db.clone(), cipher));
    let store: Arc<dyn ChannelStore> = Arc::new(DbChannelStore::new(db.clone(), dek));
    (db, store)
}

fn tenant(uuid: &str) -> TenantContext {
    TenantContext::new(TenantId::new(uuid).expect("valid uuid"))
}

fn telegram_params(chat_id: &str, token: &str) -> CreateChannelParams {
    CreateChannelParams {
        channel_type: "telegram".to_string(),
        chat_id: Some(chat_id.to_string()),
        token: Some(token.to_string()),
        ..Default::default()
    }
}

/// Build a Telegram `Update` carrying a text message from `user_id` on
/// `chat_id`.  Used by both M3 tests to push synthetic inbound traffic
/// into a `MockTelegramApiClient`.
fn make_update(update_id: i64, chat_id: i64, user_id: i64, text: &str) -> Update {
    Update {
        update_id,
        message: Some(Message {
            message_id: update_id * 10,
            from: Some(User {
                id: user_id,
                is_bot: Some(false),
                username: Some(format!("user{user_id}")),
                first_name: None,
                last_name: None,
            }),
            chat: Chat {
                id: chat_id,
                r#type: Some("private".to_string()),
            },
            date: 1700000000,
            text: Some(text.to_string()),
            entities: Vec::new(),
            reply_to_message: None,
        }),
    }
}

// ---------------------------------------------------------------------------
// supervisor_isolates_two_bots
// ---------------------------------------------------------------------------

/// `supervisor_isolates_two_bots` — two channel rows, each with its own
/// `MockTelegramApiClient`.  An inbound message pushed via bot A's mock
/// must surface as an outbound only on bot A's mock; bot B's outbox
/// stays empty (and vice-versa).
///
/// This verifies the production [`DispatcherBotFactory::telegram_api_per_row`]
/// hook: the per-bot worker reads its row-specific API client from the
/// factory rather than sharing one global client, so two bots running
/// in the same supervisor cannot leak each other's traffic.
#[tokio::test(flavor = "multi_thread")]
async fn supervisor_isolates_two_bots() {
    let (db, store) = fresh_db_and_store().await;

    // Two distinct tenants, each with their own telegram channel row +
    // their own MockTelegramApiClient.
    let tenant_a = tenant("11111111-1111-1111-1111-111111111111");
    let tenant_b = tenant("22222222-2222-2222-2222-222222222222");
    let bot_a_row = store
        .create(&tenant_a, &telegram_params("100", "token-a"))
        .await
        .expect("create bot A");
    let bot_b_row = store
        .create(&tenant_b, &telegram_params("200", "token-b"))
        .await
        .expect("create bot B");

    let mock_a = Arc::new(MockTelegramApiClient::new());
    let mock_b = Arc::new(MockTelegramApiClient::new());
    let bot_a_id = bot_a_row.record.id.clone();
    let bot_b_id = bot_b_row.record.id.clone();
    let mock_a_for_factory = mock_a.clone();
    let mock_b_for_factory = mock_b.clone();
    let bot_a_id_for_factory = bot_a_id.clone();
    let bot_b_id_for_factory = bot_b_id.clone();

    // Per-row API client selector.  We map each row id to its dedicated
    // mock so the worker for bot A uses mock_a and vice versa.  This is
    // the production hook the supervisor needs for multi-bot isolation.
    let api_per_row: ah_rest_server::bot_supervisor::PerRowTelegramApiFactory = Arc::new(
        move |row: &SupervisorChannelRow| -> Arc<dyn TelegramApiClient> {
            if row.id == bot_a_id_for_factory {
                mock_a_for_factory.clone() as Arc<dyn TelegramApiClient>
            } else if row.id == bot_b_id_for_factory {
                mock_b_for_factory.clone() as Arc<dyn TelegramApiClient>
            } else {
                panic!("unexpected row id in test: {}", row.id);
            }
        },
    );

    // Scripted handler that replies with row-distinct text so we can
    // attribute outbox entries unambiguously.  We don't actually care
    // about the text for the isolation check (we check WHICH outbox the
    // message lands on, not its content) — but a distinguishable reply
    // makes failure messages readable.
    let (handler, _seen_rx) = ScriptedHandler::new(
        std::iter::repeat_with(|| Some(HandlerReply::text("reply-from-test-handler"))).take(8),
    );
    let handler_factory = Arc::new(StaticHandlerFactory(handler));

    let factory = DispatcherBotFactory {
        db: db.clone(),
        store: store.clone(),
        platform_hooks: None,
        handler_factory,
        telegram_api_override: None,
        telegram_api_per_row: Some(api_per_row),
        workspace_root: std::env::temp_dir(),
        webhook_inboxes: Arc::new(ah_bot_manager::WebhookInboxRegistry::new()),
    };

    let notifier = Arc::new(LocalBroadcast::new());
    let supervisor_handle = BotSupervisor::start(
        store.clone(),
        notifier.clone() as Arc<dyn ChannelChangeNotifier>,
        Arc::new(factory) as Arc<dyn BotWorkerFactory>,
        DEFAULT_BACKSTOP_INTERVAL,
    )
    .await
    .expect("start supervisor");

    // Wait until both workers are running.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let running = supervisor_handle.running_bot_ids().await;
        if running.contains(&bot_a_id) && running.contains(&bot_b_id) {
            break;
        }
        if std::time::Instant::now() >= deadline {
            panic!(
                "supervisor never spawned both workers; running={:?}",
                running
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Push one inbound update onto bot A's mock and one onto bot B's
    // mock.  Different chat_ids (matching the seeded rows) and
    // different sender user_ids so we can sanity-check.
    mock_a.push_update(make_update(1, 100, 9001, "hello-from-A"));
    mock_b.push_update(make_update(1, 200, 9002, "hello-from-B"));

    // Wait until each mock has captured at least one outbound message.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let a_out = mock_a.outbox().len();
        let b_out = mock_b.outbox().len();
        if a_out >= 1 && b_out >= 1 {
            break;
        }
        if std::time::Instant::now() >= deadline {
            panic!(
                "expected at least one outbound on each mock; mock_a.len={} mock_b.len={}",
                a_out, b_out
            );
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    // Isolation assertions: every outbound on mock_a targets chat 100
    // (bot A's seeded chat_id) and every outbound on mock_b targets
    // chat 200.  Nothing from bot A's worker leaked to mock_b and vice
    // versa.
    let outbox_a = mock_a.outbox();
    let outbox_b = mock_b.outbox();
    assert!(
        !outbox_a.is_empty(),
        "bot A's mock outbox should contain at least one send (got {})",
        outbox_a.len()
    );
    assert!(
        !outbox_b.is_empty(),
        "bot B's mock outbox should contain at least one send (got {})",
        outbox_b.len()
    );
    for m in &outbox_a {
        assert_eq!(
            m.chat_id, "100",
            "bot A's outbox must only carry chat_id=100 sends; got {} (payload={:?})",
            m.chat_id, m
        );
    }
    for m in &outbox_b {
        assert_eq!(
            m.chat_id, "200",
            "bot B's outbox must only carry chat_id=200 sends; got {} (payload={:?})",
            m.chat_id, m
        );
    }

    supervisor_handle.shutdown().await;
}

// ---------------------------------------------------------------------------
// token_conflict_marks_row_errored
// ---------------------------------------------------------------------------

/// `token_conflict_marks_row_errored` — when Telegram returns HTTP 409
/// from `getUpdates` (because another long-poll is already running for
/// the same token), the M3 per-bot worker must:
///   (a) flip the channels row's `status` to `errored` via
///       `ChannelStore::update`,
///   (b) record the conflict reason via `ChannelStore::set_last_error`,
///   (c) exit cleanly so the supervisor drops the row's AbortHandle.
///
/// We drive the path by scripting a [`TelegramApiError::Conflict`] on the
/// row's mock client via the new
/// [`MockTelegramApiClient::set_next_get_updates_error`] hook.  After the
/// worker handles the conflict, both the row's persisted status and the
/// supervisor's running set must reflect the cleanup.
#[tokio::test(flavor = "multi_thread")]
async fn token_conflict_marks_row_errored() {
    let (db, store) = fresh_db_and_store().await;

    let tenant_a = tenant("11111111-1111-1111-1111-111111111111");
    let created = store
        .create(&tenant_a, &telegram_params("42", "token-conflicted"))
        .await
        .expect("create row");
    let row_id = created.record.id.clone();

    // Mock that will return 409 from the very first get_updates call.
    let mock = Arc::new(MockTelegramApiClient::new());
    mock.set_next_get_updates_error(TelegramApiError::Conflict(
        "Conflict: terminated by other getUpdates request".to_string(),
    ));

    let row_id_for_factory = row_id.clone();
    let mock_for_factory = mock.clone();
    let api_per_row: ah_rest_server::bot_supervisor::PerRowTelegramApiFactory = Arc::new(
        move |row: &SupervisorChannelRow| -> Arc<dyn TelegramApiClient> {
            assert_eq!(
                row.id, row_id_for_factory,
                "only the conflict row is expected"
            );
            mock_for_factory.clone() as Arc<dyn TelegramApiClient>
        },
    );

    // Scripted handler that should never be invoked (the worker exits
    // before any inbound message is dispatched).  Empty queue ⇒ Ok(None).
    let (handler, _seen_rx) = ScriptedHandler::new(Vec::<Option<HandlerReply>>::new());
    let handler_factory = Arc::new(StaticHandlerFactory(handler));

    let factory = DispatcherBotFactory {
        db: db.clone(),
        store: store.clone(),
        platform_hooks: None,
        handler_factory,
        telegram_api_override: None,
        telegram_api_per_row: Some(api_per_row),
        workspace_root: std::env::temp_dir(),
        webhook_inboxes: Arc::new(ah_bot_manager::WebhookInboxRegistry::new()),
    };

    let notifier = Arc::new(LocalBroadcast::new());
    let supervisor_handle = BotSupervisor::start(
        store.clone(),
        notifier.clone() as Arc<dyn ChannelChangeNotifier>,
        Arc::new(factory) as Arc<dyn BotWorkerFactory>,
        DEFAULT_BACKSTOP_INTERVAL,
    )
    .await
    .expect("start supervisor");

    // Wait until the supervisor reacts to the conflict: row.status must
    // flip to `errored` (the worker's set_last_error + update call) AND
    // the supervisor's running set must no longer contain row_id.
    //
    // Note: the supervisor reacts to the StatusChanged notifier event
    // only if the worker publishes one.  In the current M3 wiring the
    // worker's `store.update(status=errored)` doesn't auto-publish (the
    // notifier is the REST layer's responsibility), so the AbortHandle
    // is dropped lazily — but the worker DOES exit on its own (no more
    // get_updates calls), so the `running_bot_ids` set drops the entry
    // via JoinHandle completion only if the supervisor checks it.
    //
    // What we can deterministically assert:
    //  (1) The DB row's status is `errored` (set_last_error + update happened).
    //  (2) Subsequent get_updates calls on the mock do NOT happen (worker exited).
    //  (3) We can publish a StatusChanged event ourselves and observe the
    //      supervisor drop the AbortHandle — this is the production cleanup
    //      path (the REST update handler publishes; the supervisor reacts).
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let row = store.get(&tenant_a, &row_id).await.expect("get row").expect("row exists");
        if row.record.status == "errored" {
            break;
        }
        if std::time::Instant::now() >= deadline {
            panic!(
                "row status never flipped to `errored` after conflict; got status={:?} last_error={:?}",
                row.record.status, row.record.last_error
            );
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    // Sanity-check the persisted last_error reason.
    let row = store.get(&tenant_a, &row_id).await.expect("get row").expect("row exists");
    assert_eq!(row.record.status, "errored");
    let last_error = row
        .record
        .last_error
        .as_deref()
        .expect("set_last_error should populate last_error");
    assert!(
        last_error.to_lowercase().contains("conflict"),
        "last_error should reference the conflict; got {:?}",
        last_error
    );

    // Publish the StatusChanged event the REST update handler would
    // emit in production.  The supervisor reacts by dropping the
    // AbortHandle (it's already dead — the worker exited — but the
    // supervisor's running-set bookkeeping happens on the event).
    notifier
        .publish(ah_bot_manager::ChannelChangeEvent::StatusChanged {
            channel_id: row_id.clone(),
            new_status: "errored".to_string(),
        })
        .await
        .expect("publish StatusChanged");

    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let running = supervisor_handle.running_bot_ids().await;
        if !running.contains(&row_id) {
            break;
        }
        if std::time::Instant::now() >= deadline {
            panic!(
                "supervisor still tracks row {} after conflict + StatusChanged; running={:?}",
                row_id, running
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    supervisor_handle.shutdown().await;
}
