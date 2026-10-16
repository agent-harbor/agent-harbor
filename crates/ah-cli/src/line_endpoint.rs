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
//!   * **Reads in parallel, answers in series.** Each peer is read on a task of
//!     its own, so a silent one never holds the endpoint; answers are
//!     serialized, so whatever the answerer decides against its store is not
//!     raced by a second handler.
//!   * **One request per connection**, however many lines arrive.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::Serialize;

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
    use super::{Arc, Context, LineAnswerer, LineEndpointNames, LineLimits, Path, Result};

    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{UnixListener, UnixStream};
    use tracing::{debug, warn};

    /// A bound, serving endpoint. Dropping it stops serving and removes the
    /// socket together with its private directory.
    #[must_use = "dropping the endpoint closes the channel it was bound for"]
    pub struct LineEndpoint {
        scoped: ah_core::task_manager_wire::ScopedSocketPath,
        serving: tokio::task::JoinHandle<()>,
        operation: &'static str,
    }

    impl LineEndpoint {
        /// Allocate a private directory, bind the socket in it and start
        /// serving `answerer`.
        ///
        /// # Errors
        ///
        /// Returns an error when the directory cannot be allocated or the
        /// socket cannot be bound.
        pub fn bind<A: LineAnswerer>(
            names: LineEndpointNames,
            limits: LineLimits,
            answerer: A,
        ) -> Result<Self> {
            let scoped = ah_core::task_manager_wire::ScopedSocketPath::new(
                names.directory_prefix,
                names.socket_file,
            )
            .with_context(|| format!("allocate the {} endpoint's directory", names.operation))?;
            let listener = UnixListener::bind(scoped.path())
                .with_context(|| format!("bind {}", scoped.path().display()))?;
            let serving =
                tokio::spawn(serve(listener, Arc::new(answerer), limits, names.operation));
            Ok(Self {
                scoped,
                serving,
                operation: names.operation,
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

    async fn serve<A: LineAnswerer>(
        listener: UnixListener,
        answerer: Arc<A>,
        limits: LineLimits,
        operation: &'static str,
    ) {
        let answering = Arc::new(tokio::sync::Mutex::new(()));
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let answerer = Arc::clone(&answerer);
                    let answering = Arc::clone(&answering);
                    tokio::spawn(async move {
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
