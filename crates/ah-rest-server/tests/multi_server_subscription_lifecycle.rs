// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Authenticated subscriptions must end with their owner and their identity.

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use ah_config_types::server::{ServerAuthMode, ServerEntry};
use ah_rest_server::tray_metrics::{MultiServerSubscriber, TrayActivity, TrayScope};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

const DEADLINE: Duration = Duration::from_secs(5);

struct TestLog {
    path: std::path::PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn record(&mut self, message: &str) {
        writeln!(self.file, "{message}").expect("write test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().expect("log metadata").len();
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

fn frame(agents: u32) -> TrayActivity {
    TrayActivity {
        active_agents: agents,
        tokens_per_sec: f64::from(agents),
        target_tokens_per_sec: 0.0,
        idle_since_ms: None,
        rate_history: None,
        scope: TrayScope::Fleet,
        degraded: None,
        executors: None,
    }
}

fn catalog(listener: &TcpListener) -> BTreeMap<String, ServerEntry> {
    BTreeMap::from([(
        "work".to_string(),
        ServerEntry {
            fallback_urls: Vec::new(),
            url: format!(
                "http://{}",
                listener.local_addr().expect("listener address")
            ),
            auth_mode: ServerAuthMode::ApiKey,
            api_key: Some("fixture-key-old".to_string()),
            api_key_file: None,
            user_id: Some("alice".to_string()),
            enabled: true,
            ca_cert_file: None,
        },
    )])
}

/// Accept the real SSE client's HTTP request and leave the response open.
async fn accept_subscription(listener: &TcpListener) -> (TcpStream, String) {
    timeout(DEADLINE, async {
        let (mut socket, _) = listener.accept().await.expect("accept subscription");
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(socket.read_u8().await.expect("read request"));
            assert!(
                request.len() < 8192,
                "request headers exceeded fixture limit"
            );
        }
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            )
            .await
            .expect("open SSE response");
        (
            socket,
            String::from_utf8(request).expect("text request").to_ascii_lowercase(),
        )
    })
    .await
    .expect("subscriber must connect within deadline")
}

async fn publish_and_observe(
    socket: &mut TcpStream,
    subscriber: &MultiServerSubscriber,
    agents: u32,
) {
    let event = format!(
        "event: activity\ndata: {}\n\n",
        serde_json::to_string(&frame(agents)).unwrap()
    );
    socket.write_all(event.as_bytes()).await.expect("send remote frame");
    timeout(DEADLINE, async {
        loop {
            if subscriber.merged(frame(0)).expect("configured server").active_agents == agents {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the real client must ingest the remote frame");
}

async fn assert_disconnected(socket: &mut TcpStream) {
    let mut byte = [0];
    let result = timeout(DEADLINE, socket.read(&mut byte))
        .await
        .expect("stale authenticated socket must close");
    match result {
        Ok(0) => {}
        Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
        other => panic!("expected EOF or reset on stale subscription, got {other:?}"),
    }
}

#[tokio::test]
async fn dropping_subscriber_closes_authenticated_connection() {
    let mut log = TestLog::new("subscriber-owner-drop");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let subscriber = Arc::new(MultiServerSubscriber::new("local"));
    subscriber.reconcile(&catalog(&listener));
    let (mut socket, request) = accept_subscription(&listener).await;
    assert!(request.contains("authorization: apikey fixture-key-old\r\n"));
    publish_and_observe(&mut socket, &subscriber, 7).await;
    log.record("authenticated connection opened and remote frame ingested");

    let weak = Arc::downgrade(&subscriber);
    drop(subscriber);
    assert_disconnected(&mut socket).await;
    assert!(
        weak.upgrade().is_none(),
        "subscription task must not keep its owner and credentials alive"
    );
    log.record("dropping the owner closed its authenticated SSE connection");
}

#[tokio::test]
async fn replacing_subscription_identity_revokes_old_connection_and_cached_frame() {
    let mut log = TestLog::new("subscriber-identity-replacement");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut catalog = catalog(&listener);
    let subscriber = Arc::new(MultiServerSubscriber::new("local"));
    subscriber.reconcile(&catalog);
    let (mut socket, _) = accept_subscription(&listener).await;
    publish_and_observe(&mut socket, &subscriber, 7).await;

    // Each transition changes only one component of the authentication context.
    for transition in 0..3 {
        let entry = catalog.get_mut("work").unwrap();
        match transition {
            0 => entry.api_key = Some("fixture-key-new".to_string()),
            1 => entry.user_id = Some("bob".to_string()),
            _ => entry.auth_mode = ServerAuthMode::Header,
        }
        subscriber.reconcile(&catalog);
        log.record("reloaded the same URL with a changed authentication context");
        let merged = subscriber.merged(frame(0)).unwrap();
        assert_eq!(
            merged.active_agents, 0,
            "old principal's cached activity must be cleared synchronously"
        );
        assert_eq!(merged.degraded, Some(true));
        assert_disconnected(&mut socket).await;
        let (mut replacement, request) = accept_subscription(&listener).await;
        if transition < 2 {
            assert!(request.contains("authorization: apikey fixture-key-new\r\n"));
        } else {
            assert!(
                !request.contains("authorization:"),
                "header-only mode must no longer send the old key"
            );
        }
        let user = if transition == 0 { "alice" } else { "bob" };
        assert!(request.contains(&format!("x-user-id: {user}\r\n")));
        publish_and_observe(&mut replacement, &subscriber, 11 + transition).await;
        socket = replacement;
    }
    subscriber.reconcile(&BTreeMap::new());
    assert_disconnected(&mut socket).await;
    assert!(subscriber.merged(frame(0)).is_none());
    log.record("all replaced identities and the removed subscription disconnected");
}
