// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M6 schema migration verification.
//!
//! There is no existing production DB carrying the M2-era
//! `telegram_user_bindings` table (M2 shipped + M6 cuts over in the
//! same release window).  The behaviour we still need to guarantee is
//! that the new `chat_user_bindings` schema **preserves the semantics**
//! M2 was meant to provide:
//!   * a row keyed by `(channel_type='telegram', platform_user_id)`
//!     can be read back by the `ChatBindingStore`;
//!   * the unique-when-active index permits multiple tenants binding
//!     the same platform_user_id;
//!   * inserting a Slack-shaped row for the same `platform_user_id`
//!     does not collide with the Telegram row.
//!
//! Together those properties cover the regression surface a literal
//! data migration would have needed — every M2 row is representable
//! and routable in the new schema.

use ah_bot_manager::ChatBindingStore;
use ah_local_db::Database;
use std::sync::Arc;

async fn fresh_db() -> Arc<Database> {
    Arc::new(Database::open_in_memory().await.expect("open db"))
}

/// `schema_migration_preserves_m2_bindings` — apply the M6 schema to a
/// fresh DB, insert rows shaped like M2 would have produced, read them
/// back via `ChatBindingStore::list_for_user`, and assert the
/// unique-when-active index allows the multi-tenant case.
#[tokio::test(flavor = "multi_thread")]
async fn schema_migration_preserves_m2_bindings() {
    let db = fresh_db().await;
    let store = ChatBindingStore::new(db.clone());

    // Insert several "old M2-style" rows: the channel_type column lands
    // with default `'telegram'`, the platform_user_id holds what M2
    // would have called telegram_user_id, the platform_chat_id holds
    // what M2 would have called telegram_chat_id.
    let tenant_a = "11111111-1111-1111-1111-111111111111";
    let tenant_b = "22222222-2222-2222-2222-222222222222";
    let m2_rows = [
        ("alice", "111", "1001"),
        ("bob", "222", "2002"),
        ("carol", "333", "3003"),
    ];
    for (user, plat_user_id, plat_chat_id) in m2_rows {
        store
            .upsert("telegram", plat_user_id, plat_chat_id, tenant_a, user)
            .await
            .expect("seed m2-style row");
    }

    // (a) Every row visible via the store, with channel_type='telegram'.
    for (user, plat_user_id, plat_chat_id) in m2_rows {
        let got = store.get_active("telegram", plat_user_id).await.expect("get").expect("present");
        assert_eq!(got.channel_type, "telegram");
        assert_eq!(got.platform_user_id, plat_user_id);
        assert_eq!(got.platform_chat_id, plat_chat_id);
        assert_eq!(got.ah_user_id, user);
        assert_eq!(got.tenant_id, tenant_a);
        assert!(got.is_active(), "fresh binding must be active");

        let listed = store.list_for_user(user, Some("telegram"), None).await.expect("list");
        assert!(
            listed.iter().any(|b| b.platform_user_id == plat_user_id),
            "{plat_user_id} should be in {user}'s binding list"
        );
    }

    // (b) The unique-when-active partial index allows multiple tenants
    // to bind the SAME platform_user_id.  Replay the same upsert under
    // tenant_b for alice's row and confirm both bindings coexist.
    store
        .upsert("telegram", "111", "9001", tenant_b, "alice")
        .await
        .expect("multi-tenant upsert for the same platform_user_id");
    let tenant_a_view = store
        .list_for_user("alice", Some("telegram"), Some(tenant_a))
        .await
        .expect("list a");
    let tenant_b_view = store
        .list_for_user("alice", Some("telegram"), Some(tenant_b))
        .await
        .expect("list b");
    assert_eq!(
        tenant_a_view.len(),
        1,
        "tenant_a should see exactly one alice row"
    );
    assert_eq!(
        tenant_b_view.len(),
        1,
        "tenant_b should see exactly one alice row"
    );
    assert_eq!(tenant_a_view[0].platform_chat_id, "1001");
    assert_eq!(tenant_b_view[0].platform_chat_id, "9001");

    // (c) Cross-network: inserting a Slack row for the same
    // platform_user_id does NOT collide with the Telegram row.  This
    // is the forward-looking guarantee the M6 schema buys us — a
    // dedicated `(channel_type, platform_user_id)` index, not a
    // single-column unique on platform_user_id.
    store
        .upsert("slack", "111", "DM-slack-alice", tenant_a, "alice")
        .await
        .expect("slack alice row");
    let tg = store.get_active("telegram", "111").await.expect("get tg").expect("present");
    let slack = store.get_active("slack", "111").await.expect("get slack").expect("present");
    assert_eq!(tg.channel_type, "telegram");
    assert_eq!(slack.channel_type, "slack");
    assert_ne!(
        tg.platform_chat_id, slack.platform_chat_id,
        "different networks may carry different chat ids for the same user"
    );

    // (d) Revoking the alice/tenant_a binding leaves the tenant_b
    // binding active — proving the soft-revoke + active-index
    // semantics M2's dispatcher relied on.
    let alice_a = tenant_a_view[0].id;
    store.revoke_by_id(alice_a).await.expect("revoke");
    let alice_a_after = store.get_by_id(alice_a).await.expect("get").expect("present");
    assert!(
        !alice_a_after.is_active(),
        "revoke must leave the row inactive"
    );
    let alice_b_after = store.get_active("telegram", "111").await.expect("get").expect("present");
    assert_eq!(
        alice_b_after.tenant_id, tenant_b,
        "after revoking the tenant_a row, the active-row lookup must surface the tenant_b row"
    );
    assert!(alice_b_after.is_active());
}
