// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A short, bounded retry of transient connection failures, shared by every
//! network call one remote-mode launch makes before its agent starts
//! (`specs/Remote-LLM-Proxy-Launch.md` § "Transient connection failures",
//! decision Q103).
//!
//! A launch in remote mode reaches the Agent Harbor server (the proxy's
//! registration, a device token) and the proxy (its CA certificate, the
//! capture session), and resolves the proxy's host name for the sandboxed
//! relay. On a busy fleet any of them can fail for a moment: a `.local`
//! lookup that the mDNS responder answers `EBUSY`, a listener that is being
//! restarted. [`ConnectRetry`] repeats such a call after a short delay
//! instead of refusing the launch at once.
//!
//! What it repeats is decided by the caller's classifier, and the
//! classifiers here repeat only what is safe to repeat:
//!
//! - [`transient_connect_failure`]: an HTTP request that failed **while
//!   connecting** (`reqwest::Error::is_connect`: refused, reset or timed out
//!   at connect, or the name did not resolve), so the request was never
//!   sent and repeating a `POST` cannot apply it twice. A TLS failure is a
//!   connect-stage error too, but it is never transient: a certificate the
//!   device does not trust stays untrusted, so it is refused at once. A
//!   connect-stage failure is repeated only when its chain shows a failed
//!   lookup, a transient I/O error or a connect timeout.
//! - [`transient_lookup_failure`]: a host-name lookup that failed. Name
//!   resolution has no reliable "this is permanent" answer (an mDNS
//!   responder that is busy can answer "no such name"), so every lookup
//!   failure is repeated; one that persists costs the bounded budget only.
//!
//! An answer from the server or the proxy (any HTTP status, a refusal, a
//! malformed body) and a failure after the request was sent are never
//! repeated.
//!
//! The budget is a fixed schedule of delays ([`DEFAULT_SCHEDULE`], 3.75 s in
//! all) that every call made through clones of one [`ConnectRetry`] draws
//! from, so the latency the retries add to one launch is bounded however
//! many calls it makes. Each retry is logged at `warn`, naming the endpoint,
//! the attempt and the failure; when the budget is spent the caller's error
//! says how often it retried ([`Exhausted::note`]).

use std::collections::VecDeque;
use std::error::Error as StdError;
use std::future::Future;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The delays between attempts: 250 ms, 500 ms, 1 s and 2 s, 3.75 s in all.
/// Short enough that a launch whose server or proxy is really down still
/// fails within a few seconds, long enough to ride out a busy resolver or a
/// listener being restarted.
pub const DEFAULT_SCHEDULE: [Duration; 4] = [
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
];

/// A retry budget for transient connection failures. Clones share the
/// budget: give every call of one launch a clone of the same value.
#[derive(Clone, Debug)]
pub struct ConnectRetry {
    budget: Arc<Mutex<Budget>>,
}

#[derive(Debug)]
struct Budget {
    /// The delays not yet used, in order.
    remaining: VecDeque<Duration>,
}

/// A call that failed: its last error, and how often it was retried.
#[derive(Debug)]
pub struct Exhausted<E> {
    /// The last attempt's error.
    pub error: E,
    /// How many times this call was repeated after a transient failure.
    pub retries: u32,
    /// How long this call waited between its attempts.
    pub waited: Duration,
}

impl<E> Exhausted<E> {
    /// A clause for the caller's error message: empty when the call was not
    /// retried, else how often and over how long it was.
    pub fn note(&self) -> String {
        match self.retries {
            0 => String::new(),
            retries => format!(
                " (retried {retries} time{} over {:.2} s as a transient connection failure)",
                if retries == 1 { "" } else { "s" },
                self.waited.as_secs_f64()
            ),
        }
    }
}

impl Default for ConnectRetry {
    fn default() -> Self {
        Self::with_schedule(DEFAULT_SCHEDULE)
    }
}

impl ConnectRetry {
    /// A budget of [`DEFAULT_SCHEDULE`].
    pub fn new() -> Self {
        Self::default()
    }

    /// A budget of these delays, used in order (tests use short ones).
    pub fn with_schedule(delays: impl IntoIterator<Item = Duration>) -> Self {
        Self {
            budget: Arc::new(Mutex::new(Budget {
                remaining: delays.into_iter().collect(),
            })),
        }
    }

    /// A budget that never retries.
    pub fn disabled() -> Self {
        Self::with_schedule([])
    }

    /// The delays still available.
    pub fn remaining(&self) -> Vec<Duration> {
        self.lock().remaining.iter().copied().collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Budget> {
        // A panic while holding the lock cannot leave the queue inconsistent.
        self.budget.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn take_delay(&self) -> Option<Duration> {
        self.lock().remaining.pop_front()
    }

    /// Run `attempt` until it succeeds, fails with an error `transient` does
    /// not describe (it returns the failure's description for the log when
    /// the error is transient), or the shared budget is spent.
    ///
    /// `endpoint` names what is being reached, for the log.
    pub async fn run<T, E, F, Fut>(
        &self,
        endpoint: &str,
        mut attempt: F,
        transient: impl Fn(&E) -> Option<String>,
    ) -> Result<T, Exhausted<E>>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T, E>>,
    {
        let mut retries = 0u32;
        let mut waited = Duration::ZERO;
        loop {
            let error = match attempt().await {
                Ok(value) => {
                    if retries > 0 {
                        tracing::info!(
                            endpoint,
                            retries,
                            waited_ms = waited.as_millis() as u64,
                            "reached after transient connection failures"
                        );
                    }
                    return Ok(value);
                }
                Err(error) => error,
            };
            let Some(description) = transient(&error) else {
                return Err(Exhausted {
                    error,
                    retries,
                    waited,
                });
            };
            let Some(delay) = self.take_delay() else {
                tracing::warn!(
                    endpoint,
                    attempt = retries + 1,
                    error = %description,
                    "transient connection failure, and the launch's retry budget is spent; \
                     giving up"
                );
                return Err(Exhausted {
                    error,
                    retries,
                    waited,
                });
            };
            tracing::warn!(
                endpoint,
                attempt = retries + 1,
                retry_in_ms = delay.as_millis() as u64,
                error = %description,
                "transient connection failure; retrying"
            );
            tokio::time::sleep(delay).await;
            retries += 1;
            waited += delay;
        }
    }
}

/// Every cause of `error`, outermost first. An [`io::Error`] that wraps a
/// custom error is followed into that error (`io::Error::source` skips it),
/// so a TLS failure carried in an `io::Error` is seen.
fn causes<'a>(error: &'a (dyn StdError + 'static)) -> Vec<&'a (dyn StdError + 'static)> {
    let mut found = Vec::new();
    let mut next = Some(error);
    while let Some(cause) = next {
        found.push(cause);
        next = match cause.downcast_ref::<io::Error>().and_then(io::Error::get_ref) {
            Some(inner) => Some(inner as &(dyn StdError + 'static)),
            None => cause.source(),
        };
    }
    found
}

/// The whole chain on one line, for the log.
fn describe(error: &(dyn StdError + 'static)) -> String {
    let mut text = String::new();
    for cause in causes(error) {
        let line = cause.to_string();
        // reqwest and hyper repeat their source in their own message.
        if text.contains(&line) {
            continue;
        }
        if !text.is_empty() {
            text.push_str(": ");
        }
        text.push_str(&line);
    }
    text
}

/// Whether the chain holds a TLS failure (a refused certificate, a
/// handshake the peer did not complete): never transient.
fn is_tls_failure(chain: &[&(dyn StdError + 'static)]) -> bool {
    chain.iter().any(|cause| {
        cause.is::<rustls::Error>()
            || cause
                .downcast_ref::<io::Error>()
                .is_some_and(|io| io.kind() == io::ErrorKind::InvalidData)
    })
}

/// Whether an I/O failure is one a peer that is briefly unavailable causes.
fn is_transient_io(error: &io::Error) -> bool {
    use io::ErrorKind as K;
    matches!(
        error.kind(),
        K::ConnectionRefused
            | K::ConnectionReset
            | K::ConnectionAborted
            | K::NotConnected
            | K::TimedOut
            | K::HostUnreachable
            | K::NetworkUnreachable
            | K::AddrNotAvailable
            | K::ResourceBusy
            | K::WouldBlock
            | K::Interrupted
    )
}

/// Whether a cause is hyper's resolver failure (`hyper_util`'s connector
/// reports a failed lookup as a `ConnectError` whose message is `dns error`;
/// the type is private, so its message is what identifies it).
fn is_dns_failure(cause: &(dyn StdError + 'static)) -> bool {
    cause.to_string().starts_with("dns error")
}

/// The classifier for HTTP calls ([`ConnectRetry::run`]): the failure's
/// description when it happened while connecting and was not a TLS failure,
/// so the request was never sent (module documentation).
///
/// A chain that carries a `reqwest::Error` must be a connect-stage failure
/// (`is_connect`), so an I/O error after the request was sent is never
/// repeated, and must also show *why* it could not connect: a failed name
/// resolution, a transient I/O error (refused, reset, timed out,
/// unreachable) or a connect timeout. A connect-stage failure with neither
/// is a TLS failure of a backend whose error type is not known here (the
/// OpenSSL one, for example) and is refused at once, like a `rustls` one. A
/// chain without a `reqwest::Error` (a raw connect) is decided by its I/O
/// errors.
pub fn transient_connect_failure(error: &(dyn StdError + 'static)) -> Option<String> {
    let chain = causes(error);
    if is_tls_failure(&chain) {
        return None;
    }
    let transient_io = || {
        chain
            .iter()
            .filter_map(|cause| cause.downcast_ref::<io::Error>())
            .any(is_transient_io)
    };
    let transient = match chain.iter().find_map(|cause| cause.downcast_ref::<reqwest::Error>()) {
        Some(http) => {
            http.is_connect()
                && (http.is_timeout()
                    || chain.iter().any(|cause| is_dns_failure(*cause))
                    || transient_io())
        }
        None => transient_io(),
    };
    transient.then(|| describe(error))
}

/// [`transient_connect_failure`] for an [`anyhow::Error`].
pub fn transient_connect_failure_anyhow(error: &anyhow::Error) -> Option<String> {
    transient_connect_failure(error.as_ref())
}

/// The classifier for a host-name lookup (`tokio::net::lookup_host`): every
/// failure except a malformed request is repeated (module documentation).
pub fn transient_lookup_failure(error: &io::Error) -> Option<String> {
    (error.kind() != io::ErrorKind::InvalidInput).then(|| describe(error))
}

#[cfg(test)]
mod tests {
    //! The classifiers are tested against real failures: a real refused
    //! connection, a real unresolvable name and a real TLS handshake against
    //! a listener that does not speak TLS, all on loopback. No mock.

    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A loopback port nothing listens on.
    fn closed_port() -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.local_addr().expect("addr").port()
    }

    fn client() -> reqwest::Client {
        reqwest::Client::builder().no_proxy().build().expect("client")
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn refused_connection_is_transient() {
        let error = client()
            .post(format!("http://127.0.0.1:{}/x", closed_port()))
            .send()
            .await
            .expect_err("nothing listens");
        let anyhow = anyhow::Error::new(error).context("REST request failed");
        let description = transient_connect_failure_anyhow(&anyhow).expect("transient");
        assert!(description.contains("REST request failed"), "{description}");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn unresolvable_name_is_transient() {
        // `.invalid` never resolves (RFC 6761 § 6.4).
        let error = client()
            .get("http://agent-harbor-connect-retry.invalid/x")
            .send()
            .await
            .expect_err("does not resolve");
        assert!(transient_connect_failure(&error).is_some(), "{error:?}");
        let Err(lookup) =
            tokio::net::lookup_host(("agent-harbor-connect-retry.invalid", 443)).await
        else {
            panic!("`.invalid` resolved");
        };
        assert!(transient_lookup_failure(&lookup).is_some());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn busy_resolver_is_transient() {
        // The fleet's `.local` failure: `dns error: Device or resource busy
        // (os error 16)`, an `EBUSY` from the resolver under a context.
        let busy = io::Error::from_raw_os_error(16);
        assert!(transient_lookup_failure(&busy).is_some());
        let wrapped = anyhow::Error::new(busy).context("dns error");
        assert!(transient_connect_failure_anyhow(&wrapped).is_some());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn tls_failure_is_not_transient() {
        // A listener that answers the ClientHello with bytes that are not
        // TLS: a TLS failure at the connect stage.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        tokio::spawn(async move {
            use tokio::io::AsyncWriteExt as _;
            while let Ok((mut stream, _)) = listener.accept().await {
                let _ = stream.write_all(b"HTTP/1.1 400 Not TLS\r\n\r\n").await;
            }
        });
        // Both TLS backends the build links: the default one (OpenSSL
        // through native-tls) and rustls, which the proxy client uses.
        let rustls =
            reqwest::Client::builder().no_proxy().use_rustls_tls().build().expect("client");
        for client in [client(), rustls] {
            let error = client
                .get(format!("https://127.0.0.1:{port}/x"))
                .send()
                .await
                .expect_err("not TLS");
            assert!(error.is_connect(), "a connect-stage failure: {error:?}");
            assert_eq!(transient_connect_failure(&error), None, "{error:?}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn answers_and_other_failures_are_not_transient() {
        let refused = anyhow::anyhow!("REST request failed with HTTP 403 Forbidden");
        assert_eq!(transient_connect_failure_anyhow(&refused), None);
        let invalid = io::Error::new(io::ErrorKind::InvalidData, "bad record");
        assert_eq!(transient_connect_failure(&invalid), None);
        let input = io::Error::new(io::ErrorKind::InvalidInput, "bad port");
        assert_eq!(transient_lookup_failure(&input), None);
        let refused_io = io::Error::from(io::ErrorKind::ConnectionRefused);
        assert!(transient_connect_failure(&refused_io).is_some());
    }

    /// An attempt that fails transiently `failures` times, then succeeds.
    async fn flaky(retry: &ConnectRetry, failures: u32) -> (Result<u32, Exhausted<String>>, u32) {
        let calls = AtomicU32::new(0);
        let result = retry
            .run(
                "test",
                || {
                    let call = calls.fetch_add(1, Ordering::SeqCst);
                    async move {
                        if call < failures {
                            Err("refused".to_string())
                        } else {
                            Ok(call)
                        }
                    }
                },
                |error: &String| Some(error.clone()),
            )
            .await;
        (result, calls.load(Ordering::SeqCst))
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn recovers_within_the_budget() {
        let retry = ConnectRetry::with_schedule([ms(1), ms(2), ms(3), ms(4)]);
        let (result, calls) = flaky(&retry, 2).await;
        assert_eq!(result.expect("recovers"), 2);
        assert_eq!(calls, 3);
        assert_eq!(retry.remaining(), vec![ms(3), ms(4)], "two delays used");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn gives_up_when_the_budget_is_spent() {
        let retry = ConnectRetry::with_schedule([ms(1), ms(2)]);
        let (result, calls) = flaky(&retry, 10).await;
        let exhausted = result.expect_err("stays down");
        assert_eq!(calls, 3, "one attempt plus one per delay");
        assert_eq!(exhausted.retries, 2);
        assert_eq!(exhausted.waited, ms(3));
        assert!(
            exhausted.note().contains("retried 2 times"),
            "{}",
            exhausted.note()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn clones_share_one_budget() {
        let retry = ConnectRetry::with_schedule([ms(1), ms(1), ms(1)]);
        let (first, _) = flaky(&retry.clone(), 2).await;
        first.expect("first call recovers");
        let (second, calls) = flaky(&retry.clone(), 10).await;
        let exhausted = second.expect_err("second call has one retry left");
        assert_eq!(calls, 2);
        assert_eq!(exhausted.retries, 1);
        assert!(retry.remaining().is_empty());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn non_transient_failure_is_not_retried() {
        let retry = ConnectRetry::new();
        let calls = AtomicU32::new(0);
        let result: Result<(), _> = retry
            .run(
                "test",
                || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    async { Err::<(), _>("403") }
                },
                |_: &&str| None,
            )
            .await;
        let exhausted = result.expect_err("refused");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(exhausted.retries, 0);
        assert_eq!(exhausted.note(), "");
        assert_eq!(
            retry.remaining().len(),
            DEFAULT_SCHEDULE.len(),
            "nothing spent"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn default_budget_is_a_few_seconds() {
        let total: Duration = DEFAULT_SCHEDULE.iter().sum();
        assert_eq!(total, ms(3750));
    }
}
