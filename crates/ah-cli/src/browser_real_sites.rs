// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(clippy::disallowed_methods)] // CLI command: prints its summary for the operator.

//! `ah browser real-sites`: the live real-site suite (BRW-AREQ1 in
//! `specs/Browser-Automation/Browser-Command.md`, § The real-site suite).
//!
//! The suite runs a read-only flow (start page, a GET search, N result
//! pages) against each site of an operator-written suite file, through
//! `ah browser run-script` on a persistent profile of its own per site, and
//! classifies each site as `pass`, `challenge` or `block` (or `error` when
//! the flow could not be judged). A result page that is a listing (the
//! site's own selectors, schema.org `Product`/`Offer` markup, or the site's
//! listing-link pattern) is captured (a screenshot and a reduced snapshot)
//! into the operator's private capture directory, and the flow reads whether
//! its price and availability are readable; a `pass` needs one listing with
//! both. It writes a per-site report that holds no page content: HTTP
//! statuses, timings, fixed reason tokens, booleans and counts.
//!
//! [`crate::browser_real_sites_schedule`] installs the suite as a per-user
//! recurring job (`ah browser real-sites schedule`), on request only.
//!
//! Besides the operator's sites, every run checks each installed site pack's
//! `health_check` (SITE-AREQ5; [`crate::browser_site_pack_health`]): the
//! check's URL is judged as a start page is, then the pack's own script runs
//! on it through the SP1 trust gate and domain confinement, and the check is
//! reported `pass`, `challenge`, `block` or `broken` (or `error`). A broken
//! version raises one issue for its publisher, or one repair task for the
//! workspace that wrote it.
//!
//! Guard rails, each enforced here rather than left to the operator:
//!
//! - The suite file comes from the user's configuration only
//!   ([`suite_candidates`]); there is no repository default, and a file
//!   inside a git work tree is refused.
//! - It never runs in CI (`CI` set) or inside an agent session.
//! - Each site's profile gets a `siteModes` block whose default is
//!   `read-only` and whose own entry is the site's configured mode, so the
//!   Electron host refuses any unsafe request the pages send (defence in
//!   depth: the flow itself only ever navigates with GET).
//! - A blocked site is retried at most `retries` times (default 1), a
//!   challenged one never, nor one whose listings were judged
//!   ([`AttemptReport::retryable`]).
//! - Captures go only to a directory outside every git work tree, made
//!   owner-only (`0700` directories, `0600` files); the report counts them.

use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use agent_browser_profiles::{METADATA_FILE_NAME, ProfileMetadata, SITE_MODES_KEY, SitePolicy};
use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use clap::Args;
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;
use wait_timeout::ChildExt;

/// The suite file's name, in each directory of [`suite_candidates`].
pub const SUITE_FILE_NAME: &str = "browser-real-sites.toml";

/// Prefix of the per-site profile names (`real-sites-<id>`).
pub const PROFILE_PREFIX: &str = "real-sites-";

/// Exit status when a site's outcome is `error` (the report is still written).
pub const EXIT_SITE_ERROR: i32 = 3;

/// The flow script; [`flow_script`] appends the call with the site's config.
const FLOW_SCRIPT: &str = include_str!("browser_real_sites_flow.js");

const DEFAULT_RETRIES: u32 = 1;
const MAX_RETRIES: u32 = 3;
const DEFAULT_TIMEOUT_SECS: u64 = 300;
const MIN_TIMEOUT_SECS: u64 = 10;
/// The Electron host runs a script for at most five minutes
/// (`MAX_SCRIPT_TIMEOUT_MS` in `electron-app/src/main/browser-automation/site-modes.ts`);
/// a longer attempt would be refused by the host, not run.
const MAX_TIMEOUT_SECS: u64 = 300;
const DEFAULT_RESULTS: u32 = 3;
const MAX_RESULTS: u32 = 10;
const DEFAULT_MIN_DELAY_MS: u64 = 4_000;
const DEFAULT_MAX_DELAY_MS: u64 = 12_000;
const DEFAULT_RETRY_DELAY_MS: u64 = 60_000;
const MAX_DELAY_MS: u64 = 600_000;
const DEFAULT_SETTLE_MS: u64 = 1_500;
const STEP_TIMEOUT_MS: u64 = 45_000;
/// Time past a site's own timeout before the run-script child is killed.
const CHILD_GRACE: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// The suite file
// ---------------------------------------------------------------------------

/// The class of a site, as BRW-AREQ1 names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SiteClass {
    DealerShop,
    Classifieds,
    ServerAuction,
    /// A hosting provider's console: its pages are behind a sign-in, which
    /// the person does once on the site's profile
    /// (`ah browser real-sites sign-in`); the suite then only reads.
    HostingConsole,
}

/// The mode the site's profile entry gets. `operator-only` is not offered:
/// the suite would load a site agents may not use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FlowMode {
    Agent,
    ReadOnly,
}

impl FlowMode {
    fn as_site_mode(self) -> &'static str {
        match self {
            FlowMode::Agent => "agent",
            FlowMode::ReadOnly => "read-only",
        }
    }
}

/// `[defaults]` of the suite file: values a site may override.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SuiteDefaults {
    pub retries: Option<u32>,
    pub timeout_secs: Option<u64>,
    pub results: Option<u32>,
    pub query: Option<String>,
}

/// `[pacing]` of the suite file.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SuitePacing {
    /// Shortest pause between two page loads (and between sites).
    pub min_delay_ms: Option<u64>,
    /// Longest pause; each pause is uniform in `[min, max]`.
    pub max_delay_ms: Option<u64>,
    /// Pause before a retry of a blocked site; jittered up to +50%.
    pub retry_delay_ms: Option<u64>,
    /// Wait after a page's DOM is ready before it is read.
    pub settle_ms: Option<u64>,
}

/// One `[[sites]]` entry.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SiteEntry {
    /// The operator's label; names the profile and the report file.
    pub id: String,
    pub class: SiteClass,
    pub start_url: String,
    pub mode: FlowMode,
    /// The host the site-mode entry names (default: the start URL's host
    /// without a leading `www.`). Result links must be on it.
    pub site: Option<String>,
    pub query: Option<String>,
    /// A search URL with `{query}` where the URL-encoded query goes. Without
    /// it the start page's first GET search form is used.
    pub search_url: Option<String>,
    pub results: Option<u32>,
    /// A JavaScript regular expression the path and query of a result link
    /// must match.
    pub result_link_pattern: Option<String>,
    /// A CSS selector for result links (default `a[href]`).
    pub result_link_selector: Option<String>,
    /// A CSS selector present only on the site's listing pages. Without it
    /// (or where it matches nothing) a page is a listing when it carries
    /// schema.org `Product`/`Offer` markup, or was reached through a link
    /// that matched `result_link_pattern`.
    pub listing_selector: Option<String>,
    /// A CSS selector for a listing's price (its text, or its `content`
    /// attribute, must hold a digit). Falls back to schema.org.
    pub price_selector: Option<String>,
    /// A CSS selector for a listing's availability. Falls back to schema.org.
    pub availability_selector: Option<String>,
    /// The results page itself holds the listings (a catalog with no page
    /// per listing): it is read and captured as the listing, and no result
    /// link is opened. Needs `listing_selector`.
    pub listings_on_results: Option<bool>,
    /// The site's sign-in page, for `ah browser real-sites sign-in`: the
    /// person signs the site's profile in once through a handoff. Only that
    /// command loads it; the suite never signs in.
    pub sign_in_url: Option<String>,
    pub retries: Option<u32>,
    pub timeout_secs: Option<u64>,
}

/// The suite file as written.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SuiteFile {
    #[serde(default)]
    pub defaults: SuiteDefaults,
    #[serde(default)]
    pub pacing: SuitePacing,
    #[serde(default)]
    pub sites: Vec<SiteEntry>,
}

/// Pacing, resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Pacing {
    pub min_delay_ms: u64,
    pub max_delay_ms: u64,
    pub retry_delay_ms: u64,
    pub settle_ms: u64,
}

impl Pacing {
    fn delay(&self) -> Duration {
        let ms = rand::thread_rng().gen_range(self.min_delay_ms..=self.max_delay_ms);
        Duration::from_millis(ms)
    }

    fn retry_delay(&self) -> Duration {
        let jitter = rand::thread_rng().gen_range(0..=self.retry_delay_ms / 2);
        Duration::from_millis(self.retry_delay_ms + jitter)
    }
}

/// One site, validated and with its defaults applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SitePlan {
    pub id: String,
    pub class: SiteClass,
    pub start_url: Url,
    pub mode: FlowMode,
    /// The normalized site host.
    pub site: String,
    pub query: String,
    pub search_url: Option<String>,
    pub results: u32,
    pub result_link_pattern: Option<String>,
    pub result_link_selector: Option<String>,
    pub listing_selector: Option<String>,
    pub price_selector: Option<String>,
    pub availability_selector: Option<String>,
    pub listings_on_results: bool,
    pub sign_in_url: Option<Url>,
    pub retries: u32,
    pub timeout_secs: u64,
}

impl SitePlan {
    /// The profile the site's flow drives.
    pub fn profile_name(&self) -> String {
        format!("{PROFILE_PREFIX}{}", self.id)
    }
}

/// A validated suite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suite {
    pub pacing: Pacing,
    pub sites: Vec<SitePlan>,
    /// `[defaults] retries`, for the site packs' health checks.
    pub pack_retries: u32,
    /// `[defaults] timeout_secs`, for the site packs' health checks.
    pub pack_timeout_secs: u64,
}

impl Suite {
    /// The suite without a suite file: no sites of the operator's own, the
    /// default pacing, retries and timeout. The installed site packs'
    /// health checks still run.
    pub fn without_file() -> Self {
        SuiteFile {
            defaults: SuiteDefaults::default(),
            pacing: SuitePacing::default(),
            sites: Vec::new(),
        }
        .validate()
        .expect("the defaults are valid")
    }
}

fn host_within(host: &str, site: &str) -> bool {
    host == site || host.strip_suffix(site).is_some_and(|rest| rest.ends_with('.'))
}

fn validate_id(id: &str) -> Result<()> {
    let ok = !id.is_empty()
        && id.len() <= 40
        && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !id.starts_with('-');
    if !ok {
        bail!("site id {id:?} must be 1-40 characters of a-z, 0-9 and '-', not starting with '-'");
    }
    if id.starts_with(crate::browser_site_pack_health::PACK_ID_PREFIX) {
        bail!(
            "site id {id:?} must not start with {:?}: that names the installed site packs' \
             health checks",
            crate::browser_site_pack_health::PACK_ID_PREFIX
        );
    }
    Ok(())
}

fn http_url(raw: &str, what: &str) -> Result<Url> {
    let url = Url::parse(raw).with_context(|| format!("{what} {raw:?} is not a URL"))?;
    if !matches!(url.scheme(), "http" | "https") {
        bail!("{what} {raw:?} must be http or https");
    }
    if url.host_str().is_none() {
        bail!("{what} {raw:?} has no host");
    }
    Ok(url)
}

/// Longest CSS selector a site may configure.
const MAX_SELECTOR_CHARS: usize = 500;

/// A configured CSS selector: trimmed, non-empty and of a sane size. Its
/// syntax is the page's to judge: a selector the page rejects ends the
/// flow with `invalid_selector`.
fn selector(raw: Option<String>, what: &str) -> Result<Option<String>> {
    let Some(raw) = raw else { return Ok(None) };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_SELECTOR_CHARS || trimmed.contains('\n')
    {
        bail!("{what} must be one line of 1-{MAX_SELECTOR_CHARS} characters");
    }
    Ok(Some(trimmed.to_string()))
}

fn url_host(url: &Url) -> Result<String> {
    agent_browser_profiles::site_modes::normalize_site(url.host_str().unwrap_or_default())
        .map(|host| host.as_str().to_string())
        .map_err(|err| anyhow!("{url}: {err}"))
}

impl SuiteFile {
    /// Parse a suite file's text.
    pub fn parse(text: &str) -> Result<Self> {
        toml::from_str(text).context("the suite file is not valid")
    }

    /// Check every entry and apply the defaults.
    pub fn validate(self) -> Result<Suite> {
        let min_delay_ms = self.pacing.min_delay_ms.unwrap_or(DEFAULT_MIN_DELAY_MS);
        let max_delay_ms =
            self.pacing.max_delay_ms.unwrap_or(DEFAULT_MAX_DELAY_MS.max(min_delay_ms));
        if min_delay_ms > max_delay_ms || max_delay_ms > MAX_DELAY_MS {
            bail!(
                "pacing: min_delay_ms ({min_delay_ms}) must not exceed max_delay_ms \
                 ({max_delay_ms}), which must not exceed {MAX_DELAY_MS}"
            );
        }
        let retry_delay_ms = self.pacing.retry_delay_ms.unwrap_or(DEFAULT_RETRY_DELAY_MS);
        let settle_ms = self.pacing.settle_ms.unwrap_or(DEFAULT_SETTLE_MS);
        if retry_delay_ms > MAX_DELAY_MS || settle_ms > MAX_DELAY_MS {
            bail!("pacing: retry_delay_ms and settle_ms must not exceed {MAX_DELAY_MS}");
        }
        // A file with no [[sites]] is valid: it sets the defaults and the
        // pacing of the installed site packs' health checks.
        let pack_retries = self.defaults.retries.unwrap_or(DEFAULT_RETRIES);
        if pack_retries > MAX_RETRIES {
            bail!(
                "[defaults] retries must be at most {MAX_RETRIES}: a blocked site is not retried \
                 harder"
            );
        }
        let pack_timeout_secs = self.defaults.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS);
        if !(MIN_TIMEOUT_SECS..=MAX_TIMEOUT_SECS).contains(&pack_timeout_secs) {
            bail!(
                "[defaults] timeout_secs must be between {MIN_TIMEOUT_SECS} and \
                 {MAX_TIMEOUT_SECS}"
            );
        }
        let mut seen = BTreeSet::new();
        let mut sites = Vec::with_capacity(self.sites.len());
        for entry in self.sites {
            let id = entry.id.clone();
            let plan =
                Self::plan_site(&self.defaults, entry).with_context(|| format!("site {id:?}"))?;
            if !seen.insert(plan.id.clone()) {
                bail!("site id {:?} appears twice", plan.id);
            }
            sites.push(plan);
        }
        Ok(Suite {
            pacing: Pacing {
                min_delay_ms,
                max_delay_ms,
                retry_delay_ms,
                settle_ms,
            },
            sites,
            pack_retries,
            pack_timeout_secs,
        })
    }

    fn plan_site(defaults: &SuiteDefaults, entry: SiteEntry) -> Result<SitePlan> {
        validate_id(&entry.id)?;
        let start_url = http_url(&entry.start_url, "start_url")?;
        let start_host = url_host(&start_url)?;
        let site = match &entry.site {
            Some(raw) => agent_browser_profiles::site_modes::normalize_site(raw)
                .map(|host| host.as_str().to_string())
                .map_err(|err| anyhow!("site: {err}"))?,
            None => start_host.strip_prefix("www.").unwrap_or(&start_host).to_string(),
        };
        if !host_within(&start_host, &site) {
            bail!("start_url's host {start_host} is not on site {site}");
        }
        let query = entry
            .query
            .or_else(|| defaults.query.clone())
            .map(|q| q.trim().to_string())
            .filter(|q| !q.is_empty())
            .ok_or_else(|| anyhow!("no query (set `query` on the site or in [defaults])"))?;
        if let Some(template) = &entry.search_url {
            if template.matches("{query}").count() != 1 {
                bail!("search_url must contain {{query}} exactly once");
            }
            let sample = http_url(&template.replace("{query}", "q"), "search_url")?;
            let host = url_host(&sample)?;
            if !host_within(&host, &site) {
                bail!("search_url's host {host} is not on site {site}");
            }
        }
        if let Some(pattern) = &entry.result_link_pattern {
            regex::Regex::new(pattern)
                .with_context(|| format!("result_link_pattern {pattern:?} is not a regex"))?;
        }
        let results = entry.results.or(defaults.results).unwrap_or(DEFAULT_RESULTS);
        if results == 0 || results > MAX_RESULTS {
            bail!("results must be between 1 and {MAX_RESULTS}");
        }
        let retries = entry.retries.or(defaults.retries).unwrap_or(DEFAULT_RETRIES);
        if retries > MAX_RETRIES {
            bail!("retries must be at most {MAX_RETRIES}: a blocked site is not retried harder");
        }
        let result_link_selector = selector(entry.result_link_selector, "result_link_selector")?;
        let listing_selector = selector(entry.listing_selector, "listing_selector")?;
        let price_selector = selector(entry.price_selector, "price_selector")?;
        let availability_selector = selector(entry.availability_selector, "availability_selector")?;
        let listings_on_results = entry.listings_on_results.unwrap_or(false);
        if listings_on_results && listing_selector.is_none() {
            bail!("listings_on_results needs listing_selector (what marks a listing on the page)");
        }
        let sign_in_url = match &entry.sign_in_url {
            Some(raw) => {
                let url = http_url(raw, "sign_in_url")?;
                let host = url_host(&url)?;
                if !host_within(&host, &site) {
                    bail!("sign_in_url's host {host} is not on site {site}");
                }
                Some(url)
            }
            None => None,
        };
        let timeout_secs =
            entry.timeout_secs.or(defaults.timeout_secs).unwrap_or(DEFAULT_TIMEOUT_SECS);
        if !(MIN_TIMEOUT_SECS..=MAX_TIMEOUT_SECS).contains(&timeout_secs) {
            bail!("timeout_secs must be between {MIN_TIMEOUT_SECS} and {MAX_TIMEOUT_SECS}");
        }
        Ok(SitePlan {
            id: entry.id,
            class: entry.class,
            start_url,
            mode: entry.mode,
            site,
            query,
            search_url: entry.search_url,
            results,
            result_link_pattern: entry.result_link_pattern,
            result_link_selector,
            listing_selector,
            price_selector,
            availability_selector,
            listings_on_results,
            sign_in_url,
            retries,
            timeout_secs,
        })
    }
}

// ---------------------------------------------------------------------------
// Where the suite file and the reports live
// ---------------------------------------------------------------------------

/// The paths the suite file is looked up at, in order; the first that exists
/// is used. All are user configuration, never the repository:
///
/// 1. `$AH_HOME/browser-real-sites.toml` when `AH_HOME` is set (and then
///    only that, as `AH_HOME` relocates the whole user configuration);
/// 2. beside the user configuration file (`config-core`'s
///    `resolve_user_config_path`: `AH_USER_CONFIG_LOCATION`, the system
///    file's `user-config-location`, else the platform default, which on
///    macOS is `~/Library/Application Support/agent-harbor/`);
/// 3. `$XDG_CONFIG_HOME/agent-harbor/` (or `~/.config/agent-harbor/`), for a
///    macOS user whose configuration lives in the XDG location.
pub fn suite_candidates(
    ah_home: Option<&Path>,
    user_config: &Path,
    xdg_config: &Path,
) -> Vec<PathBuf> {
    if let Some(home) = ah_home {
        return vec![home.join(SUITE_FILE_NAME)];
    }
    let mut out: Vec<PathBuf> = Vec::new();
    for config in [user_config, xdg_config] {
        if let Some(dir) = config.parent() {
            let candidate = dir.join(SUITE_FILE_NAME);
            if !out.contains(&candidate) {
                out.push(candidate);
            }
        }
    }
    out
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// [`suite_candidates`] for this process's environment.
pub fn suite_candidates_from_env() -> Vec<PathBuf> {
    let user_config =
        config_core::paths::resolve_user_config_path(&config_core::paths::system_config_path());
    suite_candidates(
        env_path("AH_HOME").as_deref(),
        &user_config,
        &config_core::paths::xdg_user_config_path(),
    )
}

/// The git work tree `path` is inside, if any (an ancestor holding `.git`).
///
/// `path` need not exist (a report directory is created after this check).
/// It is made absolute against the current directory first, so a relative
/// `--output-dir` given from a subdirectory of a repository is seen as inside
/// it, and its deepest existing ancestor is resolved through symbolic links,
/// so a link that points into a repository is seen too.
pub fn enclosing_git_work_tree(path: &Path) -> Option<PathBuf> {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let resolved = absolute
        .ancestors()
        .find_map(|existing| {
            let real = existing.canonicalize().ok()?;
            let rest = absolute.strip_prefix(existing).ok()?;
            Some(real.join(rest))
        })
        .unwrap_or(absolute);
    resolved
        .ancestors()
        .find(|dir| dir.join(".git").exists())
        .map(Path::to_path_buf)
}

/// Find the suite file, or say where it was looked for.
pub fn find_suite_file(candidates: &[PathBuf]) -> Result<PathBuf> {
    let Some(found) = candidates.iter().find(|p| p.is_file()) else {
        let list = candidates
            .iter()
            .map(|p| format!("  {}", p.display()))
            .collect::<Vec<_>>()
            .join("\n");
        bail!(
            "no real-site suite file found. The suite reads its site list from the user's \
             configuration only, never from the repository; write one at the first of:\n{list}\n\
             (format: specs/Browser-Automation/Browser-Command.md § The real-site suite)"
        );
    };
    if let Some(tree) = enclosing_git_work_tree(found) {
        bail!(
            "refusing the suite file {}: it is inside the git work tree {}; the site list \
             belongs in the user's configuration, not in a repository",
            found.display(),
            tree.display()
        );
    }
    Ok(found.clone())
}

/// Why the suite must not run in this environment, if it must not.
pub fn refusal_reason(env: impl Fn(&str) -> Option<String>) -> Option<String> {
    for name in ["CI", "GITHUB_ACTIONS"] {
        if env(name).is_some_and(|v| !v.is_empty()) {
            return Some(format!(
                "refusing to run: {name} is set. The real-site suite loads live third-party \
                 sites and never runs in CI; run it by hand or from the operator's own schedule"
            ));
        }
    }
    None
}

/// The suite's user-level data directory: `$AH_HOME/browser-real-sites`
/// when `AH_HOME` is set, else `<local data dir>/agent-harbor/browser-real-sites`.
pub fn suite_data_dir() -> Result<PathBuf> {
    let base = match env_path("AH_HOME") {
        Some(home) => home,
        None => ah_core::user_home::resolve_effective_local_data_dir()
            .ok_or_else(|| {
                anyhow!(
                    "no home directory to put the report in; pass --output-dir and --capture-dir"
                )
            })?
            .join("agent-harbor"),
    };
    Ok(base.join("browser-real-sites"))
}

fn run_stamp(started: DateTime<Utc>) -> String {
    started.format("%Y%m%dT%H%M%SZ").to_string()
}

/// The default report directory of a run started at `started`.
pub fn default_report_dir(started: DateTime<Utc>) -> Result<PathBuf> {
    Ok(suite_data_dir()?.join("reports").join(run_stamp(started)))
}

/// The default capture directory of a run started at `started`: beside the
/// reports, never inside one, so a report directory can be shared whole
/// while the captures (which hold listing content) stay private.
pub fn default_capture_dir(started: DateTime<Utc>) -> Result<PathBuf> {
    Ok(suite_data_dir()?.join("captures").join(run_stamp(started)))
}

/// Refuse `dir` (a `what` directory) when it is inside a git work tree.
pub fn refuse_inside_work_tree(dir: &Path, what: &str) -> Result<()> {
    if let Some(tree) = enclosing_git_work_tree(dir) {
        bail!(
            "refusing the {what} directory {}: it is inside the git work tree {}",
            dir.display(),
            tree.display()
        );
    }
    Ok(())
}

/// Create `dir` (and its missing parents) owner-only: `0700` on Unix. An
/// existing `dir` is narrowed to `0700` too; existing parents are left as
/// they are.
pub fn create_private_dir(dir: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        builder.mode(0o700);
        builder.create(dir).with_context(|| format!("creating {}", dir.display()))?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("restricting {}", dir.display()))?;
    }
    #[cfg(not(unix))]
    builder.create(dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(())
}

/// Make everything below `dir` owner-only: directories `0700`, regular
/// files `0600`. Symbolic links are left alone and never followed.
pub fn restrict_tree(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut stack = vec![dir.to_path_buf()];
        while let Some(current) = stack.pop() {
            let meta = fs::symlink_metadata(&current)
                .with_context(|| format!("reading {}", current.display()))?;
            if meta.is_dir() {
                fs::set_permissions(&current, fs::Permissions::from_mode(0o700))
                    .with_context(|| format!("restricting {}", current.display()))?;
                for entry in fs::read_dir(&current)? {
                    stack.push(entry?.path());
                }
            } else if meta.is_file() {
                fs::set_permissions(&current, fs::Permissions::from_mode(0o600))
                    .with_context(|| format!("restricting {}", current.display()))?;
            }
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

// ---------------------------------------------------------------------------
// Profiles
// ---------------------------------------------------------------------------

/// The `siteModes` block of a site's profile: `read-only` everywhere but the
/// site itself, which gets the configured mode.
pub fn profile_site_modes(plan: &SitePlan) -> Value {
    site_modes_with(plan, plan.mode, "ah browser real-sites")
}

fn site_modes_with(plan: &SitePlan, mode: FlowMode, note: &str) -> Value {
    json!({
        "default": "read-only",
        "sites": [{
            "site": plan.site,
            "mode": mode.as_site_mode(),
            "note": note,
        }],
    })
}

/// Create (or update the site modes of) the site's persistent profile under
/// `base_dir`. Other metadata, and the profile's cookies, are kept.
/// A sign-in left pending by an interrupted `sign-in` is cleared with it.
pub fn prepare_profile(base_dir: &Path, plan: &SitePlan) -> Result<String> {
    write_profile_modes(base_dir, plan, profile_site_modes(plan), None)
}

/// The key of a profile's `metadata.json` under which an earlier version
/// of `ah browser real-sites sign-in` (commit 1737e24c94) recorded a
/// sign-in in progress: the owning process (`pid`, `pidStartTime`) and the
/// site modes to put back (`restoreSiteModes`), written together with the
/// site widened to `agent` on disk. The sign-in no longer writes either:
/// its widening lives only in the memory of the Electron host it starts
/// ([`crate::browser::run_person_sign_in`]). A profile such a version left
/// behind (the sign-in was killed, crashed, or the host went down) is still
/// put right: while the record names a process that is not alive,
/// [`restore_interrupted_sign_in`] restores the recorded modes before
/// `ah browser` drives the profile again.
pub const SIGN_IN_PENDING_KEY: &str = "realSitesSignInPending";

/// The `siteModes` to fall back to when a pending sign-in's record cannot
/// be read: everything read-only (fail closed).
fn all_read_only_site_modes() -> Value {
    json!({ "default": "read-only" })
}

/// The process a pending sign-in record names, if it names one.
fn pending_owner(pending: &Value) -> Option<ah_automation_sessions::ProcessRef> {
    let pid = u32::try_from(pending["pid"].as_u64()?).ok()?;
    let start_time = pending["pidStartTime"].as_u64()?;
    Some(ah_automation_sessions::ProcessRef { pid, start_time })
}

/// Whether the pending sign-in record `pending` belongs to a process that is
/// still running (the same `(pid, start time)`, so a reused PID does not
/// count).
fn pending_owner_alive(pending: &Value) -> bool {
    pending_owner(pending).is_some_and(ah_automation_sessions::process_alive)
}

/// Fail closed after an interrupted `ah browser real-sites sign-in`: when
/// the profile at `profile_dir` carries a [`SIGN_IN_PENDING_KEY`] record
/// whose process is no longer running, write the recorded `siteModes` back
/// (all read-only if the record is unreadable) and drop the record. A
/// record of a running sign-in is left alone. Returns whether it restored.
///
/// `ah browser` calls this before it drives any profile, so a killed
/// sign-in never leaves a site writable for the next agent script.
pub fn restore_interrupted_sign_in(profile_dir: &Path) -> Result<bool> {
    let path = profile_dir.join(METADATA_FILE_NAME);
    if !path.is_file() {
        return Ok(false);
    }
    let mut metadata = ProfileMetadata::read_from(&path)?;
    let Some(pending) = metadata.extra.get(SIGN_IN_PENDING_KEY).cloned() else {
        return Ok(false);
    };
    if pending_owner_alive(&pending) {
        return Ok(false);
    }
    let restore = pending
        .get("restoreSiteModes")
        .filter(|modes| SitePolicy::from_config(Some(modes)).is_ok())
        .cloned()
        .unwrap_or_else(all_read_only_site_modes);
    metadata.extra.insert(SITE_MODES_KEY.to_string(), restore);
    metadata.extra.remove(SIGN_IN_PENDING_KEY);
    metadata.updated_at = Utc::now();
    metadata
        .write_to(&path)
        .with_context(|| format!("restoring the site modes of {}", path.display()))?;
    Ok(true)
}

/// Write `modes` as the profile's `siteModes`, with `pending` as its
/// [`SIGN_IN_PENDING_KEY`] record (or none), in one file write. Outside the
/// tests (which write the records an earlier version left) `pending` is
/// always `None`, so the write drops any such record.
fn write_profile_modes(
    base_dir: &Path,
    plan: &SitePlan,
    modes: Value,
    pending: Option<Value>,
) -> Result<String> {
    let name = plan.profile_name();
    agent_browser_profiles::validate_profile_name(&name)?;
    let dir = base_dir.join(&name);
    fs::create_dir_all(dir.join("browsers").join("chromium"))
        .with_context(|| format!("creating the profile {}", dir.display()))?;
    let metadata_path = dir.join(METADATA_FILE_NAME);
    let mut metadata = if metadata_path.exists() {
        ProfileMetadata::read_from(&metadata_path)?
    } else {
        ProfileMetadata {
            profile_name: name.clone(),
            description: Some("Profile of one site of the ah browser real-sites suite".into()),
            created_by: vec!["ah-cli".into(), "browser real-sites".into()],
            ..ProfileMetadata::default()
        }
    };
    SitePolicy::from_config(Some(&modes)).map_err(|err| anyhow!("siteModes: {err}"))?;
    metadata.extra.insert(SITE_MODES_KEY.to_string(), modes);
    match pending {
        Some(pending) => {
            metadata.extra.insert(SIGN_IN_PENDING_KEY.to_string(), pending);
        }
        None => {
            metadata.extra.remove(SIGN_IN_PENDING_KEY);
        }
    }
    metadata.updated_at = Utc::now();
    metadata.write_to(&metadata_path)?;
    Ok(name)
}

// ---------------------------------------------------------------------------
// Running and classifying
// ---------------------------------------------------------------------------

/// A site's outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    Pass,
    Challenge,
    Block,
    /// A site pack's health check: the site answered with ordinary pages,
    /// and the pack's own script failed on them (or said it found the site
    /// changed). Only a pack check has this outcome; it is not retried.
    Broken,
    /// The flow could not be judged (a timeout, no search form, a script
    /// failure); see `reason`.
    Error,
}

impl Outcome {
    fn parse(raw: &str) -> Self {
        match raw {
            "pass" => Outcome::Pass,
            "challenge" => Outcome::Challenge,
            "block" => Outcome::Block,
            _ => Outcome::Error,
        }
    }

    /// Whether another attempt may be made after this outcome. A challenge
    /// is reported, never pushed through again.
    pub fn retryable(self) -> bool {
        matches!(self, Outcome::Block | Outcome::Error)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Pass => "pass",
            Outcome::Challenge => "challenge",
            Outcome::Block => "block",
            Outcome::Broken => "broken",
            Outcome::Error => "error",
        }
    }
}

/// Reasons of an `error` whose flow ran to its end and judged the site's
/// listings: another attempt would load the same pages to the same end, so
/// it is not made.
const JUDGED_REASONS: &[&str] = &[
    "sign_in_required",
    "no_listing_found",
    "price_or_availability_unreadable",
    "invalid_selector",
];

/// The normalized availability tokens a listing may report.
const AVAILABILITY_TOKENS: &[&str] = &[
    "in_stock",
    "out_of_stock",
    "limited",
    "preorder",
    "backorder",
    "unknown",
];

/// How a listing, or its price or availability, was found.
const DETECTOR_TOKENS: &[&str] = &["selector", "schema_org", "pattern"];

/// One listing the flow opened. Booleans and fixed tokens only: the price
/// and availability themselves are only ever in the private capture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListingReport {
    /// The result page's index (as in the `result` step's `index`).
    pub index: u64,
    /// `selector`, `schema_org` or `pattern`.
    pub detected_by: Option<String>,
    pub price_readable: bool,
    /// Where the price was read: `selector` or `schema_org`.
    pub price_via: Option<String>,
    pub availability_readable: bool,
    pub availability_via: Option<String>,
    /// One of [`AVAILABILITY_TOKENS`].
    pub availability: String,
    /// Whether its screenshot and snapshot are both on disk.
    pub captured: bool,
}

impl ListingReport {
    /// Whether this listing shows what BRW-AREQ1 asks of one.
    pub fn readable(&self) -> bool {
        self.price_readable && self.availability_readable
    }
}

fn token_in(value: &Value, allowed: &[&str]) -> Option<String> {
    value.as_str().filter(|s| allowed.contains(s)).map(str::to_string)
}

/// Keep only the fields of a flow's listing that the report may hold.
fn sanitize_listing(listing: &Value) -> Option<ListingReport> {
    Some(ListingReport {
        index: listing["index"].as_u64()?,
        detected_by: token_in(&listing["detected_by"], DETECTOR_TOKENS),
        price_readable: listing["price_readable"].as_bool().unwrap_or(false),
        price_via: token_in(&listing["price_via"], DETECTOR_TOKENS),
        availability_readable: listing["availability_readable"].as_bool().unwrap_or(false),
        availability_via: token_in(&listing["availability_via"], DETECTOR_TOKENS),
        availability: token_in(&listing["availability"], AVAILABILITY_TOKENS)
            .unwrap_or_else(|| "unknown".into()),
        // Set from the files on disk, not from the flow's word.
        captured: false,
    })
}

/// One attempt at a site's flow.
#[derive(Debug, Clone, Serialize)]
pub struct AttemptReport {
    pub attempt: u32,
    pub started_at: DateTime<Utc>,
    pub wall_ms: u64,
    pub outcome: Outcome,
    pub reason: Option<String>,
    /// The `ah browser run-script` exit status.
    pub exit_code: Option<i32>,
    /// The envelope's or the flow's error code (`TIMEOUT`, ...), never a message.
    pub error_code: Option<String>,
    /// Each page load: `kind` (start, search, result), `status`, `ms` and
    /// counts only.
    pub steps: Vec<Value>,
    pub results_found: u64,
    pub results_opened: u64,
    /// The result pages that were listings, in the order opened.
    pub listings: Vec<ListingReport>,
    /// Listings whose screenshot and snapshot were written to the capture
    /// directory (counted, never quoted).
    pub captures: u64,
}

impl AttemptReport {
    /// Listings whose price and availability both read.
    pub fn readable_listings(&self) -> usize {
        self.listings.iter().filter(|l| l.readable()).count()
    }

    /// Whether another attempt may follow this one: never after a pass or a
    /// challenge, nor after an error whose flow judged the listings
    /// ([`JUDGED_REASONS`]); after a block or another error, yes.
    pub fn retryable(&self) -> bool {
        self.outcome.retryable()
            && !(self.outcome == Outcome::Error
                && self.reason.as_deref().is_some_and(|r| JUDGED_REASONS.contains(&r)))
    }

    /// Mark the listings whose capture files (`listing-<index>.png` and
    /// `.json`) are in `dir`, and count them.
    pub fn record_captures(&mut self, dir: &Path) {
        for listing in &mut self.listings {
            let stem = format!("listing-{}", listing.index);
            listing.captured = dir.join(format!("{stem}.png")).is_file()
                && dir.join(format!("{stem}.json")).is_file();
        }
        self.captures = self.listings.iter().filter(|l| l.captured).count() as u64;
    }
}

/// A site's report.
#[derive(Debug, Clone, Serialize)]
pub struct SiteReport {
    pub id: String,
    pub class: SiteClass,
    pub mode: FlowMode,
    pub site: String,
    pub profile: String,
    pub outcome: Outcome,
    pub reason: Option<String>,
    pub retries_allowed: u32,
    pub attempts: Vec<AttemptReport>,
    pub started_at: DateTime<Utc>,
    pub wall_ms: u64,
}

/// Run `attempt` until it is not retryable or `retries` retries are used.
/// `pause` runs before each retry. The last attempt's outcome is the site's.
pub fn run_with_retries(
    retries: u32,
    mut attempt: impl FnMut(u32) -> AttemptReport,
    mut pause: impl FnMut(),
) -> Vec<AttemptReport> {
    let mut attempts = Vec::new();
    for number in 1..=retries + 1 {
        if number > 1 {
            pause();
        }
        let report = attempt(number);
        let retry = report.retryable();
        attempts.push(report);
        if !retry {
            break;
        }
    }
    attempts
}

/// Keep only the fields of a flow step that the report may hold.
fn sanitize_step(step: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for key in [
        "kind",
        "via",
        "index",
        "status",
        "ms",
        "title_chars",
        "consent_overlay",
        "error_code",
        "net_error",
    ] {
        if let Some(value) = step.get(key) {
            let allowed = match value {
                Value::String(s) => {
                    s.len() <= 64
                        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                }
                Value::Number(_) | Value::Bool(_) | Value::Null => true,
                _ => false,
            };
            if allowed {
                out.insert(key.to_string(), value.clone());
            }
        }
    }
    Value::Object(out)
}

fn token(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|s| {
            s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })
        .map(str::to_string)
}

/// Turn a run-script result into an attempt report.
pub fn attempt_from_envelope(
    attempt: u32,
    started_at: DateTime<Utc>,
    wall: Duration,
    exit_code: Option<i32>,
    envelope: Option<&Value>,
) -> AttemptReport {
    let mut report = AttemptReport {
        attempt,
        started_at,
        wall_ms: u64::try_from(wall.as_millis()).unwrap_or(u64::MAX),
        outcome: Outcome::Error,
        reason: None,
        exit_code,
        error_code: None,
        steps: Vec::new(),
        results_found: 0,
        results_opened: 0,
        listings: Vec::new(),
        captures: 0,
    };
    let payload = envelope.map(|e| &e["result"]["payload"]).filter(|p| p.is_object());
    match (exit_code, payload) {
        (Some(0), Some(payload)) => {
            report.outcome = Outcome::parse(payload["outcome"].as_str().unwrap_or_default());
            report.reason = token(&payload["reason"]);
            report.error_code = token(&payload["error_code"]);
            report.steps = payload["steps"]
                .as_array()
                .map(|steps| steps.iter().map(sanitize_step).collect())
                .unwrap_or_default();
            report.results_found = payload["results_found"].as_u64().unwrap_or(0);
            report.results_opened = payload["results_opened"].as_u64().unwrap_or(0);
            report.listings = payload["listings"]
                .as_array()
                .map(|listings| {
                    listings
                        .iter()
                        .filter_map(sanitize_listing)
                        .take(MAX_RESULTS as usize)
                        .collect()
                })
                .unwrap_or_default();
        }
        (Some(124), _) => report.reason = Some("timeout".into()),
        _ => {
            report.error_code = envelope.and_then(|e| token(&e["error"]["code"]));
            report.reason = Some(match report.error_code.as_deref() {
                Some("SITE_MODE_REFUSED") => "site_mode_refused".into(),
                Some(_) => "run_failed".into(),
                None if exit_code.is_none() => "killed".into(),
                None => "no_envelope".into(),
            });
        }
    }
    report
}

/// The flow script for one site.
pub fn flow_script(plan: &SitePlan, pacing: &Pacing) -> Result<String> {
    let cfg = json!({
        "start_url": plan.start_url.as_str(),
        "site": plan.site,
        "query": plan.query,
        "search_url": plan.search_url,
        "results": plan.results,
        "result_link_pattern": plan.result_link_pattern,
        "result_link_selector": plan.result_link_selector,
        "listing_selector": plan.listing_selector,
        "price_selector": plan.price_selector,
        "availability_selector": plan.availability_selector,
        "listings_on_results": plan.listings_on_results,
        "capture": true,
        "min_delay_ms": pacing.min_delay_ms,
        "max_delay_ms": pacing.max_delay_ms,
        "settle_ms": pacing.settle_ms,
        "step_timeout_ms": STEP_TIMEOUT_MS.min(plan.timeout_secs * 1000),
    });
    Ok(format!(
        "{FLOW_SCRIPT}\nreturn await globalThis.ahRealSiteFlow(Object.freeze({}));\n",
        serde_json::to_string(&cfg)?
    ))
}

/// Runs one attempt as an `ah browser run-script` child of `ah_exe`.
struct ChildRunner {
    ah_exe: PathBuf,
}

impl ChildRunner {
    fn base_command(&self) -> Command {
        let mut cmd = Command::new(&self.ah_exe);
        cmd.env_remove("AH_BROWSER_INSTANCE");
        cmd
    }

    /// Run `ah <args>` with `script` (when given) on its stdin, for at most
    /// `limit`: its exit status (`None` when it was killed) and its stdout
    /// parsed as the JSON envelope. stderr is discarded: it can quote page
    /// URLs.
    fn run_child(
        &self,
        args: &[std::ffi::OsString],
        script: Option<&str>,
        limit: Duration,
    ) -> Result<ChildRun> {
        let started = Instant::now();
        let mut cmd = self.base_command();
        cmd.args(args);
        cmd.stdin(if script.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let mut child = cmd.spawn().context("starting ah browser run-script")?;
        if let (Some(script), Some(mut stdin)) = (script, child.stdin.take()) {
            stdin.write_all(script.as_bytes())?;
        }
        // Drain both pipes so a chatty child never blocks on a full pipe.
        let mut stdout = child.stdout.take().ok_or_else(|| anyhow!("no stdout"))?;
        let mut stderr = child.stderr.take().ok_or_else(|| anyhow!("no stderr"))?;
        let out_reader = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stdout.read_to_end(&mut buf);
            buf
        });
        let err_reader = std::thread::spawn(move || {
            let _ = std::io::copy(&mut stderr, &mut std::io::sink());
        });
        let code = match child.wait_timeout(limit)? {
            Some(status) => status.code(),
            None => {
                // Our own child, by handle: never a kill by name.
                let _ = child.kill();
                let _ = child.wait();
                None
            }
        };
        let stdout = out_reader.join().unwrap_or_default();
        let _ = err_reader.join();
        Ok(ChildRun {
            code,
            envelope: serde_json::from_slice(&stdout).ok(),
            wall: started.elapsed(),
        })
    }

    /// One attempt; its captures go to `capture_dir` (owner-only).
    fn run_attempt(
        &self,
        plan: &SitePlan,
        profile: &str,
        script: &str,
        attempt: u32,
        capture_dir: &Path,
    ) -> AttemptReport {
        let started_at = Utc::now();
        // Without its private capture directory the attempt does not run:
        // the screenshots must not land anywhere else.
        if create_private_dir(capture_dir).is_err() {
            let mut report = attempt_from_envelope(attempt, started_at, Duration::ZERO, None, None);
            report.reason = Some("capture_dir_failed".into());
            return report;
        }
        let args = run_script_args(profile, None, plan.timeout_secs, capture_dir);
        let limit = Duration::from_secs(plan.timeout_secs) + CHILD_GRACE;
        let mut report = match self.run_child(&args, Some(script), limit) {
            Ok(run) => attempt_from_envelope(
                attempt,
                started_at,
                run.wall,
                run.code,
                run.envelope.as_ref(),
            ),
            Err(_) => {
                let mut report =
                    attempt_from_envelope(attempt, started_at, Duration::ZERO, None, None);
                report.reason = Some("spawn_failed".into());
                report
            }
        };
        self.finish_attempt(profile, capture_dir, &mut report);
        report
    }

    /// After an attempt: stop the profile's instances, make the captures
    /// owner-only, count them, and remove an empty capture directory.
    fn finish_attempt(&self, profile: &str, capture_dir: &Path, report: &mut AttemptReport) {
        self.kill_profile_instances(profile);
        // The run-script child wrote the captures with the default umask.
        let _ = restrict_tree(capture_dir);
        report.record_captures(capture_dir);
        // An attempt that captured nothing leaves no directory behind.
        let _ = fs::remove_dir(capture_dir);
    }

    /// One attempt at a site pack's health check
    /// ([`crate::browser_site_pack_health`]), in three `run-script` runs on
    /// one fresh durable instance of the check's profile:
    ///
    /// 1. the suite's flow loads the check's URL (a GET) and judges it as a
    ///    start page: a challenge or a block ends the attempt there, before
    ///    the pack's code runs;
    /// 2. the pack's health-check script runs on that page through the SP1
    ///    gate and the domain confinement (`run-script --pack --instance`);
    /// 3. when the script failed, or returned `healthy: false`, the suite's
    ///    flow judges the page the script left, without loading anything: a
    ///    challenge or a block there is the site's doing; anything else is a
    ///    `broken` pack.
    fn run_pack_attempt(
        &self,
        plan: &crate::browser_site_pack_health::PackPlan,
        profile: &str,
        pacing: &Pacing,
        attempt: u32,
        capture_dir: &Path,
    ) -> AttemptReport {
        let started_at = Utc::now();
        let started = Instant::now();
        if create_private_dir(capture_dir).is_err() {
            let mut report = attempt_from_envelope(attempt, started_at, Duration::ZERO, None, None);
            report.reason = Some("capture_dir_failed".into());
            return report;
        }
        let mut report =
            self.pack_attempt_steps(plan, profile, pacing, attempt, started_at, capture_dir);
        report.wall_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.finish_attempt(profile, capture_dir, &mut report);
        report
    }

    fn pack_attempt_steps(
        &self,
        plan: &crate::browser_site_pack_health::PackPlan,
        profile: &str,
        pacing: &Pacing,
        attempt: u32,
        started_at: DateTime<Utc>,
        capture_dir: &Path,
    ) -> AttemptReport {
        let limit = Duration::from_secs(plan.timeout_secs) + CHILD_GRACE;
        let spawn_failed = || {
            let mut report = attempt_from_envelope(attempt, started_at, Duration::ZERO, None, None);
            report.reason = Some("spawn_failed".into());
            report
        };
        // 1. The check's page, judged as a start page.
        let Ok(probe_script) =
            health_flow_script(Some(&plan.url), "start", pacing, plan.timeout_secs)
        else {
            return spawn_failed();
        };
        let args = run_script_args(profile, None, plan.timeout_secs, capture_dir);
        let Ok(probe) = self.run_child(&args, Some(&probe_script), limit) else {
            return spawn_failed();
        };
        let mut report = attempt_from_envelope(
            attempt,
            started_at,
            probe.wall,
            probe.code,
            probe.envelope.as_ref(),
        );
        match report.outcome {
            Outcome::Pass => {}
            // The pack's page is gone: the site changed under the pack.
            Outcome::Error
                if matches!(
                    report.reason.as_deref(),
                    Some("http_404") | Some("http_410")
                ) =>
            {
                report.outcome = Outcome::Broken;
                return report;
            }
            _ => return report,
        }
        let Some(instance) = probe
            .envelope
            .as_ref()
            .and_then(|envelope| envelope["instance_id"].as_str())
            .map(str::to_string)
        else {
            report.outcome = Outcome::Error;
            report.reason = Some("no_instance".into());
            return report;
        };
        // 2. The pack's own script, on that page, followed in the same run by
        // the judgement of the page it leaves (`--pack-after`): the run's end
        // sends the page to `about:blank` (SP5, Browser-Command.md § "Site
        // packs"), so no later command could see it.
        let after_script = health_flow_script(None, "after", pacing, plan.timeout_secs)
            .ok()
            .and_then(|script| {
                let path = capture_dir.join(format!("pack-after-{attempt}.js"));
                fs::write(&path, script).ok().map(|()| path)
            });
        let mut args = run_script_args(
            profile,
            Some((&plan.qualified, &plan.script, &instance)),
            plan.timeout_secs,
            capture_dir,
        );
        if let Some(path) = &after_script {
            args.extend(["--pack-after".into(), path.as_os_str().to_os_string()]);
        }
        let Ok(run) = self.run_child(&args, None, limit) else {
            return spawn_failed();
        };
        let verdict = pack_run_verdict(run.code, run.envelope.as_ref());
        report.steps.push(json!({
            "kind": "pack",
            "ms": u64::try_from(run.wall.as_millis()).unwrap_or(u64::MAX),
            "error_code": run
                .envelope
                .as_ref()
                .and_then(|envelope| token(&envelope["error"]["code"])),
        }));
        let failure = match verdict {
            PackRunVerdict::Passed => {
                report.outcome = Outcome::Pass;
                report.reason = None;
                return report;
            }
            PackRunVerdict::Unjudged(reason) => {
                report.outcome = Outcome::Error;
                report.reason = Some(reason);
                return report;
            }
            PackRunVerdict::Failed(reason) => reason,
        };
        report.error_code =
            run.envelope.as_ref().and_then(|envelope| token(&envelope["error"]["code"]));
        // 3. The page the script left: the site's doing, or the pack's? Judged
        // in the pack's run, before its end cleared the page (step 2).
        let judged = run.envelope.as_ref().and_then(pack_after_payload).map(|payload| {
            attempt_from_envelope(
                attempt,
                started_at,
                run.wall,
                Some(0),
                Some(&json!({ "result": { "payload": payload } })),
            )
        });
        match judged {
            Some(after) if matches!(after.outcome, Outcome::Challenge | Outcome::Block) => {
                report.steps.extend(after.steps);
                report.outcome = after.outcome;
                report.reason = after.reason;
            }
            Some(after) => {
                report.steps.extend(after.steps);
                report.outcome = Outcome::Broken;
                report.reason = Some(failure);
            }
            None => {
                report.outcome = Outcome::Broken;
                report.reason = Some(failure);
            }
        }
        report
    }

    /// Stop the instances of the suite's own profile that the attempt left.
    fn kill_profile_instances(&self, profile: &str) {
        let Ok(registry) =
            ah_automation_sessions::Registry::open(ah_automation_sessions::EntityKind::Browser)
        else {
            return;
        };
        let Ok(entities) = registry.list() else {
            return;
        };
        for entity in entities.into_iter().filter(|e| e.profile == profile) {
            let _ = self
                .base_command()
                .args(["browser", "instance", "kill", &entity.id])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

/// The judgement `--pack-after` made of the page a pack's script left: the
/// `result` of the run's `site_pack_after` event (`automation-rpc.ts`), when
/// it returned one.
fn pack_after_payload(envelope: &Value) -> Option<Value> {
    envelope["events"]
        .as_array()?
        .iter()
        .rev()
        .find(|event| event["type"] == "site_pack_after")
        .map(|event| event["result"].clone())
        .filter(Value::is_object)
}

/// What [`ChildRunner::run_child`] saw.
struct ChildRun {
    code: Option<i32>,
    envelope: Option<Value>,
    wall: Duration,
}

/// The arguments of one `ah browser run-script` child: on a fresh durable
/// instance of `profile` (`--new`) with the script on stdin, or, with
/// `on_instance` = `(pack, script, instance)`, the pack's script on that
/// instance.
fn run_script_args(
    profile: &str,
    on_instance: Option<(&str, &str, &str)>,
    timeout_secs: u64,
    capture_dir: &Path,
) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = vec!["browser".into(), "run-script".into()];
    match on_instance {
        Some((pack, script, instance)) => {
            args.extend([
                "--pack".into(),
                pack.into(),
                script.into(),
                "--instance".into(),
                instance.into(),
            ]);
        }
        None => args.push("--new".into()),
    }
    args.extend([
        "--profile".into(),
        profile.into(),
        "--json".into(),
        "--timeout".into(),
        timeout_secs.to_string().into(),
        "--output-dir".into(),
        capture_dir.as_os_str().to_os_string(),
    ]);
    args
}

/// How a pack's health-check script ended.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PackRunVerdict {
    /// It returned, and not `healthy: false`.
    Passed,
    /// It failed (thrown, timed out, refused, a missing selector) or said
    /// it found the site changed: the reason token.
    Failed(String),
    /// The run could not be judged (no envelope, the host was busy or not
    /// ready): the reason token. Never counts against the pack.
    Unjudged(String),
}

/// Judge a `run-script --pack` child by its exit status and envelope.
fn pack_run_verdict(code: Option<i32>, envelope: Option<&Value>) -> PackRunVerdict {
    let Some(envelope) = envelope else {
        return PackRunVerdict::Unjudged(
            if code.is_none() {
                "killed"
            } else {
                "no_envelope"
            }
            .to_string(),
        );
    };
    if code == Some(0) && envelope["error"].is_null() {
        let payload = &envelope["result"]["payload"];
        if payload["healthy"] == Value::Bool(false) {
            return PackRunVerdict::Failed(
                token(&payload["reason"]).unwrap_or_else(|| "reported_unhealthy".to_string()),
            );
        }
        return PackRunVerdict::Passed;
    }
    let outside_domains = envelope["events"].as_array().is_some_and(|events| {
        events.iter().any(|event| {
            event["type"] == "site_mode_refused"
                && event["reason"] == crate::browser_site_pack::OUTSIDE_PACK_DOMAINS
        })
    });
    let reason = match envelope["error"]["code"].as_str() {
        _ if code == Some(124) => "timeout",
        Some("TIMEOUT") => "timeout",
        Some("SITE_MODE_REFUSED") if outside_domains => "outside_pack_domains",
        Some("SITE_MODE_REFUSED") => "site_mode_refused",
        Some("EVAL_ERROR") => "script_failed",
        Some("SELECTOR_NOT_FOUND") => "selector_not_found",
        Some("NAVIGATION_FAILED") => "navigation_failed",
        Some("NETWORK_REFUSED") => "network_refused",
        Some("FILE_INPUT_REFUSED") => "script_failed",
        Some(code) if code.starts_with("HANDOFF_") => "handoff_requested",
        // The host or the instance, not the pack.
        Some(_) | None => return PackRunVerdict::Unjudged("run_failed".to_string()),
    };
    PackRunVerdict::Failed(reason.to_string())
}

/// The flow script of a pack check's judgement (`phase` `start`: load
/// `url` and judge it; `after`: judge the page shown now).
pub fn health_flow_script(
    url: Option<&Url>,
    phase: &str,
    pacing: &Pacing,
    timeout_secs: u64,
) -> Result<String> {
    let cfg = json!({
        "health": phase,
        "start_url": url.map(Url::as_str),
        "capture": false,
        "min_delay_ms": pacing.min_delay_ms,
        "max_delay_ms": pacing.max_delay_ms,
        "settle_ms": pacing.settle_ms,
        "step_timeout_ms": STEP_TIMEOUT_MS.min(timeout_secs * 1000),
    });
    Ok(format!(
        "{FLOW_SCRIPT}\nreturn await globalThis.ahRealSiteFlow(Object.freeze({}));\n",
        serde_json::to_string(&cfg)?
    ))
}

// ---------------------------------------------------------------------------
// The report
// ---------------------------------------------------------------------------

/// A site pack's health check (SITE-AREQ5).
#[derive(Debug, Clone, Serialize)]
pub struct PackCheckReport {
    /// `pack-<extension>-<pack>`: the report file's name.
    pub id: String,
    /// `<extension>/<pack>`.
    pub pack: String,
    /// The pack version checked (its content hash), when it loaded.
    pub pack_hash: Option<String>,
    pub extension_identity: Option<String>,
    /// `bundled`, `marketplace` or `unsigned`.
    pub source: Option<String>,
    /// Who repairs it when it is broken.
    pub owner: Option<crate::browser_site_pack_health::PackOwner>,
    pub profile: Option<String>,
    pub outcome: Outcome,
    pub reason: Option<String>,
    /// The approval request the SP1 gate named when it refused to run this
    /// version (`reason` `unapproved`).
    pub approval_request: Option<String>,
    /// The issue or repair task this broken version raised (`new` when this
    /// run raised it).
    pub raised: Option<crate::browser_site_pack_health::Raised>,
    pub retries_allowed: u32,
    pub attempts: Vec<AttemptReport>,
    pub started_at: DateTime<Utc>,
    pub wall_ms: u64,
}

/// An installed pack whose health check does not run.
#[derive(Debug, Clone, Serialize)]
pub struct SkippedPack {
    pub pack: String,
    /// `operator_only`: the pack's terms posture keeps agents off the site.
    pub reason: String,
}

/// The whole run.
#[derive(Debug, Clone, Serialize)]
pub struct SuiteReport {
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    /// The suite file, when there is one (without one only the installed
    /// site packs' health checks run).
    pub suite_file: Option<PathBuf>,
    pub pacing: Pacing,
    pub sites: Vec<SiteReport>,
    /// The installed site packs' health checks.
    pub packs: Vec<PackCheckReport>,
    pub skipped_packs: Vec<SkippedPack>,
}

impl SuiteReport {
    /// One line per site.
    pub fn summary(&self) -> String {
        let mut text = format!(
            "ah browser real-sites: {} site(s), {} site pack check(s), started {}\n",
            self.sites.len(),
            self.packs.len(),
            self.started_at.to_rfc3339()
        );
        for site in &self.sites {
            let statuses: Vec<String> = site
                .attempts
                .last()
                .map(|a| {
                    a.steps
                        .iter()
                        .map(|s| {
                            format!(
                                "{}={}",
                                s["kind"].as_str().unwrap_or("?"),
                                s["status"]
                                    .as_u64()
                                    .map(|v| v.to_string())
                                    .unwrap_or_else(|| "-".into())
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            let (listings, readable, captures) = site
                .attempts
                .last()
                .map(|a| (a.listings.len(), a.readable_listings(), a.captures))
                .unwrap_or_default();
            text.push_str(&format!(
                "{:<20} {:<14} {:<9} {:<32} attempts {} ({:.1}s)  {}  listings {} readable {} captured {}\n",
                site.id,
                serde_json::to_value(site.class)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_default(),
                site.outcome.as_str(),
                site.reason.as_deref().unwrap_or("-"),
                site.attempts.len(),
                site.wall_ms as f64 / 1000.0,
                statuses.join(" "),
                listings,
                readable,
                captures,
            ));
        }
        for pack in &self.packs {
            let raised = pack
                .raised
                .as_ref()
                .map(|raised| {
                    format!(
                        "  {} {}{}",
                        raised.kind,
                        raised.id,
                        if raised.new { " (new)" } else { "" }
                    )
                })
                .or_else(|| {
                    pack.approval_request
                        .as_ref()
                        .map(|request| format!("  approval request {request}"))
                })
                .unwrap_or_default();
            text.push_str(&format!(
                "{:<20} {:<14} {:<9} {:<32} attempts {} ({:.1}s){}\n",
                pack.pack,
                "site-pack",
                pack.outcome.as_str(),
                pack.reason.as_deref().unwrap_or("-"),
                pack.attempts.len(),
                pack.wall_ms as f64 / 1000.0,
                raised,
            ));
        }
        for skipped in &self.skipped_packs {
            text.push_str(&format!(
                "{:<20} {:<14} skipped   {}\n",
                skipped.pack, "site-pack", skipped.reason
            ));
        }
        text
    }

    /// Whether a site or a pack check could not be judged (exit status
    /// [`EXIT_SITE_ERROR`]).
    pub fn has_error(&self) -> bool {
        self.sites.iter().any(|s| s.outcome == Outcome::Error)
            || self.packs.iter().any(|p| p.outcome == Outcome::Error)
    }

    /// Write `report.json`, `summary.txt` and `sites/<id>.json` into `dir`.
    pub fn write(&self, dir: &Path) -> Result<()> {
        fs::create_dir_all(dir.join("sites"))
            .with_context(|| format!("creating {}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
        for site in &self.sites {
            let path = dir.join("sites").join(format!("{}.json", site.id));
            fs::write(&path, serde_json::to_string_pretty(site)? + "\n")
                .with_context(|| format!("writing {}", path.display()))?;
        }
        if !self.packs.is_empty() {
            fs::create_dir_all(dir.join("packs"))
                .with_context(|| format!("creating {}", dir.join("packs").display()))?;
        }
        for pack in &self.packs {
            let path = dir.join("packs").join(format!("{}.json", pack.id));
            fs::write(&path, serde_json::to_string_pretty(pack)? + "\n")
                .with_context(|| format!("writing {}", path.display()))?;
        }
        fs::write(
            dir.join("report.json"),
            serde_json::to_string_pretty(self)? + "\n",
        )?;
        fs::write(dir.join("summary.txt"), self.summary())?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// The command
// ---------------------------------------------------------------------------

/// `ah browser real-sites`.
#[derive(Debug, Clone, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct RealSitesArgs {
    #[command(subcommand)]
    pub command: Option<RealSitesCommand>,

    /// Directory for the report (default: under the user's data directory,
    /// or `$AH_HOME/browser-real-sites/reports/<time>`)
    #[arg(long, value_name = "DIR")]
    pub output_dir: Option<PathBuf>,

    /// Private directory for the listings' captures (default: beside the
    /// reports, `.../browser-real-sites/captures/<time>`); never inside a
    /// git work tree, made owner-only
    #[arg(long, value_name = "DIR")]
    pub capture_dir: Option<PathBuf>,

    /// Only the site with this id (repeatable). With `--site` and no
    /// `--pack`, no site pack's health check runs
    #[arg(long = "site", value_name = "ID")]
    pub sites: Vec<String>,

    /// Only the health check of this installed site pack, `<extension>/<pack>`
    /// (repeatable). With `--pack` and no `--site`, none of the suite
    /// file's sites runs
    #[arg(long = "pack", value_name = "EXTENSION/PACK")]
    pub packs: Vec<String>,

    /// Print the report as JSON instead of the summary
    #[arg(long)]
    pub json: bool,
}

/// The subcommands of `ah browser real-sites`.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum RealSitesCommand {
    /// Install, remove or show the suite's per-user recurring schedule
    /// (opt-in: nothing is scheduled unless this installs it)
    Schedule(crate::browser_real_sites_schedule::ScheduleArgs),
    /// Hand a site's sign-in page to the person, once, on the site's suite
    /// profile (a console); the suite then reads the signed-in pages
    SignIn(SignInArgs),
}

/// `ah browser real-sites sign-in`.
#[derive(Debug, Clone, Args)]
pub struct SignInArgs {
    /// The site (its `id` in the suite file); it must have `sign_in_url`
    #[arg(long = "site", value_name = "ID")]
    pub site: String,

    /// How long the sign-in run may take, in seconds (60-3600; the person
    /// has this less 30 s, so they may come to it later)
    #[arg(long, value_name = "SECS", default_value_t = DEFAULT_SIGN_IN_SECS)]
    pub timeout: u64,

    /// Print the result as JSON
    #[arg(long)]
    pub json: bool,
}

/// Time of a sign-in run kept for loading the pages and reading the result.
const SIGN_IN_MARGIN_SECS: u64 = 30;

/// The shortest sign-in run.
const MIN_SIGN_IN_SECS: u64 = 60;

/// The longest sign-in run: the Electron host's limit on a sign-in run
/// (`MAX_PERSON_SIGN_IN_TIMEOUT_MS` in
/// `electron-app/src/main/browser-automation/site-modes.ts`), an hour, so a
/// person who works asynchronously can still arrive after the request is
/// raised. Every other script keeps the host's five minutes
/// ([`MAX_TIMEOUT_SECS`]).
const MAX_SIGN_IN_SECS: u64 = 3600;

/// Default length of a sign-in run: half an hour.
const DEFAULT_SIGN_IN_SECS: u64 = 1800;

/// Why a sign-in did not sign the site in, as `reason` of its result:
/// the person declined or nobody came before the request expired (the
/// handoff's own outcome), or the check after the person's turn found the
/// start page redirected to a sign-in page, on a challenge page, on another
/// host than its own, or not loading.
const SIGN_IN_REASONS: &[&str] = &[
    "declined",
    "timeout",
    "still_on_sign_in",
    "interstitial",
    "left_the_start_page",
    "start_page_failed",
];

/// The script of a sign-in: load the sign-in page (a GET), hand the page to
/// the person, then check that the console opens signed in. Where the
/// person left the page proves nothing (Done may be pressed on a bot-check
/// interstitial or any account page), so the check loads the site's
/// `start_url` (a GET) with the suite's own flow in its sign-in check mode
/// (`signInCheck` in `browser_real_sites_flow.js`), judged by the suite's
/// sign-in and challenge rules. The flow's source is put in front.
const SIGN_IN_SCRIPT: &str = r#"
await browser.goto(CFG.sign_in_url, { waitUntil: 'domcontentloaded', timeout: 45000 });
let ended = null;
try {
  await ah.requestHumanAttention({
    kind: 'login_expired',
    title: 'Sign in for the real-site suite',
    body: 'Sign this site in on the real-site suite profile ' + CFG.profile + '; the suite will then only read its pages.',
    expect_response: false,
    urgency: 'medium',
    expires_in_secs: CFG.expires_in_secs,
  });
} catch (error) {
  const code = error && error.code;
  if (code === 'HANDOFF_DECLINED') ended = 'declined';
  else if (code === 'HANDOFF_TIMEOUT') ended = 'timeout';
  else throw error;
}
if (ended !== null) {
  ah.reportHandoffOutcome(false, ended);
  return { signed_in: false, reason: ended };
}
const check = await globalThis.ahRealSiteFlow(Object.freeze(CFG.check));
const signedIn = check.outcome === 'pass';
const reason = signedIn ? null : (check.reason || 'start_page_failed');
ah.reportHandoffOutcome(signedIn, signedIn ? 'signed in' : reason);
return { signed_in: signedIn, reason, landed_host: check.landed_host || null };
"#;

/// What a sign-in runs, once its suite, site and profile are checked
/// ([`SignInArgs::prepare`]).
struct SignInRun {
    profile: String,
    /// The site whose `read-only` mode the Electron host lifts to `agent`
    /// while the handoff waits on the person ([`sign_in_widened_site`]).
    site: String,
    script: String,
    timeout: Duration,
    /// The site's `start_url`, for the operator's hint ([`sign_in_hint`]).
    start_url: String,
}

/// What a sign-in found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInOutcome {
    pub signed_in: bool,
    /// One of [`SIGN_IN_REASONS`] when not signed in.
    pub reason: Option<String>,
    /// For `left_the_start_page`: the host the start page opened on, when
    /// it is a plain host name ([`landed_host_of`]).
    pub landed_host: Option<String>,
}

impl SignInOutcome {
    /// The outcome a sign-in script returned. Anything but a run that
    /// reported `signed_in: true` is not signed in, and its reason is one
    /// of [`SIGN_IN_REASONS`] (`start_page_failed` for anything else).
    fn from_result(result: Option<&Value>) -> Self {
        let signed_in = result.is_some_and(|result| result["signed_in"] == true);
        let reason = (!signed_in).then(|| {
            result
                .and_then(|result| token_in(&result["reason"], SIGN_IN_REASONS))
                .unwrap_or_else(|| "start_page_failed".to_string())
        });
        let landed_host = (reason.as_deref() == Some("left_the_start_page"))
            .then(|| result.and_then(|result| landed_host_of(&result["landed_host"])))
            .flatten();
        Self {
            signed_in,
            reason,
            landed_host,
        }
    }
}

/// The host a sign-in's check landed on, as the page reported it: kept
/// only when it is a plain DNS name or IPv4 address (lower case letters,
/// digits, dots and hyphens, at most 253 characters), so the operator's
/// terminal shows nothing else the page put there.
fn landed_host_of(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|host| {
            (1..=253).contains(&host.len())
                && host
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
        })
        .map(str::to_string)
}

/// What the operator should change after a sign-in that ended with
/// `reason`, when the remedy is theirs: for `left_the_start_page`, the
/// check is strict about `start_url`'s own host (a page on any other host,
/// an account host after an OAuth redirect say, proves nothing about the
/// console), so `start_url` must name a page of the console's own host.
fn sign_in_hint(reason: &str, start_url: &str, landed_host: Option<&str>) -> Option<String> {
    (reason == "left_the_start_page").then(|| {
        let landed = landed_host.map_or_else(
            || "another host".to_string(),
            |host| format!("{host}, another host than its own"),
        );
        let example = landed_host
            .map(|host| format!(" (a page on {host}, if that is the console)"))
            .unwrap_or_default();
        format!(
            "its start_url {start_url} opened on {landed}; set start_url in \
             browser-real-sites.toml to a page of the console's own host{example}, \
             then run the sign-in again"
        )
    })
}

/// The site a sign-in widens, in memory and while its handoff waits only:
/// the site's own `siteModes` entry ([`profile_site_modes`]), which must be
/// `read-only` there (the Electron host refuses any other).
fn sign_in_widened_site(plan: &SitePlan) -> &str {
    &plan.site
}

/// The script of a sign-in of `plan` on `profile`, the person having
/// `expires_in_secs` ([`SIGN_IN_SCRIPT`]).
fn sign_in_script(
    plan: &SitePlan,
    sign_in_url: &Url,
    profile: &str,
    pacing: &Pacing,
    expires_in_secs: u64,
) -> Result<String> {
    // The check after the person's turn: the suite's flow, its start page
    // only (`signInCheck`).
    let check = json!({
        "sign_in_check": true,
        "start_url": plan.start_url.as_str(),
        "site": plan.site,
        "settle_ms": pacing.settle_ms,
        "step_timeout_ms": STEP_TIMEOUT_MS,
        "min_delay_ms": 0,
        "max_delay_ms": 0,
    });
    // The request expires before the run's own limit, so an unanswered
    // sign-in ends as a handoff timeout rather than a killed run.
    let cfg = json!({
        "sign_in_url": sign_in_url.as_str(),
        "profile": profile,
        "expires_in_secs": expires_in_secs,
        "check": check,
    });
    Ok(format!(
        "{FLOW_SCRIPT}\nconst CFG = Object.freeze({});\n{SIGN_IN_SCRIPT}",
        serde_json::to_string(&cfg)?
    ))
}

impl SignInArgs {
    /// Check the suite, the site and the timeout, put right a profile an
    /// interrupted sign-in of an earlier version left widened, and write
    /// the site's configured modes: the only modes the profile ever has on
    /// disk.
    fn prepare(&self) -> Result<SignInRun> {
        refuse_environment()?;
        let (suite_file, suite) = load_suite()?;
        let plan = suite.sites.iter().find(|s| s.id == self.site).ok_or_else(|| {
            anyhow!(
                "--site {}: no such site in {}",
                self.site,
                suite_file.display()
            )
        })?;
        let sign_in_url = plan.sign_in_url.as_ref().ok_or_else(|| {
            anyhow!(
                "site {} has no sign_in_url in {}",
                plan.id,
                suite_file.display()
            )
        })?;
        if !(MIN_SIGN_IN_SECS..=MAX_SIGN_IN_SECS).contains(&self.timeout) {
            bail!("--timeout must be between {MIN_SIGN_IN_SECS} and {MAX_SIGN_IN_SECS} seconds");
        }
        let base_dir = agent_browser_profiles::resolve_base_dir()?;
        let profile_dir = base_dir.join(plan.profile_name());
        // A record an earlier version's sign-in left (commit 1737e24c94) is
        // put right first; one whose process still runs keeps the profile.
        restore_interrupted_sign_in(&profile_dir)?;
        let metadata_path = profile_dir.join(METADATA_FILE_NAME);
        if metadata_path.is_file()
            && ProfileMetadata::read_from(&metadata_path)?
                .extra
                .contains_key(SIGN_IN_PENDING_KEY)
        {
            bail!("a sign-in of site {} is already running", plan.id);
        }
        let profile = prepare_profile(&base_dir, plan)?;
        let script = sign_in_script(
            plan,
            sign_in_url,
            &profile,
            &suite.pacing,
            self.timeout - SIGN_IN_MARGIN_SECS,
        )?;
        Ok(SignInRun {
            profile,
            site: sign_in_widened_site(plan).to_string(),
            script,
            timeout: Duration::from_secs(self.timeout),
            start_url: plan.start_url.to_string(),
        })
    }

    /// Run the sign-in and say whether the console now opens signed in.
    ///
    /// The person's form may post only through the widening the run gives
    /// the Electron host it starts itself, in memory, while the handoff
    /// waits ([`crate::browser::run_person_sign_in`]). The profile's
    /// `metadata.json` keeps the configured modes throughout, so any other
    /// `ah browser` command on the profile, during the sign-in or after it,
    /// is held to them, and a sign-in that is killed leaves nothing to put
    /// back.
    async fn run(self) -> Result<(SignInOutcome, String)> {
        let run = tokio::task::spawn_blocking(move || self.prepare())
            .await
            .context("the sign-in stopped")??;
        let execution =
            crate::browser::run_person_sign_in(&run.profile, &run.site, &run.script, run.timeout)
                .await?;
        if let Some(error) = execution.error {
            // The operator's own terminal: the message may name the site.
            bail!("the sign-in run failed: {}: {}", error.code, error.message);
        }
        Ok((
            SignInOutcome::from_result(execution.result.as_ref()),
            run.start_url,
        ))
    }
}

/// Read and validate the suite file of the user configuration.
fn load_suite() -> Result<(PathBuf, Suite)> {
    let suite_file = find_suite_file(&suite_candidates_from_env())?;
    let text = fs::read_to_string(&suite_file)
        .with_context(|| format!("reading {}", suite_file.display()))?;
    let suite = SuiteFile::parse(&text)
        .and_then(SuiteFile::validate)
        .with_context(|| format!("in {}", suite_file.display()))?;
    Ok((suite_file, suite))
}

impl RealSitesArgs {
    pub async fn run(self, global_json: bool) -> Result<()> {
        let json = self.json || global_json;
        match self.command {
            Some(RealSitesCommand::Schedule(args)) => return args.run(json),
            Some(RealSitesCommand::SignIn(args)) => {
                let site = args.site.clone();
                let json = json || args.json;
                let (outcome, start_url) = args.run().await?;
                let hint = outcome.reason.as_deref().and_then(|reason| {
                    sign_in_hint(reason, &start_url, outcome.landed_host.as_deref())
                });
                if json {
                    println!(
                        "{}",
                        json!({
                            "site": site,
                            "signed_in": outcome.signed_in,
                            "reason": outcome.reason,
                            "hint": hint,
                        })
                    );
                } else if outcome.signed_in {
                    println!("{site}: signed in");
                } else {
                    println!(
                        "{site}: not signed in ({})",
                        outcome.reason.as_deref().unwrap_or("start_page_failed")
                    );
                }
                if let Some(reason) = outcome.reason {
                    match hint {
                        Some(hint) => bail!("site {site} is not signed in: {reason}: {hint}"),
                        None => bail!("site {site} is not signed in: {reason}"),
                    }
                }
                return Ok(());
            }
            None => {}
        }
        let report = tokio::task::spawn_blocking(move || self.run_blocking())
            .await
            .context("the real-site suite stopped")??;
        let (report, dir, capture_dir) = report;
        if json {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else {
            print!("{}", report.summary());
        }
        eprintln!("report: {}", dir.display());
        eprintln!("captures (private): {}", capture_dir.display());
        if report.has_error() {
            std::process::exit(EXIT_SITE_ERROR);
        }
        Ok(())
    }

    fn run_blocking(self) -> Result<(SuiteReport, PathBuf, PathBuf)> {
        refuse_environment()?;
        // The test-only redirect of a pack's check to a loopback fixture is
        // refused outright outside the test harness, before anything runs.
        crate::browser_site_pack::test_site_pack_redirect("")
            .map_err(|message| anyhow!(message))?;
        let installed = installed_packs();
        let (suite_file, mut suite) = match load_suite() {
            Ok((file, suite)) => (Some(file), suite),
            // No suite file: the installed packs' health checks still run.
            // A suite file that exists but is refused (it does not parse,
            // it is inside a git work tree) stays an error: silently
            // dropping the operator's sites would hide the mistake.
            Err(_)
                if !installed.is_empty()
                    && !suite_candidates_from_env().iter().any(|path| path.is_file()) =>
            {
                (None, Suite::without_file())
            }
            Err(error) => return Err(error),
        };
        let file_label = || {
            suite_file
                .as_ref()
                .map(|file| file.display().to_string())
                .unwrap_or_else(|| "the suite (no suite file)".to_string())
        };
        if !self.sites.is_empty() {
            for wanted in &self.sites {
                if !suite.sites.iter().any(|s| &s.id == wanted) {
                    bail!("--site {wanted}: no such site in {}", file_label());
                }
            }
            suite.sites.retain(|s| self.sites.contains(&s.id));
        } else if !self.packs.is_empty() {
            suite.sites.clear();
        }
        for wanted in &self.packs {
            if !installed.iter().any(|(name, _)| name == wanted) {
                bail!("--pack {wanted}: no installed site pack of that name (<extension>/<pack>)");
            }
        }
        let installed: Vec<_> = installed
            .into_iter()
            .filter(|(name, _)| {
                if self.packs.is_empty() {
                    self.sites.is_empty()
                } else {
                    self.packs.contains(name)
                }
            })
            .collect();
        if suite.sites.is_empty() && installed.is_empty() {
            bail!(
                "nothing to run: {} lists no [[sites]] and no installed site pack has a health \
                 check",
                file_label()
            );
        }
        let started_at = Utc::now();
        let dir = match self.output_dir {
            Some(dir) => dir,
            None => default_report_dir(started_at)?,
        };
        refuse_inside_work_tree(&dir, "report")?;
        let capture_dir = match self.capture_dir {
            Some(dir) => std::path::absolute(&dir).unwrap_or(dir),
            None => default_capture_dir(started_at)?,
        };
        refuse_inside_work_tree(&capture_dir, "capture")?;
        if same_or_within(&capture_dir, &dir) {
            bail!(
                "refusing the capture directory {}: it is inside the report directory {}, which \
                 is meant to be shareable",
                capture_dir.display(),
                dir.display()
            );
        }
        create_private_dir(&capture_dir)?;
        let base_dir = agent_browser_profiles::resolve_base_dir()?;
        let runner = ChildRunner {
            ah_exe: std::env::current_exe().context("locating the ah binary")?,
        };
        let mut sites = Vec::with_capacity(suite.sites.len());
        for (index, plan) in suite.sites.iter().enumerate() {
            if index > 0 {
                std::thread::sleep(suite.pacing.delay());
            }
            sites.push(run_site(
                &runner,
                &base_dir,
                plan,
                &suite.pacing,
                &capture_dir.join(&plan.id),
            )?);
        }
        let mut packs = Vec::with_capacity(installed.len());
        let mut skipped_packs = Vec::new();
        for (name, loaded) in installed {
            let started = Utc::now();
            let plan = loaded.map_err(|error| anyhow!("{error}")).and_then(|resolved| {
                crate::browser_site_pack_health::PackPlan::new(
                    &resolved,
                    suite.pack_retries,
                    suite.pack_timeout_secs,
                )
            });
            let plan = match plan {
                Ok(plan) => plan,
                Err(_) => {
                    // The pack no longer loads: it is reported, not run.
                    packs.push(PackCheckReport {
                        id: crate::browser_site_pack_health::pack_check_id(
                            name.split('/').next().unwrap_or(&name),
                            name.split('/').nth(1).unwrap_or_default(),
                        ),
                        pack: name,
                        pack_hash: None,
                        extension_identity: None,
                        source: None,
                        owner: None,
                        profile: None,
                        outcome: Outcome::Error,
                        reason: Some("pack_invalid".into()),
                        approval_request: None,
                        raised: None,
                        retries_allowed: suite.pack_retries,
                        attempts: Vec::new(),
                        started_at: started,
                        wall_ms: 0,
                    });
                    continue;
                }
            };
            if plan.operator_only {
                skipped_packs.push(SkippedPack {
                    pack: plan.qualified.clone(),
                    reason: "operator_only".into(),
                });
                continue;
            }
            if !sites.is_empty() || !packs.is_empty() {
                std::thread::sleep(suite.pacing.delay());
            }
            packs.push(run_pack_check(
                &runner,
                &base_dir,
                &plan,
                &suite.pacing,
                &capture_dir.join(&plan.id),
                &dir,
            )?);
        }
        let report = SuiteReport {
            started_at,
            finished_at: Utc::now(),
            suite_file,
            pacing: suite.pacing,
            sites,
            packs,
            skipped_packs,
        };
        report.write(&dir)?;
        // A run that captured nothing leaves no empty directories behind.
        let _ = fs::remove_dir(&capture_dir);
        Ok((report, dir, capture_dir))
    }
}

/// Whether `path` is `dir` or below it, after both are made absolute.
fn same_or_within(path: &Path, dir: &Path) -> bool {
    let abs = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    abs(path).starts_with(abs(dir))
}

/// Refuse to run (or to install a schedule) under CI or inside an agent
/// session: the suite is the operator's.
pub fn refuse_environment() -> Result<()> {
    if let Some(reason) = refusal_reason(|name| std::env::var(name).ok()) {
        bail!(reason);
    }
    if crate::history_cmd::client::session_credentials_from_env()?.is_some() {
        bail!(
            "refusing to run inside an agent session: the real-site suite is the operator's, \
             run from a terminal"
        );
    }
    Ok(())
}

fn run_site(
    runner: &ChildRunner,
    base_dir: &Path,
    plan: &SitePlan,
    pacing: &Pacing,
    capture_dir: &Path,
) -> Result<SiteReport> {
    let started_at = Utc::now();
    let started = Instant::now();
    let profile = prepare_profile(base_dir, plan)?;
    let script = flow_script(plan, pacing)?;
    let attempts = run_with_retries(
        plan.retries,
        |number| {
            runner.run_attempt(
                plan,
                &profile,
                &script,
                number,
                &capture_dir.join(format!("attempt-{number}")),
            )
        },
        || std::thread::sleep(pacing.retry_delay()),
    );
    // The site's directory goes when no attempt captured anything.
    let _ = fs::remove_dir(capture_dir);
    let last = attempts.last().ok_or_else(|| anyhow!("no attempt ran"))?;
    Ok(SiteReport {
        id: plan.id.clone(),
        class: plan.class,
        mode: plan.mode,
        site: plan.site.clone(),
        profile,
        outcome: last.outcome,
        reason: last.reason.clone(),
        retries_allowed: plan.retries,
        started_at,
        wall_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        attempts,
    })
}

/// The site packs the suite checks, loaded: every installed pack and every
/// pack of a bundled Extension a person enabled
/// ([`ah_extensions::site_pack::checked_site_packs`]).
fn installed_packs() -> Vec<(
    String,
    std::result::Result<ah_extensions::site_pack::ResolvedSitePack, ah_extensions::ExtensionError>,
)> {
    let context = crate::browser_site_pack::pack_context();
    ah_extensions::site_pack::checked_site_packs(&context.store, &context.enabled)
}

/// What a run of the suite covers now: the suite file's site ids (none
/// without a readable file) and the installed site packs' checks
/// (`<extension>/<pack>`, operator-only packs left out). `schedule status`
/// shows them: a pack installed since the schedule was is in its next run.
pub fn scheduled_checks() -> (Vec<String>, Vec<String>) {
    let sites = load_suite()
        .map(|(_, suite)| suite.sites.into_iter().map(|site| site.id).collect())
        .unwrap_or_default();
    let packs = installed_packs()
        .into_iter()
        .filter(|(_, loaded)| {
            !matches!(loaded, Ok(resolved) if resolved.pack.effective_default_mode()
                == agent_browser_profiles::SiteMode::OperatorOnly)
        })
        .map(|(name, _)| name)
        .collect();
    (sites, packs)
}

/// Who asks the SP1 gate for a health check's run, in the audit log and on
/// an approval request it raises.
pub const HEALTH_CHECK_REQUESTER: &str = "ah browser real-sites (site-pack health check)";

/// Write the pack check's profile: `read-only` everywhere, its domains
/// included ([`crate::browser_site_pack_health::PackPlan::site_modes`]).
fn prepare_pack_profile(
    base_dir: &Path,
    plan: &crate::browser_site_pack_health::PackPlan,
) -> Result<String> {
    let name = plan.profile_name();
    agent_browser_profiles::validate_profile_name(&name)?;
    let dir = base_dir.join(&name);
    fs::create_dir_all(dir.join("browsers").join("chromium"))
        .with_context(|| format!("creating the profile {}", dir.display()))?;
    let metadata_path = dir.join(METADATA_FILE_NAME);
    let mut metadata = if metadata_path.exists() {
        ProfileMetadata::read_from(&metadata_path)?
    } else {
        ProfileMetadata {
            profile_name: name.clone(),
            description: Some(
                "Profile of one site pack's health check (ah browser real-sites)".into(),
            ),
            created_by: vec!["ah-cli".into(), "browser real-sites".into()],
            ..ProfileMetadata::default()
        }
    };
    let modes = plan.site_modes();
    SitePolicy::from_config(Some(&modes)).map_err(|err| anyhow!("siteModes: {err}"))?;
    metadata.extra.insert(SITE_MODES_KEY.to_string(), modes);
    metadata.updated_at = Utc::now();
    metadata.write_to(&metadata_path)?;
    Ok(name)
}

/// One installed pack's health check: the SP1 gate first (an unapproved
/// version loads nothing and is reported `error` / `unapproved`, the gate
/// having raised or named its approval request), then up to `retries`
/// retries of [`ChildRunner::run_pack_attempt`], then the ledger and what a
/// broken version raises ([`crate::browser_site_pack_health::record_check`]).
fn run_pack_check(
    runner: &ChildRunner,
    base_dir: &Path,
    plan: &crate::browser_site_pack_health::PackPlan,
    pacing: &Pacing,
    capture_dir: &Path,
    report_dir: &Path,
) -> Result<PackCheckReport> {
    use crate::browser_site_pack_health as health;
    let started_at = Utc::now();
    let started = Instant::now();
    let profile = prepare_pack_profile(base_dir, plan)?;
    let gate = health::block_on(crate::browser_site_pack::gate_as(
        &plan.qualified,
        &plan.script,
        &profile,
        HEALTH_CHECK_REQUESTER,
        false,
    ));
    let (attempts, outcome, reason, approval_request) = match gate {
        Err(refusal) => {
            let reason = match refusal.code {
                crate::browser_site_pack::SITE_PACK_UNAPPROVED => "unapproved",
                // Disabled between the listing and the check.
                crate::browser_site_pack::SITE_PACK_DISABLED => "disabled",
                _ => "pack_invalid",
            };
            (
                Vec::new(),
                Outcome::Error,
                Some(reason.to_string()),
                refusal.request,
            )
        }
        Ok(_) => {
            let attempts = run_with_retries(
                plan.retries,
                |number| {
                    runner.run_pack_attempt(
                        plan,
                        &profile,
                        pacing,
                        number,
                        &capture_dir.join(format!("attempt-{number}")),
                    )
                },
                || std::thread::sleep(pacing.retry_delay()),
            );
            let last = attempts.last().ok_or_else(|| anyhow!("no attempt ran"))?;
            let (outcome, reason) = (last.outcome, last.reason.clone());
            (attempts, outcome, reason, None)
        }
    };
    let _ = fs::remove_dir(capture_dir);
    let checked_at = Utc::now();
    let issues = health::OutboxIssueSink::in_store();
    let repairs = health::DraftRepairSink::from_env()?;
    let raised = match health::record_check(
        &health::ledger_path(),
        &health::CheckResult {
            plan,
            outcome: outcome.as_str(),
            reason: reason.as_deref(),
            at: checked_at,
            report: Some(report_dir),
        },
        &health::Sinks {
            issues: &issues,
            repairs: &repairs,
        },
    ) {
        Ok(raised) => raised,
        Err(error) => {
            // The check itself is still reported; the next run that finds
            // the version broken raises what this one could not.
            eprintln!(
                "site pack {}: recording the health check failed: {error:#}",
                plan.qualified
            );
            None
        }
    };
    ah_extensions::site_pack::append_site_pack_audit(
        &ah_extensions::site_pack::SitePackAuditRecord {
            timestamp: checked_at.to_rfc3339(),
            event: "health_checked".to_string(),
            pack: plan.qualified.clone(),
            pack_hash: Some(plan.hash.clone()),
            script: Some(plan.script.clone()),
            profile: profile.clone(),
            requested_by: HEALTH_CHECK_REQUESTER.to_string(),
            detail: match (&reason, &raised) {
                (Some(reason), Some(raised)) => format!(
                    "{}: {reason}; {} {}{}",
                    outcome.as_str(),
                    raised.kind,
                    raised.id,
                    if raised.new {
                        " raised"
                    } else {
                        " (already raised)"
                    }
                ),
                (Some(reason), None) => format!("{}: {reason}", outcome.as_str()),
                _ => outcome.as_str().to_string(),
            },
            approval_request: approval_request.clone(),
        },
    );
    Ok(PackCheckReport {
        id: plan.id.clone(),
        pack: plan.qualified.clone(),
        pack_hash: Some(plan.hash.clone()),
        extension_identity: Some(plan.extension_identity.clone()),
        source: Some(plan.source.clone()),
        owner: Some(plan.owner.clone()),
        profile: Some(profile),
        outcome,
        reason,
        approval_request,
        raised,
        retries_allowed: plan.retries,
        attempts,
        started_at,
        wall_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
[defaults]
query = "disk"

[pacing]
min_delay_ms = 10
max_delay_ms = 20

[[sites]]
id = "shop-a"
class = "dealer-shop"
start_url = "https://www.shop.example/"
mode = "agent"

[[sites]]
id = "auction"
class = "server-auction"
start_url = "https://auction.example.net/list"
mode = "read-only"
search_url = "https://auction.example.net/list?q={query}"
retries = 0
"#;

    #[test]
    fn a_suite_file_gets_its_defaults() {
        let suite = SuiteFile::parse(SAMPLE).unwrap().validate().unwrap();
        let shop = &suite.sites[0];
        assert_eq!(shop.site, "shop.example");
        assert_eq!(shop.retries, DEFAULT_RETRIES);
        assert_eq!(shop.results, DEFAULT_RESULTS);
        assert_eq!(shop.query, "disk");
        assert_eq!(shop.profile_name(), "real-sites-shop-a");
        assert_eq!(suite.sites[1].retries, 0);
        assert_eq!(suite.pacing.min_delay_ms, 10);
    }

    #[test]
    fn a_suite_file_with_a_mistake_is_refused() {
        let cases = [
            (
                "operator-only mode",
                SAMPLE.replace("mode = \"agent\"", "mode = \"operator-only\""),
            ),
            (
                "unknown key",
                SAMPLE.replace("mode = \"agent\"", "mode = \"agent\"\nsubmit = true"),
            ),
            (
                "retries past the cap",
                SAMPLE.replace("retries = 0", "retries = 9"),
            ),
            (
                "search on another site",
                SAMPLE.replace("auction.example.net/list?q", "other.example/list?q"),
            ),
            ("no {query}", SAMPLE.replace("q={query}", "q=x")),
            (
                "bad id",
                SAMPLE.replace("id = \"shop-a\"", "id = \"Shop A\""),
            ),
            (
                "duplicate id",
                SAMPLE.replace("id = \"auction\"", "id = \"shop-a\""),
            ),
            (
                "not http",
                SAMPLE.replace("https://www.shop.example/", "file:///etc/passwd"),
            ),
            ("unknown class", SAMPLE.replace("dealer-shop", "bank")),
            (
                "an attempt longer than the host runs a script",
                SAMPLE.replace("retries = 0", "retries = 0\ntimeout_secs = 301"),
            ),
        ];
        for (what, text) in cases {
            let result = SuiteFile::parse(&text).and_then(SuiteFile::validate);
            assert!(result.is_err(), "{what} should be refused");
        }
        assert!(
            SuiteFile::parse(&SAMPLE.replace("id = \"shop-a\"", "id = \"pack-shop\""))
                .and_then(SuiteFile::validate)
                .is_err(),
            "a site id in the pack checks' namespace"
        );
        assert!(
            SuiteFile::parse("[defaults]\nretries = 4\n").unwrap().validate().is_err(),
            "retries past the cap, for the packs"
        );
    }

    #[test]
    fn a_suite_file_without_sites_sets_the_pack_checks_defaults() {
        let suite = SuiteFile::parse("[defaults]\nretries = 2\ntimeout_secs = 60\n")
            .unwrap()
            .validate()
            .unwrap();
        assert!(suite.sites.is_empty());
        assert_eq!((suite.pack_retries, suite.pack_timeout_secs), (2, 60));
        let none = Suite::without_file();
        assert!(none.sites.is_empty());
        assert_eq!(
            (none.pack_retries, none.pack_timeout_secs),
            (DEFAULT_RETRIES, DEFAULT_TIMEOUT_SECS)
        );
    }

    #[test]
    fn a_pack_run_is_judged_by_its_envelope() {
        let ok = |payload: Value| json!({ "status": "ok", "result": { "payload": payload }, "error": null });
        assert_eq!(
            pack_run_verdict(Some(0), Some(&ok(json!({ "items": 2 })))),
            PackRunVerdict::Passed
        );
        assert_eq!(
            pack_run_verdict(
                Some(0),
                Some(&ok(json!({ "healthy": false, "reason": "grid_changed" })))
            ),
            PackRunVerdict::Failed("grid_changed".into())
        );
        assert_eq!(
            pack_run_verdict(
                Some(0),
                Some(&ok(
                    json!({ "healthy": false, "reason": "a sentence with spaces" })
                ))
            ),
            PackRunVerdict::Failed("reported_unhealthy".into()),
            "a reason that is no token is not copied"
        );
        let failed = |code: &str, events: Value| json!({ "status": "error", "error": { "code": code, "message": "m" }, "events": events });
        for (code, reason) in [
            ("EVAL_ERROR", "script_failed"),
            ("SELECTOR_NOT_FOUND", "selector_not_found"),
            ("NAVIGATION_FAILED", "navigation_failed"),
            ("TIMEOUT", "timeout"),
            ("SITE_MODE_REFUSED", "site_mode_refused"),
            ("HANDOFF_UNAVAILABLE", "handoff_requested"),
        ] {
            assert_eq!(
                pack_run_verdict(Some(1), Some(&failed(code, json!([])))),
                PackRunVerdict::Failed(reason.into()),
                "{code}"
            );
        }
        assert_eq!(
            pack_run_verdict(
                Some(1),
                Some(&failed(
                    "SITE_MODE_REFUSED",
                    json!([{ "type": "site_mode_refused", "reason": "outside-pack-domains" }])
                ))
            ),
            PackRunVerdict::Failed("outside_pack_domains".into())
        );
        // The host or the run, not the pack: never counted against it.
        for code in [
            "PROFILE_BUSY",
            "PROFILE_NOT_READY",
            "INTERNAL",
            "INVALID_ARGUMENT",
        ] {
            assert_eq!(
                pack_run_verdict(Some(1), Some(&failed(code, json!([])))),
                PackRunVerdict::Unjudged("run_failed".into()),
                "{code}"
            );
        }
        assert_eq!(
            pack_run_verdict(Some(1), None),
            PackRunVerdict::Unjudged("no_envelope".into())
        );
        assert_eq!(
            pack_run_verdict(None, None),
            PackRunVerdict::Unjudged("killed".into())
        );
    }

    #[test]
    fn a_broken_pack_is_not_retried_and_a_block_is_within_the_bound() {
        let attempt = |outcome: Outcome| AttemptReport {
            attempt: 1,
            started_at: Utc::now(),
            wall_ms: 0,
            outcome,
            reason: None,
            exit_code: Some(0),
            error_code: None,
            steps: Vec::new(),
            results_found: 0,
            results_opened: 0,
            listings: Vec::new(),
            captures: 0,
        };
        for (outcome, retries, expected) in [
            (Outcome::Broken, 3, 1),
            (Outcome::Challenge, 3, 1),
            (Outcome::Block, 2, 3),
            (Outcome::Block, 0, 1),
        ] {
            let mut pauses = 0;
            let attempts = run_with_retries(retries, |_| attempt(outcome), || pauses += 1);
            assert_eq!(
                attempts.len(),
                expected,
                "{outcome:?} with {retries} retries"
            );
            assert_eq!(pauses, expected - 1);
        }
    }

    #[test]
    fn a_health_flow_script_judges_without_capturing() {
        let pacing = SuiteFile::parse("").unwrap().validate().unwrap().pacing;
        let url = Url::parse("https://shop.example/catalog").unwrap();
        let start = health_flow_script(Some(&url), "start", &pacing, 60).unwrap();
        assert!(start.contains("\"health\":\"start\"") && start.contains("shop.example/catalog"));
        assert!(start.contains("\"capture\":false"));
        let after = health_flow_script(None, "after", &pacing, 60).unwrap();
        assert!(after.contains("\"health\":\"after\"") && after.contains("\"start_url\":null"));
    }

    /// The page a pack's script left is judged in the pack's run
    /// (`--pack-after`) and read back from its `site_pack_after` event; an
    /// event without a result, or none, is no judgement.
    #[test]
    fn the_pack_after_judgement_is_read_from_the_runs_event() {
        let envelope = json!({ "events": [
            { "type": "console", "text": "x" },
            { "type": "site_pack_after", "result": { "outcome": "challenge", "reason": "captcha" } },
        ]});
        assert_eq!(
            pack_after_payload(&envelope),
            Some(json!({ "outcome": "challenge", "reason": "captcha" }))
        );
        let failed = json!({ "events": [
            { "type": "site_pack_after", "error": { "code": "EVAL_ERROR" } },
        ]});
        assert_eq!(pack_after_payload(&failed), None);
        assert_eq!(pack_after_payload(&json!({ "events": [] })), None);
        assert_eq!(pack_after_payload(&json!({})), None);
    }

    #[test]
    fn the_suite_file_is_looked_up_in_user_configuration_only() {
        let home = Path::new("/home/u/.ah");
        assert_eq!(
            suite_candidates(
                Some(home),
                Path::new("/c/config.toml"),
                Path::new("/x/config.toml")
            ),
            vec![home.join(SUITE_FILE_NAME)]
        );
        assert_eq!(
            suite_candidates(
                None,
                Path::new("/c/config.toml"),
                Path::new("/x/config.toml")
            ),
            vec![
                PathBuf::from("/c").join(SUITE_FILE_NAME),
                PathBuf::from("/x").join(SUITE_FILE_NAME)
            ]
        );
        assert_eq!(
            suite_candidates(
                None,
                Path::new("/c/config.toml"),
                Path::new("/c/config.toml")
            )
            .len(),
            1
        );
    }

    #[test]
    fn a_path_below_or_linked_into_a_work_tree_is_inside_it() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let repo = root.join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(repo.join("sub")).unwrap();
        fs::create_dir_all(root.join("outside")).unwrap();
        // A directory that does not exist yet, below the work tree.
        assert_eq!(
            enclosing_git_work_tree(&repo.join("sub/not/yet")),
            Some(repo.clone())
        );
        assert_eq!(enclosing_git_work_tree(&root.join("outside/not/yet")), None);
        // A symbolic link into the work tree, followed by a missing tail.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(repo.join("sub"), root.join("outside/link")).unwrap();
            assert_eq!(
                enclosing_git_work_tree(&root.join("outside/link/reports/x")),
                Some(repo.clone())
            );
        }
    }

    #[test]
    fn ci_refuses_the_suite() {
        assert!(refusal_reason(|n| (n == "CI").then(|| "true".to_string())).is_some());
        assert!(refusal_reason(|n| (n == "GITHUB_ACTIONS").then(|| "1".to_string())).is_some());
        assert!(refusal_reason(|n| (n == "CI").then(String::new)).is_none());
        assert!(refusal_reason(|_| None).is_none());
    }

    fn attempt(outcome: Outcome) -> AttemptReport {
        let mut report = attempt_from_envelope(1, Utc::now(), Duration::ZERO, None, None);
        report.outcome = outcome;
        report
    }

    #[test]
    fn a_block_is_retried_only_as_configured_and_a_challenge_never() {
        for retries in 0..=MAX_RETRIES {
            let mut pauses = 0;
            let attempts = run_with_retries(retries, |_| attempt(Outcome::Block), || pauses += 1);
            assert_eq!(attempts.len() as u32, retries + 1);
            assert_eq!(pauses, retries);
        }
        let attempts = run_with_retries(3, |_| attempt(Outcome::Challenge), || {});
        assert_eq!(attempts.len(), 1);
        let attempts = run_with_retries(
            3,
            |n| {
                attempt(if n == 1 {
                    Outcome::Block
                } else {
                    Outcome::Pass
                })
            },
            || {},
        );
        assert_eq!(attempts.len(), 2);
    }

    #[test]
    fn only_tokens_and_numbers_of_a_step_reach_the_report() {
        let envelope = json!({
            "result": { "payload": {
                "outcome": "pass",
                "reason": "a listing title with spaces",
                "steps": [{ "kind": "result", "status": 200, "ms": 5, "title": "Listing", "url": "https://x/1", "net_error": "has space" }],
                "results_found": 4,
                "results_opened": 1
            }}
        });
        let report = attempt_from_envelope(1, Utc::now(), Duration::ZERO, Some(0), Some(&envelope));
        assert_eq!(report.outcome, Outcome::Pass);
        assert_eq!(report.reason, None);
        assert_eq!(
            report.steps,
            vec![json!({ "kind": "result", "status": 200, "ms": 5 })]
        );
        assert_eq!(report.results_found, 4);
    }

    #[test]
    fn a_failed_run_is_an_error_with_its_code() {
        let timeout = attempt_from_envelope(1, Utc::now(), Duration::ZERO, Some(124), None);
        assert_eq!(
            (timeout.outcome, timeout.reason.as_deref()),
            (Outcome::Error, Some("timeout"))
        );
        let refused = json!({ "error": { "code": "SITE_MODE_REFUSED", "message": "refused GET https://x/listing" } });
        let refused = attempt_from_envelope(1, Utc::now(), Duration::ZERO, Some(1), Some(&refused));
        assert_eq!(refused.reason.as_deref(), Some("site_mode_refused"));
    }

    #[test]
    fn a_listing_reaches_the_report_as_booleans_and_tokens_only() {
        let envelope = json!({
            "result": { "payload": {
                "outcome": "pass",
                "steps": [],
                "listings": [
                    { "index": 0, "detected_by": "schema_org", "price_readable": true,
                      "price_via": "schema_org", "availability_readable": true,
                      "availability_via": "selector", "availability": "in_stock",
                      "captured": true, "price": "EUR 98765.43", "title": "Listing", "url": "https://x/1",
                      "snapshot": { "price_text": "98765.43" } },
                    { "index": 1, "detected_by": "a page title", "price_readable": "yes",
                      "availability": "In stock now", "availability_readable": false },
                    { "detected_by": "selector" }
                ]
            }}
        });
        let report = attempt_from_envelope(1, Utc::now(), Duration::ZERO, Some(0), Some(&envelope));
        assert_eq!(
            report.listings.len(),
            2,
            "an entry without an index is dropped"
        );
        let first = &report.listings[0];
        assert!(
            first.readable() && !first.captured,
            "captured comes from the disk only"
        );
        assert_eq!(first.availability, "in_stock");
        let second = &report.listings[1];
        assert_eq!(second.detected_by, None);
        assert!(!second.price_readable, "a non-boolean is not readable");
        assert_eq!(second.availability, "unknown");
        let text = serde_json::to_string(&report).unwrap();
        for leak in [
            "EUR",
            "98765",
            "Listing",
            "https://x",
            "snapshot",
            "In stock now",
        ] {
            assert!(!text.contains(leak), "{leak} reached the report: {text}");
        }
        assert_eq!(report.readable_listings(), 1);
    }

    #[test]
    fn an_error_that_judged_the_listings_is_not_retried() {
        for reason in JUDGED_REASONS {
            let mut report = attempt(Outcome::Error);
            report.reason = Some((*reason).to_string());
            let attempts = run_with_retries(3, |_| report.clone(), || {});
            assert_eq!(attempts.len(), 1, "{reason} was retried");
        }
        let mut timeout = attempt(Outcome::Error);
        timeout.reason = Some("timeout".into());
        assert!(timeout.retryable(), "a timeout is still retried");
    }

    #[test]
    fn captures_are_counted_from_the_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let mut report = attempt(Outcome::Pass);
        let listing = |index| ListingReport {
            index,
            detected_by: Some("schema_org".into()),
            price_readable: true,
            price_via: None,
            availability_readable: true,
            availability_via: None,
            availability: "unknown".into(),
            captured: true,
        };
        report.listings = vec![listing(0), listing(2)];
        fs::write(tmp.path().join("listing-0.png"), b"png").unwrap();
        fs::write(tmp.path().join("listing-0.json"), b"{}").unwrap();
        fs::write(tmp.path().join("listing-2.json"), b"{}").unwrap();
        report.record_captures(tmp.path());
        assert_eq!(report.captures, 1);
        assert!(report.listings[0].captured && !report.listings[1].captured);
    }

    #[cfg(unix)]
    #[test]
    fn a_private_tree_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("captures/run/site");
        create_private_dir(&dir).unwrap();
        fs::create_dir_all(dir.join("attempt-1")).unwrap();
        fs::write(dir.join("attempt-1/listing-0.png"), b"png").unwrap();
        fs::set_permissions(
            dir.join("attempt-1/listing-0.png"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        restrict_tree(&tmp.path().join("captures")).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        for d in [
            "captures",
            "captures/run",
            "captures/run/site",
            "captures/run/site/attempt-1",
        ] {
            assert_eq!(mode(&tmp.path().join(d)), 0o700, "{d}");
        }
        assert_eq!(mode(&dir.join("attempt-1/listing-0.png")), 0o600);
    }

    #[test]
    fn listing_selectors_are_one_line_of_sane_length() {
        let ok = SAMPLE.replace(
            "retries = 0",
            "retries = 0\nlisting_selector = \" .lot-detail \"\nprice_selector = \".price\"",
        );
        let suite = SuiteFile::parse(&ok).unwrap().validate().unwrap();
        assert_eq!(
            suite.sites[1].listing_selector.as_deref(),
            Some(".lot-detail")
        );
        assert_eq!(suite.sites[1].price_selector.as_deref(), Some(".price"));
        for bad in [
            "\"\"".to_string(),
            "\"   \"".to_string(),
            format!("\"{}\"", "a".repeat(MAX_SELECTOR_CHARS + 1)),
        ] {
            let text = SAMPLE.replace(
                "retries = 0",
                &format!("retries = 0\navailability_selector = {bad}"),
            );
            assert!(
                SuiteFile::parse(&text).and_then(SuiteFile::validate).is_err(),
                "{bad} should be refused"
            );
        }
    }

    #[test]
    fn a_console_site_signs_in_on_its_own_site_and_reads_read_only() {
        let console = SAMPLE.replace(
            "class = \"server-auction\"",
            "class = \"hosting-console\"\nsign_in_url = \"https://auction.example.net/login\"",
        );
        let suite = SuiteFile::parse(&console).unwrap().validate().unwrap();
        let plan = &suite.sites[1];
        assert_eq!(plan.class, SiteClass::HostingConsole);
        assert_eq!(plan.mode, FlowMode::ReadOnly);
        // The site the sign-in widens (in the Electron host's memory, while
        // the person signs in) is the site's own entry of the profile, and
        // that entry is read-only: the only kind the host lets a sign-in
        // widen. Every other site stays read-only by default.
        let modes = profile_site_modes(plan);
        let entries = modes["sites"].as_array().unwrap();
        assert_eq!(entries.len(), 1, "{modes}");
        assert_eq!(entries[0]["site"], sign_in_widened_site(plan));
        assert_eq!(entries[0]["mode"], "read-only");
        assert_eq!(modes["default"], "read-only");
        let login = Url::parse("https://auction.example.net/login").unwrap();
        let reading = SitePolicy::from_config(Some(&modes)).unwrap();
        assert!(
            !reading.permits(&login, "POST"),
            "the suite reads the console read-only"
        );
        let elsewhere = console.replace(
            "https://auction.example.net/login",
            "https://sso.other.example/login",
        );
        assert!(
            SuiteFile::parse(&elsewhere).and_then(SuiteFile::validate).is_err(),
            "a sign-in page on another site is refused"
        );
    }

    /// The sign-in judges the console by loading its start page with the
    /// suite's own flow (`signInCheck`), not by where the person left the
    /// page; the person has the run less its margin.
    #[test]
    fn a_sign_in_checks_the_start_page_with_the_suites_flow() {
        let console = SAMPLE.replace(
            "class = \"server-auction\"",
            "class = \"hosting-console\"\nsign_in_url = \"https://auction.example.net/login\"",
        );
        let suite = SuiteFile::parse(&console).unwrap().validate().unwrap();
        let plan = &suite.sites[1];
        let script = sign_in_script(
            plan,
            plan.sign_in_url.as_ref().unwrap(),
            "real-sites-auction",
            &suite.pacing,
            1770,
        )
        .unwrap();
        assert!(
            script.starts_with(FLOW_SCRIPT),
            "the suite's flow comes first"
        );
        let cfg_line = script
            .lines()
            .find_map(|line| line.strip_prefix("const CFG = Object.freeze("))
            .and_then(|rest| rest.strip_suffix(");"))
            .expect("the sign-in's config");
        let cfg: Value = serde_json::from_str(cfg_line).unwrap();
        assert_eq!(cfg["sign_in_url"], "https://auction.example.net/login");
        assert_eq!(cfg["expires_in_secs"], 1770);
        assert_eq!(cfg["check"]["sign_in_check"], true);
        assert_eq!(cfg["check"]["start_url"], plan.start_url.as_str());
        assert_eq!(cfg["check"]["site"], plan.site);
        assert!(script.contains("globalThis.ahRealSiteFlow(Object.freeze(CFG.check))"));
        // No path rule of its own: the flow's is the only one.
        assert!(!SIGN_IN_SCRIPT.contains("SIGN_IN"), "{SIGN_IN_SCRIPT}");
    }

    /// Only a run that reported `signed_in: true` signed the site in; any
    /// other result is not signed in, with a known reason.
    #[test]
    fn a_sign_in_outcome_is_signed_in_only_when_the_check_passed() {
        let outcome = |value: Value| SignInOutcome::from_result(Some(&value));
        assert_eq!(
            outcome(json!({ "signed_in": true, "reason": null })),
            SignInOutcome {
                signed_in: true,
                reason: None,
                landed_host: None
            }
        );
        for reason in SIGN_IN_REASONS {
            assert_eq!(
                outcome(json!({ "signed_in": false, "reason": reason })),
                SignInOutcome {
                    signed_in: false,
                    reason: Some(reason.to_string()),
                    landed_host: None
                }
            );
        }
        for result in [
            json!({ "signed_in": false, "reason": "something the page said" }),
            json!({ "signed_in": "true" }),
            json!(null),
        ] {
            assert_eq!(
                outcome(result.clone()),
                SignInOutcome {
                    signed_in: false,
                    reason: Some("start_page_failed".into()),
                    landed_host: None
                },
                "{result}"
            );
        }
        assert!(!SignInOutcome::from_result(None).signed_in);
    }

    /// A start page that opened on another host tells the operator to
    /// point `start_url` at the console's own host, naming the host it
    /// opened on when that is a plain host name; no other reason gets a
    /// hint, and a host the page made up is not repeated.
    #[test]
    fn a_sign_in_that_left_its_start_host_says_to_point_start_url_at_the_console() {
        let outcome = |value: Value| SignInOutcome::from_result(Some(&value));
        let left = outcome(json!({
            "signed_in": false,
            "reason": "left_the_start_page",
            "landed_host": "account.example.net",
        }));
        assert_eq!(left.landed_host.as_deref(), Some("account.example.net"));
        let hint = sign_in_hint(
            "left_the_start_page",
            "https://auction.example.net/console",
            left.landed_host.as_deref(),
        )
        .expect("a hint");
        assert_eq!(
            hint,
            "its start_url https://auction.example.net/console opened on account.example.net, \
             another host than its own; set start_url in browser-real-sites.toml to a page of \
             the console's own host (a page on account.example.net, if that is the console), \
             then run the sign-in again"
        );
        for made_up in [
            json!("evil.example\n\u{1b}[2J"),
            json!("Account.Example.Net"),
            json!("a".repeat(254)),
            json!(42),
        ] {
            let result = outcome(json!({
                "signed_in": false,
                "reason": "left_the_start_page",
                "landed_host": made_up,
            }));
            assert_eq!(result.landed_host, None, "{made_up}");
        }
        let unnamed = sign_in_hint("left_the_start_page", "https://a.example/", None).unwrap();
        assert!(
            unnamed.contains("opened on another host; set start_url"),
            "{unnamed}"
        );
        // Only that reason, and only its result's host.
        let other = outcome(json!({
            "signed_in": false,
            "reason": "still_on_sign_in",
            "landed_host": "account.example.net",
        }));
        assert_eq!(other.landed_host, None);
        for reason in SIGN_IN_REASONS.iter().filter(|r| **r != "left_the_start_page") {
            assert_eq!(
                sign_in_hint(reason, "https://a.example/", None),
                None,
                "{reason}"
            );
        }
    }

    #[test]
    fn listings_on_the_results_page_need_a_listing_selector() {
        let without = SAMPLE.replace("retries = 0", "retries = 0\nlistings_on_results = true");
        assert!(SuiteFile::parse(&without).and_then(SuiteFile::validate).is_err());
        let with = SAMPLE.replace(
            "retries = 0",
            "retries = 0\nlistings_on_results = true\nlisting_selector = \".lot\"",
        );
        let suite = SuiteFile::parse(&with).unwrap().validate().unwrap();
        assert!(suite.sites[1].listings_on_results && !suite.sites[0].listings_on_results);
    }

    #[test]
    fn the_capture_directory_is_never_inside_the_report_directory() {
        assert!(same_or_within(
            Path::new("/r/report/captures"),
            Path::new("/r/report")
        ));
        assert!(same_or_within(
            Path::new("/r/report"),
            Path::new("/r/report")
        ));
        assert!(!same_or_within(
            Path::new("/r/captures"),
            Path::new("/r/report")
        ));
    }

    /// `(pid, start time)` of this process, and of one that has exited.
    fn alive_and_dead_owners() -> (Value, Value) {
        let me = std::process::id();
        let me_started = ah_automation_sessions::read_process_info(me).unwrap().unwrap().start_time;
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        let started = ah_automation_sessions::read_process_info(child.id())
            .unwrap()
            .unwrap()
            .start_time;
        let dead = json!({ "pid": child.id(), "pidStartTime": started });
        child.kill().unwrap();
        child.wait().unwrap();
        (json!({ "pid": me, "pidStartTime": me_started }), dead)
    }

    /// The `siteModes` an earlier version's sign-in (commit 1737e24c94)
    /// wrote with its [`SIGN_IN_PENDING_KEY`] record: the site `agent`.
    /// The sign-in writes neither any more; the tests write them to show
    /// such a profile is still put right.
    fn sign_in_site_modes(plan: &SitePlan) -> Value {
        site_modes_with(
            plan,
            FlowMode::Agent,
            "ah browser real-sites sign-in (the person signs in)",
        )
    }

    fn site_modes_of(dir: &Path) -> Value {
        let metadata = ProfileMetadata::read_from(dir.join(METADATA_FILE_NAME)).unwrap();
        let mut out = json!({ "siteModes": metadata.extra.get(SITE_MODES_KEY).cloned() });
        if let Some(pending) = metadata.extra.get(SIGN_IN_PENDING_KEY) {
            out["pending"] = pending.clone();
        }
        out
    }

    /// A sign-in killed while its site was widened to `agent` (here: its
    /// record names a process that has exited) is put back to the
    /// configured mode by the next reader; a running sign-in's is not; an
    /// unreadable record falls back to all read-only.
    #[test]
    fn an_interrupted_sign_in_is_restored_to_the_configured_mode() {
        let console = SAMPLE.replace(
            "class = \"server-auction\"",
            "class = \"hosting-console\"\nsign_in_url = \"https://auction.example.net/login\"",
        );
        let suite = SuiteFile::parse(&console).unwrap().validate().unwrap();
        let plan = &suite.sites[1];
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join(plan.profile_name());
        let login = Url::parse("https://auction.example.net/login").unwrap();
        let posts = |dir: &Path| {
            let modes = site_modes_of(dir)["siteModes"].clone();
            SitePolicy::from_config(Some(&modes)).unwrap().permits(&login, "POST")
        };
        let (alive, dead) = alive_and_dead_owners();
        let widen = |owner: &Value, restore: Value| {
            let mut pending = owner.clone();
            pending["restoreSiteModes"] = restore;
            write_profile_modes(base.path(), plan, sign_in_site_modes(plan), Some(pending))
                .unwrap();
        };

        // Nothing pending: nothing to do.
        prepare_profile(base.path(), plan).unwrap();
        assert!(!restore_interrupted_sign_in(&dir).unwrap());
        assert!(!posts(&dir));

        // The sign-in is still running: its widened mode stays.
        widen(&alive, profile_site_modes(plan));
        assert!(!restore_interrupted_sign_in(&dir).unwrap());
        assert!(
            posts(&dir),
            "a running sign-in keeps the person's form working"
        );

        // The sign-in died: the configured mode is back, the record gone.
        widen(&dead, profile_site_modes(plan));
        assert!(posts(&dir));
        assert!(restore_interrupted_sign_in(&dir).unwrap());
        let after = site_modes_of(&dir);
        assert!(
            !posts(&dir),
            "a killed sign-in left the site writable: {after}"
        );
        assert_eq!(after["siteModes"], profile_site_modes(plan));
        assert!(after.get("pending").is_none(), "{after}");
        assert!(!restore_interrupted_sign_in(&dir).unwrap());

        // An unreadable record: everything read-only.
        widen(&dead, json!({ "default": "bogus" }));
        assert!(restore_interrupted_sign_in(&dir).unwrap());
        assert_eq!(
            site_modes_of(&dir)["siteModes"],
            json!({ "default": "read-only" })
        );
        assert!(!posts(&dir));

        // The suite's own profile preparation clears a record too.
        widen(&dead, profile_site_modes(plan));
        prepare_profile(base.path(), plan).unwrap();
        assert!(site_modes_of(&dir).get("pending").is_none());
        assert!(!posts(&dir));
    }

    #[test]
    fn the_profile_is_read_only_around_the_site() {
        let suite = SuiteFile::parse(SAMPLE).unwrap().validate().unwrap();
        let policy = SitePolicy::from_config(Some(&profile_site_modes(&suite.sites[0]))).unwrap();
        let on_site = Url::parse("https://www.shop.example/basket").unwrap();
        let elsewhere = Url::parse("https://tracker.example/collect").unwrap();
        assert!(
            policy.permits(&on_site, "POST"),
            "the site's own mode is agent"
        );
        assert!(!policy.permits(&elsewhere, "POST"));
        assert!(policy.permits(&elsewhere, "GET"));
        let policy = SitePolicy::from_config(Some(&profile_site_modes(&suite.sites[1]))).unwrap();
        let auction = Url::parse("https://auction.example.net/bid").unwrap();
        assert!(!policy.permits(&auction, "POST"));
    }
}
