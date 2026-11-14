// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How the device relay reaches the remote proxy for each tunnel
//! (`specs/Remote-LLM-Proxy-Launch.md` § "Transient failures while the agent
//! runs", decision Q112).
//!
//! The relay opens a new TCP connection to the proxy for every provider
//! `CONNECT` (and for each attempt of the credential shim's link). A device's
//! name service can fail for seconds at a time: a busy mDNS responder answers
//! a `.local` lookup "no such name", Wi-Fi reconnects, and a redeploy restarts
//! the responder. Before Q112, one such failure refused the agent's tunnel at
//! once, and Claude Code ended its turn with `ERR_PROXY_TUNNEL` while the
//! proxy itself was healthy. [`Dialer`] makes the dial survive that:
//!
//! - **It remembers the address that worked.** The relay calls
//!   [`Dialer::remember`] once a connection's TLS handshake has completed
//!   against the verified CA, so only an address that proved to be the
//!   proxy is remembered. When a later lookup fails, that address is dialled
//!   instead. The handshake still verifies the URL's host, so the fallback
//!   changes the route, never what is trusted (as `--remote-proxy-dial` does,
//!   decision Q93). A lookup that succeeds is tried first, so a proxy that
//!   moved is followed; when none of its addresses can be reached and it
//!   left the remembered address out, that address is dialled too
//!   (decision Q115).
//! - **It bounds the lookup.** A lookup that does not answer within
//!   [`LOOKUP_TIMEOUT`] counts as failed: an overloaded `nscd` can hold a
//!   lookup for seconds, and the agent is waiting on its `CONNECT`. A lookup
//!   that timed out falls back to the remembered address like any failed one,
//!   and is not repeated when there is none.
//! - **It tries the remembered address first** when a lookup returns it among
//!   several, so a dead address listed before it does not delay every tunnel.
//! - **It repeats a transient failure** after the delays of
//!   [`TRANSIENT_RETRY_SCHEDULE`], with a budget for each [`Dialer::dial`]
//!   call (that is, each tunnel): a failed lookup with no remembered address
//!   to fall back to, or a connection that was refused, reset or found the
//!   network unreachable. A timeout is not repeated, since it has already
//!   waited longer than the whole budget. TLS failures and everything after
//!   the relay's `CONNECT` is sent are the caller's and are never repeated.
//! - **It says why it gave up** ([`DialError::cause`],
//!   [`DialError::agent_message`], decision Q115): the step that failed and
//!   the OS error class, which the relay puts in its refusal to the agent,
//!   its tunnel log and its end-of-session line.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::net::TcpStream;

use super::transient::{TRANSIENT_RETRY_SCHEDULE, io_error_class, is_transient_io, retry_note};

/// How long a lookup may take before it counts as failed (module
/// documentation). Well under the connect timeout, and longer than a
/// healthy mDNS answer.
pub const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// The tunnel-log code of a lookup that failed when no remembered address
/// could be reached either.
pub const LOOKUP_FAILED_CODE: &str = "remote_relay_proxy_lookup_failed";

/// The tunnel-log code of a connection to the proxy that failed or timed out.
pub const UNREACHABLE_CODE: &str = "remote_relay_proxy_unreachable";

/// A host-name lookup: the addresses of `(host, port)`.
pub type Lookup = Arc<
    dyn Fn(String, u16) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send>>
        + Send
        + Sync,
>;

/// A TCP connection to one address. The relay's is [`system_connect`]; a
/// test stands in one that fails on demand with an OS error a loopback
/// socket cannot produce (`EHOSTUNREACH`, `ENFILE`).
pub type Connect = Arc<
    dyn Fn(SocketAddr) -> Pin<Box<dyn Future<Output = io::Result<TcpStream>> + Send>> + Send + Sync,
>;

/// The system's connect (`tokio::net::TcpStream::connect`).
pub fn system_connect() -> Connect {
    Arc::new(|addr| Box::pin(TcpStream::connect(addr)))
}

/// The system resolver (`getaddrinfo` through `tokio::net::lookup_host`).
pub fn system_lookup() -> Lookup {
    Arc::new(|host, port| {
        Box::pin(async move {
            tokio::net::lookup_host((host.as_str(), port))
                .await
                .map(|addrs| addrs.collect())
        })
    })
}

/// Where the proxy is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    /// A name that is looked up for each dial.
    Name {
        /// The host name (or address literal), without brackets.
        host: String,
        /// The port.
        port: u16,
    },
    /// An address the launcher resolved (`--remote-proxy-dial`, decision Q93):
    /// no lookup.
    Fixed(SocketAddr),
}

impl Route {
    /// The route as `host:port`, for the log.
    fn display(&self) -> String {
        match self {
            Self::Name { host, port } if host.contains(':') => format!("[{host}]:{port}"),
            Self::Name { host, port } => format!("{host}:{port}"),
            Self::Fixed(addr) => addr.to_string(),
        }
    }
}

/// A TCP connection to the proxy and the address it was made to (for
/// [`Dialer::remember`] once its handshake completes).
pub struct Dialed {
    /// The connection.
    pub stream: TcpStream,
    /// The address it was made to.
    pub addr: SocketAddr,
}

/// Why one attempt failed.
#[derive(Debug)]
enum Failure {
    /// The lookup failed, with no remembered address to fall back to, or the
    /// remembered address could not be reached either (`fallback`).
    Lookup {
        host: String,
        error: io::Error,
        fallback: Option<(SocketAddr, Box<Failure>)>,
    },
    /// The connection to `addr` failed.
    Connect { addr: SocketAddr, error: io::Error },
    /// The connection to `addr` did not complete in time.
    TimedOut { addr: SocketAddr, after: Duration },
    /// The lookup answered, every address it gave failed (`answered`), and
    /// so did the remembered address it had left out (`remembered`,
    /// decision Q115).
    Bypassed {
        answered: Box<Failure>,
        remembered: SocketAddr,
        fallback: Box<Failure>,
    },
}

impl Failure {
    /// Whether a repeat may succeed (module documentation).
    fn is_transient(&self) -> bool {
        match self {
            // Repeated only when neither part timed out: a repeat would wait
            // on that address again.
            Self::Bypassed {
                answered, fallback, ..
            } => answered.is_transient() && fallback.is_transient(),
            // A lookup has no reliable "permanent" answer: a busy mDNS
            // responder can answer "no such name" (decision Q103).
            Self::Lookup {
                error, fallback, ..
            } => match fallback {
                // A lookup that timed out has already made the agent wait
                // [`LOOKUP_TIMEOUT`].
                None => !matches!(
                    error.kind(),
                    io::ErrorKind::InvalidInput | io::ErrorKind::TimedOut
                ),
                Some((_, failure)) => failure.is_transient(),
            },
            // `TimedOut` from the OS is a timeout too: not repeated.
            Self::Connect { error, .. } => {
                error.kind() != io::ErrorKind::TimedOut && is_transient_io(error)
            }
            Self::TimedOut { .. } => false,
        }
    }

    /// The failure for the tunnel log; `route` names the proxy as
    /// configured, so the log keeps its name beside the address dialled.
    fn describe(&self, route: &str) -> String {
        let to = |addr: &SocketAddr| {
            if addr.to_string() == route {
                route.to_string()
            } else {
                format!("{route} ({addr})")
            }
        };
        match self {
            Self::Lookup {
                host,
                error,
                fallback,
            } => {
                let mut text = format!("name lookup of {host} failed: {error}");
                if let Some((addr, failure)) = fallback {
                    text.push_str(&format!(
                        "; its last working address {addr} failed too: {}",
                        failure.describe(route)
                    ));
                }
                text
            }
            Self::Connect { addr, error } => format!("no connection to {}: {error}", to(addr)),
            Self::TimedOut { addr, after } => {
                format!(
                    "no connection to {}: timed out after {} s",
                    to(addr),
                    after.as_secs()
                )
            }
            Self::Bypassed {
                answered,
                remembered,
                fallback,
            } => format!(
                "{}; its last working address {remembered}, which the lookup left out, failed \
                 too: {}",
                answered.describe(route),
                fallback.describe(route)
            ),
        }
    }

    /// The failure's cause, short enough for the agent's refusal and the
    /// end-of-session line (decision Q115): which step failed and the OS
    /// error class ([`io_error_class`]), never an address.
    fn cause(&self) -> String {
        match self {
            Self::Lookup {
                error, fallback, ..
            } => {
                let mut cause = format!("proxy lookup failed: {}", io_error_class(error));
                if let Some((_, failure)) = fallback {
                    cause.push_str(&format!("; last working address: {}", failure.cause()));
                }
                cause
            }
            Self::Connect { error, .. } => io_error_class(error),
            Self::TimedOut { after, .. } => {
                format!("connection timed out after {} s", after.as_secs())
            }
            Self::Bypassed {
                answered, fallback, ..
            } => format!(
                "{}; last working address: {}",
                answered.cause(),
                fallback.cause()
            ),
        }
    }
}

/// Why a dial gave up: the tunnel-log code and detail of the refusal.
#[derive(Debug)]
pub struct DialError {
    code: &'static str,
    detail: String,
    cause: String,
    retries: u32,
}

impl DialError {
    /// A handshake to `addr` that did not complete in time: the TCP
    /// connection was made, so the dial itself succeeded.
    pub fn handshake_timed_out(route: &str, addr: SocketAddr, after: Duration) -> Self {
        Self {
            code: UNREACHABLE_CODE,
            detail: format!(
                "no TLS handshake with {route} ({addr}): timed out after {} s",
                after.as_secs()
            ),
            cause: format!("TLS handshake timed out after {} s", after.as_secs()),
            retries: 0,
        }
    }

    /// The tunnel-log code ([`LOOKUP_FAILED_CODE`] or [`UNREACHABLE_CODE`]).
    pub fn code(&self) -> &'static str {
        self.code
    }

    /// The failure and, when there were any, the retries.
    pub fn detail(&self) -> &str {
        &self.detail
    }

    /// The step that failed and its OS error class, without addresses, for
    /// example `No route to host (EHOSTUNREACH)` or `proxy lookup failed:
    /// Too many open files in system (ENFILE)` (decision Q115).
    pub fn cause(&self) -> &str {
        &self.cause
    }

    /// The refusal's message to the agent (decision Q115): what failed, its
    /// class and how often it was retried, for example `proxy unreachable:
    /// No route to host (EHOSTUNREACH), retried 4 times`. It names no
    /// address, header or credential.
    pub fn agent_message(&self) -> String {
        let cause = self.cause.as_str();
        // A lookup cause already says it was the lookup.
        let mut message = if cause.starts_with("proxy lookup failed") {
            cause.to_string()
        } else {
            format!("proxy unreachable: {cause}")
        };
        match self.retries {
            0 => {}
            1 => message.push_str(", retried once"),
            retries => message.push_str(&format!(", retried {retries} times")),
        }
        message
    }
}

impl std::fmt::Display for DialError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.detail, self.code)
    }
}

/// How the relay dials the proxy (module documentation). One per relay,
/// shared by its connections.
pub struct Dialer {
    route: Route,
    lookup: Lookup,
    connect: Connect,
    /// The address of the last connection whose handshake completed.
    remembered: Mutex<Option<SocketAddr>>,
    schedule: Vec<Duration>,
    connect_timeout: Duration,
    lookup_timeout: Duration,
}

impl Dialer {
    /// A dialer for `route` with the system resolver, the Q103 schedule and
    /// `connect_timeout` for each connection.
    pub fn new(route: Route, connect_timeout: Duration) -> Self {
        Self::with(
            route,
            system_lookup(),
            TRANSIENT_RETRY_SCHEDULE.to_vec(),
            connect_timeout,
        )
    }

    /// A dialer with its parts given (tests use a scripted lookup and short
    /// delays).
    pub fn with(
        route: Route,
        lookup: Lookup,
        schedule: Vec<Duration>,
        connect_timeout: Duration,
    ) -> Self {
        Self {
            route,
            lookup,
            connect: system_connect(),
            remembered: Mutex::new(None),
            schedule,
            connect_timeout,
            lookup_timeout: LOOKUP_TIMEOUT.min(connect_timeout),
        }
    }

    /// The same dialer with another connect (tests use one that fails on
    /// demand, [`Connect`]).
    pub fn with_connect(mut self, connect: Connect) -> Self {
        self.connect = connect;
        self
    }

    /// The same dialer with another lookup timeout (tests use a short one).
    pub fn with_lookup_timeout(mut self, lookup_timeout: Duration) -> Self {
        self.lookup_timeout = lookup_timeout;
        self
    }

    /// The route, as `host:port`.
    pub fn route_display(&self) -> String {
        self.route.display()
    }

    /// The remembered address, if any.
    pub fn remembered(&self) -> Option<SocketAddr> {
        *self.remembered.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Remember `addr` as the proxy's working address: call it once a
    /// connection to it has completed its TLS handshake with the verified
    /// CA. A fixed route has nothing to remember.
    pub fn remember(&self, addr: SocketAddr) {
        if matches!(self.route, Route::Name { .. }) {
            *self.remembered.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(addr);
        }
    }

    /// A TCP connection to the proxy, repeating transient failures within
    /// this call's own budget (module documentation).
    pub async fn dial(&self) -> Result<Dialed, DialError> {
        let mut retries = 0u32;
        let mut waited = Duration::ZERO;
        loop {
            let failure = match self.attempt().await {
                Ok(dialed) => {
                    if retries > 0 {
                        tracing::info!(
                            proxy = %self.route.display(),
                            addr = %dialed.addr,
                            retries,
                            waited_ms = waited.as_millis() as u64,
                            "device relay: reached the remote proxy after transient connection \
                             failures"
                        );
                    }
                    return Ok(dialed);
                }
                Err(failure) => failure,
            };
            let delay = failure
                .is_transient()
                .then(|| self.schedule.get(retries as usize).copied())
                .flatten();
            let Some(delay) = delay else {
                let code = match failure {
                    Failure::Lookup { .. } => LOOKUP_FAILED_CODE,
                    Failure::Connect { .. }
                    | Failure::TimedOut { .. }
                    | Failure::Bypassed { .. } => UNREACHABLE_CODE,
                };
                return Err(DialError {
                    code,
                    detail: format!(
                        "{}{}",
                        failure.describe(&self.route.display()),
                        retry_note(retries, waited)
                    ),
                    cause: failure.cause(),
                    retries,
                });
            };
            tracing::warn!(
                proxy = %self.route.display(),
                attempt = retries + 1,
                retry_in_ms = delay.as_millis() as u64,
                error = %failure.describe(&self.route.display()),
                "device relay: transient connection failure; retrying"
            );
            tokio::time::sleep(delay).await;
            retries += 1;
            waited += delay;
        }
    }

    /// One attempt: look the name up (or take the fixed address), falling
    /// back to the remembered address when the lookup fails, and try each
    /// address in order.
    async fn attempt(&self) -> Result<Dialed, Failure> {
        let (host, port) = match &self.route {
            Route::Fixed(addr) => return self.connect_any(&[*addr]).await,
            Route::Name { host, port } => (host, *port),
        };
        let lookup = tokio::time::timeout(self.lookup_timeout, (self.lookup)(host.clone(), port));
        let error = match lookup.await {
            Ok(Ok(addrs)) if !addrs.is_empty() => return self.connect_answered(&addrs).await,
            Ok(Ok(_)) => io::Error::new(io::ErrorKind::NotFound, "the name resolved to no address"),
            Ok(Err(error)) => error,
            Err(_) => io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "the lookup timed out after {} ms",
                    self.lookup_timeout.as_millis()
                ),
            ),
        };
        let Some(remembered) = self.remembered() else {
            return Err(Failure::Lookup {
                host: host.clone(),
                error,
                fallback: None,
            });
        };
        tracing::warn!(
            proxy = %self.route.display(),
            %remembered,
            %error,
            "device relay: the proxy's name did not resolve; dialling its last working address"
        );
        self.connect_any(&[remembered]).await.map_err(|failure| Failure::Lookup {
            host: host.clone(),
            error,
            fallback: Some((remembered, Box::new(failure))),
        })
    }

    /// A connection to one of the addresses a lookup answered
    /// ([`Self::connect_any`]); when none accepts one and the remembered
    /// address is not among them, the remembered address too (decision
    /// Q115). A lookup can answer without the address that works: on a
    /// macOS device whose route to the proxy failed and recovered, the
    /// proxy's `.local` name kept resolving to its other addresses only,
    /// every one unreachable, while the address of two days' tunnels was
    /// left out of the answer. The answer is still tried first, so a proxy
    /// that moved is followed, and the handshake still verifies the URL's
    /// host, so only the route changes.
    async fn connect_answered(&self, addrs: &[SocketAddr]) -> Result<Dialed, Failure> {
        let answered = match self.connect_any(addrs).await {
            Ok(dialed) => return Ok(dialed),
            Err(failure) => failure,
        };
        let Some(remembered) = self.remembered().filter(|addr| !addrs.contains(addr)) else {
            return Err(answered);
        };
        tracing::warn!(
            proxy = %self.route.display(),
            %remembered,
            error = %answered.describe(&self.route.display()),
            "device relay: no address the lookup answered was reachable; dialling the proxy's \
             last working address"
        );
        self.connect_any(&[remembered]).await.map_err(|fallback| Failure::Bypassed {
            answered: Box::new(answered),
            remembered,
            fallback: Box::new(fallback),
        })
    }

    /// A connection to the first of `addrs` that accepts one, trying the
    /// remembered address first when it is among them; when none does, the
    /// failure that decides whether the attempt is repeated ([`decisive`]).
    async fn connect_any(&self, addrs: &[SocketAddr]) -> Result<Dialed, Failure> {
        let mut order = addrs.to_vec();
        let remembered = self.remembered();
        if let Some(position) = order.iter().position(|addr| Some(*addr) == remembered) {
            order.swap(0, position);
        }
        let mut failures = Vec::with_capacity(order.len());
        for addr in order {
            match tokio::time::timeout(self.connect_timeout, (self.connect)(addr)).await {
                Ok(Ok(stream)) => return Ok(Dialed { stream, addr }),
                Ok(Err(error)) => failures.push(Failure::Connect { addr, error }),
                Err(_) => failures.push(Failure::TimedOut {
                    addr,
                    after: self.connect_timeout,
                }),
            }
        }
        Err(decisive(failures))
    }
}

/// Of the failures of one attempt's addresses, the one that decides it: a
/// timeout when any address timed out, since repeating the attempt would wait
/// on that address again; otherwise the last failure. `failures` is never
/// empty (a fixed address, a non-empty lookup, or the remembered address).
fn decisive(failures: Vec<Failure>) -> Failure {
    let timed_out = failures.iter().position(|failure| matches!(failure, Failure::TimedOut { .. }));
    let mut failures = failures;
    match timed_out {
        Some(index) => failures.swap_remove(index),
        None => failures.pop().unwrap_or_else(|| Failure::Connect {
            addr: SocketAddr::from(([0, 0, 0, 0], 0)),
            error: io::Error::new(io::ErrorKind::NotFound, "no address to dial"),
        }),
    }
}

#[cfg(test)]
mod tests {
    //! Real loopback listeners and real refused connections. The lookup is
    //! scripted: the property under test is how the dial behaves when a
    //! device's resolver fails for a moment, and the system resolver cannot
    //! be made to fail on demand.

    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// A loopback address nothing listens on.
    fn closed_addr() -> SocketAddr {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.local_addr().expect("addr")
    }

    /// A lookup that answers from `script` in order (and repeats the last
    /// answer), counting its calls. `Err` answers are `EBUSY`, the fleet's
    /// `.local` failure.
    fn scripted(script: Vec<Option<SocketAddr>>) -> (Lookup, Arc<AtomicU32>) {
        let calls = Arc::new(AtomicU32::new(0));
        let counter = calls.clone();
        let script = Arc::new(Mutex::new(VecDeque::from(script)));
        let lookup: Lookup = Arc::new(move |_host, _port| {
            counter.fetch_add(1, Ordering::SeqCst);
            let mut script = script.lock().expect("script");
            let answer = if script.len() > 1 {
                script.pop_front().flatten()
            } else {
                script.front().copied().flatten()
            };
            Box::pin(async move {
                answer.map(|addr| vec![addr]).ok_or_else(|| io::Error::from_raw_os_error(16))
            })
        });
        (lookup, calls)
    }

    fn named(lookup: Lookup, schedule: Vec<Duration>) -> Dialer {
        Dialer::with(
            Route::Name {
                host: "proxy.local".to_string(),
                port: 18443,
            },
            lookup,
            schedule,
            Duration::from_secs(5),
        )
    }

    #[tokio::test]
    async fn lookup_failure_dials_the_remembered_address() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let (lookup, calls) = scripted(vec![Some(addr), None]);
        let dialer = named(lookup, vec![]);
        let first = dialer.dial().await.expect("the lookup works");
        assert_eq!(first.addr, addr);
        assert_eq!(
            dialer.remembered(),
            None,
            "nothing until a handshake completes"
        );
        dialer.remember(first.addr);
        // The resolver fails now, with no retries left: only the remembered
        // address can serve the dial.
        let second = dialer.dial().await.expect("the remembered address serves it");
        assert_eq!(second.addr, addr);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "the name was looked up both times"
        );
    }

    /// The persistent case (decision Q112): after one failed exchange with
    /// `nscd`, glibc resolves a process's next 100 lookups in-process, where
    /// a Nix-built relay cannot resolve a `.local` name. A long-running relay
    /// then saw about 100 tunnels in a row refused while new launches
    /// worked. With the remembered address, none of those dials fails or
    /// waits, and the dial follows the name once it resolves again.
    #[tokio::test]
    async fn long_lookup_outage_costs_no_tunnel() {
        let old = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let new = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let (old_addr, new_addr) = (
            old.local_addr().expect("addr"),
            new.local_addr().expect("addr"),
        );
        // Accept and drop, so 150 dials never fill the listener's backlog.
        let acceptor = tokio::spawn(async move {
            while let Ok((stream, _)) = old.accept().await {
                drop(stream);
            }
        });
        let mut script = vec![Some(old_addr)];
        script.extend(std::iter::repeat_n(None, 150));
        script.push(Some(new_addr));
        let (lookup, calls) = scripted(script);
        // A schedule that would take far longer than the test allows if any
        // dial spent it.
        let dialer = named(lookup, vec![Duration::from_secs(60); 4]);
        let first = dialer.dial().await.expect("the first lookup works");
        dialer.remember(first.addr);
        let outage = tokio::time::timeout(Duration::from_secs(20), async {
            for _ in 0..150 {
                let dialed = dialer.dial().await.expect("served by the remembered address");
                assert_eq!(dialed.addr, old_addr);
                dialer.remember(dialed.addr);
            }
        })
        .await;
        assert!(
            outage.is_ok(),
            "no dial waited for a retry during the outage"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            151,
            "one lookup per dial, no retries"
        );
        let after = dialer.dial().await.expect("the name resolves again");
        assert_eq!(
            after.addr, new_addr,
            "the dial follows the name once it resolves"
        );
        acceptor.abort();
    }

    #[tokio::test]
    async fn successful_lookup_wins_over_the_remembered_address() {
        let old = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let new = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let (old_addr, new_addr) = (
            old.local_addr().expect("addr"),
            new.local_addr().expect("addr"),
        );
        let (lookup, _) = scripted(vec![Some(new_addr)]);
        let dialer = named(lookup, vec![]);
        dialer.remember(old_addr);
        let dialed = dialer.dial().await.expect("dial");
        assert_eq!(
            dialed.addr, new_addr,
            "the proxy moved, and the lookup says so"
        );
        dialer.remember(dialed.addr);
        assert_eq!(dialer.remembered(), Some(new_addr));
    }

    /// Decision Q115: a lookup that answers, but only with addresses that
    /// cannot be reached, and leaves out the remembered one. Before Q115 the
    /// dial never tried the remembered address, so every tunnel was refused
    /// while the proxy was reachable there.
    #[tokio::test]
    async fn a_lookup_that_leaves_out_the_working_address_falls_back_to_it() {
        let proven = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let proven_addr = proven.local_addr().expect("addr");
        let (dead_a, dead_b) = (closed_addr(), closed_addr());
        let lookup: Lookup =
            Arc::new(move |_host, _port| Box::pin(async move { Ok(vec![dead_a, dead_b]) }));
        // No retries: the fallback must serve the first attempt.
        let dialer = named(lookup, vec![]);
        dialer.remember(proven_addr);
        let dialed = dialer.dial().await.expect("the remembered address serves it");
        assert_eq!(dialed.addr, proven_addr);
    }

    /// When the remembered address fails too, the refusal says both, and a
    /// refused (transient) pair is repeated.
    #[tokio::test]
    async fn a_bypassed_remembered_address_that_fails_too_is_unreachable() {
        let (dead, proven) = (closed_addr(), closed_addr());
        let lookup: Lookup = Arc::new(move |_host, _port| Box::pin(async move { Ok(vec![dead]) }));
        let dialer = named(lookup, vec![ms(1)]);
        dialer.remember(proven);
        let error = dialer.dial().await.err().expect("nothing listens");
        assert_eq!(error.code(), UNREACHABLE_CODE);
        assert!(
            error.detail().contains(&format!(
                "its last working address {proven}, which the lookup left out, failed too"
            )),
            "{error}"
        );
        assert!(error.detail().contains("retried 1 time "), "{error}");
        assert!(
            error.cause().contains("; last working address: "),
            "{}",
            error.cause()
        );
        assert!(
            !error.cause().contains("127.0.0.1"),
            "no address in the cause"
        );
    }

    /// A connect that fails with `failure` while `fault` is set, and is the
    /// system's connect otherwise.
    #[cfg(unix)]
    fn faulty_connect(fault: Arc<std::sync::atomic::AtomicBool>, failure: i32) -> Connect {
        Arc::new(move |addr| {
            let failing = fault.load(Ordering::SeqCst);
            Box::pin(async move {
                if failing {
                    Err(io::Error::from_raw_os_error(failure))
                } else {
                    TcpStream::connect(addr).await
                }
            })
        })
    }

    /// Decision Q115: a full file table (`ENFILE`) or descriptor limit
    /// (`EMFILE`) when the relay opens its socket, and a host that is down,
    /// are repeated like a refused connection, and the dial succeeds once
    /// they clear. Before Q115 they were refused at once.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_full_file_table_or_a_host_that_is_down_is_repeated() {
        for failure in [libc::ENFILE, libc::EMFILE, libc::EHOSTDOWN] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let addr = listener.local_addr().expect("addr");
            let fault = Arc::new(std::sync::atomic::AtomicBool::new(true));
            let dialer = Dialer::with(
                Route::Fixed(addr),
                system_lookup(),
                vec![ms(100), ms(100), ms(100)],
                Duration::from_secs(5),
            )
            .with_connect(faulty_connect(fault.clone(), failure));
            let clear = {
                let fault = fault.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(ms(150)).await;
                    fault.store(false, Ordering::SeqCst);
                })
            };
            let dialed = dialer.dial().await.unwrap_or_else(|error| {
                panic!("os error {failure} should have been repeated: {error}")
            });
            assert_eq!(dialed.addr, addr);
            clear.await.expect("join");
        }
    }

    /// The cause and the agent's message name the step and the OS error
    /// class, and the retries, but no address.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_refusal_names_its_cause_for_the_agent() {
        let addr = closed_addr();
        let fault = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let dialer = Dialer::with(
            Route::Fixed(addr),
            system_lookup(),
            vec![ms(1), ms(1)],
            Duration::from_secs(5),
        )
        .with_connect(faulty_connect(fault, libc::EHOSTUNREACH));
        let error = dialer.dial().await.err().expect("unreachable");
        assert_eq!(
            error.cause(),
            io_error_class(&io::Error::from_raw_os_error(libc::EHOSTUNREACH))
        );
        assert!(
            error.cause().ends_with("(EHOSTUNREACH)"),
            "{}",
            error.cause()
        );
        let message = error.agent_message();
        assert!(message.starts_with("proxy unreachable: "), "{message}");
        assert!(
            message.ends_with("(EHOSTUNREACH), retried 2 times"),
            "{message}"
        );
        assert!(!message.contains("127.0.0.1"), "{message}");

        let (lookup, _) = enfile_lookup();
        let error = named(lookup, vec![]).dial().await.err().expect("no lookup");
        assert_eq!(error.code(), LOOKUP_FAILED_CODE);
        assert!(
            error.agent_message().starts_with("proxy lookup failed: ")
                && error.agent_message().ends_with("(ENFILE)"),
            "{}",
            error.agent_message()
        );
    }

    /// A lookup that fails with `ENFILE`, as `getaddrinfo` does when it
    /// cannot open its socket to the resolver.
    #[cfg(unix)]
    fn enfile_lookup() -> (Lookup, Arc<AtomicU32>) {
        let calls = Arc::new(AtomicU32::new(0));
        let counter = calls.clone();
        let lookup: Lookup = Arc::new(move |_host, _port| {
            counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Err(io::Error::from_raw_os_error(libc::ENFILE)) })
        });
        (lookup, calls)
    }

    #[tokio::test]
    async fn lookup_failure_without_a_remembered_address_is_retried_then_refused() {
        let (lookup, calls) = scripted(vec![None]);
        let dialer = named(lookup, vec![ms(1), ms(2)]);
        let error = dialer.dial().await.err().expect("never resolves");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            3,
            "one attempt plus one per delay"
        );
        assert_eq!(error.code(), LOOKUP_FAILED_CODE);
        assert!(
            error.detail().starts_with("name lookup of proxy.local failed: "),
            "{error}"
        );
        assert!(
            error
                .detail()
                .ends_with(" (retried 2 times over 0.00 s as a transient connection failure)"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn lookup_recovers_within_the_budget() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let (lookup, calls) = scripted(vec![None, None, Some(addr)]);
        let dialer = named(lookup, vec![ms(1), ms(1), ms(1), ms(1)]);
        let dialed = dialer.dial().await.expect("resolves on the third attempt");
        assert_eq!(dialed.addr, addr);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn refused_connection_is_retried_within_the_tunnels_own_budget() {
        let addr = closed_addr();
        let dialer = Dialer::with(
            Route::Fixed(addr),
            system_lookup(),
            vec![ms(1), ms(1)],
            Duration::from_secs(5),
        );
        for _ in 0..2 {
            // Each dial has the whole budget: a long session's blips do not
            // spend it for later tunnels.
            let error = dialer.dial().await.err().expect("nothing listens");
            assert_eq!(error.code(), UNREACHABLE_CODE);
            assert!(
                error.detail().starts_with(&format!("no connection to {addr}: ")),
                "{error}"
            );
            assert!(error.detail().contains("retried 2 times"), "{error}");
        }
    }

    #[tokio::test]
    async fn refused_connection_recovers_when_the_listener_returns() {
        let addr = closed_addr();
        let accepted = tokio::spawn(async move {
            tokio::time::sleep(ms(150)).await;
            let listener = tokio::net::TcpListener::bind(addr).await.expect("rebind");
            listener.accept().await.is_ok()
        });
        let dialer = Dialer::with(
            Route::Fixed(addr),
            system_lookup(),
            TRANSIENT_RETRY_SCHEDULE.to_vec(),
            Duration::from_secs(5),
        );
        let dialed = dialer.dial().await.expect("the listener came back");
        assert_eq!(dialed.addr, addr);
        assert!(
            accepted.await.expect("join"),
            "the listener accepted the dial"
        );
    }

    #[tokio::test]
    async fn remembered_address_that_fails_too_is_a_lookup_failure() {
        let dead = closed_addr();
        let (lookup, _) = scripted(vec![None]);
        let dialer = named(lookup, vec![ms(1)]);
        dialer.remember(dead);
        let error = dialer.dial().await.err().expect("nothing works");
        assert_eq!(error.code(), LOOKUP_FAILED_CODE);
        assert!(
            error.detail().contains(&format!("its last working address {dead} failed too")),
            "{error}"
        );
        assert!(error.detail().contains("retried 1 time "), "{error}");
    }

    /// A lookup that never answers (an overloaded `nscd`).
    fn hanging_lookup() -> (Lookup, Arc<AtomicU32>) {
        let calls = Arc::new(AtomicU32::new(0));
        let counter = calls.clone();
        let lookup: Lookup = Arc::new(move |_host, _port| {
            counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(std::future::pending())
        });
        (lookup, calls)
    }

    #[tokio::test]
    async fn hanging_lookup_falls_back_to_the_remembered_address() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let (lookup, _) = hanging_lookup();
        let dialer = named(lookup, vec![Duration::from_secs(60); 4]).with_lookup_timeout(ms(50));
        dialer.remember(addr);
        let dialed = tokio::time::timeout(Duration::from_secs(10), dialer.dial())
            .await
            .expect("bounded by the lookup timeout")
            .expect("served by the remembered address");
        assert_eq!(dialed.addr, addr);
    }

    #[tokio::test]
    async fn hanging_lookup_without_a_remembered_address_is_not_repeated() {
        let (lookup, calls) = hanging_lookup();
        let dialer = named(lookup, vec![Duration::from_secs(60); 4]).with_lookup_timeout(ms(50));
        let error = tokio::time::timeout(Duration::from_secs(10), dialer.dial())
            .await
            .expect("bounded by the lookup timeout")
            .err()
            .expect("nothing to dial");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "a timed-out lookup is not repeated"
        );
        assert_eq!(error.code(), LOOKUP_FAILED_CODE);
        assert!(
            error.detail().contains("the lookup timed out after 50 ms"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn remembered_address_is_tried_first_among_several() {
        let first = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let second = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let (first_addr, second_addr) = (
            first.local_addr().expect("addr"),
            second.local_addr().expect("addr"),
        );
        let lookup: Lookup = Arc::new(move |_host, _port| {
            Box::pin(async move { Ok(vec![first_addr, second_addr]) })
        });
        let dialer = named(lookup, vec![]);
        assert_eq!(
            dialer.dial().await.expect("dial").addr,
            first_addr,
            "lookup order"
        );
        dialer.remember(second_addr);
        assert_eq!(
            dialer.dial().await.expect("dial").addr,
            second_addr,
            "the remembered address goes first"
        );
    }

    #[test]
    fn a_timed_out_address_decides_the_attempt() {
        let (a, b) = (closed_addr(), closed_addr());
        let timed_out = Failure::TimedOut {
            addr: a,
            after: Duration::from_secs(30),
        };
        let refused = Failure::Connect {
            addr: b,
            error: io::Error::from(io::ErrorKind::ConnectionRefused),
        };
        // In either order, a timeout among the addresses is not repeated.
        let chosen = decisive(vec![timed_out, refused]);
        assert!(!chosen.is_transient(), "{chosen:?}");
        let chosen = decisive(vec![
            Failure::Connect {
                addr: b,
                error: io::Error::from(io::ErrorKind::ConnectionRefused),
            },
            Failure::TimedOut {
                addr: a,
                after: Duration::from_secs(30),
            },
        ]);
        assert!(!chosen.is_transient(), "{chosen:?}");
        let only_refused = decisive(vec![Failure::Connect {
            addr: b,
            error: io::Error::from(io::ErrorKind::ConnectionRefused),
        }]);
        assert!(only_refused.is_transient());
    }

    #[test]
    fn detail_names_the_proxy_and_the_address() {
        let addr: SocketAddr = "10.100.0.19:18443".parse().expect("addr");
        let failure = Failure::Connect {
            addr,
            error: io::Error::from(io::ErrorKind::ConnectionRefused),
        };
        assert!(
            failure
                .describe("macbook-2012.local:18443")
                .starts_with("no connection to macbook-2012.local:18443 (10.100.0.19:18443): "),
            "{}",
            failure.describe("macbook-2012.local:18443")
        );
        assert!(
            failure
                .describe("10.100.0.19:18443")
                .starts_with("no connection to 10.100.0.19:18443: ")
        );
    }

    #[test]
    fn timeouts_and_malformed_lookups_are_not_repeated() {
        let addr = closed_addr();
        assert!(
            !Failure::TimedOut {
                addr,
                after: Duration::from_secs(30)
            }
            .is_transient()
        );
        assert!(
            !Failure::Connect {
                addr,
                error: io::Error::from(io::ErrorKind::TimedOut)
            }
            .is_transient()
        );
        assert!(
            !Failure::Lookup {
                host: "x".into(),
                error: io::Error::from(io::ErrorKind::InvalidInput),
                fallback: None
            }
            .is_transient()
        );
        assert!(
            Failure::Connect {
                addr,
                error: io::Error::from(io::ErrorKind::ConnectionRefused)
            }
            .is_transient()
        );
        assert!(
            Failure::Lookup {
                host: "x".into(),
                error: io::Error::from_raw_os_error(16),
                fallback: None
            }
            .is_transient()
        );
    }

    #[test]
    fn fixed_route_remembers_nothing() {
        let dialer = Dialer::new(Route::Fixed(closed_addr()), Duration::from_secs(1));
        dialer.remember(closed_addr());
        assert_eq!(dialer.remembered(), None);
    }

    #[test]
    fn route_display_brackets_ipv6() {
        let v6 = Route::Name {
            host: "::1".into(),
            port: 443,
        };
        assert_eq!(v6.display(), "[::1]:443");
        let name = Route::Name {
            host: "proxy.local".into(),
            port: 18443,
        };
        assert_eq!(name.display(), "proxy.local:18443");
    }
}
