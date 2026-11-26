// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The server's own `forge.provider@1.1` for GitHub, `core:github` (protocol
//! 1.5 core providers; `specs/Forge-CI-Provider-Contracts.md` § "Refs,
//! comparisons and pull request checks (1.1)" and § "The core's GitHub
//! provider"; the operator's decision (2) of 2026-11-22,
//! milestones/2026-11-04-Promotion-Monitor.milestones.org PMON-M4).
//!
//! A consumer plugin (the promotion monitor) asks, through its host, for
//! branch tips, branches by prefix, ref comparisons and the newest pull
//! requests into a base with their head's checks. The supervisor
//! ([`crate::plugin_core_services`]) hands each call here. The server makes
//! the GitHub calls with **its own** token, configured for the server
//! ([`GithubTokenSource`]); the token stays in this process, in the
//! [`ReqwestTransport`], and never reaches the plugin host.
//!
//! **Batching.** The calls of a refresh arrive together (four per repository),
//! so the provider gathers them while they keep arriving (each within 25 ms of
//! the last, at most 1 s) and answers up to
//! [`DEFAULT_BATCH_REPOS`] repositories with one GraphQL query: one
//! `repository` alias per repository (`r<j>`), one field alias per call inside
//! it (`c<i>`), every owner, name and ref passed as a GraphQL variable, never
//! spliced into the query text. That is the request volume of dotfiles
//! `promotion-status` (one query per 8 repositories). GitHub answers HTTP 502
//! when a query is too expensive to finish in time; the provider then halves
//! the number of repositories per query and asks again, and keeps the smaller
//! size until the queue drains; a repository that still gets 502 alone is
//! answered `unavailable`.
//! <https://docs.github.com/en/graphql/overview/rate-limits-and-query-limits-for-the-graphql-api>
//!
//! **Errors are told apart**, not all treated as a 502: a 401, or a 403 that is
//! no rate limit, is `unauthorized`; a 403 or 429 with `x-ratelimit-remaining:
//! 0`, a `retry-after`, a secondary-rate-limit message, or a 200 whose
//! errors are `RATE_LIMITED`, is `rate-limited` (and the provider answers
//! further calls `rate-limited` without asking GitHub until the reset time it
//! was given); a 5xx other than 502, or no HTTP answer at all, is
//! `unavailable`; a repository GitHub does not know (or the token cannot see)
//! is `not-found` for that repository only; anything else is `failed`.
//! <https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api>

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ah_plugin_protocol::forge_refs::{
    Branch, BranchTip, CheckState, METHOD_CAPABILITIES, METHOD_ID, PullRequestHead,
    PullRequestHeadCommit, RefComparison, RefsCall,
};
use ah_plugin_protocol::providers::PrState;
use ah_plugin_protocol::services::{
    SERVICE_ERROR_FAILED, SERVICE_ERROR_INVALID, SERVICE_ERROR_NOT_FOUND,
    SERVICE_ERROR_RATE_LIMITED, SERVICE_ERROR_UNAUTHORIZED, SERVICE_ERROR_UNAVAILABLE,
    SERVICE_ERROR_UNSUPPORTED,
};
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use tracing::{debug, warn};

/// The id the core's GitHub provider is offered under.
pub const CORE_GITHUB_PROVIDER_ID: &str = "core:github";
/// The forge it serves (`RepoRef.provider`).
pub const GITHUB_FORGE: &str = "github";
/// GitHub's GraphQL endpoint.
pub const DEFAULT_GRAPHQL_URL: &str = "https://api.github.com/graphql";
/// Repositories per query, as `promotion-status`.
pub const DEFAULT_BATCH_REPOS: usize = 8;
/// How long the provider waits for a further call of a burst before it
/// sends a query.
pub const DEFAULT_GATHER: Duration = Duration::from_millis(25);
/// The longest a burst is gathered before its first query.
pub const MAX_GATHER: Duration = Duration::from_secs(1);
/// Branches asked for per page of `listBranches` (GitHub's largest page).
pub const BRANCH_PAGE_SIZE: u64 = 100;
/// The most pages one `listBranches` call reads.
pub const MAX_BRANCH_PAGES: usize = 5;
/// How long the provider stays quiet after a rate-limit answer that named no
/// reset time.
pub const DEFAULT_RATE_LIMIT_PAUSE: Duration = Duration::from_secs(60);
/// The longest the provider stays quiet after a rate-limit answer, whatever
/// reset time it named.
pub const MAX_RATE_LIMIT_PAUSE: Duration = Duration::from_secs(3600);
/// The HTTP timeout of one GraphQL request.
pub const HTTP_TIMEOUT: Duration = Duration::from_secs(60);

/// Config keys (under `experimental.plugins`) and environment variables the
/// token and endpoint come from ([`GithubTokenSource`]).
pub const TOKEN_ENV: &str = "AH_PLUGIN_FORGE_GITHUB_TOKEN";
/// The file form of [`TOKEN_ENV`].
pub const TOKEN_FILE_ENV: &str = "AH_PLUGIN_FORGE_GITHUB_TOKEN_FILE";
/// The GraphQL endpoint override (GitHub Enterprise Server, tests).
pub const GRAPHQL_URL_ENV: &str = "AH_PLUGIN_FORGE_GITHUB_GRAPHQL_URL";

/// Why a call failed: a `SERVICE_ERROR_*` code and a sentence for a person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgeCallError {
    pub code: &'static str,
    pub message: String,
}

impl ForgeCallError {
    /// An error with `code` (a `SERVICE_ERROR_*`) and a message.
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// One HTTP answer from the GraphQL endpoint, with the headers the error
/// mapping reads.
#[derive(Debug, Clone, Default)]
pub struct HttpAnswer {
    pub status: u16,
    /// `retry-after`, in seconds.
    pub retry_after_secs: Option<u64>,
    /// `x-ratelimit-remaining`.
    pub rate_limit_remaining: Option<u64>,
    /// `x-ratelimit-reset`, in seconds since the epoch.
    pub rate_limit_reset_epoch: Option<i64>,
    pub body: String,
}

/// Where a GraphQL request goes: GitHub over HTTPS in production
/// ([`ReqwestTransport`]), a replay of recorded responses in tests.
#[async_trait::async_trait]
pub trait GraphqlTransport: Send + Sync {
    /// POST one request body (`{ query, variables }`). `Err` when no HTTP
    /// answer came (a connection failure, a timeout).
    async fn post(&self, body: &Value) -> anyhow::Result<HttpAnswer>;
}

/// The production transport: HTTPS to the GraphQL endpoint with the server's
/// token in the `Authorization` header, and nowhere else.
pub struct ReqwestTransport {
    client: reqwest::Client,
    url: String,
    token: zeroize::Zeroizing<String>,
}

impl std::fmt::Debug for ReqwestTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReqwestTransport")
            .field("url", &self.url)
            .field("token", &"<redacted>")
            .finish()
    }
}

impl ReqwestTransport {
    /// A transport to `url` authenticating with `token`.
    pub fn new(url: impl Into<String>, token: zeroize::Zeroizing<String>) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(HTTP_TIMEOUT)
            .user_agent("agent-harbor-core-forge-provider")
            .build()?;
        Ok(Self {
            client,
            url: url.into(),
            token,
        })
    }
}

#[async_trait::async_trait]
impl GraphqlTransport for ReqwestTransport {
    async fn post(&self, body: &Value) -> anyhow::Result<HttpAnswer> {
        let response = self
            .client
            .post(&self.url)
            .header(
                reqwest::header::AUTHORIZATION,
                format!("bearer {}", self.token.as_str()),
            )
            .json(body)
            .send()
            .await?;
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .map(str::to_string)
        };
        let retry_after_secs = header("retry-after").and_then(|v| v.parse().ok());
        let rate_limit_remaining = header("x-ratelimit-remaining").and_then(|v| v.parse().ok());
        let rate_limit_reset_epoch = header("x-ratelimit-reset").and_then(|v| v.parse().ok());
        let status = response.status().as_u16();
        let body = response.text().await?;
        Ok(HttpAnswer {
            status,
            retry_after_secs,
            rate_limit_remaining,
            rate_limit_reset_epoch,
            body,
        })
    }
}

/// Where the server's GitHub token comes from, resolved once at startup, from
/// the server's environment only:
///
/// - [`TOKEN_ENV`]: the token itself; or
/// - [`TOKEN_FILE_ENV`]: a file holding it, read only when it is a private
///   regular file (the rule [`crate::config::ApiKeySources`] applies to the
///   API key file);
/// - [`GRAPHQL_URL_ENV`]: the endpoint (default [`DEFAULT_GRAPHQL_URL`]).
///
/// There is no configuration key for any of them: `experimental.plugins` is a
/// boolean in a section that denies unknown fields
/// (`ah_config_types::experimental::ExperimentalConfig`), so keys under it
/// would make the configuration fail to load, and a new key needs the
/// operator's approval.
///
/// Setting both the token and a token file is an error. Every name holding a
/// token matches the server-secret rule (`AH_*` with `TOKEN`), so it is
/// scrubbed from every child, the plugin host included.
#[derive(Debug, Clone, Default)]
pub struct GithubTokenSource {
    pub token: Option<String>,
    pub token_file: Option<std::path::PathBuf>,
    pub graphql_url: Option<String>,
}

impl GithubTokenSource {
    /// Read the server's environment ([`TOKEN_ENV`], [`TOKEN_FILE_ENV`],
    /// [`GRAPHQL_URL_ENV`]); an empty value counts as unset.
    pub fn from_env() -> Self {
        let nonempty = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        Self {
            token: nonempty(TOKEN_ENV),
            token_file: nonempty(TOKEN_FILE_ENV).map(std::path::PathBuf::from),
            graphql_url: nonempty(GRAPHQL_URL_ENV),
        }
    }

    /// The token and the endpoint, or `Ok(None)` when no token is configured
    /// (the core then offers no GitHub provider).
    pub fn resolve(&self) -> Result<Option<(zeroize::Zeroizing<String>, String)>, String> {
        let token = match (&self.token, &self.token_file) {
            (Some(_), Some(_)) => {
                return Err(format!("set only one of {TOKEN_ENV} and {TOKEN_FILE_ENV}"));
            }
            (Some(token), None) => zeroize::Zeroizing::new(token.trim().to_string()),
            (None, Some(path)) => {
                let raw = zeroize::Zeroizing::new(crate::config::read_private_secret_file(
                    path,
                    "GitHub token file",
                )?);
                let token = raw.trim();
                if token.is_empty() {
                    return Err(format!("GitHub token file {} is empty", path.display()));
                }
                zeroize::Zeroizing::new(token.to_string())
            }
            (None, None) => return Ok(None),
        };
        let url = self.graphql_url.clone().unwrap_or_else(|| DEFAULT_GRAPHQL_URL.to_string());
        check_endpoint(&url)?;
        Ok(Some((token, url)))
    }
}

/// The token is sent only to an `https://` endpoint, or to plain `http://` on
/// the loopback address (a local test double). The URL is parsed, so a host
/// that merely starts with `127.0.0.1` (`http://127.0.0.1.example.com`) is
/// not mistaken for the loopback address, and an endpoint carrying
/// credentials of its own (`https://user:pass@host`) is refused.
fn check_endpoint(url: &str) -> Result<(), String> {
    let parsed = reqwest::Url::parse(url)
        .map_err(|err| format!("the GitHub GraphQL endpoint {url} is not a URL: {err}"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("the GitHub GraphQL endpoint must not carry credentials".to_string());
    }
    let loopback = matches!(
        parsed.host(),
        Some(url::Host::Ipv4(ip)) if ip.is_loopback()
    ) || matches!(parsed.host(), Some(url::Host::Ipv6(ip)) if ip.is_loopback());
    match parsed.scheme() {
        "https" => Ok(()),
        "http" if loopback => Ok(()),
        _ => Err(format!(
            "the GitHub GraphQL endpoint must be an https:// URL (or http:// on the loopback \
             address), got {url}"
        )),
    }
}

/// How the provider batches (production uses the defaults; tests shorten the
/// window).
#[derive(Debug, Clone, Copy)]
pub struct BatchOptions {
    pub batch_repos: usize,
    pub gather: Duration,
}

impl Default for BatchOptions {
    fn default() -> Self {
        Self {
            batch_repos: DEFAULT_BATCH_REPOS,
            gather: DEFAULT_GATHER,
        }
    }
}

/// The capabilities `core:github` reports: the 1.1 reads only. It serves none
/// of the 1.0 history methods (`history: false`), no events and no write-back.
pub fn capabilities() -> Value {
    json!({
        "reviews": false,
        "reviewRequests": false,
        "events": false,
        "mergedBy": false,
        "lineStats": false,
        "history": false,
        "refs": true,
        "compare": true,
        "prChecks": true,
    })
}

/// One queued call of a repository.
#[derive(Debug)]
enum Work {
    Compare {
        base: String,
        head: String,
    },
    Tips {
        names: Vec<String>,
    },
    Branches {
        prefix: String,
        first: u32,
        compare_to: Option<String>,
        after: Option<String>,
        found: Vec<Branch>,
        pages: usize,
    },
    PrHeads {
        base: String,
        last: u32,
    },
}

struct Pending {
    owner: String,
    name: String,
    work: Work,
    reply: oneshot::Sender<Result<Value, ForgeCallError>>,
}

impl Pending {
    fn repo(&self) -> (String, String) {
        (self.owner.clone(), self.name.clone())
    }

    fn fail(self, err: ForgeCallError) {
        let _ = self.reply.send(Err(err));
    }
}

/// The server's GitHub `forge.provider@1.1`. Cheap to share; the batching
/// task ends when the last handle is dropped.
#[derive(Clone)]
pub struct GithubForgeProvider {
    tx: mpsc::UnboundedSender<Pending>,
    queries: Arc<AtomicUsize>,
}

impl std::fmt::Debug for GithubForgeProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GithubForgeProvider").finish_non_exhaustive()
    }
}

impl GithubForgeProvider {
    /// Start the provider over `transport` (spawns its batching task on the
    /// current Tokio runtime).
    pub fn start(transport: Arc<dyn GraphqlTransport>, options: BatchOptions) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let queries = Arc::new(AtomicUsize::new(0));
        tokio::spawn(run_batcher(rx, transport, options, queries.clone()));
        Self { tx, queries }
    }

    /// How many GraphQL requests the provider has sent (for tests and logs).
    pub fn queries_sent(&self) -> usize {
        self.queries.load(Ordering::SeqCst)
    }

    /// Answer one brokered call: `id`, `capabilities`, or one of the 1.1
    /// methods; any other method is `unsupported`.
    pub async fn invoke(&self, method: &str, args: &Value) -> Result<Value, ForgeCallError> {
        match method {
            METHOD_ID => return Ok(json!({ "value": GITHUB_FORGE })),
            METHOD_CAPABILITIES => return Ok(json!({ "value": capabilities() })),
            _ => {}
        }
        let call = match RefsCall::parse(method, args) {
            Ok(Some(call)) => call,
            Ok(None) => {
                return Err(ForgeCallError::new(
                    SERVICE_ERROR_UNSUPPORTED,
                    format!(
                        "{CORE_GITHUB_PROVIDER_ID} serves only the forge.provider@1.1 refs, \
                         compare and prChecks methods (capabilities.history is false), not \
                         {method}"
                    ),
                ));
            }
            Err(why) => return Err(ForgeCallError::new(SERVICE_ERROR_INVALID, why)),
        };
        let repo = call.repo();
        if repo.provider != GITHUB_FORGE {
            return Err(ForgeCallError::new(
                SERVICE_ERROR_INVALID,
                format!(
                    "{CORE_GITHUB_PROVIDER_ID} reads GitHub repositories, not a {} one",
                    repo.provider
                ),
            ));
        }
        let (owner, name) = (repo.owner.clone(), repo.name.clone());
        let work = match call {
            RefsCall::CompareRefs { base, head, .. } => Work::Compare { base, head },
            RefsCall::GetBranches { names, .. } => Work::Tips { names },
            RefsCall::ListBranches {
                prefix,
                first,
                compare_to,
                ..
            } => Work::Branches {
                prefix,
                first,
                compare_to,
                after: None,
                found: Vec::new(),
                pages: 0,
            },
            RefsCall::ListPullRequestHeads { base, last, .. } => Work::PrHeads { base, last },
        };
        let (reply, answer) = oneshot::channel();
        self.tx
            .send(Pending {
                owner,
                name,
                work,
                reply,
            })
            .map_err(|_| {
                ForgeCallError::new(SERVICE_ERROR_UNAVAILABLE, "the GitHub provider stopped")
            })?;
        answer.await.unwrap_or_else(|_| {
            Err(ForgeCallError::new(
                SERVICE_ERROR_UNAVAILABLE,
                "the GitHub provider stopped",
            ))
        })
    }
}

/// Take the queued calls of the first `repos` distinct repositories, in
/// queue order; the others stay queued in order.
fn take_chunk(queue: &mut VecDeque<Pending>, repos: usize) -> Vec<Pending> {
    let mut chosen: Vec<(String, String)> = Vec::new();
    let mut chunk = Vec::new();
    let mut rest = VecDeque::new();
    while let Some(p) = queue.pop_front() {
        let key = p.repo();
        if chosen.contains(&key) {
            chunk.push(p);
        } else if chosen.len() < repos {
            chosen.push(key);
            chunk.push(p);
        } else {
            rest.push_back(p);
        }
    }
    *queue = rest;
    chunk
}

/// The batching loop: gather, send one query per chunk, answer every call.
async fn run_batcher(
    mut rx: mpsc::UnboundedReceiver<Pending>,
    transport: Arc<dyn GraphqlTransport>,
    options: BatchOptions,
    queries: Arc<AtomicUsize>,
) {
    let full = options.batch_repos.max(1);
    let mut size = full;
    let mut queue: VecDeque<Pending> = VecDeque::new();
    // After a rate-limit answer: no request until then.
    let mut quiet_until: Option<(Instant, String)> = None;
    loop {
        if queue.is_empty() {
            // A new burst starts at the full size. A refresh sends all its
            // calls at once (four per repository), so the window gathers the
            // whole burst before the first query: each repository's calls
            // then share one query.
            size = full;
            match rx.recv().await {
                Some(p) => queue.push_back(p),
                None => return,
            }
            // Keep gathering while calls keep arriving, each within the
            // window of the last, up to MAX_GATHER: a host on a loaded
            // machine writes a burst's lines more slowly than a fixed window
            // would wait.
            let cap = Instant::now() + MAX_GATHER;
            loop {
                let deadline = (Instant::now() + options.gather).min(cap);
                match tokio::time::timeout_at(deadline, rx.recv()).await {
                    Ok(Some(p)) => queue.push_back(p),
                    Ok(None) | Err(_) => break,
                }
            }
        }
        // And whatever else has arrived since.
        while let Ok(p) = rx.try_recv() {
            queue.push_back(p);
        }
        let chunk = take_chunk(&mut queue, size);
        if let Some((until, why)) = &quiet_until {
            if Instant::now() < *until {
                for p in chunk {
                    p.fail(ForgeCallError::new(SERVICE_ERROR_RATE_LIMITED, why.clone()));
                }
                continue;
            }
            quiet_until = None;
        }
        let repos = distinct_count(&chunk);
        let (body, layout) = build_query(&chunk);
        queries.fetch_add(1, Ordering::SeqCst);
        debug!(
            repos,
            calls = chunk.len(),
            "core:github: sending a GraphQL query"
        );
        let outcome = match transport.post(&body).await {
            Ok(answer) => classify_http(&answer),
            Err(err) => Outcome::Failed(
                ForgeCallError::new(
                    SERVICE_ERROR_UNAVAILABLE,
                    format!("GitHub did not answer: {err}"),
                ),
                None,
            ),
        };
        match outcome {
            Outcome::BadGateway if repos > 1 => {
                // Too expensive to finish in time: ask again with half as many
                // repositories, keeping the order.
                size = (repos / 2).max(1);
                debug!(size, "core:github: HTTP 502, halving the batch");
                for p in chunk.into_iter().rev() {
                    queue.push_front(p);
                }
            }
            Outcome::BadGateway => {
                let repo = chunk.first().map(|p| format!("{}/{}", p.owner, p.name));
                for p in chunk {
                    p.fail(ForgeCallError::new(
                        SERVICE_ERROR_UNAVAILABLE,
                        format!(
                            "GitHub answered HTTP 502 for {} even alone",
                            repo.clone().unwrap_or_default()
                        ),
                    ));
                }
            }
            Outcome::Failed(err, pause) => {
                if let Some(pause) = pause {
                    quiet_until = Some((Instant::now() + pause, err.message.clone()));
                }
                warn!(code = err.code, message = %err.message, "core:github: query failed");
                for p in chunk {
                    p.fail(err.clone());
                }
            }
            Outcome::Answered(response) => {
                for (p, (j, i)) in chunk.into_iter().zip(layout) {
                    if let Some(next) = answer_call(p, &response, j, i) {
                        // A further page of branches: ask in the next query.
                        queue.push_front(next);
                    }
                }
            }
        }
    }
}

fn distinct_count(chunk: &[Pending]) -> usize {
    let mut seen: Vec<(&str, &str)> = Vec::new();
    for p in chunk {
        let key = (p.owner.as_str(), p.name.as_str());
        if !seen.contains(&key) {
            seen.push(key);
        }
    }
    seen.len()
}

/// What one GraphQL request came back as.
enum Outcome {
    /// A body with `data` (some aliases may carry errors).
    Answered(Value),
    /// HTTP 502: the query was too expensive.
    BadGateway,
    /// Every call of the chunk fails with this, and the provider stays quiet
    /// for the pause, if any (a rate limit).
    Failed(ForgeCallError, Option<Duration>),
}

/// How long to stay quiet after a rate-limit answer: what GitHub said, at
/// most [`MAX_RATE_LIMIT_PAUSE`] (GitHub's primary limit resets within the
/// hour; a larger value is a bad header, and an unbounded one would overflow
/// the deadline and stop the provider).
fn rate_limit_pause(answer: &HttpAnswer) -> Duration {
    let said = if let Some(secs) = answer.retry_after_secs {
        Duration::from_secs(secs)
    } else {
        match answer.rate_limit_reset_epoch {
            Some(reset) if reset > chrono::Utc::now().timestamp() => Duration::from_secs(
                u64::try_from(reset - chrono::Utc::now().timestamp()).unwrap_or(0),
            ),
            _ => DEFAULT_RATE_LIMIT_PAUSE,
        }
    };
    said.min(MAX_RATE_LIMIT_PAUSE)
}

fn rate_limited(answer: &HttpAnswer, detail: &str) -> Outcome {
    let pause = rate_limit_pause(answer);
    let until = chrono::Utc::now()
        + chrono::Duration::from_std(pause).unwrap_or_else(|_| chrono::Duration::seconds(60));
    Outcome::Failed(
        ForgeCallError::new(
            SERVICE_ERROR_RATE_LIMITED,
            format!(
                "GitHub's rate limit is exhausted ({detail}); the provider asks again after {}",
                until.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            ),
        ),
        Some(pause),
    )
}

/// The first 200 characters of a body, for a message.
fn excerpt(body: &str) -> String {
    body.chars().take(200).collect()
}

/// Tell the HTTP answers apart (see the module docs).
fn classify_http(answer: &HttpAnswer) -> Outcome {
    let status = answer.status;
    let lower = answer.body.to_ascii_lowercase();
    match status {
        502 => Outcome::BadGateway,
        401 => Outcome::Failed(
            ForgeCallError::new(
                SERVICE_ERROR_UNAUTHORIZED,
                format!(
                    "GitHub refused the server's token (HTTP 401): {}",
                    excerpt(&answer.body)
                ),
            ),
            None,
        ),
        403 | 429
            if status == 429
                || answer.rate_limit_remaining == Some(0)
                || answer.retry_after_secs.is_some()
                || lower.contains("rate limit") =>
        {
            rate_limited(answer, &format!("HTTP {status}"))
        }
        403 => Outcome::Failed(
            ForgeCallError::new(
                SERVICE_ERROR_UNAUTHORIZED,
                format!(
                    "GitHub refused the request (HTTP 403): {}",
                    excerpt(&answer.body)
                ),
            ),
            None,
        ),
        500..=599 => Outcome::Failed(
            ForgeCallError::new(
                SERVICE_ERROR_UNAVAILABLE,
                format!("GitHub answered HTTP {status}"),
            ),
            None,
        ),
        200..=299 => {
            let Ok(body) = serde_json::from_str::<Value>(&answer.body) else {
                return Outcome::Failed(
                    ForgeCallError::new(
                        SERVICE_ERROR_FAILED,
                        "GitHub answered a body that is not JSON",
                    ),
                    None,
                );
            };
            if body.get("data").is_some_and(Value::is_object) {
                return Outcome::Answered(body);
            }
            // No data: the whole query failed.
            let errors = body.get("errors").and_then(Value::as_array).cloned().unwrap_or_default();
            if errors
                .iter()
                .any(|e| e.get("type").and_then(Value::as_str) == Some("RATE_LIMITED"))
            {
                return rate_limited(answer, "RATE_LIMITED");
            }
            let messages: Vec<String> = errors
                .iter()
                .filter_map(|e| e.get("message").and_then(Value::as_str))
                .map(str::to_string)
                .collect();
            Outcome::Failed(
                ForgeCallError::new(
                    SERVICE_ERROR_FAILED,
                    format!(
                        "the GitHub query failed: {}",
                        if messages.is_empty() {
                            "no data".to_string()
                        } else {
                            messages.join("; ")
                        }
                    ),
                ),
                None,
            )
        }
        _ => Outcome::Failed(
            ForgeCallError::new(
                SERVICE_ERROR_FAILED,
                format!("GitHub answered HTTP {status}: {}", excerpt(&answer.body)),
            ),
            None,
        ),
    }
}

/// The GraphQL request for a chunk, and each call's place in it: `(j, i)`,
/// its repository alias `r<j>` and its field alias `c<i>` there.
fn build_query(chunk: &[Pending]) -> (Value, Vec<(usize, usize)>) {
    let mut repos: Vec<((String, String), Vec<usize>)> = Vec::new();
    let mut layout = Vec::with_capacity(chunk.len());
    for (k, p) in chunk.iter().enumerate() {
        let key = p.repo();
        let j = match repos.iter().position(|(r, _)| *r == key) {
            Some(j) => j,
            None => {
                repos.push((key, Vec::new()));
                repos.len() - 1
            }
        };
        let calls = &mut repos[j].1;
        layout.push((j, calls.len()));
        calls.push(k);
    }
    let mut decls: Vec<String> = Vec::new();
    let mut vars = Map::new();
    let mut fields: Vec<String> = Vec::new();
    let mut var = |decls: &mut Vec<String>, name: String, ty: &str, value: Value| {
        decls.push(format!("${name}: {ty}"));
        vars.insert(name.clone(), value);
        format!("${name}")
    };
    const TARGET: &str = "target { oid ... on Commit { committedDate } }";
    for (j, ((owner, name), calls)) in repos.iter().enumerate() {
        let o = var(&mut decls, format!("r{j}o"), "String!", json!(owner));
        let n = var(&mut decls, format!("r{j}n"), "String!", json!(name));
        let mut inner: Vec<String> = Vec::new();
        for (i, k) in calls.iter().enumerate() {
            let pre = format!("r{j}c{i}");
            match &chunk[*k].work {
                Work::Compare { base, head } => {
                    let b = var(
                        &mut decls,
                        format!("{pre}base"),
                        "String!",
                        json!(format!("refs/heads/{base}")),
                    );
                    let h = var(&mut decls, format!("{pre}head"), "String!", json!(head));
                    inner.push(format!(
                        "c{i}: ref(qualifiedName: {b}) {{ compare(headRef: {h}) {{ aheadBy behindBy }} }}"
                    ));
                }
                Work::Tips { names } => {
                    for (m, branch) in names.iter().enumerate() {
                        let t = var(
                            &mut decls,
                            format!("{pre}t{m}"),
                            "String!",
                            json!(format!("refs/heads/{branch}")),
                        );
                        inner.push(format!(
                            "c{i}t{m}: ref(qualifiedName: {t}) {{ name {TARGET} }}"
                        ));
                    }
                }
                Work::Branches {
                    prefix,
                    compare_to,
                    after,
                    ..
                } => {
                    let q = var(&mut decls, format!("{pre}prefix"), "String!", json!(prefix));
                    let f = var(
                        &mut decls,
                        format!("{pre}first"),
                        "Int!",
                        json!(BRANCH_PAGE_SIZE),
                    );
                    let a = var(&mut decls, format!("{pre}after"), "String", json!(after));
                    let cmp = match compare_to {
                        Some(to) => {
                            let c = var(&mut decls, format!("{pre}cmp"), "String!", json!(to));
                            format!(" cmp: compare(headRef: {c}) {{ behindBy }}")
                        }
                        None => String::new(),
                    };
                    inner.push(format!(
                        "c{i}: refs(refPrefix: \"refs/heads/\", query: {q}, first: {f}, after: {a}) \
                         {{ pageInfo {{ hasNextPage endCursor }} nodes {{ name {TARGET}{cmp} }} }}"
                    ));
                }
                Work::PrHeads { base, last } => {
                    let b = var(&mut decls, format!("{pre}prBase"), "String!", json!(base));
                    let l = var(&mut decls, format!("{pre}last"), "Int!", json!(last));
                    inner.push(format!(
                        "c{i}: pullRequests(baseRefName: {b}, first: {l}, orderBy: {{ field: CREATED_AT, \
                         direction: DESC }}) {{ nodes {{ number headRefName state mergedAt url \
                         commits(last: 1) {{ nodes {{ commit {{ committedDate statusCheckRollup {{ state }} }} }} }} }} }}"
                    ));
                }
            }
        }
        fields.push(format!(
            "r{j}: repository(owner: {o}, name: {n}) {{ {} }}",
            inner.join(" ")
        ));
    }
    let query = format!("query({}) {{\n{}\n}}", decls.join(", "), fields.join("\n"));
    (json!({ "query": query, "variables": vars }), layout)
}

/// The errors of a response whose `path` starts with `prefix`.
fn errors_under<'a>(response: &'a Value, prefix: &[&str]) -> Vec<&'a Value> {
    response
        .get("errors")
        .and_then(Value::as_array)
        .map(|errors| {
            errors
                .iter()
                .filter(|e| {
                    let Some(path) = e.get("path").and_then(Value::as_array) else {
                        return false;
                    };
                    path.len() >= prefix.len()
                        && prefix.iter().zip(path).all(|(want, got)| match got {
                            Value::String(s) => s == want,
                            Value::Number(n) => n.to_string() == *want,
                            _ => false,
                        })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn is_not_found(error: &Value) -> bool {
    error.get("type").and_then(Value::as_str) == Some("NOT_FOUND")
}

fn messages(errors: &[&Value]) -> String {
    errors
        .iter()
        .filter_map(|e| e.get("message").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("; ")
}

/// A `target { oid committedDate }` as a tip, or `None` when it has no oid.
fn tip_of(node: &Value) -> Option<(String, Option<String>)> {
    let target = node.get("target")?;
    let sha = target.get("oid")?.as_str()?.to_string();
    let date = target.get("committedDate").and_then(Value::as_str).map(str::to_string);
    Some((sha, date))
}

fn malformed(what: &str) -> ForgeCallError {
    ForgeCallError::new(
        SERVICE_ERROR_FAILED,
        format!("GitHub's answer has no usable {what}"),
    )
}

/// Answer one call from an answered response. Returns the call again when
/// it needs a further page (`listBranches`).
fn answer_call(p: Pending, response: &Value, j: usize, i: usize) -> Option<Pending> {
    let r = format!("r{j}");
    let c = format!("c{i}");
    let repo = &response["data"][&r];
    if repo.is_null() {
        let errs = errors_under(response, &[r.as_str()]);
        let err = if errs.iter().any(|e| is_not_found(e)) || errs.is_empty() {
            ForgeCallError::new(
                SERVICE_ERROR_NOT_FOUND,
                format!(
                    "GitHub has no repository {}/{} the server's token can see{}",
                    p.owner,
                    p.name,
                    if errs.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", messages(&errs))
                    }
                ),
            )
        } else {
            ForgeCallError::new(SERVICE_ERROR_FAILED, messages(&errs))
        };
        p.fail(err);
        return None;
    }
    let Pending {
        owner,
        name,
        work,
        reply,
    } = p;
    let result = match work {
        Work::Compare { .. } => {
            let node = &repo[&c];
            let missing_head = errors_under(response, &[r.as_str(), c.as_str(), "compare"]);
            if node.is_null() || node["compare"].is_null() {
                // The base (no ref) or the head (NOT_FOUND on the compare)
                // does not exist.
                if missing_head.iter().all(|e| is_not_found(e)) {
                    Ok(Value::Null)
                } else {
                    Err(ForgeCallError::new(
                        SERVICE_ERROR_FAILED,
                        messages(&missing_head),
                    ))
                }
            } else {
                let cmp = &node["compare"];
                match (cmp["aheadBy"].as_u64(), cmp["behindBy"].as_u64()) {
                    (Some(ahead_by), Some(behind_by)) => Ok(json!(RefComparison {
                        ahead_by,
                        behind_by
                    })),
                    _ => Err(malformed("comparison")),
                }
            }
        }
        Work::Tips { names } => {
            let mut items = Vec::with_capacity(names.len());
            let mut bad = None;
            for (m, branch) in names.iter().enumerate() {
                let node = &repo[format!("{c}t{m}")];
                if node.is_null() {
                    items.push(Value::Null);
                } else if let Some((sha, committed_at)) = tip_of(node) {
                    items.push(json!(BranchTip {
                        name: branch.clone(),
                        sha,
                        committed_at
                    }));
                } else {
                    bad = Some(malformed("branch tip"));
                }
            }
            match bad {
                Some(err) => Err(err),
                None => Ok(json!({ "items": items })),
            }
        }
        Work::Branches {
            prefix,
            first,
            compare_to,
            after: _,
            mut found,
            pages,
        } => {
            let node = &repo[&c];
            // A missing `compareTo` ref answers NOT_FOUND on each node's
            // comparison: that branch has no `aheadBy`, nothing failed.
            let other_errors: Vec<&Value> = errors_under(response, &[r.as_str(), c.as_str()])
                .into_iter()
                .filter(|e| !is_not_found(e))
                .collect();
            if !other_errors.is_empty() {
                Err(ForgeCallError::new(
                    SERVICE_ERROR_FAILED,
                    messages(&other_errors),
                ))
            } else if !node.is_object() {
                Err(malformed("branch list"))
            } else {
                let mut bad = false;
                for b in node["nodes"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
                    let Some(branch) = b.get("name").and_then(Value::as_str) else {
                        bad = true;
                        continue;
                    };
                    // GitHub's `query` matches anywhere in the name: keep only
                    // the names that START with the prefix.
                    if !branch.starts_with(&prefix) {
                        continue;
                    }
                    let Some((sha, committed_at)) = tip_of(b) else {
                        bad = true;
                        continue;
                    };
                    found.push(Branch {
                        name: branch.to_string(),
                        sha,
                        committed_at,
                        ahead_by: compare_to
                            .as_ref()
                            .and_then(|_| b.get("cmp"))
                            .and_then(|cmp| cmp.get("behindBy"))
                            .and_then(Value::as_u64),
                    });
                }
                let has_next = node["pageInfo"]["hasNextPage"].as_bool().unwrap_or(false);
                let cursor = node["pageInfo"]["endCursor"].as_str().map(str::to_string);
                if bad {
                    Err(malformed("branch"))
                } else if has_next
                    && cursor.is_some()
                    && found.len() < first as usize
                    && pages + 1 < MAX_BRANCH_PAGES
                {
                    return Some(Pending {
                        owner,
                        name,
                        work: Work::Branches {
                            prefix,
                            first,
                            compare_to,
                            after: cursor,
                            found,
                            pages: pages + 1,
                        },
                        reply,
                    });
                } else {
                    let truncated = found.len() > first as usize || has_next;
                    found.truncate(first as usize);
                    let mut value = json!({ "items": found });
                    if truncated {
                        value["truncated"] = json!(true);
                    }
                    Ok(value)
                }
            }
        }
        Work::PrHeads { .. } => {
            let node = &repo[&c];
            let errs = errors_under(response, &[r.as_str(), c.as_str()]);
            if !errs.is_empty() {
                Err(ForgeCallError::new(SERVICE_ERROR_FAILED, messages(&errs)))
            } else {
                let mut items = Vec::new();
                let mut bad = None;
                for pr in node["nodes"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
                    match pull_request_head(pr) {
                        Some(head) => items.push(head),
                        None => bad = Some(malformed("pull request")),
                    }
                }
                match bad {
                    Some(err) => Err(err),
                    None => Ok(json!({ "items": items })),
                }
            }
        }
    };
    let _ = reply.send(result);
    None
}

/// One `PullRequest` node as a [`PullRequestHead`].
fn pull_request_head(pr: &Value) -> Option<PullRequestHead> {
    let state = match pr.get("state")?.as_str()? {
        "OPEN" => PrState::Open,
        "MERGED" => PrState::Merged,
        "CLOSED" => PrState::Closed,
        _ => return None,
    };
    let head = pr["commits"]["nodes"].as_array().and_then(|nodes| nodes.first()).map(|node| {
        let commit = &node["commit"];
        Some(PullRequestHeadCommit {
            committed_at: commit["committedDate"].as_str().map(str::to_string),
            checks: match commit["statusCheckRollup"]["state"].as_str() {
                None => None,
                Some(state) => Some(CheckState::parse(state)?),
            },
        })
    });
    let head = match head {
        Some(Some(head)) => Some(head),
        Some(None) => return None,
        None => None,
    };
    Some(PullRequestHead {
        number: pr.get("number")?.as_u64()?,
        url: pr.get("url")?.as_str()?.to_string(),
        state,
        head_ref: pr.get("headRefName")?.as_str()?.to_string(),
        merged_at: pr.get("mergedAt").and_then(Value::as_str).map(str::to_string),
        head,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(status: u16, body: &str) -> HttpAnswer {
        HttpAnswer {
            status,
            body: body.to_string(),
            ..HttpAnswer::default()
        }
    }

    fn code(outcome: Outcome) -> &'static str {
        match outcome {
            Outcome::Answered(_) => "answered",
            Outcome::BadGateway => "502",
            Outcome::Failed(err, _) => err.code,
        }
    }

    #[test]
    fn http_answers_are_told_apart() {
        assert_eq!(code(classify_http(&answer(502, ""))), "502");
        assert_eq!(
            code(classify_http(&answer(401, "Bad credentials"))),
            "unauthorized"
        );
        assert_eq!(
            code(classify_http(&answer(403, "Resource not accessible"))),
            "unauthorized"
        );
        assert_eq!(
            code(classify_http(&HttpAnswer {
                status: 403,
                rate_limit_remaining: Some(0),
                rate_limit_reset_epoch: Some(chrono::Utc::now().timestamp() + 120),
                ..HttpAnswer::default()
            })),
            "rate-limited"
        );
        assert_eq!(
            code(classify_http(&answer(
                403,
                "You have exceeded a secondary rate limit"
            ))),
            "rate-limited"
        );
        assert_eq!(code(classify_http(&answer(429, ""))), "rate-limited");
        assert_eq!(code(classify_http(&answer(503, ""))), "unavailable");
        assert_eq!(code(classify_http(&answer(200, "<html>"))), "failed");
        assert_eq!(
            code(classify_http(&answer(
                200,
                r#"{"errors":[{"type":"RATE_LIMITED","message":"API rate limit exceeded"}]}"#
            ))),
            "rate-limited"
        );
        assert_eq!(
            code(classify_http(&answer(
                200,
                r#"{"errors":[{"message":"Parse error"}]}"#
            ))),
            "failed"
        );
        assert_eq!(
            code(classify_http(&answer(200, r#"{"data":{}}"#))),
            "answered"
        );
    }

    #[test]
    fn a_rate_limit_pause_follows_the_headers() {
        let retry = HttpAnswer {
            retry_after_secs: Some(42),
            ..HttpAnswer::default()
        };
        assert_eq!(rate_limit_pause(&retry), Duration::from_secs(42));
        assert_eq!(
            rate_limit_pause(&HttpAnswer::default()),
            DEFAULT_RATE_LIMIT_PAUSE
        );
        // A bad header cannot stop the provider for ever (or overflow its
        // deadline): the pause is capped.
        let absurd = HttpAnswer {
            retry_after_secs: Some(u64::MAX),
            ..HttpAnswer::default()
        };
        assert_eq!(rate_limit_pause(&absurd), MAX_RATE_LIMIT_PAUSE);
        let far_reset = HttpAnswer {
            rate_limit_reset_epoch: Some(i64::MAX),
            ..HttpAnswer::default()
        };
        assert_eq!(rate_limit_pause(&far_reset), MAX_RATE_LIMIT_PAUSE);
    }

    #[test]
    fn the_token_source_refuses_two_tokens_and_a_plain_http_endpoint() {
        let both = GithubTokenSource {
            token: Some("t".into()),
            token_file: Some("/x".into()),
            graphql_url: None,
        };
        assert!(both.resolve().is_err());
        let http = GithubTokenSource {
            token: Some("t".into()),
            token_file: None,
            graphql_url: Some("http://example.com/graphql".into()),
        };
        assert!(http.resolve().is_err());
        let endpoint = |url: &str| GithubTokenSource {
            token: Some("t".into()),
            token_file: None,
            graphql_url: Some(url.into()),
        };
        // Only the loopback address itself may be plain http, not a host
        // name that starts like it; no endpoint may carry credentials.
        for bad in [
            "http://127.0.0.1.attacker.example/graphql",
            "http://localhost.attacker.example/graphql",
            "https://user:pass@ghe.example/api/graphql",
            "ftp://ghe.example/graphql",
            "not a url",
        ] {
            assert!(endpoint(bad).resolve().is_err(), "{bad}");
        }
        for good in [
            "https://ghe.example/api/graphql",
            "http://127.0.0.1:8080/graphql",
            "http://[::1]:8080/graphql",
        ] {
            assert!(endpoint(good).resolve().is_ok(), "{good}");
        }
        assert!(GithubTokenSource::default().resolve().unwrap().is_none());
        let ok = GithubTokenSource {
            token: Some(" ghp_x \n".into()),
            token_file: None,
            graphql_url: None,
        };
        let (token, url) = ok.resolve().unwrap().unwrap();
        assert_eq!(
            (token.as_str(), url.as_str()),
            ("ghp_x", DEFAULT_GRAPHQL_URL)
        );
    }

    /// The token source reads the three environment variables and nothing
    /// else: no configuration key can carry them (`experimental.plugins` is a
    /// boolean in a section that denies unknown fields), so there is no
    /// configuration input at all. nextest runs each test in its own process,
    /// so the variables set here are this test's own.
    #[test]
    fn the_token_source_reads_only_its_environment_variables() {
        for name in [TOKEN_ENV, TOKEN_FILE_ENV, GRAPHQL_URL_ENV] {
            std::env::remove_var(name);
        }
        let none = GithubTokenSource::from_env();
        assert!(
            none.token.is_none() && none.token_file.is_none() && none.graphql_url.is_none(),
            "{none:?}"
        );
        assert!(none.resolve().unwrap().is_none(), "no token: no provider");
        std::env::set_var(TOKEN_FILE_ENV, "/run/secrets/gh");
        std::env::set_var(GRAPHQL_URL_ENV, "https://ghe.example/api/graphql");
        std::env::set_var(TOKEN_ENV, "  ");
        let set = GithubTokenSource::from_env();
        assert_eq!(set.token, None, "an empty value counts as unset");
        assert_eq!(
            set.token_file.as_deref(),
            Some(std::path::Path::new("/run/secrets/gh"))
        );
        assert_eq!(
            set.graphql_url.as_deref(),
            Some("https://ghe.example/api/graphql")
        );
        let both = GithubTokenSource {
            token: Some("t".into()),
            ..set
        };
        let err = both.resolve().unwrap_err();
        assert!(
            err.contains(TOKEN_ENV)
                && err.contains(TOKEN_FILE_ENV)
                && !err.contains("experimental"),
            "{err}"
        );
    }

    #[test]
    fn the_transport_never_prints_its_token() {
        let t = ReqwestTransport::new(
            DEFAULT_GRAPHQL_URL,
            zeroize::Zeroizing::new("ghp_SECRET".into()),
        )
        .unwrap();
        assert!(!format!("{t:?}").contains("ghp_SECRET"));
    }
}
