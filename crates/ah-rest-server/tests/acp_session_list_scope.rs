// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_rest_server::auth::Claims;
use common::acp::spawn_acp_server;
use futures::{SinkExt, StreamExt};
use jsonwebtoken::{EncodingKey, Header};
use serde_json::json;
use tokio_tungstenite::tungstenite::Message as WsMessage;

mod common;

async fn read_response(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    target_id: i64,
) -> serde_json::Value {
    while let Some(msg) = socket.next().await {
        let msg = msg.expect("ws frame");
        if let WsMessage::Text(text) = msg {
            let value: serde_json::Value = serde_json::from_str(&text).expect("json");
            if value.get("id").and_then(|v| v.as_i64()) == Some(target_id) {
                return value;
            }
        }
    }
    panic!("response with id {} not received", target_id);
}

/// Verifies session/list scopes results to JWT tenant ID.
#[tokio::test]
async fn acp_session_list_scopes_to_jwt_tenant() {
    let jwt_secret = "scope-secret";
    let (acp_url, handle) = spawn_acp_server(
        |cfg| {
            cfg.jwt_secret = Some(jwt_secret.to_string());
            cfg.api_key = Some("secret".into());
        },
        None,
    )
    .await;

    // helper to connect with optional bearer
    let connect_with_bearer = |token: Option<String>| {
        let acp_url = acp_url.clone();
        async move {
            let request = token
                .as_deref()
                .map(|token| common::acp::acp_request_with_bearer(&acp_url, token))
                .unwrap_or_else(|| common::acp::acp_request_with_api_key(&acp_url));
            tokio_tungstenite::connect_async(request).await.expect("connect").0
        }
    };

    // anonymous creates session with no tenant
    let mut socket1 = connect_with_bearer(None).await;
    socket1
        .send(WsMessage::Text(
            json!({"id":1,"method":"initialize","params":{"protocolVersion":"1.0"}}).to_string(),
        ))
        .await
        .unwrap();
    let _ = socket1.next().await;
    socket1
        .send(WsMessage::Text(
            json!({"id":2,"method":"session/new","params":{"prompt":"anon","agent":"sonnet"}})
                .to_string(),
        ))
        .await
        .unwrap();
    let _ = socket1.next().await;
    socket1.close(None).await.unwrap();

    // bearer with tenant creates scoped session
    let claims = Claims {
        sub: "user-1".into(),
        exp: (chrono::Utc::now().timestamp() + 300) as usize,
        iss: None,
        aud: None,
        org_id: Some("tenant-1".into()),
        project_id: Some("proj-1".into()),
        roles: vec![],
        active_team_id: None,
    };
    let token = jsonwebtoken::encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(jwt_secret.as_ref()),
    )
    .unwrap();
    let mut socket2 = connect_with_bearer(Some(token)).await;
    socket2
        .send(WsMessage::Text(
            json!({"id":10,"method":"initialize","params":{"protocolVersion":"1.0"}}).to_string(),
        ))
        .await
        .unwrap();
    let _ = socket2.next().await;
    socket2
        .send(WsMessage::Text(
            json!({"id":11,"method":"session/new","params":{"prompt":"tenant scoped","agent":"sonnet"}})
                .to_string(),
        ))
        .await
        .unwrap();
    let created = read_response(&mut socket2, 11).await;
    let tenant_session_id = created
        .pointer("/result/sessionId")
        .and_then(|v| v.as_str())
        .expect("session id")
        .to_string();

    // list with bearer should only return tenant-1 session
    socket2
        .send(WsMessage::Text(
            json!({"id":12,"method":"session/list","params":{}}).to_string(),
        ))
        .await
        .unwrap();
    let list = read_response(&mut socket2, 12).await;
    let items = list.pointer("/result/items").and_then(|v| v.as_array()).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0].get("id").and_then(|v| v.as_str()),
        Some(tenant_session_id.as_str())
    );
    assert_eq!(
        items[0].get("tenantId").and_then(|v| v.as_str()),
        Some("tenant-1")
    );

    handle.abort();
}
