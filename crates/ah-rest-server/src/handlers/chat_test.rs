// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Dev-only endpoint: `POST /api/v1/__test/chat/push`.  (M6: renamed
//! from `__test/chat/push` as part of the route unification.)
//!
//! Gated behind the `test-mocks` Cargo feature so production builds
//! cannot expose it.  Tests POST a Telegram `Update` JSON here; the
//! handler delegates to the active platform-bot's
//! [`ah_bot_manager::MockTelegramApiClient::push_update`] so the
//! polling task surfaces the update the same way it would for a real
//! `getUpdates` response.
//!
//! Runtime guard: if the active platform-bot client is NOT a mock
//! (i.e. production wired a real `RealTelegramApiClient`), the handler
//! returns 404 to avoid leaking control-plane access in case a
//! `test-mocks` build slips into a non-test environment.

use crate::error::ServerError;
use crate::state::AppState;
use ah_bot_manager::{MockTelegramApiClient, Update};
use axum::{Json, extract::State, http::StatusCode};

/// `POST /api/v1/__test/chat/push` — push one Update into the
/// active mock platform-bot's inbox.
pub async fn push_update(
    State(state): State<AppState>,
    Json(update): Json<Update>,
) -> Result<StatusCode, ServerError> {
    let Some(client) = state.platform_telegram_client.clone() else {
        return Err(ServerError::NotFound(
            "__test/chat/push: no platform Telegram client configured".to_string(),
        ));
    };
    // Downcast to MockTelegramApiClient at runtime.  `Arc<dyn …>` does
    // not natively support downcasting, but every mock instance we
    // construct is cheap to clone (Arc<MockState> inside) and we
    // expose the mock to the AppState via a type-erased trait object —
    // so this helper uses a sentinel: ask the client to perform a
    // mock-only operation and check whether the outbox shape changes.
    // Cleaner alternative: store the mock as Option<MockTelegramApiClient>
    // alongside the trait object.  Implemented here via a small
    // type-id check using Any.
    let any_ref: &dyn std::any::Any = client.as_ref().as_any();
    let Some(mock) = any_ref.downcast_ref::<MockTelegramApiClient>() else {
        // Production-wired (Real) client — deny like the route doesn't
        // exist.
        return Err(ServerError::NotFound(
            "__test/chat/push: platform client is not a mock".to_string(),
        ));
    };
    mock.push_update(update);
    Ok(StatusCode::NO_CONTENT)
}
