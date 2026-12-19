// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SEC-858: why the host check applies to single-user servers only
//! (specs/REST-Service/API.md §"Security and Tenancy", **Host**).
//!
//! A page loaded through DNS rebinding gains the browser's network position
//! and none of its credentials. A multi-tenant server answers no request
//! without a credential: the tenant middleware refuses it with `401`
//! (`middleware::tenant::resolve_tenant_from_request_credentials`, "Multi-tenant
//! mode requires Bearer JWT token"). So a rebinding page's request, which
//! names a foreign host and carries no credential, is refused there whatever
//! host it names, on a state-changing route as on a read; a browser request
//! from another origin is refused before that (`403`). No mocks: a real
//! multi-tenant `Server` on `127.0.0.1:0`, requests over raw TCP.

use std::net::SocketAddr;
use std::time::Duration;

use ah_rest_server::{DeploymentMode, Server, ServerConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

async fn status_of(addr: SocketAddr, request: String) -> u16 {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n") {
        let read = tokio::time::timeout(Duration::from_secs(30), stream.read(&mut byte))
            .await
            .expect("a response within 30 s")
            .expect("read");
        assert!(read > 0, "the server closed before answering {request:?}");
        head.push(byte[0]);
    }
    let line = String::from_utf8_lossy(&head);
    line.split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or_else(|| panic!("a status line, got {line:?}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_multi_tenant_server_refuses_a_rebinding_pages_requests_without_a_credential() {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: "sqlite::memory:".to_string(),
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some("sec858-scope-test-secret-long-enough-for-hmac-256".to_string()),
        ..Default::default()
    };
    let bound = Server::new(config).await.expect("server").bind().await.expect("bind");
    let addr = bound.local_addr();
    let _serving = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let hostile = format!("attacker.example:{}", addr.port());
    // A state-changing request without a credential, and a read: refused by
    // the tenant middleware.
    let body = r#"{"prompt":"x","agent":{"type":"claude"}}"#;
    let create = |extra: &str| {
        format!(
            "POST /api/v1/tasks HTTP/1.1\r\nHost: {hostile}\r\n{extra}\
             Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    };
    assert_eq!(
        status_of(addr, create("")).await,
        401,
        "task creation without a credential"
    );
    // From a page of another origin it is refused before that (the Origin
    // check applies to multi-tenant deployments too: a WebUI cookie is an
    // ambient credential there).
    assert_eq!(
        status_of(addr, create("Origin: https://attacker.example\r\n")).await,
        403,
        "task creation from another origin"
    );
    let list =
        format!("GET /api/v1/sessions HTTP/1.1\r\nHost: {hostile}\r\nConnection: close\r\n\r\n");
    assert_eq!(
        status_of(addr, list).await,
        401,
        "the session list without a credential"
    );
}
