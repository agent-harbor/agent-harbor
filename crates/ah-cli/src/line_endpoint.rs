// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The serving half shared by Agent Harbor's **capability endpoints**: a Unix
//! socket in a private directory, bound outside a sandbox and handed to the
//! untrusted process inside it, that answers one JSON line with one JSON line.
//!
//! Two endpoints are built on it — the supervisor channel's append-only
//! endpoint (`crate::supervisor_notify`) and the notification hook's drain
//! endpoint (`crate::notification_drain`). What each one *does* is its own
//! [`LineAnswerer`]; everything that makes it safe to hand to an untrusted peer
//! is here, once:
//!
//!   * **A private directory per endpoint**
//!     ([`ah_core::task_manager_wire::ScopedSocketPath`]). A sandbox carries the
//!     socket's *directory* in, so a shared directory would expose every other
//!     endpoint in it; and dropping the endpoint removes the directory with the
//!     socket, so nothing outlives the launch that bound it.
//!   * **Bounded reads.** At most [`LineLimits::max_request_bytes`] are read,
//!     and a peer has [`LineLimits::read_deadline`] to send its line. A peer
//!     that connects and sends nothing is within every byte limit there is;
//!     measured against the supervisor endpoint before the deadline existed,
//!     one such peer held the channel for the rest of the launch.
//!   * **Bounded concurrency.** At most [`LineLimits::max_connections`]
//!     connections are held at once ([`MAX_CONCURRENT_CONNECTIONS`] for both
//!     endpoints). Without a cap, a peer that opens connections in a loop costs
//!     the trusted host one descriptor, one task and one read buffer per
//!     connection, each for up to a whole read deadline, without bound. A
//!     saturated endpoint stops *accepting* rather than accepting and closing;
//!     `serve` explains why that is the choice that cannot starve a legitimate
//!     holder.
//!   * **Reads in parallel, answers in series.** Each peer is read on a task of
//!     its own, so a silent one never holds the endpoint; answers are
//!     serialized, so whatever the answerer decides against its store is not
//!     raced by a second handler.
//!   * **One request per connection**, however many lines arrive.

use std::future::Future;
// These four are used only by the Unix endpoint below (`use super::{..}`);
// ungated, `-D warnings` failed the Windows build on them.
#[cfg(unix)]
use std::path::Path;
use std::pin::Pin;
#[cfg(unix)]
use std::sync::Arc;
use std::time::Duration;

#[cfg(unix)]
use anyhow::{Context, Result};
use serde::Serialize;

/// The connection cap both capability endpoints are bound with.
///
/// A legitimate holder connects, sends one short line and is answered at once,
/// so it holds a slot for milliseconds: even a hook fired for every call of a
/// burst of parallel tool calls stays well below this. An idle peer holds a
/// slot for a whole read deadline, so this is also the most descriptors, tasks
/// and request buffers (`max_request_bytes` each) an untrusted peer can make
/// the trusted host keep alive at once.
pub const MAX_CONCURRENT_CONNECTIONS: usize = 16;

/// How often, at most, a saturated endpoint says so at `warn`. A peer that
/// keeps the endpoint saturated would otherwise produce one line per accepted
/// connection; in between, saturations are counted and reported with the next
/// warning.
#[cfg(unix)]
const SATURATION_WARN_INTERVAL: Duration = Duration::from_secs(60);

/// What one endpoint does with a request line.
pub trait LineAnswerer: Send + Sync + 'static {
    /// The answer, written back as one JSON line.
    type Response: Serialize + Send;

    /// Answer one request line. Infallible by design: a refusal is a response,
    /// because the holder must learn why it was not served.
    fn answer<'a>(
        &'a self,
        line: &'a str,
    ) -> Pin<Box<dyn Future<Output = Self::Response> + Send + 'a>>;
}

/// The bounds an endpoint holds its untrusted peer to.
#[derive(Debug, Clone, Copy)]
pub struct LineLimits {
    /// The most bytes a request line may be.
    pub max_request_bytes: u64,
    /// How long a connected peer has to send its line.
    pub read_deadline: Duration,
    /// The most connections held at once. Further peers wait in the socket's
    /// accept queue, in arrival order, until a held one closes. Must be at
    /// least 1.
    pub max_connections: usize,
}

/// The names an endpoint logs and allocates under.
#[derive(Debug, Clone, Copy)]
pub struct LineEndpointNames {
    /// `operation` field of every log line (`specs/Logging-Guidelines.md`).
    pub operation: &'static str,
    /// Prefix of the endpoint's private directory.
    pub directory_prefix: &'static str,
    /// The socket's file name inside it.
    pub socket_file: &'static str,
}

#[cfg(unix)]
mod unix {
    use super::{
        Arc, Context, Duration, LineAnswerer, LineEndpointNames, LineLimits, Path, Result,
        SATURATION_WARN_INTERVAL,
    };

    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{UnixListener, UnixStream};
    use tokio::sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError};
    use tracing::{debug, warn};

    /// A bound, serving endpoint. Dropping it stops serving and removes the
    /// socket together with its private directory.
    #[must_use = "dropping the endpoint closes the channel it was bound for"]
    pub struct LineEndpoint {
        scoped: ah_core::task_manager_wire::ScopedSocketPath,
        serving: tokio::task::JoinHandle<()>,
        operation: &'static str,
        #[cfg_attr(not(test), allow(dead_code))]
        held: Arc<ConnectionGauge>,
    }

    impl LineEndpoint {
        /// Allocate a private directory, bind the socket in it and start
        /// serving `answerer`.
        ///
        /// # Errors
        ///
        /// Returns an error when `limits.max_connections` is zero, or when the
        /// directory cannot be allocated or the socket cannot be bound.
        pub fn bind<A: LineAnswerer>(
            names: LineEndpointNames,
            limits: LineLimits,
            answerer: A,
        ) -> Result<Self> {
            // A zero cap would accept nothing, ever: a silent outage rather
            // than a bound, so it is refused up front.
            anyhow::ensure!(
                limits.max_connections > 0,
                "the {} endpoint needs room for at least one connection",
                names.operation
            );
            let scoped = ah_core::task_manager_wire::ScopedSocketPath::new(
                names.directory_prefix,
                names.socket_file,
            )
            .with_context(|| format!("allocate the {} endpoint's directory", names.operation))?;
            let listener = UnixListener::bind(scoped.path())
                .with_context(|| format!("bind {}", scoped.path().display()))?;
            let held = Arc::new(ConnectionGauge::default());
            let serving = tokio::spawn(serve(
                listener,
                Arc::new(answerer),
                limits,
                names.operation,
                Arc::clone(&held),
            ));
            Ok(Self {
                scoped,
                serving,
                operation: names.operation,
                held,
            })
        }

        /// The path a holder connects to.
        #[must_use]
        pub fn socket_path(&self) -> &Path {
            self.scoped.path()
        }

        /// The private directory a sandbox has to carry for the socket to be
        /// reachable inside it.
        #[must_use]
        pub fn socket_dir(&self) -> &Path {
            self.scoped.path().parent().unwrap_or_else(|| Path::new("/"))
        }

        /// The connections this endpoint holds right now.
        #[cfg(test)]
        pub(crate) fn held_connections(&self) -> usize {
            self.held.current.load(Ordering::SeqCst)
        }

        /// The most connections this endpoint has held at once since it was
        /// bound.
        #[cfg(test)]
        pub(crate) fn peak_held_connections(&self) -> usize {
            self.held.peak.load(Ordering::SeqCst)
        }
    }

    impl Drop for LineEndpoint {
        fn drop(&mut self) {
            self.serving.abort();
            debug!(
                component = "ah-cli",
                operation = self.operation,
                socket = %self.scoped.path().display(),
                "closed the endpoint"
            );
        }
    }

    /// How many connections are held now, and the most held at once. Kept
    /// apart from the semaphore so the cap can be observed independently of
    /// the mechanism that enforces it.
    #[derive(Default)]
    struct ConnectionGauge {
        current: AtomicUsize,
        peak: AtomicUsize,
    }

    /// One held connection: its slot under the cap and its place in the
    /// gauge, both given back when the connection's task ends, however it
    /// ends.
    struct HeldConnection {
        _slot: OwnedSemaphorePermit,
        gauge: Arc<ConnectionGauge>,
    }

    impl HeldConnection {
        fn new(slot: OwnedSemaphorePermit, gauge: Arc<ConnectionGauge>) -> Self {
            let now = gauge.current.fetch_add(1, Ordering::SeqCst) + 1;
            gauge.peak.fetch_max(now, Ordering::SeqCst);
            Self { _slot: slot, gauge }
        }
    }

    impl Drop for HeldConnection {
        fn drop(&mut self) {
            self.gauge.current.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// Rate-limits the saturation warning to one per
    /// [`SATURATION_WARN_INTERVAL`], counting the saturations it did not log
    /// so the next warning still reports how hard the cap was pressed.
    #[derive(Default)]
    struct SaturationLog {
        last_warned: Option<Instant>,
        unlogged: u64,
    }

    impl SaturationLog {
        fn saturated(&mut self, operation: &'static str, limits: LineLimits) {
            let due = self
                .last_warned
                .is_none_or(|warned| warned.elapsed() >= SATURATION_WARN_INTERVAL);
            if !due {
                self.unlogged = self.unlogged.saturating_add(1);
                return;
            }
            warn!(
                component = "ah-cli",
                operation,
                max_connections = limits.max_connections,
                read_deadline_ms = duration_millis(limits.read_deadline),
                saturations_since_last_warning = self.unlogged,
                "the endpoint holds as many connections as it allows; new peers wait to be \
                 accepted until one closes, and an idle one is dropped at the read deadline"
            );
            self.last_warned = Some(Instant::now());
            self.unlogged = 0;
        }
    }

    fn duration_millis(duration: Duration) -> u64 {
        u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
    }

    /// Accept and answer connections, at most `limits.max_connections` at once.
    ///
    /// **A saturated endpoint waits to accept; it does not accept and close.**
    /// Both bound the host's resources: a peer that is not accepted costs the
    /// host nothing but a place in the kernel's accept queue, which the listen
    /// backlog bounds in turn (past it, the *peer's* `connect` is what waits
    /// or fails). They differ in who gets the next free slot:
    ///
    ///   * Accept-and-close hands it to whoever happens to connect the instant
    ///     a slot frees. A peer reconnecting in a tight loop wins that race
    ///     every time, and a legitimate hook arriving while the endpoint is
    ///     full is turned away on every attempt: starved indefinitely.
    ///   * Waiting serves the accept queue in arrival order (it is FIFO for
    ///     Unix stream sockets). Connections opened after a legitimate holder
    ///     queue *behind* it, so it is accepted once those ahead of it are
    ///     served or dropped, each within one read deadline, however fast the
    ///     peer reconnects.
    ///
    /// Waiting also spends no work on the flood, where accept-and-close would
    /// accept, close and log every excess connection.
    async fn serve<A: LineAnswerer>(
        listener: UnixListener,
        answerer: Arc<A>,
        limits: LineLimits,
        operation: &'static str,
        held: Arc<ConnectionGauge>,
    ) {
        let answering = Arc::new(tokio::sync::Mutex::new(()));
        let slots = Arc::new(Semaphore::new(limits.max_connections));
        let mut saturation = SaturationLog::default();
        loop {
            // A slot is taken *before* accepting, so a connection beyond the
            // cap is never accepted at all.
            let slot = match Arc::clone(&slots).try_acquire_owned() {
                Ok(slot) => slot,
                Err(TryAcquireError::NoPermits) => {
                    saturation.saturated(operation, limits);
                    match Arc::clone(&slots).acquire_owned().await {
                        Ok(slot) => slot,
                        // The semaphore is never closed; this arm only keeps
                        // the loop total.
                        Err(_) => return,
                    }
                }
                Err(TryAcquireError::Closed) => return,
            };
            match listener.accept().await {
                Ok((stream, _)) => {
                    let connection = HeldConnection::new(slot, Arc::clone(&held));
                    let answerer = Arc::clone(&answerer);
                    let answering = Arc::clone(&answering);
                    tokio::spawn(async move {
                        // Held for the task's whole life, released on any exit.
                        let _connection = connection;
                        if let Err(error) =
                            answer_one(stream, answerer.as_ref(), &answering, limits).await
                        {
                            warn!(
                                component = "ah-cli",
                                operation, "a request could not be served: {error:#}"
                            );
                        }
                    });
                }
                Err(error) => {
                    warn!(
                        component = "ah-cli",
                        operation, "the endpoint stopped accepting: {error:#}"
                    );
                    return;
                }
            }
        }
    }

    /// One request, one response, one connection.
    async fn answer_one<A: LineAnswerer>(
        stream: UnixStream,
        answerer: &A,
        answering: &tokio::sync::Mutex<()>,
        limits: LineLimits,
    ) -> Result<()> {
        let (reader, mut writer) = stream.into_split();
        let mut reader = BufReader::new(reader.take(limits.max_request_bytes));
        let mut line = String::new();
        match tokio::time::timeout(limits.read_deadline, reader.read_line(&mut line)).await {
            Ok(read) => {
                read.context("read the request line")?;
            }
            Err(_) => {
                anyhow::bail!(
                    "a peer connected and sent no request within {:?}; the connection was \
                     dropped",
                    limits.read_deadline
                );
            }
        }
        let response = {
            let _serialized = answering.lock().await;
            answerer.answer(&line).await
        };
        let mut encoded = serde_json::to_string(&response).context("encode the response")?;
        encoded.push('\n');
        writer.write_all(encoded.as_bytes()).await.context("write the response")?;
        writer.flush().await.context("flush the response")?;
        Ok(())
    }
}

#[cfg(unix)]
pub use unix::LineEndpoint;

#[cfg(all(test, unix))]
mod tests {
    use super::{LineAnswerer, LineEndpoint, LineEndpointNames, LineLimits};

    use std::future::Future;
    use std::pin::Pin;
    use std::time::{Duration, Instant};

    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;

    /// Answers every line with the line itself, so a served request is
    /// recognizable.
    struct Echo;

    impl LineAnswerer for Echo {
        type Response = serde_json::Value;

        fn answer<'a>(
            &'a self,
            line: &'a str,
        ) -> Pin<Box<dyn Future<Output = Self::Response> + Send + 'a>> {
            Box::pin(async move { serde_json::json!({ "echo": line.trim_end() }) })
        }
    }

    fn bind_echo(limits: LineLimits) -> LineEndpoint {
        LineEndpoint::bind(
            LineEndpointNames {
                operation: "line_endpoint_test",
                directory_prefix: "lep-",
                socket_file: "test.sock",
            },
            limits,
            Echo,
        )
        .expect("bind the test endpoint")
    }

    /// Regression: an untrusted peer opening idle connections in a loop made
    /// the host hold one task and one descriptor per connection, without
    /// bound, for a whole read deadline each. The cap must hold under such a
    /// flood, and a legitimate request queued behind the flood must still be
    /// served once the idle connections ahead of it are dropped.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn an_idle_connection_flood_is_capped_and_a_queued_request_is_still_served() {
        const LIMIT: usize = 4;
        const FLOOD: usize = LIMIT * 3;
        // Generous enough that a loaded test host does not drop an idle
        // connection before the cap is sampled.
        const DEADLINE: Duration = Duration::from_secs(2);
        let endpoint = bind_echo(LineLimits {
            max_request_bytes: 1024,
            read_deadline: DEADLINE,
            max_connections: LIMIT,
        });

        let mut idle = Vec::with_capacity(FLOOD);
        for _ in 0..FLOOD {
            idle.push(UnixStream::connect(endpoint.socket_path()).await.expect("connect idle"));
        }

        // Give the server time to accept everything it is willing to, while
        // staying well inside the read deadline so no idle connection has been
        // dropped yet.
        let settling = Instant::now();
        while endpoint.held_connections() < LIMIT && settling.elapsed() < DEADLINE / 3 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(DEADLINE / 5).await;
        assert_eq!(
            endpoint.held_connections(),
            LIMIT,
            "the endpoint must fill its cap under a flood, and hold no more"
        );
        assert!(
            endpoint.peak_held_connections() <= LIMIT,
            "held {} connections at once under a flood of {FLOOD}; the cap is {LIMIT}",
            endpoint.peak_held_connections()
        );

        // A legitimate request now queues behind FLOOD - LIMIT idle peers:
        // they are accepted LIMIT at a time and dropped a read deadline later,
        // so it is served after about FLOOD / LIMIT deadlines.
        let bound = DEADLINE * u32::try_from(FLOOD / LIMIT + 3).expect("small");
        let asked = Instant::now();
        let reply = tokio::time::timeout(bound, async {
            let stream = UnixStream::connect(endpoint.socket_path()).await?;
            let (reader, mut writer) = stream.into_split();
            writer.write_all(b"hello\n").await?;
            let mut line = String::new();
            BufReader::new(reader).read_line(&mut line).await?;
            std::io::Result::Ok(line)
        })
        .await
        .unwrap_or_else(|_| panic!("a queued request was not served within {bound:?}"))
        .expect("exchange the request");
        let reply: serde_json::Value = serde_json::from_str(&reply).expect("decode the reply");
        assert_eq!(reply, serde_json::json!({ "echo": "hello" }));
        assert!(
            endpoint.peak_held_connections() <= LIMIT,
            "held {} connections at once while draining the flood; the cap is {LIMIT} \
             (served after {:?})",
            endpoint.peak_held_connections(),
            asked.elapsed()
        );
        drop(idle);
    }

    /// Dropping an endpoint while it is saturated (its serving loop parked on
    /// the cap, not on `accept`) must still stop it at once: the listener is
    /// closed, so a peer still waiting in the accept queue is disconnected
    /// rather than left waiting for a slot that will never be granted.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn dropping_a_saturated_endpoint_disconnects_queued_peers_promptly() {
        // Far longer than the test's bound, so only teardown can explain the
        // queued peer being released.
        const DEADLINE: Duration = Duration::from_secs(60);
        const BOUND: Duration = Duration::from_secs(10);
        let endpoint = bind_echo(LineLimits {
            max_request_bytes: 1024,
            read_deadline: DEADLINE,
            max_connections: 1,
        });
        let socket = endpoint.socket_path().to_path_buf();

        let _held = UnixStream::connect(&socket).await.expect("connect the held peer");
        let waiting = Instant::now();
        while endpoint.held_connections() < 1 {
            assert!(
                waiting.elapsed() < BOUND,
                "the first peer was never accepted"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let queued = UnixStream::connect(&socket).await.expect("connect the queued peer");
        let (reader, mut writer) = queued.into_split();
        writer.write_all(b"hello\n").await.expect("send the queued request");

        drop(endpoint);

        // The queued peer is never answered: its read ends (EOF or a reset)
        // because the listener it queued on is gone.
        let mut line = String::new();
        let ended = tokio::time::timeout(BOUND, BufReader::new(reader).read_line(&mut line))
            .await
            .unwrap_or_else(|_| panic!("a queued peer was still waiting {BOUND:?} after teardown"));
        assert!(
            matches!(ended, Ok(0) | Err(_)),
            "a queued peer was answered after teardown: {line:?}"
        );
        assert!(!socket.exists(), "teardown must remove the socket");
    }

    /// A zero cap would accept nothing, ever; it is refused at bind time.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_zero_connection_cap_is_refused() {
        let refused = LineEndpoint::bind(
            LineEndpointNames {
                operation: "line_endpoint_test",
                directory_prefix: "lep-",
                socket_file: "test.sock",
            },
            LineLimits {
                max_request_bytes: 1024,
                read_deadline: Duration::from_secs(1),
                max_connections: 0,
            },
            Echo,
        );
        assert!(refused.is_err(), "a zero connection cap must be refused");
    }
}
