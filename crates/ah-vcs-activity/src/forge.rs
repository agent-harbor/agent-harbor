// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **forge import** (`specs/VCS-Activity-Metrics.md` § "Forge import";
//! milestone VAM-M4): the registry's lowest source, which asks GitHub and
//! GitLab who the authors the registry cannot resolve are, and which public
//! keys the accounts it knows sign with. It reads identity data only, never
//! activity, and is off unless `forge-import = true` is set in a host file.
//!
//! A **run** ([`ForgeImporter::run`]) goes forge by forge (`github.com`, then
//! `gitlab.com`) and, within a forge, asks:
//!
//! 1. **Self** (once a day, only with a token): the token's own account and
//!    verified emails (GitHub `GET /user` and `GET /user/emails`, the
//!    `user:email` scope; GitLab `GET /user` and `GET /user/emails`, an
//!    email counting once `confirmed_at` is set). They go to the author that
//!    already owns the account or one of the emails, else to `self`.
//! 2. **Unknown emails**, the most active first: an email a pass could not
//!    resolve, in a repository on this forge. A no-reply address names its
//!    account with no request. Otherwise GitHub is asked for the account of
//!    the email's sample commit (`GET /repos/{owner}/{repo}/commits/{sha}`,
//!    its `author`) and GitLab for the user whose public email it is (`GET
//!    /users?search=<email>`, exactly one match), since GitLab's commit
//!    response names no account. An email the forge names no account for is
//!    asked again after 30 days.
//! 3. **Keys** (once a day per account): the public signing keys of every
//!    account of this forge the registry knows, whatever source named it
//!    (GitHub `GET /users/{login}/gpg_keys` and `/ssh_signing_keys`, the
//!    login read first with `GET /user/{id}` when no source recorded one;
//!    GitLab `GET /users/:id/gpg_keys` and `GET /users/:id/keys`, a key whose
//!    `usage_type` is `auth` only skipped). OpenPGP keys are recorded by the
//!    key ids GitHub lists (of keys and subkeys that can sign) or the
//!    fingerprints of GitLab's armored blocks; SSH keys by fingerprint.
//!    Nothing is verified (Q4, decided with VAM-M4 as "not in VAM-M4").
//!
//! An account the registry does not know becomes a new author whose key is
//! derived from the login ([`crate::registry::derive_author_key`]), source
//! `forge`; an account it knows keeps its author, so a configured
//! `forge-accounts` entry gains its emails and keys. Every write goes
//! through `VcsAuthorStore::link_forge`, which never replaces a row another
//! source stored, and a feature a higher source owns is not written at all:
//! the import never overrides what the user configured or linked.
//!
//! **Bounds.** A run sends each forge at most `forge-import-max-requests`
//! (100) requests. The forge's rate-limit headers stop it sooner: GitHub's
//! `x-ratelimit-remaining` and `x-ratelimit-reset`
//! (<https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api>)
//! and GitLab's `RateLimit-Remaining` and `RateLimit-Reset`
//! (<https://docs.gitlab.com/user/gitlab_com/#rate-limits-on-gitlabcom>);
//! a remaining count of 0, a 429, or a 403 carrying either stops the
//! forge's run, and no request goes to it before the reset time (or
//! `Retry-After`). A transport error, a 5xx or a refused token (401) also
//! stops the forge's run. Only an answered lookup is recorded
//! (`vcs_forge_lookups`), so what a stopped run did not ask is asked next run.
//!
//! **Credentials** (Q5, decided 2026-11-26): a dedicated token reference in
//! the host configuration ([`TokenReference`]: an environment variable or a
//! file, as `[telemetry.otel]` references its credentials), read when a run
//! needs it; the `gh` / `glab` CLI's token is never read. Requests are
//! unauthenticated where the API allows: the keys endpoints never carry the
//! token; the self endpoints always do; the commit and user lookups carry it
//! when one is configured, because the repository may be private. The token
//! is sent only in a header marked sensitive (GitHub `Authorization: Bearer`,
//! GitLab `PRIVATE-TOKEN`), redirects are not followed (so it never reaches
//! another host), and no log line or error carries it, a URL, an email or a
//! login.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ah_config_types::vcs_activity_metrics::{
    DEFAULT_FORGE_IMPORT_MAX_REQUESTS, DEFAULT_GITHUB_API_URL, DEFAULT_GITLAB_API_URL,
    ForgeImportEndpoint, TokenReference, VcsActivityMetricsSettings, normalize_email,
    normalize_openpgp_key,
};
use ah_local_db::{
    Database, VcsAuthorFeatureRecord, VcsAuthorRecord, VcsAuthorStore, VcsForgeLookup,
};
use reqwest::StatusCode;
use reqwest::header::{HeaderMap, HeaderValue};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use tracing::{debug, info, warn};

use crate::count::UnresolvedAuthor;
use crate::identity::{
    FeatureKind, forge_account_of_email, openpgp_public_key_fingerprints,
    ssh_fingerprint_of_public_key,
};
use crate::registry::{Registry, SELF_AUTHOR, Source, derive_author_key};

/// Seconds in a day.
const DAY: u64 = 86_400;

/// How long the self and keys lookups stand ("once a day").
pub const DAILY: u64 = DAY;

/// How long an email the forge named no account for stands before it is
/// asked again.
pub const NOT_FOUND_RETRY: u64 = 30 * DAY;

/// The longest one request may take: a run is sequential, and a forge that
/// does not answer stops its run at the first timeout.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// The most bytes read of one response (a page of armored keys is tens of
/// kilobytes; nothing the import reads comes near this).
const MAX_BODY: usize = 4 * 1024 * 1024;

/// The most bytes read of a token file.
const MAX_TOKEN_FILE: u64 = 64 * 1024;

/// How long a forge rests when it signalled a rate limit without saying
/// until when.
const RATE_LIMIT_FALLBACK: u64 = 60;

/// The longest a forge's reset time is believed: a skewed or hostile header
/// must not silence the import for good.
const MAX_REST: u64 = DAY;

/// The `User-Agent` of every request, which GitHub requires
/// (<https://docs.github.com/en/rest/using-the-rest-api/getting-started-with-the-rest-api#user-agent>).
const USER_AGENT: &str = concat!("agent-harbor-vcs-activity/", env!("CARGO_PKG_VERSION"));

/// The page size asked of every list endpoint; the import reads one page.
const PER_PAGE: &str = "per_page=100";

/// A forge the import knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ForgeKind {
    /// github.com.
    GitHub,
    /// gitlab.com.
    GitLab,
}

impl ForgeKind {
    /// Every forge, in the order a run asks them.
    pub const ALL: [ForgeKind; 2] = [Self::GitHub, Self::GitLab];

    /// The host of its repositories' canonical forms, and of its lookups.
    pub fn host(self) -> &'static str {
        match self {
            Self::GitHub => "github.com",
            Self::GitLab => "gitlab.com",
        }
    }

    /// The forge account of numeric id `id` (`github:<id>`, `gitlab:<id>`).
    pub fn account(self, id: u64) -> String {
        match self {
            Self::GitHub => format!("github:{id}"),
            Self::GitLab => format!("gitlab:{id}"),
        }
    }

    /// The numeric id of `account` when it is one of this forge's.
    pub fn account_id(self, account: &str) -> Option<u64> {
        let prefix = match self {
            Self::GitHub => "github:",
            Self::GitLab => "gitlab:",
        };
        account.strip_prefix(prefix)?.parse().ok()
    }

    fn default_api_url(self) -> &'static str {
        match self {
            Self::GitHub => DEFAULT_GITHUB_API_URL,
            Self::GitLab => DEFAULT_GITLAB_API_URL,
        }
    }
}

/// The forge import's settings: `forge-import`, `forge-import-max-requests`
/// and each forge's API URL and token reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgeImportSettings {
    /// `forge-import` (default false).
    pub enabled: bool,
    /// `forge-import-max-requests` (default 100).
    pub max_requests: u32,
    /// GitHub's API URL and token reference.
    pub github: ForgeImportEndpoint,
    /// GitLab's API URL and token reference.
    pub gitlab: ForgeImportEndpoint,
}

impl Default for ForgeImportSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            max_requests: DEFAULT_FORGE_IMPORT_MAX_REQUESTS,
            github: ForgeImportEndpoint::default(),
            gitlab: ForgeImportEndpoint::default(),
        }
    }
}

impl ForgeImportSettings {
    /// These settings with the validated section laid over them.
    pub fn with_config(self, settings: &VcsActivityMetricsSettings) -> Self {
        let endpoint =
            |mine: ForgeImportEndpoint, theirs: &ForgeImportEndpoint| ForgeImportEndpoint {
                api_url: theirs.api_url.clone().or(mine.api_url),
                token: theirs.token.clone().or(mine.token),
            };
        Self {
            enabled: settings.forge_import.unwrap_or(self.enabled),
            max_requests: settings.forge_import_max_requests.unwrap_or(self.max_requests),
            github: endpoint(self.github, &settings.forge_import_github),
            gitlab: endpoint(self.gitlab, &settings.forge_import_gitlab),
        }
    }

    /// The endpoint of `forge`.
    pub fn endpoint(&self, forge: ForgeKind) -> &ForgeImportEndpoint {
        match forge {
            ForgeKind::GitHub => &self.github,
            ForgeKind::GitLab => &self.gitlab,
        }
    }

    /// The API base URL of `forge`, without a trailing `/`.
    pub fn api_url(&self, forge: ForgeKind) -> String {
        self.endpoint(forge)
            .api_url
            .clone()
            .unwrap_or_else(|| forge.default_api_url().to_string())
    }
}

/// A token read from its reference. Its `Debug` never shows it.
struct Token(String);

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(redacted)")
    }
}

/// Read the token `reference` names (an error names the variable or the
/// file, never a value).
fn read_token(reference: &TokenReference) -> Result<Token, String> {
    let value = match reference {
        TokenReference::Env(name) => std::env::var(name)
            .map_err(|_| format!("the token variable {name} is not set (or not UTF-8)"))?,
        TokenReference::File(path) => read_token_file(path)?,
    };
    let value = value.trim();
    if value.is_empty() {
        return Err(match reference {
            TokenReference::Env(name) => format!("the token variable {name} is empty"),
            TokenReference::File(path) => format!("the token file {} is empty", path.display()),
        });
    }
    if !value.bytes().all(|b| (0x21..0x7f).contains(&b)) {
        return Err("the token holds characters a header cannot carry".to_string());
    }
    Ok(Token(value.to_string()))
}

fn read_token_file(path: &Path) -> Result<String, String> {
    use std::io::Read as _;
    let file = std::fs::File::open(path)
        .map_err(|error| format!("the token file {} cannot be read: {error}", path.display()))?;
    let mut text = String::new();
    file.take(MAX_TOKEN_FILE)
        .read_to_string(&mut text)
        .map_err(|error| format!("the token file {} cannot be read: {error}", path.display()))?;
    Ok(text)
}

/// Why a forge's run stopped before it asked everything due.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    /// `forge-import-max-requests` requests were sent.
    Budget,
    /// The forge signalled its rate limit; nothing is sent to it before
    /// `until` (Unix seconds).
    RateLimited {
        /// The forge's reset time.
        until: u64,
    },
    /// The token could not be read, the forge refused it, did not answer or
    /// failed (the message names no secret, URL or email).
    Failed(String),
}

/// What one forge's run did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgeRunSummary {
    /// The forge.
    pub forge: ForgeKind,
    /// The requests sent.
    pub requests: u32,
    /// The features (and authors) written.
    pub stored: u32,
    /// Why it stopped early, if it did.
    pub stopped: Option<StopReason>,
}

/// What a run did, forge by forge.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportSummary {
    /// One entry per forge asked (none when the import is off).
    pub forges: Vec<ForgeRunSummary>,
}

impl ImportSummary {
    /// The features and authors every forge's run wrote.
    pub fn stored(&self) -> u32 {
        self.forges.iter().map(|forge| forge.stored).sum()
    }

    /// The requests sent.
    pub fn requests(&self) -> u32 {
        self.forges.iter().map(|forge| forge.requests).sum()
    }

    /// The run of `forge`, if it was asked.
    pub fn forge(&self, forge: ForgeKind) -> Option<&ForgeRunSummary> {
        self.forges.iter().find(|summary| summary.forge == forge)
    }
}

/// A forge's answer to one request.
enum Reply<T> {
    /// 2xx, its body.
    Found(T),
    /// 404, 410, 422 or another 4xx that is not a rate limit or a refused
    /// token: the subject has no answer (an email with no account, a commit
    /// the forge does not show, an account that is gone).
    NotFound,
}

/// Percent-encode every byte outside RFC 3986's unreserved set
/// (<https://www.rfc-editor.org/rfc/rfc3986#section-2.3>).
fn percent_encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// Whether `name` may stand in a URL path as a login or a path segment: the
/// characters GitHub and GitLab allow in them.
fn is_path_segment(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('.')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

/// One forge's run: the request budget, the token and the stop reason.
struct Session<'a> {
    client: &'a reqwest::Client,
    forge: ForgeKind,
    base: String,
    token: Option<Token>,
    budget: u32,
    sent: u32,
    stopped: Option<StopReason>,
}

/// The value of the first of `names` in `headers`, as a number.
fn header_number(headers: &HeaderMap, names: &[&str]) -> Option<u64> {
    names
        .iter()
        .find_map(|name| headers.get(*name)?.to_str().ok()?.trim().parse::<u64>().ok())
}

impl Session<'_> {
    /// `GET <base><path>`, authenticated when `authenticated` and a token is
    /// configured. `None` when the run stops (the reason is kept): the
    /// budget is spent, the forge rate-limited, refused the token, failed or
    /// did not answer. A response whose rate-limit headers say none remain
    /// is answered, and stops the run after it.
    async fn get<T: DeserializeOwned>(
        &mut self,
        path: &str,
        authenticated: bool,
        now: u64,
    ) -> Option<Reply<T>> {
        if self.stopped.is_some() {
            return None;
        }
        if self.sent >= self.budget {
            self.stopped = Some(StopReason::Budget);
            return None;
        }
        self.sent += 1;
        let mut request = self.client.get(format!("{}{path}", self.base));
        request = match self.forge {
            ForgeKind::GitHub => request
                .header("accept", "application/vnd.github+json")
                .header("x-github-api-version", "2022-11-28"),
            ForgeKind::GitLab => request.header("accept", "application/json"),
        };
        if authenticated {
            if let Some(token) = &self.token {
                let (name, value) = match self.forge {
                    // <https://docs.github.com/en/rest/authentication/authenticating-to-the-rest-api>
                    ForgeKind::GitHub => ("authorization", format!("Bearer {}", token.0)),
                    // <https://docs.gitlab.com/api/rest/authentication/#personalprojectgroup-access-tokens>
                    ForgeKind::GitLab => ("private-token", token.0.clone()),
                };
                let Ok(mut value) = HeaderValue::from_str(&value) else {
                    self.stopped = Some(StopReason::Failed(
                        "the token cannot be sent as a header".into(),
                    ));
                    return None;
                };
                value.set_sensitive(true);
                request = request.header(name, value);
            }
        }
        let response = match request.send().await {
            Ok(response) => response,
            Err(error) => {
                // `without_url`: a GitLab user search carries the email in
                // its query, and no log line may.
                let error = error.without_url();
                self.stopped = Some(StopReason::Failed(format!("request failed: {error}")));
                return None;
            }
        };
        let status = response.status();
        let headers = response.headers().clone();
        let remaining = header_number(&headers, &["x-ratelimit-remaining", "ratelimit-remaining"]);
        let reset = header_number(&headers, &["x-ratelimit-reset", "ratelimit-reset"]);
        let retry_after = header_number(&headers, &["retry-after"]);
        let rest_until = || {
            let until = reset
                .filter(|reset| *reset > now)
                .or_else(|| retry_after.map(|after| now.saturating_add(after)))
                .unwrap_or(now + RATE_LIMIT_FALLBACK);
            until.min(now + MAX_REST)
        };
        let limited = status == StatusCode::TOO_MANY_REQUESTS
            || (status == StatusCode::FORBIDDEN && (remaining == Some(0) || retry_after.is_some()));
        if limited {
            self.stopped = Some(StopReason::RateLimited {
                until: rest_until(),
            });
            return None;
        }
        if status == StatusCode::UNAUTHORIZED {
            self.stopped = Some(StopReason::Failed(
                if self.token.is_some() && authenticated {
                    "the forge refused the token (401)".into()
                } else {
                    "the forge asks for a token (401); configure the forge's -token-env or \
                 -token-file key"
                        .into()
                },
            ));
            return None;
        }
        if status.is_server_error() {
            self.stopped = Some(StopReason::Failed(format!("the forge answered {status}")));
            return None;
        }
        let reply = if status.is_success() {
            match read_body(response).await {
                Ok(body) => match serde_json::from_slice::<T>(&body) {
                    Ok(value) => Reply::Found(value),
                    Err(error) => {
                        self.stopped = Some(StopReason::Failed(format!(
                            "the forge's answer did not parse: {error}"
                        )));
                        return None;
                    }
                },
                Err(error) => {
                    self.stopped = Some(StopReason::Failed(error));
                    return None;
                }
            }
        } else {
            Reply::NotFound
        };
        if remaining == Some(0) {
            self.stopped = Some(StopReason::RateLimited {
                until: rest_until(),
            });
        }
        Some(reply)
    }
}

/// A response body, at most [`MAX_BODY`] bytes.
async fn read_body(mut response: reqwest::Response) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("reading the answer failed: {}", error.without_url()))?
    {
        if body.len() + chunk.len() > MAX_BODY {
            return Err(format!("the answer is larger than {MAX_BODY} bytes"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

// The response shapes the import reads; every other field is ignored.

/// A GitHub or GitLab account (`login`/`id`, `username`/`id`).
#[derive(Debug, Deserialize)]
struct Account {
    id: u64,
    #[serde(alias = "username")]
    login: String,
}

/// GitHub `GET /repos/{owner}/{repo}/commits/{ref}`: `author` is null when
/// no account has the commit's email.
#[derive(Debug, Deserialize)]
struct GithubCommit {
    author: Option<Account>,
}

/// GitHub `GET /user/emails`.
#[derive(Debug, Deserialize)]
struct GithubEmail {
    email: String,
    #[serde(default)]
    verified: bool,
}

/// GitLab `GET /user/emails`: confirmed once `confirmed_at` is set.
#[derive(Debug, Deserialize)]
struct GitlabEmail {
    email: String,
    #[serde(default)]
    confirmed_at: Option<String>,
}

/// GitHub `GET /users/{username}/gpg_keys`, a key or a subkey.
#[derive(Debug, Deserialize)]
struct GithubGpgKey {
    key_id: Option<String>,
    #[serde(default)]
    can_sign: bool,
    #[serde(default)]
    revoked: bool,
    #[serde(default)]
    subkeys: Vec<GithubGpgKey>,
}

/// GitHub `GET /users/{username}/ssh_signing_keys` and GitLab `GET
/// /users/:id/keys` (whose `usage_type` is `auth`, `signing` or
/// `auth_and_signing`).
#[derive(Debug, Deserialize)]
struct SshKey {
    key: String,
    #[serde(default)]
    usage_type: Option<String>,
}

/// GitLab `GET /users/:id/gpg_keys`.
#[derive(Debug, Deserialize)]
struct GitlabGpgKey {
    key: String,
}

/// The key ids of a GitHub GPG key list: every key and subkey that can sign
/// and is not revoked.
fn github_signing_key_ids(keys: &[GithubGpgKey]) -> Vec<String> {
    let mut ids = Vec::new();
    let mut pending: Vec<&GithubGpgKey> = keys.iter().collect();
    while let Some(key) = pending.pop() {
        if key.revoked {
            continue;
        }
        if key.can_sign {
            if let Some(id) = key.key_id.as_deref().and_then(normalize_openpgp_key) {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        pending.extend(key.subkeys.iter());
    }
    ids.sort();
    ids
}

/// The forge import (module documentation).
pub struct ForgeImporter {
    db: Arc<Database>,
    settings: ForgeImportSettings,
    clients: BTreeMap<ForgeKind, reqwest::Client>,
    /// A forge's reset time after it signalled its rate limit.
    resting_until: std::sync::Mutex<BTreeMap<ForgeKind, u64>>,
}

impl std::fmt::Debug for ForgeImporter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ForgeImporter")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

/// Whether `url` names a loopback host.
fn is_loopback(url: &str) -> bool {
    reqwest::Url::parse(url).ok().is_some_and(|url| {
        let host = url.host_str().unwrap_or_default();
        let host = host.trim_start_matches('[').trim_end_matches(']');
        host.eq_ignore_ascii_case("localhost")
            || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
    })
}

/// What a run knows while it writes: the registry it started from and what
/// it stored since.
struct Known<'a> {
    registry: &'a Registry,
    /// Features this run stored, by kind and value: their author.
    added: HashMap<(FeatureKind, String), String>,
    /// Logins this run learned, by account.
    logins: BTreeMap<String, String>,
    /// Every author key taken.
    taken: BTreeSet<String>,
}

impl Known<'_> {
    /// The author owning `(kind, value)`, and whether a source above the
    /// forge assigned it.
    fn owner(&self, kind: FeatureKind, value: &str) -> Option<(String, bool)> {
        if let Some(owner) = self.registry.owner(kind, value) {
            return Some((owner.author.clone(), owner.source < Source::Forge));
        }
        self.added.get(&(kind, value.to_string())).map(|author| (author.clone(), false))
    }
}

impl ForgeImporter {
    /// An importer over `db` (the daemon's database, where the registry's
    /// stored rows and the lookups are).
    pub fn new(db: Arc<Database>, settings: ForgeImportSettings) -> anyhow::Result<Self> {
        let mut clients = BTreeMap::new();
        for forge in ForgeKind::ALL {
            let mut builder = reqwest::Client::builder()
                .timeout(REQUEST_TIMEOUT)
                .user_agent(USER_AGENT)
                // A redirect would carry the request (and a GitLab token
                // header) to wherever the forge pointed: never followed.
                .redirect(reqwest::redirect::Policy::none());
            if is_loopback(&settings.api_url(forge)) {
                // A loopback API (a local proxy or a test's server) is
                // reached directly, never through the environment's proxy.
                builder = builder.no_proxy();
            }
            clients.insert(forge, builder.build()?);
        }
        Ok(Self {
            db,
            settings,
            clients,
            resting_until: std::sync::Mutex::new(BTreeMap::new()),
        })
    }

    /// The settings.
    pub fn settings(&self) -> &ForgeImportSettings {
        &self.settings
    }

    /// Run the import at `now` (Unix seconds) over `registry` (as the last
    /// pass built it) and `unresolved` (the authors that pass could not
    /// resolve): module documentation. Nothing is asked when the import is
    /// off. Errors of the database are logged and end the forge's run.
    pub async fn run(
        &self,
        registry: &Registry,
        unresolved: &[UnresolvedAuthor],
        now: u64,
    ) -> ImportSummary {
        let mut summary = ImportSummary::default();
        if !self.settings.enabled {
            return summary;
        }
        let mut known = Known {
            registry,
            added: HashMap::new(),
            logins: BTreeMap::new(),
            taken: registry.authors().map(|author| author.key.clone()).collect(),
        };
        for forge in ForgeKind::ALL {
            let forge_summary = self.run_forge(forge, &mut known, unresolved, now).await;
            match &forge_summary.stopped {
                Some(StopReason::Failed(reason)) => {
                    warn!(
                        forge = forge.host(),
                        "vcs activity: forge import stopped: {reason}"
                    )
                }
                Some(StopReason::RateLimited { until }) => info!(
                    forge = forge.host(),
                    until, "vcs activity: forge import rate-limited"
                ),
                _ => {}
            }
            debug!(
                forge = forge.host(),
                requests = forge_summary.requests,
                stored = forge_summary.stored,
                "vcs activity: forge import run"
            );
            summary.forges.push(forge_summary);
        }
        summary
    }

    async fn run_forge(
        &self,
        forge: ForgeKind,
        known: &mut Known<'_>,
        unresolved: &[UnresolvedAuthor],
        now: u64,
    ) -> ForgeRunSummary {
        let mut summary = ForgeRunSummary {
            forge,
            requests: 0,
            stored: 0,
            stopped: None,
        };
        let resting = self
            .resting_until
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&forge)
            .copied()
            .filter(|until| *until > now);
        if let Some(until) = resting {
            summary.stopped = Some(StopReason::RateLimited { until });
            return summary;
        }
        let token = match &self.settings.endpoint(forge).token {
            None => None,
            Some(reference) => match read_token(reference) {
                Ok(token) => Some(token),
                Err(reason) => {
                    // Not unauthenticated instead: a private repository's
                    // commits would then all be recorded as unknown.
                    summary.stopped = Some(StopReason::Failed(reason));
                    return summary;
                }
            },
        };
        let Some(client) = self.clients.get(&forge) else {
            return summary;
        };
        let mut session = Session {
            client,
            forge,
            base: self.settings.api_url(forge),
            token,
            budget: self.settings.max_requests,
            sent: 0,
            stopped: None,
        };
        if let Err(error) = self.ask(&mut session, known, unresolved, now, &mut summary).await {
            session.stopped.get_or_insert(StopReason::Failed(format!(
                "the registry could not be written: {error:#}"
            )));
        }
        summary.requests = session.sent;
        summary.stopped = session.stopped;
        if let Some(StopReason::RateLimited { until }) = &summary.stopped {
            self.resting_until
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(forge, *until);
        }
        summary
    }

    /// The three steps of a forge's run (module documentation).
    async fn ask(
        &self,
        session: &mut Session<'_>,
        known: &mut Known<'_>,
        unresolved: &[UnresolvedAuthor],
        now: u64,
        summary: &mut ForgeRunSummary,
    ) -> anyhow::Result<()> {
        let forge = session.forge;
        let store = VcsAuthorStore::new(self.db.pool());
        let lookups: BTreeMap<(String, String), VcsForgeLookup> = store
            .forge_lookups(forge.host())
            .await?
            .into_iter()
            .map(|lookup| ((lookup.kind.clone(), lookup.subject.clone()), lookup))
            .collect();
        let due = |kind: &str, subject: &str, after: u64| {
            lookups.get(&(kind.to_string(), subject.to_string())).is_none_or(|lookup| {
                now.saturating_sub(u64::try_from(lookup.looked_up_at).unwrap_or(0)) >= after
            })
        };
        let record = |kind: &str, subject: &str, found: bool| VcsForgeLookup {
            forge: forge.host().to_string(),
            kind: kind.to_string(),
            subject: subject.to_string(),
            looked_up_at: i64::try_from(now).unwrap_or(i64::MAX),
            outcome: if found { "found" } else { "not_found" }.to_string(),
        };

        // 1. Self: the token's own account and verified emails.
        if session.token.is_some() && due("self", "", DAILY) {
            if let Some(reply) = session.get::<Account>("/user", true, now).await {
                match reply {
                    Reply::NotFound => {
                        store.record_forge_lookup(&record("self", "", false)).await?
                    }
                    Reply::Found(account) => {
                        let emails: Option<Vec<String>> = match forge {
                            ForgeKind::GitHub => session
                                .get::<Vec<GithubEmail>>(
                                    &format!("/user/emails?{PER_PAGE}"),
                                    true,
                                    now,
                                )
                                .await
                                .map(|reply| match reply {
                                    Reply::Found(emails) => emails
                                        .into_iter()
                                        .filter(|email| email.verified)
                                        .map(|email| email.email)
                                        .collect(),
                                    Reply::NotFound => Vec::new(),
                                }),
                            ForgeKind::GitLab => session
                                .get::<Vec<GitlabEmail>>(
                                    &format!("/user/emails?{PER_PAGE}"),
                                    true,
                                    now,
                                )
                                .await
                                .map(|reply| match reply {
                                    Reply::Found(emails) => emails
                                        .into_iter()
                                        .filter(|email| email.confirmed_at.is_some())
                                        .map(|email| email.email)
                                        .collect(),
                                    Reply::NotFound => Vec::new(),
                                }),
                        };
                        if let Some(emails) = emails {
                            let emails: Vec<String> = emails
                                .iter()
                                .map(|email| normalize_email(email))
                                .filter(|email| !email.is_empty())
                                .collect();
                            let account_key = forge.account(account.id);
                            let author = known
                                .owner(FeatureKind::ForgeAccount, &account_key)
                                .or_else(|| {
                                    emails
                                        .iter()
                                        .find_map(|email| known.owner(FeatureKind::Email, email))
                                })
                                .map(|(author, _)| author)
                                .unwrap_or_else(|| SELF_AUTHOR.to_string());
                            if is_path_segment(&account.login) {
                                known.logins.insert(account_key.clone(), account.login.clone());
                            }
                            summary.stored += self
                                .declare(&store, known, &author, Some(&account.login), now)
                                .await?;
                            summary.stored += self
                                .link(
                                    &store,
                                    known,
                                    FeatureKind::ForgeAccount,
                                    &account_key,
                                    &author,
                                    Some(account.login.clone()),
                                    now,
                                )
                                .await?;
                            for email in &emails {
                                summary.stored += self
                                    .link(
                                        &store,
                                        known,
                                        FeatureKind::Email,
                                        email,
                                        &author,
                                        Some(account_key.clone()),
                                        now,
                                    )
                                    .await?;
                            }
                            store.record_forge_lookup(&record("self", "", true)).await?;
                        }
                    }
                }
            }
        }

        // 2. Unknown emails, the most active first.
        let mut order: Vec<&UnresolvedAuthor> = unresolved.iter().collect();
        order.sort_by(|a, b| b.commits.cmp(&a.commits).then_with(|| a.email.cmp(&b.email)));
        for author in order {
            if session.stopped.is_some() {
                break;
            }
            if known.owner(FeatureKind::Email, &author.email).is_some() {
                continue;
            }
            // A no-reply address of this forge names its account.
            let no_reply = [&author.email, &author.raw_email]
                .into_iter()
                .filter_map(|email| forge_account_of_email(email))
                .find(|account| forge.account_id(&account.account).is_some());
            let found: Option<(String, String)> = if let Some(account) = no_reply {
                Some((account.account, account.login))
            } else {
                if author.repo.split('/').next() != Some(forge.host())
                    || !due("email", &author.email, NOT_FOUND_RETRY)
                {
                    continue;
                }
                let Some(reply) = self.account_of_email(session, author, now).await else {
                    continue;
                };
                match reply {
                    Reply::Found(account) => Some((forge.account(account.id), account.login)),
                    Reply::NotFound => {
                        store.record_forge_lookup(&record("email", &author.email, false)).await?;
                        None
                    }
                }
            };
            let Some((account, login)) = found else {
                continue;
            };
            let owner = match known.owner(FeatureKind::ForgeAccount, &account) {
                Some((owner, _)) => owner,
                None => {
                    let key = derive_author_key(&format!("{login}@{}", forge.host()), &known.taken)
                        .or_else(|| {
                            derive_author_key(
                                &format!("{}@x", account.replace(':', "-")),
                                &known.taken,
                            )
                        })
                        .unwrap_or_else(|| account.replace(':', "-"));
                    summary.stored += self.declare(&store, known, &key, Some(&login), now).await?;
                    key
                }
            };
            if is_path_segment(&login) {
                known.logins.insert(account.clone(), login.clone());
            }
            summary.stored += self
                .link(
                    &store,
                    known,
                    FeatureKind::ForgeAccount,
                    &account,
                    &owner,
                    Some(login),
                    now,
                )
                .await?;
            summary.stored += self
                .link(
                    &store,
                    known,
                    FeatureKind::Email,
                    &author.email,
                    &owner,
                    Some(account.clone()),
                    now,
                )
                .await?;
            store.record_forge_lookup(&record("email", &author.email, true)).await?;
        }

        // 3. Keys of every account of this forge the registry knows.
        let mut accounts: BTreeMap<String, (String, Option<String>)> = BTreeMap::new();
        for feature in known.registry.features() {
            if feature.kind == FeatureKind::ForgeAccount.as_str()
                && forge.account_id(&feature.value).is_some()
            {
                accounts.insert(
                    feature.value.clone(),
                    (
                        feature.author.clone(),
                        feature.display.clone().filter(|d| is_path_segment(d)),
                    ),
                );
            }
        }
        for ((kind, value), author) in &known.added {
            if *kind == FeatureKind::ForgeAccount && forge.account_id(value).is_some() {
                accounts.entry(value.clone()).or_insert_with(|| (author.clone(), None));
            }
        }
        for (account, (author, login)) in accounts {
            if session.stopped.is_some() {
                break;
            }
            if !due("keys", &account, DAILY) {
                continue;
            }
            let login = login.or_else(|| known.logins.get(&account).cloned());
            let Some(keys) = self.keys_of(session, &account, login, now).await else {
                continue;
            };
            let Some(keys) = keys else {
                store.record_forge_lookup(&record("keys", &account, false)).await?;
                continue;
            };
            for (kind, value) in keys {
                summary.stored += self
                    .link(
                        &store,
                        known,
                        kind,
                        &value,
                        &author,
                        Some(account.clone()),
                        now,
                    )
                    .await?;
            }
            store.record_forge_lookup(&record("keys", &account, true)).await?;
        }
        Ok(())
    }

    /// The account of an unknown email (step 2): `None` when the run
    /// stopped or the email cannot be asked about here.
    async fn account_of_email(
        &self,
        session: &mut Session<'_>,
        author: &UnresolvedAuthor,
        now: u64,
    ) -> Option<Reply<Account>> {
        match session.forge {
            ForgeKind::GitHub => {
                let mut path = author.repo.split('/').skip(1);
                let (Some(owner), Some(name), None) = (path.next(), path.next(), path.next())
                else {
                    return None;
                };
                if !is_path_segment(owner)
                    || !is_path_segment(name)
                    || !ah_badge_attribution::is_object_id(&author.commit_id)
                {
                    return None;
                }
                let reply = session
                    .get::<GithubCommit>(
                        &format!("/repos/{owner}/{name}/commits/{}", author.commit_id),
                        true,
                        now,
                    )
                    .await?;
                Some(match reply {
                    Reply::Found(GithubCommit {
                        author: Some(account),
                    }) if is_path_segment(&account.login) => Reply::Found(account),
                    _ => Reply::NotFound,
                })
            }
            ForgeKind::GitLab => {
                let reply = session
                    .get::<Vec<Account>>(
                        &format!("/users?search={}", percent_encode(&author.email)),
                        true,
                        now,
                    )
                    .await?;
                Some(match reply {
                    Reply::Found(mut users)
                        if users.len() == 1 && is_path_segment(&users[0].login) =>
                    {
                        Reply::Found(users.remove(0))
                    }
                    _ => Reply::NotFound,
                })
            }
        }
    }

    /// The public signing keys of `account` (step 3): `None` when the run
    /// stopped, `Some(None)` when the forge has no such account.
    async fn keys_of(
        &self,
        session: &mut Session<'_>,
        account: &str,
        login: Option<String>,
        now: u64,
    ) -> Option<Option<Vec<(FeatureKind, String)>>> {
        let forge = session.forge;
        let id = forge.account_id(account)?;
        let mut keys: Vec<(FeatureKind, String)> = Vec::new();
        let push = |keys: &mut Vec<(FeatureKind, String)>, kind, value: String| {
            if !keys.iter().any(|(k, v)| *k == kind && *v == value) {
                keys.push((kind, value));
            }
        };
        match forge {
            ForgeKind::GitHub => {
                let login = match login {
                    Some(login) => login,
                    // <https://docs.github.com/en/rest/users/users#get-a-user-using-their-id>
                    None => match session.get::<Account>(&format!("/user/{id}"), false, now).await?
                    {
                        Reply::Found(user) if is_path_segment(&user.login) => user.login,
                        _ => return Some(None),
                    },
                };
                let gpg = match session
                    .get::<Vec<GithubGpgKey>>(
                        &format!("/users/{login}/gpg_keys?{PER_PAGE}"),
                        false,
                        now,
                    )
                    .await?
                {
                    Reply::Found(gpg) => gpg,
                    Reply::NotFound => return Some(None),
                };
                let ssh = match session
                    .get::<Vec<SshKey>>(
                        &format!("/users/{login}/ssh_signing_keys?{PER_PAGE}"),
                        false,
                        now,
                    )
                    .await?
                {
                    Reply::Found(ssh) => ssh,
                    Reply::NotFound => Vec::new(),
                };
                for id in github_signing_key_ids(&gpg) {
                    push(&mut keys, FeatureKind::OpenpgpKey, id);
                }
                for key in ssh {
                    if let Some(print) = ssh_fingerprint_of_public_key(&key.key) {
                        push(&mut keys, FeatureKind::SshKey, print);
                    }
                }
            }
            ForgeKind::GitLab => {
                let gpg = match session
                    .get::<Vec<GitlabGpgKey>>(
                        &format!("/users/{id}/gpg_keys?{PER_PAGE}"),
                        false,
                        now,
                    )
                    .await?
                {
                    Reply::Found(gpg) => gpg,
                    Reply::NotFound => return Some(None),
                };
                let ssh = match session
                    .get::<Vec<SshKey>>(&format!("/users/{id}/keys?{PER_PAGE}"), false, now)
                    .await?
                {
                    Reply::Found(ssh) => ssh,
                    Reply::NotFound => Vec::new(),
                };
                for key in gpg {
                    for print in openpgp_public_key_fingerprints(&key.key) {
                        push(&mut keys, FeatureKind::OpenpgpKey, print);
                    }
                }
                for key in ssh {
                    // <https://docs.gitlab.com/api/user_keys/>: `auth` keys
                    // cannot sign; a GitLab older than `usage_type` lists
                    // every key as usable for both.
                    if key.usage_type.as_deref() == Some("auth") {
                        continue;
                    }
                    if let Some(print) = ssh_fingerprint_of_public_key(&key.key) {
                        push(&mut keys, FeatureKind::SshKey, print);
                    }
                }
            }
        }
        keys.sort();
        Some(Some(keys))
    }

    /// Declare the author `key` (source `forge`) when no source has; answers
    /// 1 when it was added.
    async fn declare(
        &self,
        store: &VcsAuthorStore<'_>,
        known: &mut Known<'_>,
        key: &str,
        login: Option<&str>,
        now: u64,
    ) -> anyhow::Result<u32> {
        if known.registry.author(key).is_some() {
            return Ok(0);
        }
        known.taken.insert(key.to_string());
        let added = store
            .declare_forge_author(&VcsAuthorRecord {
                author_key: key.to_string(),
                display_name: login.filter(|login| is_path_segment(login)).map(str::to_string),
                source: Source::Forge.as_str().to_string(),
                created_at: i64::try_from(now).unwrap_or(i64::MAX),
            })
            .await?;
        Ok(u32::from(added))
    }

    /// Link `(kind, value)` to `author` (source `forge`) unless a higher
    /// source assigned it; answers 1 when the row was written.
    #[allow(clippy::too_many_arguments)]
    async fn link(
        &self,
        store: &VcsAuthorStore<'_>,
        known: &mut Known<'_>,
        kind: FeatureKind,
        value: &str,
        author: &str,
        display: Option<String>,
        now: u64,
    ) -> anyhow::Result<u32> {
        match known.owner(kind, value) {
            // A higher source decides, and the import says nothing; or the
            // feature is already this author's.
            Some((_, true)) => return Ok(0),
            Some((owner, false)) if owner == author => return Ok(0),
            // New, or an earlier import's row that now names another author.
            _ => {}
        }
        let written = store
            .link_forge(&VcsAuthorFeatureRecord {
                kind: kind.as_str().to_string(),
                value: value.to_string(),
                author_key: author.to_string(),
                source: Source::Forge.as_str().to_string(),
                observed_at: i64::try_from(now).unwrap_or(i64::MAX),
                display,
            })
            .await?;
        if written {
            known.added.insert((kind, value.to_string()), author.to_string());
        }
        Ok(u32::from(written))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_key_ids_are_the_signing_keys_and_subkeys() {
        let keys: Vec<GithubGpgKey> = serde_json::from_str(
            r#"[{"key_id": "3262EFF25BA0D270", "can_sign": true, "revoked": false,
                 "subkeys": [{"key_id": "4A595D4C72EE49C7", "can_sign": false},
                             {"key_id": "0123456789abcdef", "can_sign": true}]},
                {"key_id": "1111111111111111", "can_sign": true, "revoked": true,
                 "subkeys": [{"key_id": "2222222222222222", "can_sign": true}]}]"#,
        )
        .expect("parse");
        assert_eq!(
            github_signing_key_ids(&keys),
            vec![
                "0123456789ABCDEF".to_string(),
                "3262EFF25BA0D270".to_string()
            ]
        );
    }

    #[test]
    fn accounts_and_hosts_are_the_registrys() {
        assert_eq!(ForgeKind::GitHub.account(7), "github:7");
        assert_eq!(ForgeKind::GitLab.account_id("gitlab:42"), Some(42));
        assert_eq!(
            ForgeKind::GitLab.account_id("gitlab:git.example.org:42"),
            None
        );
        assert_eq!(ForgeKind::GitHub.account_id("gitlab:42"), None);
        assert_eq!(percent_encode("a+b@x.io"), "a%2Bb%40x.io");
        assert!(is_path_segment("octo-cat_1.x"));
        assert!(!is_path_segment("../etc"));
        assert!(!is_path_segment("a/b"));
    }

    #[test]
    fn a_token_reference_is_read_and_never_shown() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("token");
        std::fs::write(&path, "  secret-value\n").expect("write");
        let token = read_token(&TokenReference::File(path.clone())).expect("read");
        assert_eq!(token.0, "secret-value");
        assert!(!format!("{token:?}").contains("secret"));
        std::fs::write(&path, "\n").expect("write");
        let error = read_token(&TokenReference::File(path)).expect_err("empty");
        assert!(error.contains("empty"), "{error}");
        let error = read_token(&TokenReference::Env(
            "AH_NO_SUCH_VARIABLE_FOR_THIS_TEST".into(),
        ))
        .expect_err("unset");
        assert!(
            error.contains("AH_NO_SUCH_VARIABLE_FOR_THIS_TEST"),
            "{error}"
        );
    }
}
