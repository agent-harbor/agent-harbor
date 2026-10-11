// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A deterministic fake forge that speaks the GitHub REST subset the forge
//! write client uses, serving pull requests, checks and approvals over a real
//! bare Git repository.
//!
//! # Why a fake, and why this one
//!
//! The forge write client's correctness hinges on behaviour a real forge
//! exhibits only rarely and never on demand: a response lost after the write
//! was applied, a lookup failing right after it, two creators racing for one
//! branch name. Tests have to produce each of those deterministically, and
//! they cannot do so against GitHub. A fake is therefore justified, and it is
//! built to mock as little as possible:
//!
//! - **Git is real.** Branches are refs in a bare repository; creating one is
//!   `git update-ref` with a zero old value, so create-if-absent is Git's own
//!   atomic check; a merge is a real two-parent merge commit
//!   (`git merge-tree --write-tree` + `git commit-tree`) moved onto the base
//!   with a compare-and-swap. Tests push to and fetch from the same bare
//!   repository, so every SHA the client reports can be checked with Git.
//! - **The wire protocol is real.** The fake is an HTTP server answering the
//!   GitHub REST endpoints and status codes the GitHub client calls
//!   (including 422 "Reference already exists", 409 "Head branch was
//!   modified", 405 "not mergeable", `Link` pagination and rate-limit
//!   headers), so the production [`crate::adapters::github::GitHubForgeWriteClient`]
//!   runs unchanged against it — the same contract suite runs against a real
//!   sandbox repository when credentials are provided.
//! - **Only forge-side bookkeeping is simulated:** pull-request records,
//!   commit statuses and check runs, reviews and the branch's required checks
//!   and approvals. These are GitHub database rows with no Git
//!   representation.
//!
//! # Fault injection
//!
//! - [`FakeForge::drop_response_after_apply`] applies the next write of a kind
//!   and closes the connection without answering (an ambiguous outcome).
//! - [`FakeForge::drop_response_after_apply_then_fail_reads`] does the same
//!   and then fails the reads that follow, so the resolving lookup fails.
//! - [`FakeForge::fail_write_before_apply`] answers the next write of a kind
//!   with a 502 without applying it.
//! - [`FakeForge::fail_next_reads`] answers the next `n` reads with a 503.
//! - [`FakeForge::rate_limit_next_request`] answers the next request with a
//!   GitHub secondary-rate-limit 403.
//! - [`FakeForge::hold_create_ref_until`] holds create-branch requests until
//!   `n` of them have arrived, so a race is a real race.
//!
//! # Fidelity limits
//!
//! Only `merge_method: "merge"` is supported. Required status checks are
//! configured per base branch with [`FakeForge::set_required_checks`]
//! (reported through classic branch protection) and
//! [`FakeForge::set_ruleset_required_checks`] /
//! [`FakeForge::set_required_approvals`] (reported through rulesets), and are
//! enforced at merge time like GitHub's protection. Like GitHub, an open pull
//! request is closed when its head branch is deleted and marked merged when
//! its head becomes contained in its base by a push. Authentication is not
//! verified: any bearer token is accepted and names the acting user
//! (installation tokens act as `agent-harbor-fake[bot]`).

mod git;
mod http;

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::Barrier;

use self::git::BareRepo;
use self::http::{Reply, Request, decode};
use super::{CheckState, ForgeRepo};

/// The login installation tokens minted by the fake act as.
pub const FAKE_BOT_LOGIN: &str = "agent-harbor-fake[bot]";

/// Prefix of installation tokens minted by the fake.
const FAKE_TOKEN_PREFIX: &str = "fake-installation-token-";

/// The write kinds the fake counts and can fault.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FakeWrite {
    /// `POST /git/refs`.
    CreateRef,
    /// `DELETE /git/refs/heads/{branch}`.
    DeleteRef,
    /// `POST /pulls`.
    CreatePullRequest,
    /// `PUT /pulls/{n}/merge`.
    Merge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrState {
    Open,
    Closed,
    Merged,
}

#[derive(Debug, Clone)]
struct FakePr {
    number: u64,
    title: String,
    body: String,
    author: String,
    head: String,
    base: String,
    state: PrState,
    /// Current head tip while open; frozen when closed or merged.
    head_sha: String,
    merge_commit_sha: Option<String>,
    merged_at: Option<String>,
}

#[derive(Debug, Clone)]
struct StatusRow {
    id: u64,
    sha: String,
    context: String,
    state: String,
}

#[derive(Debug, Clone)]
struct CheckRunRow {
    id: u64,
    sha: String,
    name: String,
    status: &'static str,
    conclusion: Option<&'static str>,
}

#[derive(Debug, Clone)]
struct ReviewRow {
    id: u64,
    pr: u64,
    login: String,
    state: String,
    commit_id: String,
}

#[derive(Debug, Default)]
struct Data {
    prs: Vec<FakePr>,
    statuses: Vec<StatusRow>,
    check_runs: Vec<CheckRunRow>,
    reviews: Vec<ReviewRow>,
    classic_required: HashMap<String, Vec<String>>,
    ruleset_required: HashMap<String, Vec<String>>,
    required_approvals: HashMap<String, u32>,
    /// Write kind -> reads to fail right after the dropped response.
    drop_after_apply: HashMap<FakeWrite, u32>,
    fail_before_apply: HashSet<FakeWrite>,
    fail_reads: u32,
    rate_limit_next: Option<i64>,
    create_ref_gate: Option<(Arc<Barrier>, usize)>,
    write_requests: HashMap<FakeWrite, usize>,
    applied_writes: HashMap<FakeWrite, usize>,
    token_mints: usize,
    page_size_cap: Option<usize>,
    next_id: u64,
    log: Vec<String>,
}

impl Data {
    fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
}

struct State {
    repo: ForgeRepo,
    git: BareRepo,
    base_url: String,
    /// Serialises request handling, as a forge serialises updates to one
    /// repository; the create-ref gate is passed before taking it.
    serial: tokio::sync::Mutex<()>,
    data: Mutex<Data>,
}

impl State {
    fn data(&self) -> std::sync::MutexGuard<'_, Data> {
        self.data.lock().expect("fake forge state lock")
    }
}

/// A running fake forge. Dropping it stops the server.
pub struct FakeForge {
    state: Arc<State>,
    addr: SocketAddr,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for FakeForge {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl FakeForge {
    /// Serve `owner/name` from the bare repository at `bare_path` on an
    /// ephemeral localhost port.
    pub async fn start(
        owner: &str,
        name: &str,
        bare_path: impl Into<PathBuf>,
    ) -> std::io::Result<Self> {
        let git = BareRepo::new(bare_path);
        let check = git.run(&["rev-parse", "--is-bare-repository"]).await?;
        if !check.success || check.stdout != "true" {
            return Err(std::io::Error::other(format!(
                "{} is not a bare Git repository",
                git.path().display()
            )));
        }
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let addr = listener.local_addr()?;
        let state = Arc::new(State {
            repo: ForgeRepo::new(owner, name),
            git,
            base_url: format!("http://{addr}"),
            serial: tokio::sync::Mutex::new(()),
            data: Mutex::new(Data::default()),
        });
        let server_state = state.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    continue;
                };
                let st = server_state.clone();
                tokio::spawn(async move {
                    let Ok(Some(req)) = http::read_request(&mut stream).await else {
                        return;
                    };
                    let line = format!("{} {}?{}", req.method, req.path, req.query);
                    let reply = handle(&st, req).await;
                    let outcome = match &reply {
                        Reply::Respond { status, .. } => status.to_string(),
                        Reply::Drop => "DROPPED".to_string(),
                    };
                    st.data().log.push(format!("{line} -> {outcome}"));
                    let _ = http::write_reply(&mut stream, reply).await;
                });
            }
        });
        Ok(Self {
            state,
            addr,
            server,
        })
    }

    /// Base URL to point a GitHub client at.
    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// The repository it serves.
    pub fn repo(&self) -> ForgeRepo {
        self.state.repo.clone()
    }

    /// Require these status contexts on `branch`, reported through classic
    /// branch protection.
    pub fn set_required_checks(&self, branch: &str, contexts: &[&str]) {
        self.state.data().classic_required.insert(
            branch.to_string(),
            contexts.iter().map(|s| s.to_string()).collect(),
        );
    }

    /// Require these status contexts on `branch`, reported through a ruleset.
    pub fn set_ruleset_required_checks(&self, branch: &str, contexts: &[&str]) {
        self.state.data().ruleset_required.insert(
            branch.to_string(),
            contexts.iter().map(|s| s.to_string()).collect(),
        );
    }

    /// Require `count` approving reviews on `branch`, reported through a
    /// ruleset.
    pub fn set_required_approvals(&self, branch: &str, count: u32) {
        self.state.data().required_approvals.insert(branch.to_string(), count);
    }

    /// Record a check run on `sha` (as a CI app would).
    pub fn set_check_run(&self, sha: &str, name: &str, state: CheckState) {
        let (status, conclusion) = match state {
            CheckState::Success => ("completed", Some("success")),
            CheckState::Failure => ("completed", Some("failure")),
            CheckState::Pending | CheckState::Missing => ("in_progress", None),
        };
        let mut d = self.state.data();
        let id = d.next_id();
        d.check_runs.push(CheckRunRow {
            id,
            sha: sha.to_string(),
            name: name.to_string(),
            status,
            conclusion,
        });
    }

    /// Apply the next write of `kind`, then close the connection unanswered.
    pub fn drop_response_after_apply(&self, kind: FakeWrite) {
        self.state.data().drop_after_apply.insert(kind, 0);
    }

    /// Like [`Self::drop_response_after_apply`], and then answer the `n` reads
    /// that follow the dropped write with a 503, so the lookup that should
    /// resolve the write fails too. Reads before the write are unaffected.
    pub fn drop_response_after_apply_then_fail_reads(&self, kind: FakeWrite, n: u32) {
        self.state.data().drop_after_apply.insert(kind, n);
    }

    /// Answer the next write of `kind` with a 502 without applying it.
    pub fn fail_write_before_apply(&self, kind: FakeWrite) {
        self.state.data().fail_before_apply.insert(kind);
    }

    /// Answer the next `n` reads (GET requests) with a 503.
    pub fn fail_next_reads(&self, n: u32) {
        self.state.data().fail_reads = n;
    }

    /// Answer the next request with a secondary-rate-limit 403 whose
    /// `X-RateLimit-Reset` is `reset_unix`.
    pub fn rate_limit_next_request(&self, reset_unix: i64) {
        self.state.data().rate_limit_next = Some(reset_unix);
    }

    /// Hold create-branch requests until `n` have arrived, then let them all
    /// proceed (serialised, in arrival order at the lock).
    pub fn hold_create_ref_until(&self, n: usize) {
        self.state.data().create_ref_gate = Some((Arc::new(Barrier::new(n)), n));
    }

    /// Cap every list page at `n` items, to exercise pagination.
    pub fn set_page_size_cap(&self, n: usize) {
        self.state.data().page_size_cap = Some(n.max(1));
    }

    /// Write requests of `kind` received (applied or not).
    pub fn write_requests(&self, kind: FakeWrite) -> usize {
        self.state.data().write_requests.get(&kind).copied().unwrap_or(0)
    }

    /// Writes of `kind` that changed state.
    pub fn applied_writes(&self, kind: FakeWrite) -> usize {
        self.state.data().applied_writes.get(&kind).copied().unwrap_or(0)
    }

    /// Installation tokens minted.
    pub fn token_mints(&self) -> usize {
        self.state.data().token_mints
    }

    /// Every request handled so far, as `METHOD path?query -> status`.
    pub fn request_log(&self) -> Vec<String> {
        self.state.data().log.clone()
    }
}

// ---------------------------------------------------------------------------
// Routing
// ---------------------------------------------------------------------------

enum Route {
    GetRef(String),
    MatchingRefs(String),
    CreateRef,
    DeleteRef(String),
    ListPulls,
    CreatePull,
    GetPull(u64),
    UpdatePull(u64),
    MergePull(u64),
    ListReviews(u64),
    CreateReview(u64),
    GetBranch(String),
    BranchRules(String),
    CheckRuns(String),
    CombinedStatus(String),
    CreateStatus(String),
    Compare(String, String),
}

impl Route {
    fn write_kind(&self) -> Option<FakeWrite> {
        match self {
            Self::CreateRef => Some(FakeWrite::CreateRef),
            Self::DeleteRef(_) => Some(FakeWrite::DeleteRef),
            Self::CreatePull => Some(FakeWrite::CreatePullRequest),
            Self::MergePull(_) => Some(FakeWrite::Merge),
            _ => None,
        }
    }
}

fn parse_route(repo: &ForgeRepo, method: &str, path: &str) -> Option<Route> {
    let rest = path.strip_prefix("/repos/")?;
    let (owner, rest) = rest.split_once('/')?;
    let (name, rest) = match rest.split_once('/') {
        Some((n, r)) => (n, format!("/{r}")),
        None => (rest, String::new()),
    };
    if !decode(owner).eq_ignore_ascii_case(&repo.owner)
        || !decode(name).eq_ignore_ascii_case(&repo.name)
    {
        return None;
    }
    let rest = rest.as_str();
    let tail = |prefix: &str| rest.strip_prefix(prefix).map(decode);
    let pull = |r: &str| -> Option<(u64, String)> {
        let r = r.strip_prefix("/pulls/")?;
        let (n, sub) = match r.split_once('/') {
            Some((n, s)) => (n, format!("/{s}")),
            None => (r, String::new()),
        };
        Some((n.parse().ok()?, sub))
    };
    let commit = |r: &str| -> Option<(String, String)> {
        let r = r.strip_prefix("/commits/")?;
        let (sha, sub) = r.split_once('/')?;
        Some((decode(sha), sub.to_string()))
    };
    match method {
        "GET" => {
            if let Some(b) = tail("/git/ref/heads/") {
                return Some(Route::GetRef(b));
            }
            if rest == "/git/matching-refs/heads" {
                return Some(Route::MatchingRefs(String::new()));
            }
            if let Some(p) = tail("/git/matching-refs/heads/") {
                return Some(Route::MatchingRefs(p));
            }
            if rest == "/pulls" {
                return Some(Route::ListPulls);
            }
            if let Some((n, sub)) = pull(rest) {
                return match sub.as_str() {
                    "" => Some(Route::GetPull(n)),
                    "/reviews" => Some(Route::ListReviews(n)),
                    _ => None,
                };
            }
            if let Some(b) = tail("/rules/branches/") {
                return Some(Route::BranchRules(b));
            }
            if let Some(b) = tail("/branches/") {
                return Some(Route::GetBranch(b));
            }
            if let Some((sha, sub)) = commit(rest) {
                return match sub.as_str() {
                    "check-runs" => Some(Route::CheckRuns(sha)),
                    "status" => Some(Route::CombinedStatus(sha)),
                    _ => None,
                };
            }
            if let Some(spec) = tail("/compare/") {
                let (base, head) = spec.split_once("...")?;
                return Some(Route::Compare(base.to_string(), head.to_string()));
            }
            None
        }
        "POST" => {
            if rest == "/git/refs" {
                return Some(Route::CreateRef);
            }
            if rest == "/pulls" {
                return Some(Route::CreatePull);
            }
            if let Some((n, sub)) = pull(rest) {
                return (sub == "/reviews").then_some(Route::CreateReview(n));
            }
            tail("/statuses/").map(Route::CreateStatus)
        }
        "DELETE" => tail("/git/refs/heads/").map(Route::DeleteRef),
        "PATCH" => pull(rest).and_then(|(n, sub)| sub.is_empty().then_some(Route::UpdatePull(n))),
        "PUT" => pull(rest).and_then(|(n, sub)| (sub == "/merge").then_some(Route::MergePull(n))),
        _ => None,
    }
}

async fn handle(state: &State, req: Request) -> Reply {
    // Installation-token minting (App JWT auth; the JWT is not verified).
    if req.method == "POST"
        && req.path.starts_with("/app/installations/")
        && req.path.ends_with("/access_tokens")
    {
        let jwt_shaped = req.bearer().is_some_and(|t| t.split('.').count() == 3);
        if !jwt_shaped {
            return Reply::message(401, "A JSON web token could not be decoded");
        }
        let mut d = state.data();
        d.token_mints += 1;
        let token = format!("{FAKE_TOKEN_PREFIX}{}", d.token_mints);
        let expires = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
        return Reply::json(201, json!({ "token": token, "expires_at": expires }));
    }
    let Some(token) = req.bearer() else {
        return Reply::message(401, "Requires authentication");
    };
    let login = if token.starts_with(FAKE_TOKEN_PREFIX) {
        FAKE_BOT_LOGIN.to_string()
    } else {
        token
    };
    if let Some(reset) = state.data().rate_limit_next.take() {
        // https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api#exceeding-the-rate-limit
        return Reply::Respond {
            status: 403,
            headers: vec![
                ("x-ratelimit-remaining".to_string(), "0".to_string()),
                ("x-ratelimit-reset".to_string(), reset.to_string()),
            ],
            body: json!({ "message": "API rate limit exceeded" }),
        };
    }
    let Some(route) = parse_route(&state.repo, &req.method, &req.path) else {
        return Reply::message(404, "Not Found");
    };
    let write = route.write_kind();
    if req.method == "GET" {
        let mut d = state.data();
        if d.fail_reads > 0 {
            d.fail_reads -= 1;
            return Reply::message(503, "Service Unavailable (injected)");
        }
    }
    if write == Some(FakeWrite::CreateRef) {
        let barrier = {
            let mut d = state.data();
            match d.create_ref_gate.take() {
                Some((barrier, remaining)) => {
                    if remaining > 1 {
                        d.create_ref_gate = Some((barrier.clone(), remaining - 1));
                    }
                    Some(barrier)
                }
                None => None,
            }
        };
        if let Some(barrier) = barrier {
            barrier.wait().await;
        }
    }
    let _serial = state.serial.lock().await;
    if let Some(kind) = write {
        let mut d = state.data();
        *d.write_requests.entry(kind).or_default() += 1;
        if d.fail_before_apply.remove(&kind) {
            return Reply::message(502, "Bad Gateway (injected, not applied)");
        }
    }
    if let Err(e) = refresh_prs(state).await {
        return Reply::message(500, format!("fake forge git failure: {e}"));
    }
    let reply = match dispatch(state, &req, route, &login).await {
        Ok(reply) => reply,
        Err(e) => Reply::message(500, format!("fake forge git failure: {e}")),
    };
    if let (Some(kind), Reply::Respond { status, .. }) = (write, &reply) {
        if (200..300).contains(status) {
            let mut d = state.data();
            *d.applied_writes.entry(kind).or_default() += 1;
            if let Some(reads_to_fail) = d.drop_after_apply.remove(&kind) {
                d.fail_reads = reads_to_fail;
                return Reply::Drop;
            }
        }
    }
    reply
}

/// Bring open pull requests in line with the repository, as GitHub does: a
/// deleted head closes the pull request, a head contained in its base marks it
/// merged, and otherwise the head SHA follows the branch.
async fn refresh_prs(state: &State) -> std::io::Result<()> {
    let open: Vec<FakePr> =
        state.data().prs.iter().filter(|p| p.state == PrState::Open).cloned().collect();
    for pr in open {
        let head = state.git.branch_tip(&pr.head).await?;
        let base = state.git.branch_tip(&pr.base).await?;
        let merged_into = match (&head, &base) {
            (Some(h), Some(b)) if state.git.is_ancestor(h, b).await? => Some(b.clone()),
            _ => None,
        };
        let mut d = state.data();
        let Some(slot) = d.prs.iter_mut().find(|p| p.number == pr.number) else {
            continue;
        };
        match (head, merged_into) {
            (None, _) => slot.state = PrState::Closed,
            (Some(h), merged_into) => {
                slot.head_sha = h;
                if let Some(b) = merged_into {
                    slot.state = PrState::Merged;
                    slot.merge_commit_sha = Some(b);
                    slot.merged_at = Some(chrono::Utc::now().to_rfc3339());
                }
            }
        }
    }
    Ok(())
}

async fn dispatch(
    state: &State,
    req: &Request,
    route: Route,
    login: &str,
) -> std::io::Result<Reply> {
    let git = &state.git;
    Ok(match route {
        Route::GetRef(branch) => match git.branch_tip(&branch).await? {
            Some(sha) => Reply::json(200, ref_json(state, &branch, &sha)),
            None => Reply::message(404, "Not Found"),
        },
        Route::MatchingRefs(prefix) => {
            let items: Vec<Value> = git
                .branches()
                .await?
                .into_iter()
                .filter(|(name, _)| name.starts_with(&prefix))
                .map(|(name, sha)| ref_json(state, &name, &sha))
                .collect();
            paginate(state, req, items, Value::Array)
        }
        Route::CreateRef => {
            let body = req.json();
            let refname = body.get("ref").and_then(Value::as_str).unwrap_or_default();
            let sha = body.get("sha").and_then(Value::as_str).unwrap_or_default();
            let Some(branch) = refname.strip_prefix("refs/heads/") else {
                return Ok(Reply::message(
                    422,
                    "Reference name must start with 'refs/' and have at least two slashes.",
                ));
            };
            if git.resolve_commit(sha).await?.as_deref() != Some(sha) {
                return Ok(Reply::message(422, "Object does not exist"));
            }
            if git.create_branch(branch, sha).await? {
                Reply::json(201, ref_json(state, branch, sha))
            } else if git.branch_tip(branch).await?.is_some() {
                Reply::message(422, "Reference already exists")
            } else {
                Reply::message(422, "Reference update failed")
            }
        }
        Route::DeleteRef(branch) => {
            if git.branch_tip(&branch).await?.is_none() {
                Reply::message(422, "Reference does not exist")
            } else if git.delete_branch(&branch).await? {
                // Like GitHub, deleting a head closes its open pull requests.
                refresh_prs(state).await?;
                Reply::json(204, Value::Null)
            } else {
                Reply::message(500, "Reference delete failed")
            }
        }
        Route::ListPulls => {
            let q = req.query_params();
            let wanted_state = q.get("state").cloned().unwrap_or_else(|| "open".to_string());
            let head_filter = q.get("head").map(|h| match h.split_once(':') {
                Some((_, b)) => b.to_string(),
                None => h.clone(),
            });
            let base_filter = q.get("base").cloned();
            let mut prs: Vec<FakePr> = state
                .data()
                .prs
                .iter()
                .filter(|p| head_filter.as_ref().is_none_or(|h| &p.head == h))
                .filter(|p| base_filter.as_ref().is_none_or(|b| &p.base == b))
                .filter(|p| match wanted_state.as_str() {
                    "all" => true,
                    "closed" => p.state != PrState::Open,
                    _ => p.state == PrState::Open,
                })
                .cloned()
                .collect();
            // GitHub's default sort: newest first.
            prs.sort_by(|a, b| b.number.cmp(&a.number));
            let mut items = Vec::new();
            for pr in &prs {
                items.push(pr_json(state, pr, false).await?);
            }
            paginate(state, req, items, Value::Array)
        }
        Route::CreatePull => {
            let body = req.json();
            let head = body.get("head").and_then(Value::as_str).unwrap_or_default();
            let head = head.split_once(':').map(|(_, b)| b).unwrap_or(head).to_string();
            let base = body.get("base").and_then(Value::as_str).unwrap_or_default().to_string();
            let title = body.get("title").and_then(Value::as_str).unwrap_or_default().to_string();
            let text = body.get("body").and_then(Value::as_str).unwrap_or_default().to_string();
            let (Some(head_sha), Some(base_sha)) =
                (git.branch_tip(&head).await?, git.branch_tip(&base).await?)
            else {
                return Ok(validation_failed("head or base branch does not exist"));
            };
            let exists = state
                .data()
                .prs
                .iter()
                .any(|p| p.head == head && p.base == base && p.state == PrState::Open);
            if exists {
                return Ok(validation_failed(&format!(
                    "A pull request already exists for {}:{head}.",
                    state.repo.owner
                )));
            }
            let (_, ahead) = git.behind_ahead(&base_sha, &head_sha).await?;
            if ahead == 0 {
                return Ok(validation_failed(&format!(
                    "No commits between {base} and {head}"
                )));
            }
            let pr = {
                let mut d = state.data();
                let number = d.prs.iter().map(|p| p.number).max().unwrap_or(0) + 1;
                let pr = FakePr {
                    number,
                    title,
                    body: text,
                    author: login.to_string(),
                    head,
                    base,
                    state: PrState::Open,
                    head_sha,
                    merge_commit_sha: None,
                    merged_at: None,
                };
                d.prs.push(pr.clone());
                pr
            };
            Reply::json(201, pr_json(state, &pr, true).await?)
        }
        Route::GetPull(n) => match find_pr(state, n) {
            Some(pr) => Reply::json(200, pr_json(state, &pr, true).await?),
            None => Reply::message(404, "Not Found"),
        },
        Route::UpdatePull(n) => {
            let Some(pr) = find_pr(state, n) else {
                return Ok(Reply::message(404, "Not Found"));
            };
            let body = req.json();
            match body.get("state").and_then(Value::as_str) {
                Some("closed") if pr.state == PrState::Open => {
                    set_pr(state, n, |p| p.state = PrState::Closed);
                }
                Some("open") if pr.state == PrState::Closed => {
                    if git.branch_tip(&pr.head).await?.is_none() {
                        return Ok(validation_failed("head branch was deleted"));
                    }
                    set_pr(state, n, |p| p.state = PrState::Open);
                    refresh_prs(state).await?;
                }
                _ => {}
            }
            let pr = find_pr(state, n).expect("pull request exists");
            Reply::json(200, pr_json(state, &pr, true).await?)
        }
        Route::MergePull(n) => merge(state, req, n).await?,
        Route::ListReviews(n) => {
            if find_pr(state, n).is_none() {
                return Ok(Reply::message(404, "Not Found"));
            }
            let items: Vec<Value> =
                state.data().reviews.iter().filter(|r| r.pr == n).map(review_json).collect();
            paginate(state, req, items, Value::Array)
        }
        Route::CreateReview(n) => {
            let Some(pr) = find_pr(state, n) else {
                return Ok(Reply::message(404, "Not Found"));
            };
            let review_state = match req.json().get("event").and_then(Value::as_str) {
                Some("APPROVE") => "APPROVED",
                Some("REQUEST_CHANGES") => "CHANGES_REQUESTED",
                _ => "COMMENTED",
            };
            if review_state != "COMMENTED" && pr.author == login {
                return Ok(validation_failed("Can not approve your own pull request"));
            }
            let row = {
                let mut d = state.data();
                let id = d.next_id();
                let row = ReviewRow {
                    id,
                    pr: n,
                    login: login.to_string(),
                    state: review_state.to_string(),
                    commit_id: pr.head_sha.clone(),
                };
                d.reviews.push(row.clone());
                row
            };
            Reply::json(200, review_json(&row))
        }
        Route::GetBranch(branch) => match git.branch_tip(&branch).await? {
            None => Reply::message(404, "Branch not found"),
            Some(sha) => {
                let contexts =
                    state.data().classic_required.get(&branch).cloned().unwrap_or_default();
                let protected = !contexts.is_empty();
                Reply::json(
                    200,
                    json!({
                        "name": branch,
                        "commit": { "sha": sha },
                        "protected": protected,
                        "protection": {
                            "enabled": protected,
                            "required_status_checks": {
                                "enforcement_level": if protected { "non_admins" } else { "off" },
                                "contexts": contexts,
                                "checks": contexts.iter().map(|c| json!({"context": c, "app_id": null})).collect::<Vec<_>>(),
                            }
                        }
                    }),
                )
            }
        },
        Route::BranchRules(branch) => {
            let d = state.data();
            let mut rules = Vec::new();
            if let Some(ctxs) = d.ruleset_required.get(&branch).filter(|c| !c.is_empty()) {
                rules.push(json!({
                    "type": "required_status_checks",
                    "ruleset_id": 1,
                    "parameters": {
                        "strict_required_status_checks_policy": false,
                        "required_status_checks": ctxs.iter().map(|c| json!({"context": c})).collect::<Vec<_>>(),
                    }
                }));
            }
            if let Some(n) = d.required_approvals.get(&branch).filter(|n| **n > 0) {
                rules.push(json!({
                    "type": "pull_request",
                    "ruleset_id": 2,
                    "parameters": {
                        "required_approving_review_count": n,
                        "dismiss_stale_reviews_on_push": false,
                        "require_code_owner_review": false,
                        "require_last_push_approval": false,
                        "required_review_thread_resolution": false,
                    }
                }));
            }
            drop(d);
            paginate(state, req, rules, Value::Array)
        }
        Route::CheckRuns(rev) => {
            let Some(sha) = git.resolve_branch_or_sha(&rev).await? else {
                return Ok(Reply::message(404, "No commit found for SHA"));
            };
            let items: Vec<Value> = state
                .data()
                .check_runs
                .iter()
                .filter(|r| r.sha == sha)
                .map(|r| {
                    json!({
                        "id": r.id, "name": r.name, "head_sha": r.sha,
                        "status": r.status, "conclusion": r.conclusion,
                    })
                })
                .collect();
            let total = items.len();
            paginate(
                state,
                req,
                items,
                move |page| json!({ "total_count": total, "check_runs": page }),
            )
        }
        Route::CombinedStatus(rev) => {
            let Some(sha) = git.resolve_branch_or_sha(&rev).await? else {
                return Ok(Reply::message(404, "No commit found for SHA"));
            };
            let latest = latest_statuses(&state.data(), &sha);
            let combined = if latest.iter().any(|s| s.state == "failure" || s.state == "error") {
                "failure"
            } else if latest.is_empty() || latest.iter().any(|s| s.state == "pending") {
                "pending"
            } else {
                "success"
            };
            let statuses: Vec<Value> = latest
                .iter()
                .map(|s| json!({ "id": s.id, "context": s.context, "state": s.state }))
                .collect();
            Reply::json(
                200,
                json!({
                    "state": combined, "sha": sha,
                    "total_count": statuses.len(), "statuses": statuses,
                }),
            )
        }
        Route::CreateStatus(sha) => {
            if git.resolve_commit(&sha).await?.is_none() {
                return Ok(validation_failed("No commit found for SHA"));
            }
            let body = req.json();
            let st = body.get("state").and_then(Value::as_str).unwrap_or_default();
            if !matches!(st, "pending" | "success" | "failure" | "error") {
                return Ok(validation_failed("state is not included in the list"));
            }
            let context =
                body.get("context").and_then(Value::as_str).unwrap_or("default").to_string();
            let row = {
                let mut d = state.data();
                let id = d.next_id();
                let row = StatusRow {
                    id,
                    sha: sha.clone(),
                    context,
                    state: st.to_string(),
                };
                d.statuses.push(row.clone());
                row
            };
            Reply::json(
                201,
                json!({ "id": row.id, "state": row.state, "context": row.context }),
            )
        }
        Route::Compare(base, head) => {
            let (Some(b), Some(h)) = (
                git.resolve_branch_or_sha(&base).await?,
                git.resolve_branch_or_sha(&head).await?,
            ) else {
                return Ok(Reply::message(404, "Not Found"));
            };
            let (behind, ahead) = git.behind_ahead(&b, &h).await?;
            let status = match (behind, ahead) {
                (0, 0) => "identical",
                (0, _) => "ahead",
                (_, 0) => "behind",
                _ => "diverged",
            };
            let merge_base = git.merge_base(&b, &h).await?;
            Reply::json(
                200,
                json!({
                    "status": status, "ahead_by": ahead, "behind_by": behind,
                    "total_commits": ahead, "merge_base_commit": { "sha": merge_base },
                }),
            )
        }
    })
}

/// `PUT /pulls/{n}/merge`, enforcing the base branch's required checks and
/// approvals like branch protection does.
async fn merge(state: &State, req: &Request, n: u64) -> std::io::Result<Reply> {
    let Some(pr) = find_pr(state, n) else {
        return Ok(Reply::message(404, "Not Found"));
    };
    if pr.state != PrState::Open {
        return Ok(Reply::message(405, "Pull Request is not mergeable"));
    }
    let body = req.json();
    let method = body.get("merge_method").and_then(Value::as_str).unwrap_or("merge");
    if method != "merge" {
        return Ok(validation_failed(
            "the fake forge supports merge_method \"merge\" only",
        ));
    }
    if let Some(expected) = body.get("sha").and_then(Value::as_str) {
        if expected != pr.head_sha {
            return Ok(Reply::message(
                409,
                "Head branch was modified. Review and try the merge again.",
            ));
        }
    }
    {
        let d = state.data();
        let mut required: Vec<String> =
            d.classic_required.get(&pr.base).cloned().unwrap_or_default();
        required.extend(d.ruleset_required.get(&pr.base).cloned().unwrap_or_default());
        let statuses = latest_statuses(&d, &pr.head_sha);
        for ctx in &required {
            let status_ok = statuses.iter().any(|s| &s.context == ctx && s.state == "success");
            let run_ok = d
                .check_runs
                .iter()
                .filter(|r| r.sha == pr.head_sha && &r.name == ctx)
                .max_by_key(|r| r.id)
                .is_some_and(|r| matches!(r.conclusion, Some("success")));
            if !status_ok && !run_ok {
                return Ok(Reply::message(
                    405,
                    format!("Required status check \"{ctx}\" is expected."),
                ));
            }
        }
        let needed = d.required_approvals.get(&pr.base).copied().unwrap_or(0);
        let mut latest: HashMap<&str, &str> = HashMap::new();
        for r in d.reviews.iter().filter(|r| r.pr == n && r.state != "COMMENTED") {
            latest.insert(&r.login, &r.state);
        }
        let approvals = latest.values().filter(|s| **s == "APPROVED").count() as u32;
        if latest.values().any(|s| *s == "CHANGES_REQUESTED") {
            return Ok(Reply::message(405, "Changes requested by a reviewer."));
        }
        if approvals < needed {
            return Ok(Reply::message(
                405,
                format!(
                    "At least {needed} approving review is required by reviewers with write access."
                ),
            ));
        }
    }
    let Some(base_sha) = state.git.branch_tip(&pr.base).await? else {
        return Ok(Reply::message(405, "Base branch does not exist"));
    };
    let message = format!(
        "Merge pull request #{n} from {}/{}\n\n{}",
        state.repo.owner, pr.head, pr.title
    );
    let Some(merge_sha) = state.git.merge_commit(&base_sha, &pr.head_sha, &message).await? else {
        return Ok(Reply::message(
            405,
            "Pull Request is not mergeable (merge conflict)",
        ));
    };
    if !state.git.move_branch(&pr.base, &merge_sha, &base_sha).await? {
        return Ok(Reply::message(
            405,
            "Base branch was modified. Review and try the merge again.",
        ));
    }
    let now = chrono::Utc::now().to_rfc3339();
    set_pr(state, n, |p| {
        p.state = PrState::Merged;
        p.merge_commit_sha = Some(merge_sha.clone());
        p.merged_at = Some(now.clone());
    });
    Ok(Reply::json(
        200,
        json!({ "sha": merge_sha, "merged": true, "message": "Pull Request successfully merged" }),
    ))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn find_pr(state: &State, n: u64) -> Option<FakePr> {
    state.data().prs.iter().find(|p| p.number == n).cloned()
}

fn set_pr(state: &State, n: u64, f: impl FnOnce(&mut FakePr)) {
    if let Some(p) = state.data().prs.iter_mut().find(|p| p.number == n) {
        f(p);
    }
}

fn latest_statuses(d: &Data, sha: &str) -> Vec<StatusRow> {
    let mut latest: HashMap<&str, &StatusRow> = HashMap::new();
    for s in d.statuses.iter().filter(|s| s.sha == sha) {
        match latest.get(s.context.as_str()) {
            Some(prev) if prev.id > s.id => {}
            _ => {
                latest.insert(&s.context, s);
            }
        }
    }
    let mut out: Vec<StatusRow> = latest.into_values().cloned().collect();
    out.sort_by(|a, b| a.context.cmp(&b.context));
    out
}

fn validation_failed(message: &str) -> Reply {
    Reply::json(
        422,
        json!({
            "message": "Validation Failed",
            "errors": [{ "resource": "PullRequest", "code": "custom", "message": message }],
        }),
    )
}

fn ref_json(state: &State, branch: &str, sha: &str) -> Value {
    json!({
        "ref": format!("refs/heads/{branch}"),
        "url": format!("{}/repos/{}/git/refs/heads/{branch}", state.base_url, state.repo),
        "object": { "sha": sha, "type": "commit" },
    })
}

fn review_json(r: &ReviewRow) -> Value {
    json!({ "id": r.id, "user": { "login": r.login }, "state": r.state, "commit_id": r.commit_id })
}

async fn pr_json(state: &State, pr: &FakePr, single: bool) -> std::io::Result<Value> {
    let base_sha = state.git.branch_tip(&pr.base).await?;
    let full_name = state.repo.to_string();
    let merged = pr.state == PrState::Merged;
    let mut v = json!({
        "number": pr.number,
        "state": if pr.state == PrState::Open { "open" } else { "closed" },
        "title": pr.title,
        "body": pr.body,
        "draft": false,
        "html_url": format!("{}/{}/pull/{}", state.base_url, full_name, pr.number),
        "user": { "login": pr.author },
        "merged_at": pr.merged_at,
        // GitHub reports a test-merge commit while a PR is open; mimic a
        // non-null value so clients must not mistake it for the merge commit.
        "merge_commit_sha": if merged { pr.merge_commit_sha.clone() } else { Some(pr.head_sha.clone()) },
        "head": {
            "ref": pr.head, "sha": pr.head_sha,
            "label": format!("{}:{}", state.repo.owner, pr.head),
            "repo": { "full_name": full_name },
        },
        "base": {
            "ref": pr.base, "sha": base_sha,
            "label": format!("{}:{}", state.repo.owner, pr.base),
            "repo": { "full_name": full_name },
        },
    });
    if single {
        v["merged"] = json!(merged);
    }
    Ok(v)
}

/// Serve `items` page by page with GitHub's `per_page`/`page` parameters and
/// a `Link: <...>; rel="next"` header
/// (<https://docs.github.com/en/rest/using-the-rest-api/using-pagination-in-the-rest-api>).
fn paginate(
    state: &State,
    req: &Request,
    items: Vec<Value>,
    wrap: impl FnOnce(Vec<Value>) -> Value,
) -> Reply {
    let q = req.query_params();
    let cap = state.data().page_size_cap.unwrap_or(100);
    let per_page = q
        .get("per_page")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(30)
        .clamp(1, 100)
        .min(cap);
    let page = q.get("page").and_then(|v| v.parse::<usize>().ok()).unwrap_or(1).max(1);
    let start = (page - 1) * per_page;
    let has_next = items.len() > start + per_page;
    let slice: Vec<Value> = items.into_iter().skip(start).take(per_page).collect();
    let mut headers = Vec::new();
    if has_next {
        let mut query: Vec<String> = req
            .query
            .split('&')
            .filter(|kv| !kv.is_empty() && !kv.starts_with("page="))
            .map(str::to_string)
            .collect();
        query.push(format!("page={}", page + 1));
        headers.push((
            "Link".to_string(),
            format!(
                "<{}{}?{}>; rel=\"next\"",
                state.base_url,
                req.path,
                query.join("&")
            ),
        ));
    }
    Reply::Respond {
        status: 200,
        headers,
        body: wrap(slice),
    }
}
