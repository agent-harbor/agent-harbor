// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Wrappers read the hub's account limits through the daemon (RA-M3 of
//! `milestones/2026-11-25-Single-Instance-Work.milestones.org`): fifty
//! remote-proxy wrappers on one workstation hold one connection to the hub
//! between them, the daemon's, where each used to poll the hub every 30 s.
//!
//! A hub (`ah server start`, SQLite) and a workstation daemon synchronizing
//! with it run as separate processes on 127.0.0.1
//! (`common/account_limits_fleet.rs`). The fifty wrappers are fifty account
//! sources (`daemon_account_source.rs`) in this process, each with its own
//! feed and its own connection to the daemon, as fifty `ah` wrappers have:
//! the part of a wrapper under test is that feed, and fifty `ah claude`
//! processes would add only their agents.
//!
//! # Mocks
//!
//! None of the components under test is replaced. A byte-recording TCP relay
//! sits between the daemon and the hub, so the requests the daemon actually
//! made of the hub can be counted; it forwards every byte unchanged in both
//! directions and answers nothing itself (justification: the requests travel
//! inside the daemon process, and the only place to count them as made is
//! the wire). Every account and key is an invented fixture.

#![cfg(unix)]

#[path = "common/account_limits_fleet.rs"]
mod account_limits_fleet;
#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use account_limits_fleet::{Hub, Node, claude_accounts, start_as_workstation, workstation_config};
use ah_cli::agent::remote_llm_proxy::daemon_account_source::{
    DaemonAccountSource, DaemonEndpoint, DefaultFeedPacing, FeedState,
};
use ah_tui::view_model::account_popup::{AccountSource as _, RestAccountSource};

/// The invented workstation key.
const KEY: &str = "ram3-invented-key-workstation-7c1d";
const DEVICE: &str = "ra3a0000000000000000000000000001";
const WRAPPERS: usize = 50;
/// How long the wrappers stay idle, all fed, while the hub's side is counted.
const IDLE: Duration = Duration::from_secs(5 * 60);

/// The bytes one client sent through the relay.
type Sent = Arc<Mutex<Vec<u8>>>;

/// A TCP relay to `127.0.0.1:upstream` that keeps the bytes clients sent
/// through it, one buffer per connection.
struct RecordingRelay {
    port: u16,
    connections: Arc<Mutex<Vec<Sent>>>,
    accept: tokio::task::JoinHandle<()>,
}

impl RecordingRelay {
    async fn start(upstream: u16) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind the relay");
        let port = listener.local_addr().expect("the relay's address").port();
        let connections = Arc::new(Mutex::new(Vec::new()));
        let all = connections.clone();
        let accept = tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let sent = Arc::new(Mutex::new(Vec::new()));
                all.lock().expect("connections").push(sent.clone());
                tokio::spawn(async move {
                    let Ok(server) = tokio::net::TcpStream::connect(("127.0.0.1", upstream)).await
                    else {
                        return;
                    };
                    let (client_read, client_write) = client.into_split();
                    let (server_read, server_write) = server.into_split();
                    let up = Self::pipe(client_read, server_write, Some(sent));
                    let down = Self::pipe(server_read, client_write, None);
                    let _ = tokio::join!(up, down);
                });
            }
        });
        Self {
            port,
            connections,
            accept,
        }
    }

    async fn pipe(
        mut from: tokio::net::tcp::OwnedReadHalf,
        mut to: tokio::net::tcp::OwnedWriteHalf,
        sink: Option<Sent>,
    ) {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let mut buffer = vec![0u8; 16 * 1024];
        loop {
            let read = match from.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            if let Some(sink) = &sink {
                sink.lock().expect("sent").extend_from_slice(&buffer[..read]);
            }
            if to.write_all(&buffer[..read]).await.is_err() {
                break;
            }
        }
        let _ = to.shutdown().await;
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// The request lines the daemon sent on each connection so far.
    fn requests(&self) -> Vec<Vec<String>> {
        self.connections
            .lock()
            .expect("connections")
            .iter()
            .map(|sent| {
                String::from_utf8_lossy(&sent.lock().expect("sent"))
                    .lines()
                    .filter(|line| {
                        ["GET ", "POST ", "PUT ", "PATCH ", "DELETE "]
                            .iter()
                            .any(|m| line.starts_with(m))
                    })
                    .map(str::to_string)
                    .collect()
            })
            .collect()
    }
}

impl Drop for RecordingRelay {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

/// A request for the hub's account-limits list (any query), not its other
/// account-limits routes.
fn is_list_read(line: &str) -> bool {
    line.strip_prefix("GET /api/v1/account-limits")
        .is_some_and(|rest| rest.starts_with(' ') || rest.starts_with('?'))
}

fn is_events(line: &str) -> bool {
    line.starts_with("GET /api/v1/account-limits/events")
}

/// RA-M3's verification: fifty wrappers in remote-proxy mode, idle for five
/// minutes, hold one long-lived connection to the hub (the daemon's stream)
/// and make at most one account-limits list read per 30 s between them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fifty_wrappers_make_one_hub_connection() {
    let hub = Hub::start(&[("workstation", KEY)], Vec::new(), &[]).await;
    let relay = RecordingRelay::start(hub.port).await;
    let mut node = Node::new(
        "ram3-",
        &workstation_config(&relay.url(), KEY),
        claude_accounts(&["work"]),
    )
    .await;
    start_as_workstation(&mut node, DEVICE, 0, &[]).await;
    let api = node.daemon_api().await;

    // A wrapper's hub client, for the fallback none of them should take.
    let fallback = RestAccountSource::new(
        ah_rest_client::RestClient::from_url(&hub.url(), ah_rest_client::AuthConfig::default())
            .expect("a hub client"),
        "session",
    );
    let sources: Vec<Arc<DaemonAccountSource>> = (0..WRAPPERS)
        .map(|_| {
            let (base, token) = (format!("{}/", api.base), api.token().to_string());
            DaemonAccountSource::spawn(
                Some("hub".to_string()),
                move || {
                    let (base, token) = (base.clone(), token.clone());
                    async move {
                        Ok(DaemonEndpoint {
                            base,
                            token: zeroize::Zeroizing::new(token),
                            control: None,
                        })
                    }
                },
                Box::new(DefaultFeedPacing::default()),
                fallback.clone(),
            )
        })
        .collect();

    // Every wrapper fed by the daemon's relay of the hub.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    loop {
        let states: Vec<FeedState> = sources.iter().map(|s| s.state()).collect();
        if states.iter().all(|s| matches!(s, FeedState::Live(_))) {
            break;
        }
        assert!(
            !states.iter().any(|s| matches!(s, FeedState::NoRelay(_))),
            "a wrapper fell back to the hub: {:?}\n{}",
            states.iter().find(|s| matches!(s, FeedState::NoRelay(_))),
            node.logs()
        );
        assert!(
            tokio::time::Instant::now() < deadline,
            "not every wrapper was fed within 2 minutes: {} of {WRAPPERS}\n{}",
            states.iter().filter(|s| matches!(s, FeedState::Live(_))).count(),
            node.logs()
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    for source in &sources {
        let list = source.limits().await.expect("the relay's list");
        // The hub's view, relayed (not the daemon's local copy): what the
        // wrappers read is the hub's, whatever accounts it lists yet.
        let view = list.view.as_ref().expect("the relay says whose view it is");
        assert_eq!(
            (view.origin.as_str(), view.hub.as_deref()),
            ("hub", Some("hub")),
            "the relay of the hub: {list:?}"
        );
    }

    let before: Vec<String> = relay.requests().into_iter().flatten().collect();
    tokio::time::sleep(IDLE).await;
    let requests = relay.requests();
    let streams: Vec<usize> = requests
        .iter()
        .enumerate()
        .filter(|(_, lines)| lines.iter().any(|line| is_events(line)))
        .map(|(n, _)| n)
        .collect();
    assert_eq!(
        streams.len(),
        1,
        "one account-limits stream to the hub for {WRAPPERS} wrappers: {requests:#?}"
    );
    let all: Vec<&String> = requests.iter().flatten().collect();
    assert_eq!(
        all.iter().filter(|line| is_events(line)).count(),
        1,
        "the stream was held, not reopened, through the idle period: {all:#?}"
    );
    let idle_reads = all.iter().filter(|line| is_list_read(line)).count()
        - before.iter().filter(|line| is_list_read(line)).count();
    let allowed = (IDLE.as_secs() / 30) as usize;
    assert!(
        idle_reads <= allowed,
        "{idle_reads} account-limits list reads in {}s of idle, at most one per 30 s ({allowed}): {all:#?}",
        IDLE.as_secs()
    );
    // Vacuity guard: the relay carried the daemon's traffic to the hub.
    assert!(
        !all.is_empty(),
        "the daemon reached the hub through the relay"
    );
    drop(sources);
}
