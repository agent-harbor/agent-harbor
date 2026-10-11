// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitHub implementation of [`ForgeWriteClient`].
//!
//! Every call goes through [`RealGitHubApiClient::request_raw`], so forge
//! writes share the adapter's installation-token cache, per-installation
//! concurrency limiter and secondary-rate-limit pause state with the channel
//! adapter: a write never mints a second token for an installation, never
//! exceeds its in-flight budget, and is not sent while the installation is
//! paused (it fails fast with [`ForgeError::Paused`] instead).
//!
//! # Endpoints
//!
//! | Operation                    | GitHub REST                                                      |
//! |------------------------------|------------------------------------------------------------------|
//! | `get_branch`                 | `GET  /repos/{o}/{r}/git/ref/heads/{branch}`                     |
//! | `list_branches_with_prefix`  | `GET  /repos/{o}/{r}/git/matching-refs/heads/{prefix}`           |
//! | `create_branch_if_absent`    | `POST /repos/{o}/{r}/git/refs` (422 "Reference already exists")  |
//! | `delete_branch`              | `DELETE /repos/{o}/{r}/git/refs/heads/{branch}`                  |
//! | `find_pull_requests`         | `GET  /repos/{o}/{r}/pulls?state=all&head={o}:{h}&base={b}`      |
//! | `get_pull_request`           | `GET  /repos/{o}/{r}/pulls/{n}`                                  |
//! | `create_pull_request`        | `POST /repos/{o}/{r}/pulls`                                      |
//! | `pull_request_status`        | `GET  /repos/{o}/{r}/branches/{base}`, `GET /repos/{o}/{r}/rules/branches/{base}`, `GET /repos/{o}/{r}/commits/{sha}/check-runs`, `GET /repos/{o}/{r}/commits/{sha}/status`, `GET /repos/{o}/{r}/pulls/{n}/reviews`, `GET /repos/{o}/{r}/compare/{base}...{head}` |
//! | `merge_pull_request`         | `PUT  /repos/{o}/{r}/pulls/{n}/merge` (`merge_method: merge`, `sha`) |
//!
//! References: <https://docs.github.com/en/rest/git/refs>,
//! <https://docs.github.com/en/rest/pulls/pulls>,
//! <https://docs.github.com/en/rest/checks/runs>,
//! <https://docs.github.com/en/rest/commits/statuses>,
//! <https://docs.github.com/en/rest/pulls/reviews>,
//! <https://docs.github.com/en/rest/repos/rules>,
//! <https://docs.github.com/en/rest/commits/commits#compare-two-commits>.
//!
//! # Required approvals
//!
//! The approvals requirement is read from repository rulesets
//! (`pull_request` rule). Classic branch protection exposes its review
//! requirement only to callers with administration permission, so it is not
//! read; the forge still enforces it at merge time, where a shortfall surfaces
//! as [`MergeOutcome::Blocked`]. Required status checks are read from both
//! classic protection (the branch endpoint's protection summary) and rulesets.
//!
//! # Ambiguity
//!
//! A write is ambiguous when no complete response arrived after the request
//! may have been sent, or when GitHub answered with a 5xx (GitHub can apply a
//! write and still fail the response). Ambiguous writes are resolved by the
//! matching `resolve_*` lookup and never repeated.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use reqwest::Method;
use serde_json::{Value, json};

use super::client::GitHubError;
use super::client::{RawGitHubResponse, RawRequestError, RealGitHubApiClient};
use crate::conversational_channel::OrgInstall;
use crate::forge_write::{
    BranchRef, CheckState, CheckStatus, CreateBranchOutcome, CreatePullRequestOutcome,
    DeleteBranchOutcome, ForgeError, ForgeRepo, ForgeWriteClient, MergeOutcome, NewPullRequest,
    PullRequest, PullRequestState, PullRequestStatus, validate_branch_name, validate_sha,
};

/// Default per-request timeout. A request that exceeds it is treated as having
/// no response (ambiguous for a write).
pub const DEFAULT_FORGE_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Page size requested from list endpoints (GitHub's maximum).
const PER_PAGE: u32 = 100;

/// Upper bound on followed pages, so a misbehaving server cannot loop forever.
const MAX_PAGES: usize = 1000;

/// GitHub [`ForgeWriteClient`] for one installation.
///
/// Construct it from the same [`RealGitHubApiClient`] the server already
/// uses (or one built with the shared token cache, limiter registry and pause
/// state) and the installation record; the client is cheap to clone.
#[derive(Clone)]
pub struct GitHubForgeWriteClient {
    api: RealGitHubApiClient,
    install: OrgInstall,
    request_timeout: Duration,
}

/// Redacting `Debug`: the install record's `extra` carries credentials
/// (`access_token`, `app_pem`) and the adapter's token cache holds minted
/// installation tokens, so neither is printed.
impl std::fmt::Debug for GitHubForgeWriteClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHubForgeWriteClient")
            .field("install_id", &self.install.id)
            .field("org_id", &self.install.org_id)
            .field("request_timeout", &self.request_timeout)
            .finish_non_exhaustive()
    }
}

/// What a write request produced.
enum WriteResponse {
    /// A definite response.
    Response(RawGitHubResponse),
    /// No definite answer: the write may have been applied.
    Ambiguous(String),
}

impl GitHubForgeWriteClient {
    /// Build a client for `install` over `api`.
    pub fn new(api: RealGitHubApiClient, install: OrgInstall) -> Self {
        Self {
            api,
            install,
            request_timeout: DEFAULT_FORGE_REQUEST_TIMEOUT,
        }
    }

    /// Override the per-request timeout.
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// The underlying adapter client (its token cache, limiter and pause state
    /// are the shared ones).
    pub fn api(&self) -> &RealGitHubApiClient {
        &self.api
    }

    fn paused(&self) -> Option<ForgeError> {
        self.api
            .paused_until_for(&self.install, Utc::now().timestamp())
            .map(|until_unix| ForgeError::Paused { until_unix })
    }

    /// Map a rate-limited response to [`ForgeError::Paused`]; `request_raw`
    /// has already recorded the pause in the shared state.
    fn rate_limited(&self, resp: &RawGitHubResponse) -> Option<ForgeError> {
        if resp.status == 403 || resp.status == 429 {
            self.paused()
        } else {
            None
        }
    }

    fn not_sent_error(err: GitHubError, unknown: impl FnOnce(String) -> ForgeError) -> ForgeError {
        match err {
            GitHubError::Invalid(message) => ForgeError::Invalid(message),
            GitHubError::Api { status, message } if status < 500 => {
                ForgeError::Rejected { status, message }
            }
            other => unknown(other.to_string()),
        }
    }

    /// Issue a read. `Ok(None)` for 404 when `absent_on_404`; any other non-2xx
    /// is rejected (4xx) or unknown (5xx); transport failures are unknown.
    async fn read(
        &self,
        path: &str,
        absent_on_404: bool,
    ) -> Result<Option<RawGitHubResponse>, ForgeError> {
        if let Some(paused) = self.paused() {
            return Err(paused);
        }
        let resp = self
            .api
            .request_raw(&self.install, Method::GET, path, None, self.request_timeout)
            .await
            .map_err(|err| match err {
                RawRequestError::NotSent(e) => {
                    Self::not_sent_error(e, |reason| ForgeError::ObservationUnknown { reason })
                }
                RawRequestError::NoResponse(reason) => ForgeError::ObservationUnknown {
                    reason: format!("GET {path}: {reason}"),
                },
            })?;
        if (200..300).contains(&resp.status) {
            return Ok(Some(resp));
        }
        if resp.status == 404 && absent_on_404 {
            return Ok(None);
        }
        if let Some(paused) = self.rate_limited(&resp) {
            return Err(paused);
        }
        if resp.status >= 500 {
            return Err(ForgeError::ObservationUnknown {
                reason: format!("GET {path}: {}: {}", resp.status, resp.message()),
            });
        }
        Err(ForgeError::Rejected {
            status: resp.status,
            message: resp.message(),
        })
    }

    /// Read every page of a list endpoint. `items` extracts the page's items.
    async fn read_all_pages(
        &self,
        first_path: &str,
        items: impl Fn(&Value) -> Option<Vec<Value>>,
    ) -> Result<Vec<Value>, ForgeError> {
        let mut out = Vec::new();
        let mut next = Some(first_path.to_string());
        let mut pages = 0usize;
        while let Some(path) = next.take() {
            pages += 1;
            if pages > MAX_PAGES {
                return Err(ForgeError::ObservationUnknown {
                    reason: format!("{first_path}: more than {MAX_PAGES} pages"),
                });
            }
            let resp = self.read(&path, false).await?.expect("404 is an error here");
            let page = items(&resp.body).ok_or_else(|| ForgeError::ObservationUnknown {
                reason: format!("GET {path}: unexpected response shape"),
            })?;
            out.extend(page);
            next = resp.next_link;
        }
        Ok(out)
    }

    /// Issue a write.
    async fn write(
        &self,
        operation: &'static str,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<WriteResponse, ForgeError> {
        if let Some(paused) = self.paused() {
            return Err(paused);
        }
        match self
            .api
            .request_raw(&self.install, method, path, body, self.request_timeout)
            .await
        {
            Err(RawRequestError::NotSent(e)) => Err(Self::not_sent_error(e, |reason| {
                ForgeError::NotApplied { operation, reason }
            })),
            Err(RawRequestError::NoResponse(reason)) => Ok(WriteResponse::Ambiguous(reason)),
            Ok(resp) if resp.status >= 500 => Ok(WriteResponse::Ambiguous(format!(
                "{}: {}",
                resp.status,
                resp.message()
            ))),
            Ok(resp) => {
                if let Some(paused) = self.rate_limited(&resp) {
                    return Err(paused);
                }
                Ok(WriteResponse::Response(resp))
            }
        }
    }

    /// Combine an ambiguous write's failure with its resolution.
    fn after_ambiguity<T>(
        operation: &'static str,
        write_failure: String,
        resolved: Result<T, ForgeError>,
    ) -> Result<T, ForgeError> {
        match resolved {
            Ok(outcome) => {
                tracing::info!(operation, %write_failure, "forge write resolved by lookup");
                Ok(outcome)
            }
            Err(ForgeError::NotApplied { .. }) => Err(ForgeError::NotApplied {
                operation,
                reason: write_failure,
            }),
            Err(ForgeError::OutcomeUnknown { reason, .. }) => Err(ForgeError::OutcomeUnknown {
                operation,
                reason: format!("{write_failure}; lookup failed: {reason}"),
            }),
            Err(other) => Err(ForgeError::OutcomeUnknown {
                operation,
                reason: format!("{write_failure}; lookup failed: {other}"),
            }),
        }
    }

    /// Turn a failed lookup inside a `resolve_*` into the unknown outcome.
    fn lookup_failed(operation: &'static str, err: ForgeError) -> ForgeError {
        ForgeError::OutcomeUnknown {
            operation,
            reason: err.to_string(),
        }
    }

    async fn compare_behind_by(
        &self,
        repo: &ForgeRepo,
        base_branch: &str,
        head_sha: &str,
    ) -> Result<u32, ForgeError> {
        let path = format!(
            "{}/compare/{}...{}",
            repo_path(repo),
            enc_branch(base_branch),
            head_sha
        );
        let resp = self.read(&path, false).await?.expect("404 is an error here");
        resp.body
            .get("behind_by")
            .and_then(Value::as_u64)
            .map(|n| n as u32)
            .ok_or_else(|| ForgeError::ObservationUnknown {
                reason: format!("GET {path}: missing behind_by"),
            })
    }

    /// Required status-check contexts and approving-review count for `base`.
    async fn branch_requirements(
        &self,
        repo: &ForgeRepo,
        base: &str,
    ) -> Result<(Vec<String>, u32), ForgeError> {
        let mut contexts = Vec::new();
        let branch_path = format!("{}/branches/{}", repo_path(repo), enc_branch(base));
        if let Some(resp) = self.read(&branch_path, true).await? {
            if let Some(rsc) = resp.body.pointer("/protection/required_status_checks") {
                for c in rsc.get("contexts").and_then(Value::as_array).into_iter().flatten() {
                    if let Some(c) = c.as_str() {
                        contexts.push(c.to_string());
                    }
                }
                for c in rsc.get("checks").and_then(Value::as_array).into_iter().flatten() {
                    if let Some(c) = c.get("context").and_then(Value::as_str) {
                        contexts.push(c.to_string());
                    }
                }
            }
        }
        let mut required_approvals = 0u32;
        let rules_path = format!(
            "{}/rules/branches/{}?per_page={PER_PAGE}",
            repo_path(repo),
            enc_branch(base)
        );
        // 404: no rulesets endpoint (older GHES) or no rules — no requirement.
        if let Some(resp) = self.read(&rules_path, true).await? {
            for rule in resp.body.as_array().into_iter().flatten() {
                match rule.get("type").and_then(Value::as_str) {
                    Some("required_status_checks") => {
                        for c in rule
                            .pointer("/parameters/required_status_checks")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                        {
                            if let Some(c) = c.get("context").and_then(Value::as_str) {
                                contexts.push(c.to_string());
                            }
                        }
                    }
                    Some("pull_request") => {
                        let n = rule
                            .pointer("/parameters/required_approving_review_count")
                            .and_then(Value::as_u64)
                            .unwrap_or(0) as u32;
                        required_approvals = required_approvals.max(n);
                    }
                    _ => {}
                }
            }
        }
        contexts.sort();
        contexts.dedup();
        Ok((contexts, required_approvals))
    }

    /// Checks reported on `sha`, by name (check runs and status contexts).
    async fn reported_checks(
        &self,
        repo: &ForgeRepo,
        sha: &str,
    ) -> Result<BTreeMap<String, CheckState>, ForgeError> {
        let mut out: BTreeMap<String, CheckState> = BTreeMap::new();
        let runs_path = format!(
            "{}/commits/{sha}/check-runs?per_page={PER_PAGE}",
            repo_path(repo)
        );
        let runs = self
            .read_all_pages(&runs_path, |v| {
                v.get("check_runs").and_then(Value::as_array).cloned()
            })
            .await?;
        // A re-run produces a new check run with the same name; the one with
        // the highest id is the current one.
        let mut latest: HashMap<String, (u64, CheckState)> = HashMap::new();
        for run in runs {
            let Some(name) = run.get("name").and_then(Value::as_str) else {
                continue;
            };
            let id = run.get("id").and_then(Value::as_u64).unwrap_or(0);
            let state = check_run_state(&run);
            match latest.get(name) {
                Some((prev, _)) if *prev > id => {}
                _ => {
                    latest.insert(name.to_string(), (id, state));
                }
            }
        }
        for (name, (_, state)) in latest {
            merge_check(&mut out, name, state);
        }
        // The combined status already reduces to the latest status per context.
        let status_path = format!(
            "{}/commits/{sha}/status?per_page={PER_PAGE}",
            repo_path(repo)
        );
        let resp = self.read(&status_path, false).await?.expect("404 is an error here");
        for status in resp.body.get("statuses").and_then(Value::as_array).into_iter().flatten() {
            let Some(name) = status.get("context").and_then(Value::as_str) else {
                continue;
            };
            let state = match status.get("state").and_then(Value::as_str) {
                Some("success") => CheckState::Success,
                Some("pending") => CheckState::Pending,
                _ => CheckState::Failure,
            };
            merge_check(&mut out, name.to_string(), state);
        }
        Ok(out)
    }

    /// `(approvals, changes_requested)` from the latest decisive review of each
    /// reviewer.
    async fn review_summary(
        &self,
        repo: &ForgeRepo,
        number: u64,
    ) -> Result<(u32, bool), ForgeError> {
        let path = format!(
            "{}/pulls/{number}/reviews?per_page={PER_PAGE}",
            repo_path(repo)
        );
        let reviews = self.read_all_pages(&path, |v| v.as_array().cloned()).await?;
        // Reviews come back in chronological order; COMMENTED and PENDING
        // reviews do not change a reviewer's decision, DISMISSED clears it.
        let mut by_user: HashMap<String, &'static str> = HashMap::new();
        for review in &reviews {
            let Some(login) = review.pointer("/user/login").and_then(Value::as_str) else {
                continue;
            };
            match review.get("state").and_then(Value::as_str) {
                Some("APPROVED") => {
                    by_user.insert(login.to_string(), "APPROVED");
                }
                Some("CHANGES_REQUESTED") => {
                    by_user.insert(login.to_string(), "CHANGES_REQUESTED");
                }
                Some("DISMISSED") => {
                    by_user.remove(login);
                }
                _ => {}
            }
        }
        let approvals = by_user.values().filter(|s| **s == "APPROVED").count() as u32;
        let changes_requested = by_user.values().any(|s| *s == "CHANGES_REQUESTED");
        Ok((approvals, changes_requested))
    }
}

#[async_trait]
impl ForgeWriteClient for GitHubForgeWriteClient {
    async fn get_branch(
        &self,
        repo: &ForgeRepo,
        branch: &str,
    ) -> Result<Option<BranchRef>, ForgeError> {
        validate_branch_name(branch)?;
        let path = format!("{}/git/ref/heads/{}", repo_path(repo), enc_branch(branch));
        let Some(resp) = self.read(&path, true).await? else {
            return Ok(None);
        };
        let sha = resp.body.pointer("/object/sha").and_then(Value::as_str).ok_or_else(|| {
            ForgeError::ObservationUnknown {
                reason: format!("GET {path}: missing object.sha"),
            }
        })?;
        Ok(Some(BranchRef {
            name: branch.to_string(),
            sha: sha.to_string(),
        }))
    }

    async fn list_branches_with_prefix(
        &self,
        repo: &ForgeRepo,
        prefix: &str,
    ) -> Result<Vec<BranchRef>, ForgeError> {
        if !prefix.is_empty() && prefix.chars().any(|c| c.is_control() || c == ' ') {
            return Err(ForgeError::Invalid(format!(
                "invalid branch prefix {prefix:?}"
            )));
        }
        let path = format!(
            "{}/git/matching-refs/heads/{}?per_page={PER_PAGE}",
            repo_path(repo),
            enc_branch(prefix)
        );
        let refs = self.read_all_pages(&path, |v| v.as_array().cloned()).await?;
        let full_prefix = format!("refs/heads/{prefix}");
        let mut out: Vec<BranchRef> = refs
            .iter()
            .filter_map(|r| {
                let name = r.get("ref").and_then(Value::as_str)?;
                if !name.starts_with(&full_prefix) {
                    return None;
                }
                let sha = r.pointer("/object/sha").and_then(Value::as_str)?;
                Some(BranchRef {
                    name: name.trim_start_matches("refs/heads/").to_string(),
                    sha: sha.to_string(),
                })
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    async fn create_branch_if_absent(
        &self,
        repo: &ForgeRepo,
        branch: &str,
        sha: &str,
    ) -> Result<CreateBranchOutcome, ForgeError> {
        const OP: &str = "create_branch";
        validate_branch_name(branch)?;
        validate_sha(sha)?;
        let body = json!({ "ref": format!("refs/heads/{branch}"), "sha": sha });
        let path = format!("{}/git/refs", repo_path(repo));
        match self.write(OP, Method::POST, &path, Some(&body)).await? {
            WriteResponse::Ambiguous(reason) => Self::after_ambiguity(
                OP,
                reason,
                self.resolve_create_branch(repo, branch, sha).await,
            ),
            WriteResponse::Response(resp) if resp.status == 201 || resp.status == 200 => {
                Ok(CreateBranchOutcome::Created {
                    sha: sha.to_string(),
                })
            }
            WriteResponse::Response(resp)
                if resp.status == 422 && resp.message().contains("Reference already exists") =>
            {
                match self.get_branch(repo, branch).await? {
                    Some(existing) => Ok(CreateBranchOutcome::AlreadyExists { sha: existing.sha }),
                    // Existed a moment ago and was deleted since: nothing of
                    // ours was written, so the caller may simply retry.
                    None => Err(ForgeError::NotApplied {
                        operation: OP,
                        reason: "branch existed, then was deleted before its tip was read"
                            .to_string(),
                    }),
                }
            }
            WriteResponse::Response(resp) => Err(ForgeError::Rejected {
                status: resp.status,
                message: resp.message(),
            }),
        }
    }

    async fn resolve_create_branch(
        &self,
        repo: &ForgeRepo,
        branch: &str,
        sha: &str,
    ) -> Result<CreateBranchOutcome, ForgeError> {
        const OP: &str = "create_branch";
        match self.get_branch(repo, branch).await {
            Ok(Some(found)) if found.sha == sha => {
                Ok(CreateBranchOutcome::Created { sha: found.sha })
            }
            Ok(Some(found)) => Ok(CreateBranchOutcome::AlreadyExists { sha: found.sha }),
            Ok(None) => Err(ForgeError::NotApplied {
                operation: OP,
                reason: "branch is absent".to_string(),
            }),
            Err(err) => Err(Self::lookup_failed(OP, err)),
        }
    }

    async fn delete_branch(
        &self,
        repo: &ForgeRepo,
        branch: &str,
    ) -> Result<DeleteBranchOutcome, ForgeError> {
        const OP: &str = "delete_branch";
        validate_branch_name(branch)?;
        let path = format!("{}/git/refs/heads/{}", repo_path(repo), enc_branch(branch));
        match self.write(OP, Method::DELETE, &path, None).await? {
            WriteResponse::Ambiguous(reason) => {
                Self::after_ambiguity(OP, reason, self.resolve_delete_branch(repo, branch).await)
            }
            WriteResponse::Response(resp) if (200..300).contains(&resp.status) => {
                Ok(DeleteBranchOutcome::Deleted)
            }
            WriteResponse::Response(resp)
                if resp.status == 422 && resp.message().contains("Reference does not exist") =>
            {
                Ok(DeleteBranchOutcome::AlreadyAbsent)
            }
            WriteResponse::Response(resp) => Err(ForgeError::Rejected {
                status: resp.status,
                message: resp.message(),
            }),
        }
    }

    async fn resolve_delete_branch(
        &self,
        repo: &ForgeRepo,
        branch: &str,
    ) -> Result<DeleteBranchOutcome, ForgeError> {
        const OP: &str = "delete_branch";
        match self.get_branch(repo, branch).await {
            Ok(None) => Ok(DeleteBranchOutcome::Deleted),
            Ok(Some(_)) => Err(ForgeError::NotApplied {
                operation: OP,
                reason: "branch still exists".to_string(),
            }),
            Err(err) => Err(Self::lookup_failed(OP, err)),
        }
    }

    async fn find_pull_requests(
        &self,
        repo: &ForgeRepo,
        head_branch: &str,
        base_branch: &str,
    ) -> Result<Vec<PullRequest>, ForgeError> {
        validate_branch_name(head_branch)?;
        validate_branch_name(base_branch)?;
        let path = format!(
            "{}/pulls?state=all&head={}&base={}&per_page={PER_PAGE}",
            repo_path(repo),
            urlencoding::encode(&format!("{}:{head_branch}", repo.owner)),
            urlencoding::encode(base_branch),
        );
        let items = self.read_all_pages(&path, |v| v.as_array().cloned()).await?;
        let mut out = Vec::new();
        for item in &items {
            let pr = parse_pull_request(item).ok_or_else(|| ForgeError::ObservationUnknown {
                reason: format!("GET {path}: malformed pull request"),
            })?;
            // Defensive: the `head` filter is by owner:branch, so a fork's PR
            // from the same owner and branch name cannot slip in, but a server
            // that ignores the filter must not make us adopt a foreign PR.
            let same_repo = item
                .pointer("/head/repo/full_name")
                .and_then(Value::as_str)
                .is_none_or(|full| full.eq_ignore_ascii_case(&repo.to_string()));
            if pr.head_branch == head_branch && pr.base_branch == base_branch && same_repo {
                out.push(pr);
            }
        }
        out.sort_by_key(|pr| pr.number);
        out.dedup_by_key(|pr| pr.number);
        Ok(out)
    }

    async fn get_pull_request(
        &self,
        repo: &ForgeRepo,
        number: u64,
    ) -> Result<Option<PullRequest>, ForgeError> {
        let path = format!("{}/pulls/{number}", repo_path(repo));
        let Some(resp) = self.read(&path, true).await? else {
            return Ok(None);
        };
        parse_pull_request(&resp.body)
            .map(Some)
            .ok_or_else(|| ForgeError::ObservationUnknown {
                reason: format!("GET {path}: malformed pull request"),
            })
    }

    async fn create_pull_request(
        &self,
        repo: &ForgeRepo,
        request: &NewPullRequest,
    ) -> Result<CreatePullRequestOutcome, ForgeError> {
        const OP: &str = "create_pull_request";
        validate_branch_name(&request.head_branch)?;
        validate_branch_name(&request.base_branch)?;
        let body = json!({
            "title": request.title,
            "head": request.head_branch,
            "base": request.base_branch,
            "body": request.body,
            // Never a placeholder draft (promotion procedure, step 4).
            "draft": false,
        });
        let path = format!("{}/pulls", repo_path(repo));
        match self.write(OP, Method::POST, &path, Some(&body)).await? {
            WriteResponse::Ambiguous(reason) => Self::after_ambiguity(
                OP,
                reason,
                self.resolve_create_pull_request(repo, request).await,
            ),
            WriteResponse::Response(resp) if resp.status == 201 || resp.status == 200 => {
                parse_pull_request(&resp.body)
                    .map(CreatePullRequestOutcome::Created)
                    .ok_or_else(|| ForgeError::OutcomeUnknown {
                        operation: OP,
                        reason: "created, but the response is malformed".to_string(),
                    })
            }
            WriteResponse::Response(resp)
                if resp.status == 422
                    && validation_messages(&resp.body)
                        .iter()
                        .any(|m| m.contains("A pull request already exists")) =>
            {
                let open = self
                    .find_pull_requests(repo, &request.head_branch, &request.base_branch)
                    .await?
                    .into_iter()
                    .rfind(|pr| pr.state == PullRequestState::Open);
                match open {
                    Some(pr) => Ok(CreatePullRequestOutcome::AlreadyOpen(pr)),
                    None => Err(ForgeError::NotApplied {
                        operation: OP,
                        reason: "an open pull request existed, then was closed".to_string(),
                    }),
                }
            }
            WriteResponse::Response(resp) => Err(ForgeError::Rejected {
                status: resp.status,
                message: validation_messages(&resp.body).join("; "),
            }),
        }
    }

    async fn resolve_create_pull_request(
        &self,
        repo: &ForgeRepo,
        request: &NewPullRequest,
    ) -> Result<CreatePullRequestOutcome, ForgeError> {
        const OP: &str = "create_pull_request";
        match self.find_pull_requests(repo, &request.head_branch, &request.base_branch).await {
            Ok(prs) => match prs.into_iter().rfind(|pr| pr.state == PullRequestState::Open) {
                Some(pr) => Ok(CreatePullRequestOutcome::Created(pr)),
                None => Err(ForgeError::NotApplied {
                    operation: OP,
                    reason: "no open pull request for the head and base".to_string(),
                }),
            },
            Err(err) => Err(Self::lookup_failed(OP, err)),
        }
    }

    async fn pull_request_status(
        &self,
        repo: &ForgeRepo,
        number: u64,
    ) -> Result<PullRequestStatus, ForgeError> {
        let pr =
            self.get_pull_request(repo, number).await?.ok_or_else(|| ForgeError::Rejected {
                status: 404,
                message: format!("no pull request #{number} in {repo}"),
            })?;
        let (required, required_approvals) =
            self.branch_requirements(repo, &pr.base_branch).await?;
        let reported = self.reported_checks(repo, &pr.head_sha).await?;
        let mut checks: Vec<CheckStatus> = reported
            .iter()
            .map(|(name, state)| CheckStatus {
                name: name.clone(),
                state: *state,
                required: required.contains(name),
            })
            .collect();
        for name in &required {
            if !reported.contains_key(name) {
                checks.push(CheckStatus {
                    name: name.clone(),
                    state: CheckState::Missing,
                    required: true,
                });
            }
        }
        checks.sort_by(|a, b| a.name.cmp(&b.name));
        let (approvals, changes_requested) = self.review_summary(repo, number).await?;
        let behind_by = if pr.state == PullRequestState::Open {
            Some(self.compare_behind_by(repo, &pr.base_branch, &pr.head_sha).await?)
        } else {
            None
        };
        Ok(PullRequestStatus {
            pull_request: pr,
            checks,
            approvals,
            changes_requested,
            required_approvals,
            behind_by,
        })
    }

    async fn merge_pull_request(
        &self,
        repo: &ForgeRepo,
        number: u64,
        expected_head_sha: &str,
    ) -> Result<MergeOutcome, ForgeError> {
        const OP: &str = "merge";
        validate_sha(expected_head_sha)?;
        let pr =
            self.get_pull_request(repo, number).await?.ok_or_else(|| ForgeError::Rejected {
                status: 404,
                message: format!("no pull request #{number} in {repo}"),
            })?;
        match pr.state {
            PullRequestState::Merged => {
                return Ok(MergeOutcome::AlreadyMerged {
                    merge_commit_sha: pr.merge_commit_sha.unwrap_or_default(),
                });
            }
            PullRequestState::Closed => return Ok(MergeOutcome::Closed),
            PullRequestState::Open => {}
        }
        if pr.head_sha != expected_head_sha {
            return Ok(MergeOutcome::HeadMoved {
                actual_head_sha: pr.head_sha,
            });
        }
        // Up to date: the head must contain the base tip. GitHub only enforces
        // this under strict protection, so the client checks it itself. The
        // merge API pins only the head (`sha`), so a base that advances
        // between this check and the merge is not caught here; only strict
        // protection on the base closes that window.
        let behind_by = self.compare_behind_by(repo, &pr.base_branch, expected_head_sha).await?;
        if behind_by > 0 {
            return Ok(MergeOutcome::NotUpToDate { behind_by });
        }
        let body = json!({ "merge_method": "merge", "sha": expected_head_sha });
        let path = format!("{}/pulls/{number}/merge", repo_path(repo));
        match self.write(OP, Method::PUT, &path, Some(&body)).await? {
            WriteResponse::Ambiguous(reason) => Self::after_ambiguity(
                OP,
                reason,
                self.resolve_merge_pull_request(repo, number, expected_head_sha).await,
            ),
            WriteResponse::Response(resp)
                if resp.status == 200
                    && resp.body.get("merged").and_then(Value::as_bool) == Some(true) =>
            {
                let sha = resp.body.get("sha").and_then(Value::as_str).ok_or_else(|| {
                    ForgeError::OutcomeUnknown {
                        operation: OP,
                        reason: "merged, but the response has no sha".to_string(),
                    }
                })?;
                Ok(MergeOutcome::Merged {
                    merge_commit_sha: sha.to_string(),
                })
            }
            WriteResponse::Response(resp) if resp.status == 409 => {
                // "Head branch was modified": report the new head.
                match self.get_pull_request(repo, number).await? {
                    Some(now) if now.head_sha != expected_head_sha => Ok(MergeOutcome::HeadMoved {
                        actual_head_sha: now.head_sha,
                    }),
                    _ => Ok(MergeOutcome::Blocked {
                        reason: resp.message(),
                    }),
                }
            }
            WriteResponse::Response(resp) if resp.status == 405 || resp.status == 200 => {
                // Not mergeable — unless a concurrent merge just landed it.
                match self.get_pull_request(repo, number).await? {
                    Some(now) if now.state == PullRequestState::Merged => {
                        Ok(MergeOutcome::AlreadyMerged {
                            merge_commit_sha: now.merge_commit_sha.unwrap_or_default(),
                        })
                    }
                    Some(now) if now.state == PullRequestState::Closed => Ok(MergeOutcome::Closed),
                    _ => Ok(MergeOutcome::Blocked {
                        reason: resp.message(),
                    }),
                }
            }
            WriteResponse::Response(resp) => Err(ForgeError::Rejected {
                status: resp.status,
                message: resp.message(),
            }),
        }
    }

    async fn resolve_merge_pull_request(
        &self,
        repo: &ForgeRepo,
        number: u64,
        _expected_head_sha: &str,
    ) -> Result<MergeOutcome, ForgeError> {
        const OP: &str = "merge";
        match self.get_pull_request(repo, number).await {
            Ok(Some(pr)) => match pr.state {
                PullRequestState::Merged => Ok(MergeOutcome::Merged {
                    merge_commit_sha: pr.merge_commit_sha.unwrap_or_default(),
                }),
                PullRequestState::Closed => Ok(MergeOutcome::Closed),
                PullRequestState::Open => Err(ForgeError::NotApplied {
                    operation: OP,
                    reason: "the pull request is still open".to_string(),
                }),
            },
            Ok(None) => Err(Self::lookup_failed(
                OP,
                ForgeError::Rejected {
                    status: 404,
                    message: format!("no pull request #{number} in {repo}"),
                },
            )),
            Err(err) => Err(Self::lookup_failed(OP, err)),
        }
    }
}

/// `/repos/{owner}/{name}` with both segments percent-encoded.
fn repo_path(repo: &ForgeRepo) -> String {
    format!(
        "/repos/{}/{}",
        urlencoding::encode(&repo.owner),
        urlencoding::encode(&repo.name)
    )
}

/// Percent-encode a branch name for a URL path, keeping its `/` separators
/// (GitHub's ref endpoints take the ref as a multi-segment path).
fn enc_branch(branch: &str) -> String {
    branch
        .split('/')
        .map(|seg| urlencoding::encode(seg).into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Parse a GitHub pull-request object (list or single form).
fn parse_pull_request(v: &Value) -> Option<PullRequest> {
    let merged = v.get("merged").and_then(Value::as_bool).unwrap_or(false)
        || v.get("merged_at").is_some_and(|m| !m.is_null());
    let state = match (v.get("state").and_then(Value::as_str)?, merged) {
        (_, true) => PullRequestState::Merged,
        ("open", false) => PullRequestState::Open,
        _ => PullRequestState::Closed,
    };
    Some(PullRequest {
        number: v.get("number").and_then(Value::as_u64)?,
        state,
        head_branch: v.pointer("/head/ref").and_then(Value::as_str)?.to_string(),
        head_sha: v.pointer("/head/sha").and_then(Value::as_str)?.to_string(),
        base_branch: v.pointer("/base/ref").and_then(Value::as_str)?.to_string(),
        // GitHub fills `merge_commit_sha` with a test-merge commit while a PR
        // is open; it is the merge commit only once merged.
        merge_commit_sha: if merged {
            v.get("merge_commit_sha").and_then(Value::as_str).map(str::to_string)
        } else {
            None
        },
        title: v.get("title").and_then(Value::as_str).unwrap_or_default().to_string(),
        body: v.get("body").and_then(Value::as_str).unwrap_or_default().to_string(),
        url: v.get("html_url").and_then(Value::as_str).unwrap_or_default().to_string(),
    })
}

/// A check run's state from its `status` and `conclusion`.
fn check_run_state(run: &Value) -> CheckState {
    if run.get("status").and_then(Value::as_str) != Some("completed") {
        return CheckState::Pending;
    }
    match run.get("conclusion").and_then(Value::as_str) {
        Some("success") | Some("neutral") | Some("skipped") => CheckState::Success,
        _ => CheckState::Failure,
    }
}

/// Insert a check, keeping the worse state when a name is reported twice
/// (as both a check run and a status context).
fn merge_check(out: &mut BTreeMap<String, CheckState>, name: String, state: CheckState) {
    fn rank(s: CheckState) -> u8 {
        match s {
            CheckState::Success => 0,
            CheckState::Missing => 1,
            CheckState::Pending => 2,
            CheckState::Failure => 3,
        }
    }
    out.entry(name)
        .and_modify(|cur| {
            if rank(state) > rank(*cur) {
                *cur = state;
            }
        })
        .or_insert(state);
}

/// The top-level `message` plus each `errors[].message` of a 422 body.
fn validation_messages(body: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(m) = body.get("message").and_then(Value::as_str) {
        out.push(m.to_string());
    }
    for e in body.get("errors").and_then(Value::as_array).into_iter().flatten() {
        if let Some(m) = e.get("message").and_then(Value::as_str) {
            out.push(m.to_string());
        } else if let Some(s) = e.as_str() {
            out.push(s.to_string());
        }
    }
    if out.is_empty() {
        out.push(body.to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::github::client::parse_next_link;

    #[test]
    fn next_link_is_parsed() {
        let h = r#"<https://api.github.com/x?page=2>; rel="next", <https://api.github.com/x?page=5>; rel="last""#;
        assert_eq!(
            parse_next_link(h).as_deref(),
            Some("https://api.github.com/x?page=2")
        );
        assert_eq!(parse_next_link(r#"<https://a/x?page=1>; rel="prev""#), None);
    }

    #[test]
    fn branch_paths_keep_separators_and_encode_segments() {
        assert_eq!(enc_branch("a/b#c"), "a/b%23c");
        assert_eq!(enc_branch("agents-to-dev-"), "agents-to-dev-");
    }

    #[test]
    fn pull_request_state_and_merge_commit() {
        let base = json!({
            "number": 3, "state": "closed", "merged_at": null, "merge_commit_sha": "t",
            "head": {"ref": "h", "sha": "s"}, "base": {"ref": "b"}, "title": "x", "body": null,
        });
        let pr = parse_pull_request(&base).unwrap();
        assert_eq!(pr.state, PullRequestState::Closed);
        assert_eq!(pr.merge_commit_sha, None);
        let mut merged = base.clone();
        merged["merged_at"] = json!("2026-10-11T00:00:00Z");
        let pr = parse_pull_request(&merged).unwrap();
        assert_eq!(pr.state, PullRequestState::Merged);
        assert_eq!(pr.merge_commit_sha.as_deref(), Some("t"));
        let mut open = base;
        open["state"] = json!("open");
        let pr = parse_pull_request(&open).unwrap();
        assert_eq!(pr.state, PullRequestState::Open);
        assert_eq!(
            pr.merge_commit_sha, None,
            "test-merge sha is not a merge commit"
        );
    }

    #[test]
    fn debug_output_redacts_install_credentials() {
        let mut extra = std::collections::HashMap::new();
        extra.insert("access_token".to_string(), json!("ghs_secret_token_value"));
        extra.insert("app_pem".to_string(), json!("-----BEGIN PRIVATE KEY-----"));
        let install = OrgInstall {
            id: "install-1".to_string(),
            channel_type: "github".to_string(),
            bot_handle: "bot".to_string(),
            org_id: "org-1".to_string(),
            extra,
        };
        let client = GitHubForgeWriteClient::new(RealGitHubApiClient::new(), install);
        let printed = format!("{client:?}");
        assert!(printed.contains("install-1"), "{printed}");
        assert!(!printed.contains("ghs_secret_token_value"), "{printed}");
        assert!(!printed.contains("PRIVATE KEY"), "{printed}");
    }

    #[test]
    fn check_states_merge_to_the_worse() {
        let mut m = BTreeMap::new();
        merge_check(&mut m, "ci".into(), CheckState::Success);
        merge_check(&mut m, "ci".into(), CheckState::Failure);
        merge_check(&mut m, "ci".into(), CheckState::Pending);
        assert_eq!(m["ci"], CheckState::Failure);
    }
}
