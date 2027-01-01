// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use common::acp::spawn_acp_server_with_limit;
use futures::{SinkExt, StreamExt};
use hyper::StatusCode;
use serde_json::json;
use tokio_tungstenite::tungstenite::{Error as WsError, Message as WsMessage};

mod common;

/// Verifies basic ACP WebSocket transport ping/echo round-trip.
#[tokio::test]
async fn acp_transport_smoke() {
    let (acp_url, handle) = spawn_acp_server_with_limit(4).await;

    let request = json!({
        "id": 1,
        "method": "ping",
        "params": { "echo": "hello" }
    });
    let (mut socket, _) =
        tokio_tungstenite::connect_async(common::acp::acp_request_with_api_key(&acp_url))
            .await
            .expect("connect");
    socket.send(WsMessage::Text(request.to_string())).await.expect("send ping");
    let response = match socket.next().await.expect("response").expect("ws frame") {
        WsMessage::Text(text) => serde_json::from_str::<serde_json::Value>(&text).expect("json"),
        other => panic!("expected text response, got {other:?}"),
    };

    assert_eq!(response.get("id").and_then(|v| v.as_i64()), Some(1));
    assert_eq!(
        response.get("result").and_then(|v| v.get("echo")).and_then(|v| v.as_str()),
        Some("hello")
    );

    handle.abort();
}

/// Verifies ACP WebSocket authentication rejects credentials embedded in the URL.
#[tokio::test]
async fn acp_query_api_key_is_rejected() {
    let (acp_url, handle) = spawn_acp_server_with_limit(4).await;
    let acp_url = format!("{}?api_key=secret", acp_url);

    let err = tokio_tungstenite::connect_async(&acp_url)
        .await
        .expect_err("query-string API key must not authenticate");
    match err {
        WsError::Http(response) => {
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        other => panic!("expected HTTP 401, got {other:?}"),
    }

    handle.abort();
}

/// The gateway listens only where every caller must sign in: on the WebSocket
/// and on a socket it does not start without a login, whatever the auth policy
/// says, and nothing is bound. Controls: with a login both start, and stdio,
/// whose pipe belongs to the program that started this one, needs none.
#[tokio::test]
async fn the_gateway_listens_only_with_a_login() {
    use ah_rest_server::ServerConfig;
    use ah_rest_server::acp::AcpGateway;
    use ah_rest_server::config::AcpAuthPolicy::{Anonymous, InheritRestAuth};
    use ah_rest_server::config::AcpConfig;
    use ah_rest_server::config::AcpTransportMode::{Stdio, WebSocket};
    use ah_rest_server::mock_dependencies::MockServerDependencies;

    const REFUSAL: &str = "refusing to start the ACP gateway without a login on its";
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("acp.sock");
    let start = |transport, on_socket: bool, auth_policy, key: Option<&str>| {
        let config = ServerConfig {
            api_key: key.map(str::to_string),
            acp: AcpConfig {
                enabled: true,
                bind_addr: "127.0.0.1:0".parse().expect("address"),
                transport,
                auth_policy,
                uds_path: on_socket.then(|| socket.clone()),
                ..AcpConfig::default()
            },
            ..ServerConfig::default()
        };
        async move {
            let state = MockServerDependencies::new(config.clone()).await.expect("deps");
            AcpGateway::bind(config.acp.clone(), state.into_state())
                .await
                .map(|gateway| gateway.handle().is_some())
                .map_err(|error| error.to_string())
        }
    };
    let key = Some("made-up-test-key");

    for (transport, on_socket, policy, key) in [
        (WebSocket, false, InheritRestAuth, None),
        (WebSocket, false, Anonymous, key),
        (WebSocket, true, InheritRestAuth, None),
        (Stdio, true, InheritRestAuth, None),
        (Stdio, true, Anonymous, key),
    ] {
        let case = format!("{transport:?}, socket {on_socket}, {policy:?}, key {key:?}");
        let Err(refusal) = start(transport, on_socket, policy, key).await else {
            panic!("started without a login: {case}");
        };
        assert!(refusal.starts_with(REFUSAL), "{case}: {refusal}");
    }

    for (transport, on_socket, policy, key, listens) in [
        (WebSocket, true, InheritRestAuth, key, true),
        (Stdio, true, InheritRestAuth, key, false),
        (Stdio, false, Anonymous, None, false),
    ] {
        let case = format!("{transport:?}, socket {on_socket}, {policy:?}, key {key:?}");
        assert_eq!(
            start(transport, on_socket, policy, key).await,
            Ok(listens),
            "{case}"
        );
    }
}

/// A gateway over stdio serves its own pipe and opens no socket beside it: the
/// default socket path stays empty while it runs, and it ends when the pipe
/// does (here after the idle limit at the latest).
///
/// The runtime is left behind, not waited for: a read of an inherited standard
/// input that stays open and silent cannot be cancelled.
#[cfg(unix)]
#[test]
fn a_stdio_gateway_opens_no_socket() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    // The runtime ends without waiting for the read of stdin, on a failure too.
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        runtime.block_on(assert_a_stdio_gateway_opens_no_socket());
    }));
    runtime.shutdown_background();
    if let Err(failure) = outcome {
        std::panic::resume_unwind(failure);
    }
}

#[cfg(unix)]
async fn assert_a_stdio_gateway_opens_no_socket() {
    use ah_rest_server::ServerConfig;
    use ah_rest_server::acp::AcpGateway;
    use ah_rest_server::config::{AcpAuthPolicy, AcpConfig, AcpTransportMode};
    use ah_rest_server::mock_dependencies::MockServerDependencies;

    let socket_dir = common::acp::set_unique_socket_dir();
    let config = ServerConfig {
        acp: AcpConfig {
            enabled: true,
            transport: AcpTransportMode::Stdio,
            auth_policy: AcpAuthPolicy::Anonymous,
            idle_timeout_secs: 1,
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    };
    let state = MockServerDependencies::new(config.clone()).await.expect("deps").into_state();
    let gateway = AcpGateway::bind(config.acp, state).await.expect("stdio needs no login");
    let serving = tokio::spawn(gateway.run());

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        // Read before the folder, so the last look is after the gateway's end.
        let ended = serving.is_finished() || tokio::time::Instant::now() >= deadline;
        let opened = std::fs::read_dir(socket_dir.path()).expect("read the socket folder").count();
        assert_eq!(opened, 0, "a stdio gateway opened a socket");
        if ended {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(serving.is_finished(), "the gateway outlived its pipe");
    serving.await.expect("join").expect("the gateway ends without an error");
}

/// Verifies UDS ACP clients cannot create sessions before authenticating when
/// ACP inherits the REST API key/JWT policy.
#[cfg(unix)]
#[tokio::test]
async fn acp_uds_rejects_session_new_before_authenticate() {
    use common::acp::spawn_acp_server;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let socket_dir = tempfile::tempdir().expect("socket dir");
    let socket_path = socket_dir.path().join("acp.sock");
    let configured_socket_path = socket_path.clone();
    let (_acp_url, handle) = spawn_acp_server(
        |cfg| {
            cfg.acp.uds_path = Some(configured_socket_path);
        },
        None,
    )
    .await;

    for _ in 0..100 {
        if socket_path.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        socket_path.exists(),
        "ACP UDS socket was not created at {}",
        socket_path.display()
    );

    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&socket_path).expect("stat the socket").permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "the ACP socket is not owner-only");
    }

    let stream = ah_ipc::connect(&socket_path).await.expect("connect ACP UDS");
    let (reader, mut writer) = tokio::io::split(stream);
    let mut lines = BufReader::new(reader).lines();

    writer
        .write_all(
            format!(
                "{}\n",
                json!({"id":1,"method":"initialize","params":{"protocolVersion":"1.0"}})
            )
            .as_bytes(),
        )
        .await
        .expect("write initialize");
    let init_line = lines
        .next_line()
        .await
        .expect("read initialize response")
        .expect("initialize response line");
    let init_response: serde_json::Value =
        serde_json::from_str(&init_line).expect("initialize response json");
    assert_eq!(init_response.get("id").and_then(|v| v.as_i64()), Some(1));
    assert!(
        init_response.get("result").is_some(),
        "initialize should remain available before authentication: {init_response}"
    );

    writer
        .write_all(
            format!(
                "{}\n",
                json!({
                    "id":2,
                    "method":"session/new",
                    "params":{
                        "prompt":"unauthenticated UDS session creation attempt",
                        "agent":"sonnet"
                    }
                })
            )
            .as_bytes(),
        )
        .await
        .expect("write unauthenticated session/new");
    let denied_line = lines
        .next_line()
        .await
        .expect("read denied response")
        .expect("denied response line");
    let denied: serde_json::Value = serde_json::from_str(&denied_line).expect("denied json");

    assert_eq!(denied.get("id").and_then(|v| v.as_i64()), Some(2));
    assert!(
        denied.get("error").is_some(),
        "unauthenticated session/new must be denied: {denied}"
    );
    assert!(
        denied.to_string().contains("authenticate must be called"),
        "denial must identify the missing ACP authentication step: {denied}"
    );
    assert!(
        denied.pointer("/result/sessionId").is_none(),
        "denied response must not expose a session capability: {denied}"
    );

    handle.abort();
}

/// Verifies ACP rate limiting rejects connections exceeding limit.
#[tokio::test]
async fn acp_rate_limit() {
    let (acp_url, handle) = spawn_acp_server_with_limit(1).await;

    // First connection succeeds and holds the permit.
    let (mut socket1, _) =
        tokio_tungstenite::connect_async(common::acp::acp_request_with_api_key(&acp_url))
            .await
            .expect("first connect");

    // Second connection should hit rate limit.
    let err = tokio_tungstenite::connect_async(common::acp::acp_request_with_api_key(&acp_url))
        .await
        .unwrap_err();
    match err {
        WsError::Http(response) => {
            assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        }
        other => panic!("expected HTTP 429, got {other:?}"),
    }

    let _ = socket1.close(None).await;
    handle.abort();
}
