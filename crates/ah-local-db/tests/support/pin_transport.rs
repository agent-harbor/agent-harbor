// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Transparent, test-owned loopback fault boundary for a real PostgreSQL server.
//! It never fabricates a database response. The only injected fault is dropping
//! the connection after the server actually reports CommandComplete(COMMIT).
//! Framing: <https://www.postgresql.org/docs/current/protocol-message-formats.html>.

use std::net::{IpAddr, SocketAddr};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use sqlx::ConnectOptions;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};

use super::TestLog;

pub struct CommitAckProxy {
    pub url: String,
    pub observed: mpsc::UnboundedReceiver<()>,
    pub release: Arc<Notify>,
    armed: Arc<AtomicBool>,
    stop: watch::Sender<bool>,
    worker: JoinHandle<Result<()>>,
}

impl CommitAckProxy {
    pub async fn start(server_url: &str, reject_reconnect: bool, log: &TestLog) -> Result<Self> {
        let options = sqlx::postgres::PgConnectOptions::from_str(server_url)?;
        let ip: IpAddr =
            options.get_host().parse().context("PG fixture must use literal loopback")?;
        anyhow::ensure!(
            ip.is_loopback(),
            "fault injector refuses a non-loopback server"
        );
        let upstream = SocketAddr::new(ip, options.get_port());
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let mut url = options.to_url_lossy();
        url.set_host(Some("127.0.0.1")).map_err(anyhow::Error::msg)?;
        url.set_port(Some(address.port()))
            .map_err(|()| anyhow::anyhow!("proxy URL port"))?;
        // Database::open_postgres also reopens an AnyPool from the URL, so the
        // URL as well as PostgresConfig must disable TLS for visible framing.
        url.query_pairs_mut().append_pair("sslmode", "disable");
        let armed = Arc::new(AtomicBool::new(false));
        let faulted = Arc::new(AtomicBool::new(false));
        let release = Arc::new(Notify::new());
        let (observed_tx, observed) = mpsc::unbounded_channel();
        let (stop, mut stopped) = watch::channel(false);
        let state = PumpState {
            armed: armed.clone(),
            faulted,
            release: release.clone(),
            observed: observed_tx,
            log: log.clone(),
        };
        log.record(format!(
            "proxy listening={address} upstream={upstream} reject_reconnect={reject_reconnect}"
        ));
        let worker = tokio::spawn(async move {
            let mut pumps: JoinSet<Result<PumpExit>> = JoinSet::new();
            let mut result: Result<()> = async {
                loop {
                    tokio::select! {
                        _ = stopped.changed() => break,
                        joined = pumps.join_next(), if !pumps.is_empty() => {
                            joined.context("missing proxy pump")???.log(&state.log);
                        }
                        accepted = listener.accept() => {
                            let (client, _) = accepted?;
                            if reject_reconnect && state.faulted.load(Ordering::SeqCst) {
                                state.log.record("proxy rejected reconnect after real COMMIT");
                                drop(client);
                                continue;
                            }
                            let state = state.clone();
                            let mut stopped = stopped.clone();
                            pumps.spawn(async move {
                                // Both directional pumps are child futures, not
                                // detached tasks. Cancellation drops both socket
                                // halves before this join handle completes.
                                tokio::select! {
                                    _ = stopped.changed() => Ok(PumpExit::Stopped),
                                    outcome = pump(client, upstream, state) => outcome,
                                }
                            });
                        }
                    }
                }
                Ok(())
            }
            .await;
            // The enclosing owner signals shutdown even after a test assertion
            // fails. Retire listener and join every pump before returning.
            drop(listener);
            if result.is_err() {
                pumps.abort_all();
            }
            while let Some(joined) = pumps.join_next().await {
                match joined {
                    Ok(Ok(exit)) => exit.log(&state.log),
                    Ok(Err(error)) => {
                        state.log.record(format!("proxy pump error during retirement: {error:#}"));
                        result = result.and(Err(error));
                        pumps.abort_all();
                    }
                    Err(error) if error.is_cancelled() && result.is_err() => {}
                    Err(error) => {
                        state.log.record(format!("proxy pump join error: {error}"));
                        result = result.and(Err(error.into()));
                        pumps.abort_all();
                    }
                }
            }
            state.log.record("proxy listener closed; all connection pumps joined");
            result
        });
        Ok(Self {
            url: url.to_string(),
            observed,
            release,
            armed,
            stop,
            worker,
        })
    }

    pub fn arm(&self) {
        self.armed.store(true, Ordering::SeqCst);
    }

    pub async fn shutdown(self) -> Result<()> {
        self.stop.send_replace(true);
        self.worker.await.context("proxy owner panicked")?
    }
}

#[derive(Clone)]
struct PumpState {
    armed: Arc<AtomicBool>,
    faulted: Arc<AtomicBool>,
    release: Arc<Notify>,
    observed: mpsc::UnboundedSender<()>,
    log: TestLog,
}

enum PumpExit {
    Stopped,
    Closed,
    LostCommitAck,
}

impl PumpExit {
    fn log(&self, log: &TestLog) {
        log.record(match self {
            Self::Stopped => "proxy pump stopped and joined",
            Self::Closed => "proxy connection closed",
            Self::LostCommitAck => {
                "proxy dropped actual COMMIT acknowledgement and both transports"
            }
        });
    }
}

async fn pump(client: TcpStream, upstream: SocketAddr, state: PumpState) -> Result<PumpExit> {
    let server = TcpStream::connect(upstream).await?;
    client.set_nodelay(true)?;
    server.set_nodelay(true)?;
    let (mut client_read, mut client_write) = client.into_split();
    let (mut server_read, mut server_write) = server.into_split();
    let frontend = tokio::io::copy(&mut client_read, &mut server_write);
    let backend = async {
        loop {
            let mut header = [0_u8; 5];
            server_read.read_exact(&mut header).await?;
            let length = u32::from_be_bytes(header[1..5].try_into().expect("four length bytes"));
            anyhow::ensure!(
                (4..=1_048_576).contains(&length),
                "invalid/bounded PG frame length {length}"
            );
            let mut body = vec![0; (length - 4) as usize];
            server_read.read_exact(&mut body).await?;
            if header[0] == b'C' && body == b"COMMIT\0" && state.armed.swap(false, Ordering::SeqCst)
            {
                state.faulted.store(true, Ordering::SeqCst);
                state
                    .log
                    .record("server CommandComplete(COMMIT) observed; acknowledgement withheld");
                state.observed.send(()).context("COMMIT observer closed")?;
                state.release.notified().await;
                return Ok(PumpExit::LostCommitAck);
            }
            client_write.write_all(&header).await?;
            client_write.write_all(&body).await?;
        }
    };
    let outcome: Result<PumpExit> = tokio::select! {
        outcome = frontend => outcome.map(|_| PumpExit::Closed).map_err(Into::into),
        outcome = backend => outcome,
    };
    match outcome {
        Err(error)
            if error.downcast_ref::<std::io::Error>().is_some_and(|error| {
                matches!(
                    error.kind(),
                    std::io::ErrorKind::UnexpectedEof
                        | std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::BrokenPipe
                )
            }) =>
        {
            Ok(PumpExit::Closed)
        }
        other => other,
    }
}
