// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remote proxy's usage records (`specs/LLM-Request-Capture.md`
//! LRC-AREQ1, "remote proxy").
//!
//! In remote mode the device's relay is a `CONNECT` tunnel: only this proxy
//! holds the plaintext of the session's requests. For every inference
//! request of a capture session it emits one usage record
//! ([`ah_rest_api_contract::SessionLlmUsageEvent`], no request or response
//! body) to the Agent Harbor server it verifies device tokens with (the
//! hub), which forwards it on the session's event stream; the device's
//! recorder reads it there. When a capture session is opened it also sends
//! an opening notice, so the hub serves the session's stream before its
//! first request completes.
//!
//! [`UsageForwarder`] is that sender: a bounded queue drained by one task
//! that posts what is queued to `POST /api/v1/llm-proxy/usage` with the
//! proxy's service token (which needs the `llm-usage:write` scope). It never
//! blocks or fails a request: a full queue drops the record and counts it.
//!
//! **Re-posts.** A post that got no answer (a timeout, a refused or reset
//! connection) or a transient one (`408`, `429`, `5xx`) is posted again, the
//! same batch, after a doubling backoff, up to [`RetryPolicy::attempts`]
//! posts in all. The hub takes a re-post idempotently: a record whose request
//! id the session already holds is answered as taken and not forwarded again
//! (`specs/REST-Service/API.md` `POST /api/v1/llm-proxy/usage`), so a re-post
//! is safe whether or not the hub took the post that timed out. A refusal
//! (`401`/`403`, the first logged at warn level naming the scope) and any
//! other answer are final. A batch given up on is logged with what it held.
//! Every failed post is logged with its whole error chain (`{error:#}`), so
//! the log says whether it timed out, was refused or was reset. A record
//! lost here is not lost to the session's figures for good: the device falls
//! back to the agent's transcript, marked partial.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use ah_rest_api_contract::{
    LLM_PROXY_USAGE_BATCH_MAX, LlmProxyUsageBatch, LlmProxyUsageItem, SessionLlmUsageEvent,
};
use futures::future::BoxFuture;
use tokio::sync::mpsc;

use super::capture::CaptureSessionRecord;

/// How many items wait for the server at most; more are dropped and
/// counted. A record is a few hundred bytes.
pub const USAGE_QUEUE_CAPACITY: usize = 4096;

/// How a [`UsageForwarder`] re-posts a batch that got no answer or a
/// transient one (see the module documentation, "Re-posts").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Posts of one batch in all, the first included (at least 1).
    pub attempts: u32,
    /// The wait before the first re-post; each later one waits twice the one
    /// before, up to [`Self::max_backoff`].
    pub first_backoff: Duration,
    /// The longest wait between two posts of a batch.
    pub max_backoff: Duration,
}

impl Default for RetryPolicy {
    /// Five posts, 1, 2, 4 and 8 seconds apart: with the server client's
    /// 10-second limit per post
    /// ([`super::server_verifier::DEFAULT_SERVER_TIMEOUT`]), a hub that never
    /// answers holds a batch about 65 seconds before it is given up, while the
    /// queue keeps taking records behind it.
    fn default() -> Self {
        Self {
            attempts: 5,
            first_backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(8),
        }
    }
}

impl RetryPolicy {
    /// The wait before re-post number `retry` (1 for the first re-post).
    fn backoff(&self, retry: u32) -> Duration {
        let factor = 1u32.checked_shl(retry.saturating_sub(1)).unwrap_or(u32::MAX);
        self.first_backoff.saturating_mul(factor).min(self.max_backoff)
    }
}

/// What one post's outcome means for its batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PostOutcome {
    /// The server took it.
    Taken,
    /// The server refused this proxy's token or scope: final.
    Refused(u16),
    /// The server answered something a re-post cannot change: final.
    Rejected(u16),
    /// The server answered a transient status: post again.
    Transient(u16),
    /// No answer came back (timeout, connection refused or reset): post
    /// again; the server may or may not have taken it.
    NoAnswer,
}

impl PostOutcome {
    fn of(result: &anyhow::Result<u16>) -> Self {
        match result {
            Ok(status) if (200..300).contains(status) => Self::Taken,
            Ok(status @ (401 | 403)) => Self::Refused(*status),
            Ok(status @ (408 | 429 | 500..=599)) => Self::Transient(*status),
            Ok(status) => Self::Rejected(*status),
            Err(_) => Self::NoAnswer,
        }
    }

    fn retryable(self) -> bool {
        matches!(self, Self::Transient(_) | Self::NoAnswer)
    }
}

/// The most session ids a give-up log line names.
const DROPPED_SESSIONS_LOGGED: usize = 8;

/// Where a [`UsageForwarder`] posts its batches: the server, with the
/// proxy's service token (`super::ServerClient`), or a test's receiver.
pub trait UsagePoster: Send + Sync + fmt::Debug {
    /// Post one batch; the HTTP status the server answered.
    fn post<'a>(&'a self, batch: &'a LlmProxyUsageBatch) -> BoxFuture<'a, anyhow::Result<u16>>;
}

/// What emits the usage records of the requests a proxy serves.
pub trait UsageSink: Send + Sync {
    /// Queue one item; never blocks.
    fn emit(&self, item: LlmProxyUsageItem);
}

/// The item of a capture session's record (`record: None`: the session's
/// opening notice).
pub fn usage_item(
    session: &CaptureSessionRecord,
    record: Option<SessionLlmUsageEvent>,
) -> LlmProxyUsageItem {
    LlmProxyUsageItem {
        capture_session_id: session.capture_session_id.clone(),
        ah_session_id: session.ah_session_id.clone(),
        device_id: session.device_id.clone(),
        // The identity the proxy authenticated: the hub binds the session's
        // records to the user who issued this token.
        token_sha256: session.token_sha256.clone(),
        record,
    }
}

/// The queue and its sender task (see the module documentation).
pub struct UsageForwarder {
    queue: mpsc::Sender<LlmProxyUsageItem>,
    dropped: Arc<AtomicU64>,
}

impl fmt::Debug for UsageForwarder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UsageForwarder")
            .field("dropped", &self.dropped.load(Ordering::Relaxed))
            .finish()
    }
}

impl UsageForwarder {
    /// Start the sender task on the current runtime, posting to `poster`
    /// with the default [`RetryPolicy`].
    pub fn start(poster: Arc<dyn UsagePoster>, capacity: usize) -> Arc<Self> {
        Self::start_with(poster, capacity, RetryPolicy::default())
    }

    /// [`Self::start`] with re-posts by `retry`.
    pub fn start_with(
        poster: Arc<dyn UsagePoster>,
        capacity: usize,
        retry: RetryPolicy,
    ) -> Arc<Self> {
        let (queue, mut receiver) = mpsc::channel::<LlmProxyUsageItem>(capacity.max(1));
        let dropped = Arc::new(AtomicU64::new(0));
        let refusal_logged = Arc::new(AtomicBool::new(false));
        tokio::spawn(async move {
            while let Some(first) = receiver.recv().await {
                // Live: the first item goes at once, with whatever queued
                // up behind it while the previous post was in flight.
                let mut items = vec![first];
                while items.len() < LLM_PROXY_USAGE_BATCH_MAX {
                    match receiver.try_recv() {
                        Ok(item) => items.push(item),
                        Err(_) => break,
                    }
                }
                let batch = LlmProxyUsageBatch { items };
                post_batch(poster.as_ref(), &batch, retry, &refusal_logged).await;
            }
        });
        Arc::new(Self { queue, dropped })
    }

    /// How many items were dropped because the queue was full.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// Post `batch` until the server takes it, refuses it, or `retry` gives up on
/// it (see the module documentation, "Re-posts"); every failed post and a
/// batch given up on are logged.
async fn post_batch(
    poster: &dyn UsagePoster,
    batch: &LlmProxyUsageBatch,
    retry: RetryPolicy,
    refusal_logged: &AtomicBool,
) {
    let count = batch.items.len();
    let attempts = retry.attempts.max(1);
    for attempt in 1..=attempts {
        let result = poster.post(batch).await;
        let outcome = PostOutcome::of(&result);
        let last = attempt == attempts;
        match outcome {
            PostOutcome::Taken => return,
            PostOutcome::Refused(status) => {
                if !refusal_logged.swap(true, Ordering::Relaxed) {
                    tracing::warn!(
                        status,
                        "the Agent Harbor server refuses this proxy's usage records; \
                         mint its service token with --scope llm-usage:write so \
                         devices see their sessions' usage live"
                    );
                }
                return;
            }
            PostOutcome::Rejected(status) => {
                tracing::warn!(status, count, "the server did not take usage records");
                log_dropped(batch, attempt, &format!("HTTP {status}"));
                return;
            }
            PostOutcome::Transient(status) => {
                tracing::warn!(
                    status,
                    count,
                    attempt,
                    "the server did not take usage records"
                );
                if last {
                    log_dropped(batch, attempt, &format!("HTTP {status}"));
                }
            }
            PostOutcome::NoAnswer => {
                // `{error:#}` prints the whole chain: whether the post timed
                // out, was refused or was reset is in its causes.
                let error = result.err().map(|error| format!("{error:#}")).unwrap_or_default();
                tracing::warn!(
                    error,
                    count,
                    attempt,
                    "posting usage records to the server failed"
                );
                if last {
                    log_dropped(batch, attempt, &error);
                }
            }
        }
        debug_assert!(outcome.retryable());
        if !last {
            tokio::time::sleep(retry.backoff(attempt)).await;
        }
    }
}

/// Log a batch the forwarder gave up on after `attempts` posts, the last of
/// which ended in `last_error`: how many records and session notices it held,
/// and which sessions they were for.
fn log_dropped(batch: &LlmProxyUsageBatch, attempts: u32, last_error: &str) {
    let records = batch.items.iter().filter(|item| item.record.is_some()).count();
    let notices = batch.items.len() - records;
    let mut sessions: Vec<&str> =
        batch.items.iter().map(|item| item.ah_session_id.as_str()).collect();
    sessions.sort_unstable();
    sessions.dedup();
    let session_count = sessions.len();
    sessions.truncate(DROPPED_SESSIONS_LOGGED);
    tracing::warn!(
        records,
        notices,
        attempts,
        sessions = session_count,
        session_ids = %sessions.join(","),
        last_error,
        "gave up posting a batch of usage records; its records are dropped unless \
         the server took a post it did not answer"
    );
}

impl UsageSink for UsageForwarder {
    fn emit(&self, item: LlmProxyUsageItem) {
        if self.queue.try_send(item).is_err() {
            let dropped = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
            if dropped.is_power_of_two() {
                tracing::warn!(dropped, "usage record queue full; records dropped");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    //! The forwarder against a recording poster and a scripted one (stand-ins
    //! for the server: what is under test is the queue, batching, refusal
    //! handling, re-posts and their logs, and an answer sequence such as
    //! "no answer, 503, 429, 200" cannot be had from a real server on demand).
    //! The real server route has its own tests in `ah-rest-server`, and
    //! `tests/usage_feed_reposts.rs` drives a re-post against the real server
    //! through a relay that withholds its answer.

    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    #[derive(Debug, Default)]
    struct Recording {
        batches: Mutex<Vec<LlmProxyUsageBatch>>,
        status: u16,
    }

    impl UsagePoster for Recording {
        fn post<'a>(&'a self, batch: &'a LlmProxyUsageBatch) -> BoxFuture<'a, anyhow::Result<u16>> {
            Box::pin(async move {
                self.batches.lock().expect("lock").push(batch.clone());
                Ok(self.status)
            })
        }
    }

    fn item(id: &str) -> LlmProxyUsageItem {
        LlmProxyUsageItem {
            capture_session_id: "cs".into(),
            ah_session_id: "ses".into(),
            device_id: "dev".into(),
            token_sha256: "00".repeat(32),
            record: Some(SessionLlmUsageEvent {
                request_id: id.as_bytes().to_vec(),
                ..Default::default()
            }),
        }
    }

    #[tokio::test]
    async fn every_item_is_posted_once_in_order() {
        let poster = Arc::new(Recording {
            status: 200,
            ..Default::default()
        });
        let forwarder = UsageForwarder::start(poster.clone(), 16);
        for id in ["a", "b", "c"] {
            forwarder.emit(item(id));
        }
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let posted: Vec<String> = poster
                .batches
                .lock()
                .expect("lock")
                .iter()
                .flat_map(|batch| batch.items.iter())
                .filter_map(|item| item.record.as_ref())
                .map(|record| record.request_id_str().into_owned())
                .collect();
            if posted.len() == 3 {
                assert_eq!(posted, vec!["a", "b", "c"]);
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "posted {posted:?}");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(forwarder.dropped(), 0);
    }

    /// The log lines written while `body` runs on this thread (and the tasks a
    /// current-thread runtime runs on it), without ANSI colours.
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("lock").extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Captured {
        fn install(&self) -> tracing::subscriber::DefaultGuard {
            let writer = self.clone();
            tracing::subscriber::set_default(
                tracing_subscriber::fmt()
                    .with_ansi(false)
                    .with_max_level(tracing::Level::DEBUG)
                    .with_writer(move || writer.clone())
                    .finish(),
            )
        }

        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().expect("lock")).into_owned()
        }
    }

    /// A poster that answers each post with the next of `answers` (the last
    /// one again once they run out), recording every batch it was given.
    #[derive(Debug)]
    struct Scripted {
        answers: Mutex<VecDeque<Result<u16, &'static str>>>,
        last: Result<u16, &'static str>,
        batches: Mutex<Vec<LlmProxyUsageBatch>>,
    }

    impl Scripted {
        fn new(answers: &[Result<u16, &'static str>]) -> Arc<Self> {
            Arc::new(Self {
                answers: Mutex::new(answers.iter().copied().collect()),
                last: *answers.last().expect("an answer"),
                batches: Mutex::new(Vec::new()),
            })
        }

        fn posts(&self) -> Vec<Vec<String>> {
            self.batches
                .lock()
                .expect("lock")
                .iter()
                .map(|batch| {
                    batch
                        .items
                        .iter()
                        .filter_map(|item| item.record.as_ref())
                        .map(|record| record.request_id_str().into_owned())
                        .collect()
                })
                .collect()
        }
    }

    impl UsagePoster for Scripted {
        fn post<'a>(&'a self, batch: &'a LlmProxyUsageBatch) -> BoxFuture<'a, anyhow::Result<u16>> {
            Box::pin(async move {
                self.batches.lock().expect("lock").push(batch.clone());
                let answer = self.answers.lock().expect("lock").pop_front().unwrap_or(self.last);
                // An error as `ServerClient::post` returns it: the cause under
                // the context it adds.
                answer.map_err(|cause| {
                    anyhow::Error::new(std::io::Error::other(cause))
                        .context("post usage records to the Agent Harbor server")
                })
            })
        }
    }

    const FAST: RetryPolicy = RetryPolicy {
        attempts: 4,
        first_backoff: std::time::Duration::from_millis(5),
        max_backoff: std::time::Duration::from_millis(20),
    };

    /// Wait until `poster` saw `posts` posts, then a little longer so a post
    /// that should not come would.
    async fn settle(poster: &Scripted, posts: usize) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while poster.posts().len() < posts {
            assert!(
                tokio::time::Instant::now() < deadline,
                "posts: {:?}",
                poster.posts()
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    /// A post that got no answer is logged with its whole error chain, so the
    /// cause (here a reset connection) is in the line, not only the context.
    #[tokio::test]
    async fn a_failed_post_logs_its_cause() {
        let log = Captured::default();
        let _guard = log.install();
        let poster = Scripted::new(&[Err("connection reset by peer"), Ok(200)]);
        let forwarder = UsageForwarder::start_with(poster.clone(), 16, FAST);
        forwarder.emit(item("a"));
        settle(&poster, 2).await;
        let text = log.text();
        let line = text
            .lines()
            .find(|line| line.contains("posting usage records to the server failed"))
            .unwrap_or_else(|| panic!("no failure line: {text}"));
        assert!(
            line.contains(
                "post usage records to the Agent Harbor server: connection reset by peer"
            ),
            "the line names the cause under its context: {line}"
        );
        assert!(line.contains("attempt=1"), "{line}");
    }

    /// A post with no answer, or a transient answer, is posted again, the same
    /// batch, until the server takes it; nothing is given up.
    #[tokio::test]
    async fn a_post_with_no_answer_is_posted_again_until_taken() {
        let log = Captured::default();
        let _guard = log.install();
        let poster = Scripted::new(&[Err("operation timed out"), Ok(503), Ok(429), Ok(200)]);
        let forwarder = UsageForwarder::start_with(poster.clone(), 16, FAST);
        forwarder.emit(item("a"));
        forwarder.emit(item("b"));
        settle(&poster, 4).await;
        let posts = poster.posts();
        assert_eq!(posts.len(), 4, "{posts:?}");
        assert!(
            posts.iter().all(|post| post == &posts[0]),
            "the same batch: {posts:?}"
        );
        assert!(posts[0].contains(&"a".to_string()), "{posts:?}");
        assert!(!log.text().contains("gave up"), "{}", log.text());
    }

    /// A batch the server never takes is posted `attempts` times, then given
    /// up and logged with what it held; the next batch is posted afresh.
    #[tokio::test]
    async fn a_batch_is_given_up_after_its_attempts_and_logged() {
        let log = Captured::default();
        let _guard = log.install();
        let poster = Scripted::new(&[Err("operation timed out")]);
        let forwarder = UsageForwarder::start_with(poster.clone(), 16, FAST);
        forwarder.emit(item("lost"));
        settle(&poster, 4).await;
        assert_eq!(poster.posts().len(), 4, "{:?}", poster.posts());
        let text = log.text();
        let gave_up = text
            .lines()
            .find(|line| line.contains("gave up posting a batch of usage records"))
            .unwrap_or_else(|| panic!("no give-up line: {text}"));
        for field in [
            "records=1",
            "notices=0",
            "attempts=4",
            "session_ids=ses",
            "operation timed out",
        ] {
            assert!(gave_up.contains(field), "{field} in {gave_up}");
        }
        forwarder.emit(item("next"));
        settle(&poster, 5).await;
        assert_eq!(poster.posts()[4], vec!["next".to_string()]);
    }

    /// A refusal or a rejection is final: posted once.
    #[tokio::test]
    async fn a_refused_or_rejected_post_is_not_posted_again() {
        for status in [400u16, 401, 403, 404, 413] {
            let poster = Scripted::new(&[Ok(status)]);
            let forwarder = UsageForwarder::start_with(poster.clone(), 16, FAST);
            forwarder.emit(item("a"));
            settle(&poster, 1).await;
            assert_eq!(poster.posts().len(), 1, "HTTP {status} is posted once");
        }
    }

    #[test]
    fn the_backoff_doubles_up_to_its_bound() {
        let retry = RetryPolicy::default();
        let waits: Vec<u64> =
            (1..=6).map(|retry_number| retry.backoff(retry_number).as_secs()).collect();
        assert_eq!(waits, vec![1, 2, 4, 8, 8, 8]);
    }

    #[tokio::test]
    async fn a_full_queue_drops_and_counts_without_blocking() {
        // A poster that never answers keeps the first item in flight.
        #[derive(Debug)]
        struct Stuck;
        impl UsagePoster for Stuck {
            fn post<'a>(
                &'a self,
                _batch: &'a LlmProxyUsageBatch,
            ) -> BoxFuture<'a, anyhow::Result<u16>> {
                Box::pin(futures::future::pending())
            }
        }
        let forwarder = UsageForwarder::start(Arc::new(Stuck), 2);
        forwarder.emit(item("in-flight"));
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        for id in ["q1", "q2", "over-1", "over-2"] {
            forwarder.emit(item(id));
        }
        assert_eq!(forwarder.dropped(), 2);
    }
}
