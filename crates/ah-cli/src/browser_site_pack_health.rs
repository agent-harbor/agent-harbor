// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Site-pack health checks: what the real-site suite does with an installed
//! pack's `health_check` (SITE-AREQ5 in `specs/Extensions.md` § "Site
//! packs", "Health checks (SP3)"; BRW-AREQ1 in
//! `specs/Browser-Automation/Browser-Command.md` § "Site packs' health
//! checks").
//!
//! `ah browser real-sites` ([`crate::browser_real_sites`]) runs each installed
//! pack's health check on the suite's own schedule and classifies it `pass`,
//! `challenge`, `block` or `broken` (or `error` when it could not be judged).
//! This module owns what happens around that run:
//!
//! - [`PackPlan`]: the check of one installed pack, planned from the pack's
//!   descriptor and the suite's defaults (retries, timeout);
//! - [`owner_of`]: who repairs a broken pack — its **publisher** (a bundled
//!   pack's, Agent Harbor; a Marketplace or organization-registry pack's, the
//!   publisher whose signature verified at install) or the **workspace** that
//!   wrote it (an unsigned local install, recorded with the directory it was
//!   added from, `ExtensionProvenance::source_dir`);
//! - [`record_check`]: the health ledger (`<Extensions store>/site-pack-health.json`)
//!   and the one action a broken version raises, deduplicated across runs:
//!   a [`PublisherIssue`] through a [`PublisherIssueSink`], or a
//!   [`RepairTask`] through a [`RepairTaskSink`];
//! - the two sinks this build ships: [`OutboxIssueSink`] (a local outbox per
//!   publisher; nothing is sent over a network) and [`DraftRepairSink`] (a
//!   task draft in the daemon's database for the workspace, which a person
//!   launches like any other draft).
//!
//! A repair task never runs a pack: its fix is a new pack version, and a new
//! version runs only after a person approved it (SITE-AREQ3; the SP1 gate in
//! [`crate::browser_site_pack`]), which the next health check asks for.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use ah_extensions::provenance::{ExtensionProvenance, InstallSource};
use ah_extensions::site_pack::{ResolvedSitePack, SitePackSource};
use anyhow::{Context as _, Result, anyhow};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use url::Url;

/// The health ledger's basename, in the Extensions store root.
pub const HEALTH_LEDGER: &str = "site-pack-health.json";

/// The publisher-issue outbox's basename, in the Extensions store root.
pub const ISSUE_OUTBOX: &str = "site-pack-issues";

/// The publisher a bundled pack's issues go to.
pub const BUNDLED_PUBLISHER: &str = "agent-harbor";

/// The prefix of a pack check's id (`pack-<extension>-<pack>`), which names
/// its profile (`real-sites-pack-…`) and its report file.
pub const PACK_ID_PREFIX: &str = "pack-";

// ---------------------------------------------------------------------------
// Owners
// ---------------------------------------------------------------------------

/// Who repairs a broken pack (SITE-AREQ5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PackOwner {
    /// A bundled or Marketplace (or organization-registry) pack: an issue
    /// goes to this publisher.
    Publisher { publisher: String },
    /// A pack a workspace wrote and installed from its own directory: a
    /// repair task goes to the workspace.
    Workspace {
        /// The workspace: the git work tree holding `source_dir`, else
        /// `source_dir` itself.
        workspace: PathBuf,
        /// The directory the Extension was installed from.
        source_dir: PathBuf,
    },
    /// Neither is known: a hand-placed Extension, an install that predates
    /// the recorded source, or a Marketplace install whose bytes changed
    /// since it verified. The report says so and nothing is raised.
    Unknown,
}

/// The owner of `resolved` (module docs).
pub fn owner_of(resolved: &ResolvedSitePack) -> PackOwner {
    match &resolved.source {
        SitePackSource::Bundled => PackOwner::Publisher {
            publisher: BUNDLED_PUBLISHER.to_string(),
        },
        SitePackSource::Marketplace { publisher } => PackOwner::Publisher {
            publisher: publisher.clone(),
        },
        SitePackSource::Unsigned => match ExtensionProvenance::load_from_store_dir(&resolved.dir) {
            Some(ExtensionProvenance {
                source: InstallSource::LocalFile,
                source_dir: Some(source_dir),
                ..
            }) => PackOwner::Workspace {
                workspace: crate::browser_real_sites::enclosing_git_work_tree(&source_dir)
                    .unwrap_or_else(|| source_dir.clone()),
                source_dir,
            },
            _ => PackOwner::Unknown,
        },
    }
}

// ---------------------------------------------------------------------------
// Plans
// ---------------------------------------------------------------------------

/// The health check of one installed pack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackPlan {
    /// `pack-<extension>-<pack>`: the report file's and profile's name.
    pub id: String,
    /// `<extension>/<pack>`.
    pub qualified: String,
    /// The pack's content hash (the version a person approves).
    pub hash: String,
    /// The Extension's version identity.
    pub extension_identity: String,
    /// `bundled`, `marketplace` or `unsigned`.
    pub source: String,
    pub owner: PackOwner,
    /// The health check's script, one of the pack's scripts.
    pub script: String,
    /// The page the check starts on.
    pub url: Url,
    /// The pack's declared domains, normalized.
    pub domains: Vec<String>,
    /// The pack's default mode is `operator-only`: agents may not use the
    /// site, so its health check does not run in the browser.
    pub operator_only: bool,
    pub retries: u32,
    pub timeout_secs: u64,
}

impl PackPlan {
    /// Plan the check of `resolved` with the suite's `retries` and
    /// `timeout_secs`.
    pub fn new(resolved: &ResolvedSitePack, retries: u32, timeout_secs: u64) -> Result<Self> {
        let mut url = Url::parse(&resolved.pack.health_check.url).with_context(|| {
            format!(
                "site pack {}: health_check.url is not a URL",
                resolved.qualified_name()
            )
        })?;
        let mut domains = resolved.pack.normalized_domains();
        // Test-only: the check's page and the pack's confinement moved to a
        // loopback fixture (refused outside the test harness), never by
        // editing the shipped pack.
        if let Some(origin) =
            crate::browser_site_pack::test_site_pack_redirect(&resolved.qualified_name())
                .map_err(|message| anyhow::anyhow!(message))?
        {
            url = Url::parse(
                &crate::browser_site_pack::redirected_url(url.as_str(), &origin)
                    .map_err(|message| anyhow::anyhow!(message))?,
            )?;
            domains =
                vec![origin.host_str().unwrap_or_default().trim_matches(['[', ']']).to_string()];
        }
        Ok(Self {
            id: pack_check_id(&resolved.extension, &resolved.pack.name),
            qualified: resolved.qualified_name(),
            hash: resolved.hash.clone(),
            extension_identity: resolved.extension_identity.clone(),
            source: resolved.source.label().to_string(),
            owner: owner_of(resolved),
            script: resolved.pack.health_check.script.clone(),
            url,
            domains,
            operator_only: resolved.pack.effective_default_mode()
                == agent_browser_profiles::SiteMode::OperatorOnly,
            retries,
            timeout_secs,
        })
    }

    /// The suite profile the check runs in (`real-sites-pack-…`).
    pub fn profile_name(&self) -> String {
        format!("{}{}", crate::browser_real_sites::PROFILE_PREFIX, self.id)
    }

    /// The profile's `siteModes`: `read-only` everywhere, the pack's
    /// declared domains included. A health check is a read-only flow
    /// (BRW-AREQ1), so the Electron host refuses any unsafe request the
    /// pack's script or its pages would send, whatever mode the pack's terms
    /// posture would allow an agent.
    pub fn site_modes(&self) -> serde_json::Value {
        serde_json::json!({
            "default": "read-only",
            "sites": self.domains.iter().map(|domain| serde_json::json!({
                "site": domain,
                "mode": "read-only",
                "note": "ah browser real-sites (site-pack health check)",
            })).collect::<Vec<_>>(),
        })
    }
}

/// The longest pack check id: its profile, `real-sites-<id>`, stays within
/// a profile name's 63 characters.
const MAX_PACK_ID: usize = 52;

/// `pack-<extension>-<pack>`, folded to the characters a suite id and a
/// profile name take (lowercase letters, digits and `-`); a longer one is
/// cut and given a hash of the full name, so two packs never share an id.
pub fn pack_check_id(extension: &str, pack: &str) -> String {
    let fold = |raw: &str| -> String {
        raw.chars()
            .map(|c| {
                let c = c.to_ascii_lowercase();
                if c.is_ascii_alphanumeric() { c } else { '-' }
            })
            .collect()
    };
    let id = format!("{PACK_ID_PREFIX}{}-{}", fold(extension), fold(pack));
    if id.len() <= MAX_PACK_ID {
        return id;
    }
    let digest = blake3::hash(format!("{extension}/{pack}").as_bytes()).to_hex();
    format!("{}-{}", &id[..MAX_PACK_ID - 9], &digest[..8])
}

// ---------------------------------------------------------------------------
// What a broken version raises
// ---------------------------------------------------------------------------

/// A broken pack version, as reported to its owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublisherIssue {
    /// Stable per pack version: `<extension>-<pack>-<hash prefix>`.
    pub id: String,
    pub publisher: String,
    /// `<extension>/<pack>`.
    pub pack: String,
    pub extension_identity: String,
    pub pack_hash: String,
    /// `bundled` or `marketplace`.
    pub source: String,
    /// Always `broken`.
    pub outcome: String,
    /// The suite's reason token (`script_failed`, `selector_not_found`, ...).
    pub reason: Option<String>,
    pub health_check_script: String,
    pub health_check_url: String,
    /// When a run first and last found this version broken, and how many
    /// runs did.
    pub first_seen: String,
    pub last_seen: String,
    pub runs: u64,
    /// Set when a later run found the same version passing again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<String>,
}

/// A repair task for the workspace that wrote a broken pack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairTask {
    /// Stable per workspace and pack (one open repair task per pack).
    pub id: String,
    pub workspace: PathBuf,
    pub source_dir: PathBuf,
    /// `<extension>/<pack>`.
    pub pack: String,
    pub pack_hash: String,
    /// The task's prompt.
    pub prompt: String,
}

/// What a sink did with an issue or a repair task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Filed {
    pub id: String,
    /// Whether this call created it (false: it was already there).
    pub new: bool,
    /// Where it is (the outbox file, the daemon database's draft).
    pub location: String,
}

/// Where a publisher's issues go. [`OutboxIssueSink`] is this build's; a
/// delivery to a hosted Marketplace's issue endpoint would be a second
/// implementation (`specs/Extensions.md`, "Health checks (SP3)").
pub trait PublisherIssueSink {
    /// File `issue`, or, when an issue of the same id is already filed,
    /// update its `last_seen` and `runs`. Idempotent by id.
    fn file(&self, issue: &PublisherIssue) -> Result<Filed>;

    /// Mark issue `id` of `publisher` resolved at `at` (a run found the
    /// version passing again). A missing issue is no error.
    fn resolve(&self, publisher: &str, id: &str, at: &str) -> Result<()>;
}

/// Where a workspace's repair tasks go. [`DraftRepairSink`] is this build's.
pub trait RepairTaskSink {
    /// Raise `task`, unless one of its id is already open. Idempotent by id.
    fn raise(&self, task: &RepairTask) -> Result<Filed>;
}

/// The publisher-issue outbox: `<root>/<publisher>/<issue id>.json`, one
/// file per broken pack version (module docs). It never contacts a network.
pub struct OutboxIssueSink {
    root: PathBuf,
}

impl OutboxIssueSink {
    /// The outbox at `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The outbox in the Extensions store root.
    pub fn in_store() -> Self {
        Self::new(ah_extensions::extensions_store_root().join(ISSUE_OUTBOX))
    }

    fn path(&self, publisher: &str, id: &str) -> PathBuf {
        self.root.join(fold_slug(publisher)).join(format!("{}.json", fold_slug(id)))
    }
}

impl PublisherIssueSink for OutboxIssueSink {
    fn file(&self, issue: &PublisherIssue) -> Result<Filed> {
        let path = self.path(&issue.publisher, &issue.id);
        let location = path.display().to_string();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        match fs::read_to_string(&path) {
            Ok(text) => {
                let mut filed: PublisherIssue = serde_json::from_str(&text)
                    .with_context(|| format!("reading the issue {}", path.display()))?;
                filed.last_seen = issue.last_seen.clone();
                filed.runs = filed.runs.saturating_add(1);
                filed.resolved_at = None;
                write_atomically(&path, &serde_json::to_vec_pretty(&filed)?)?;
                Ok(Filed {
                    id: filed.id,
                    new: false,
                    location,
                })
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                write_atomically(&path, &serde_json::to_vec_pretty(issue)?)?;
                Ok(Filed {
                    id: issue.id.clone(),
                    new: true,
                    location,
                })
            }
            Err(error) => Err(anyhow!("reading the issue {}: {error}", path.display())),
        }
    }

    fn resolve(&self, publisher: &str, id: &str, at: &str) -> Result<()> {
        let path = self.path(publisher, id);
        let Ok(text) = fs::read_to_string(&path) else {
            return Ok(());
        };
        let mut filed: PublisherIssue = serde_json::from_str(&text)
            .with_context(|| format!("reading the issue {}", path.display()))?;
        filed.resolved_at = Some(at.to_string());
        write_atomically(&path, &serde_json::to_vec_pretty(&filed)?)
    }
}

/// Repair tasks as **task drafts** in the daemon's database (the `drafts`
/// table the dashboard and `GET /api/v1/drafts` show): a draft for the
/// workspace's repository whose prompt says what broke and how the fix gets
/// approved. A person (or the workspace's manager) launches it like any
/// draft; nothing runs on its own.
pub struct DraftRepairSink {
    database: PathBuf,
    org: String,
}

impl DraftRepairSink {
    /// Drafts in the database at `database`, for organization `org`.
    pub fn new(database: impl Into<PathBuf>, org: impl Into<String>) -> Self {
        Self {
            database: database.into(),
            org: org.into(),
        }
    }

    /// The daemon's database and organization, as the SP1 gate finds them.
    pub fn from_env() -> Result<Self> {
        Ok(Self::new(
            crate::browser_handoff::handoff_database_path()?,
            crate::browser_handoff::handoff_org_id(),
        ))
    }

    async fn raise_async(&self, task: &RepairTask) -> Result<Filed> {
        use ah_rest_api_contract::{
            DeliveryMode, DraftCreate, DraftDeliveryConfig, DraftRepoConfig, DraftRuntimeConfig,
            RepoMode, RuntimeType, encode_persisted_draft,
        };
        if let Some(parent) = self.database.parent() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        let database = ah_local_db::Database::open_sqlite_path(
            &self.database,
            &ah_local_db::PoolConfig::default(),
        )
        .await
        .map_err(|error| {
            anyhow!(
                "opening the daemon database {}: {error}",
                self.database.display()
            )
        })?;
        let tenant = ah_local_db::TenantContext::new(
            ah_local_db::TenantId::new(&self.org)
                .map_err(|error| anyhow!("the organization id: {error}"))?,
        );
        let store = ah_local_db::DraftStore::for_database(&database, &tenant);
        let location = format!("draft {} in {}", task.id, self.database.display());
        if store.get_by_id(&task.id).await.map_err(|error| anyhow!("{error}"))?.is_some() {
            return Ok(Filed {
                id: task.id.clone(),
                new: false,
                location,
            });
        }
        let workspace_url = Url::from_directory_path(&task.workspace).map_err(|()| {
            anyhow!(
                "the workspace {} is not an absolute path",
                task.workspace.display()
            )
        })?;
        let draft = DraftCreate {
            prompt: task.prompt.clone(),
            repo: DraftRepoConfig {
                mode: RepoMode::Git,
                url: Some(workspace_url.clone()),
                branch: None,
            },
            agents: Vec::new(),
            runtime: DraftRuntimeConfig {
                runtime_type: RuntimeType::Local,
            },
            delivery: DraftDeliveryConfig {
                mode: DeliveryMode::Branch,
            },
        };
        draft
            .validate_for_persistence()
            .map_err(|error| anyhow!("the repair draft: {error}"))?;
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
        let record = ah_local_db::DraftRecord {
            id: task.id.clone(),
            description: task.prompt.clone(),
            repository: workspace_url.to_string(),
            branch: None,
            models: encode_persisted_draft(&draft)?,
            created_at: now.clone(),
            updated_at: now,
            repository_id: None,
        };
        store.insert(&record).await.map_err(|error| anyhow!("{error}"))?;
        Ok(Filed {
            id: task.id.clone(),
            new: true,
            location,
        })
    }
}

impl RepairTaskSink for DraftRepairSink {
    fn raise(&self, task: &RepairTask) -> Result<Filed> {
        block_on(self.raise_async(task))
    }
}

/// Run `future` to completion from synchronous code, on a runtime of its
/// own in a thread of its own: the suite runs inside `spawn_blocking` of
/// `ah`'s runtime, where neither blocking on that runtime from an async
/// context nor nesting a runtime is allowed.
pub(crate) fn block_on<F>(future: F) -> F::Output
where
    F: std::future::Future + Send,
    F::Output: Send,
{
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a Tokio runtime for the health check")
                    .block_on(future)
            })
            .join()
            .expect("the health check's runtime thread panicked")
    })
}

/// The id of the repair task of `pack` in `workspace`: a UUID derived from
/// both, so a workspace has at most one open repair task per pack.
pub fn repair_task_id(workspace: &Path, pack: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"ah/site-pack/repair-task/v1\0");
    hasher.update(workspace.to_string_lossy().as_bytes());
    hasher.update(b"\0");
    hasher.update(pack.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&hasher.finalize().as_bytes()[..16]);
    uuid::Builder::from_custom_bytes(bytes).into_uuid().to_string()
}

/// The id of the issue of a broken pack version.
pub fn publisher_issue_id(pack: &str, hash: &str) -> String {
    format!(
        "{}-{}",
        fold_slug(&pack.replace('/', "-")),
        &hash[..hash.len().min(16)]
    )
}

fn fold_slug(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_start_matches('.')
        .to_string()
}

/// The prompt of the repair task of `plan`'s broken version.
pub fn repair_prompt(
    plan: &PackPlan,
    source_dir: &Path,
    reason: Option<&str>,
    at: &DateTime<Utc>,
    report: Option<&Path>,
) -> String {
    let extension = plan.qualified.split('/').next().unwrap_or(&plan.qualified);
    let mut prompt = format!(
        "Repair the site pack {pack}: its health check found it broken ({reason}) on {at} in \
         the real-site suite (`ah browser real-sites`).\n\n\
         - Pack version: {hash} ({identity})\n\
         - Source: {source}\n\
         - Health check: script `{script}`, starting on {url}\n",
        pack = plan.qualified,
        reason = reason.unwrap_or("no reason given"),
        at = at.to_rfc3339_opts(SecondsFormat::Secs, true),
        hash = plan.hash,
        identity = plan.extension_identity,
        source = source_dir.display(),
        script = plan.script,
        url = plan.url,
    );
    if let Some(report) = report {
        prompt.push_str(&format!(
            "- Report: {}\n",
            report.join("packs").join(format!("{}.json", plan.id)).display()
        ));
    }
    prompt.push_str(&format!(
        "\nFix the pack's scripts in {source} and keep it a site pack (`[[site_packs]]`, \
         specs/Extensions.md \"Site packs\"); then reinstall it with `ah extensions add \
         {extension} --from {source}`. The fixed pack is a new pack version: it does not run in \
         a browser profile, its health check included, until a person approves that version \
         (an approval request of step kind `site_pack`, category `org.change`, which the next \
         health check raises). Do not load the site to test the fix beyond the pack's own \
         fixtures.\n",
        source = source_dir.display(),
    ));
    prompt
}

// ---------------------------------------------------------------------------
// The ledger
// ---------------------------------------------------------------------------

/// The health ledger (`<Extensions store>/site-pack-health.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthLedger {
    #[serde(default)]
    pub packs: BTreeMap<String, PackHealth>,
}

/// One pack's entry in the ledger.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackHealth {
    pub last_checked_at: Option<String>,
    pub last_outcome: Option<String>,
    pub last_reason: Option<String>,
    pub last_hash: Option<String>,
    /// The version the latest runs found broken, while no run has found the
    /// pack passing since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub broken: Option<BrokenState>,
}

/// A broken version and what it raised.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokenState {
    pub hash: String,
    pub since: String,
    /// The runs that found this version broken.
    pub runs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raised: Option<Raised>,
}

/// What a broken version raised for its owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Raised {
    /// `repair_task` or `publisher_issue`.
    pub kind: String,
    pub id: String,
    /// Whether this run raised it (false: an earlier run did).
    #[serde(default)]
    pub new: bool,
    /// Where it is.
    pub location: String,
    /// The publisher, for an issue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher: Option<String>,
}

/// The sinks [`record_check`] raises through.
pub struct Sinks<'a> {
    pub issues: &'a dyn PublisherIssueSink,
    pub repairs: &'a dyn RepairTaskSink,
}

/// A finished check, as [`record_check`] takes it.
pub struct CheckResult<'a> {
    pub plan: &'a PackPlan,
    /// `pass`, `challenge`, `block`, `broken` or `error`.
    pub outcome: &'a str,
    pub reason: Option<&'a str>,
    pub at: DateTime<Utc>,
    /// The run's report directory, named in a repair task.
    pub report: Option<&'a Path>,
}

/// Record `check` in the ledger at `ledger_path` and, for a broken version,
/// raise its owner's issue or repair task once (module docs):
///
/// - a version a run finds broken for the first time raises one issue (a
///   publisher's pack) or one repair task (a workspace's pack); every later
///   run that finds the same version broken raises nothing new: an issue's
///   `last_seen` and `runs` are updated, a repair task is not raised again
///   even after its draft was launched;
/// - another broken version (the repair produced a new one, or the
///   publisher shipped one) raises anew, but a workspace's still-open repair
///   draft for the pack is reused rather than doubled;
/// - a passing run clears the broken state and marks a publisher's issue
///   resolved;
/// - a challenge, a block or an error says nothing about the pack's code and
///   leaves the broken state as it was.
///
/// Returns what the broken version has raised (new or earlier), if anything.
/// The ledger is updated under an exclusive lock, so two suite runs never
/// raise the same action twice.
pub fn record_check(
    ledger_path: &Path,
    check: &CheckResult<'_>,
    sinks: &Sinks<'_>,
) -> Result<Option<Raised>> {
    use fs2::FileExt as _;
    if let Some(parent) = ledger_path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let lock_path = ledger_path.with_extension("lock");
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("opening {}", lock_path.display()))?;
    lock.lock_exclusive()
        .with_context(|| format!("locking {}", lock_path.display()))?;
    let result = record_check_locked(ledger_path, check, sinks);
    let _ = fs2::FileExt::unlock(&lock);
    result
}

fn record_check_locked(
    ledger_path: &Path,
    check: &CheckResult<'_>,
    sinks: &Sinks<'_>,
) -> Result<Option<Raised>> {
    let mut ledger: HealthLedger = match fs::read_to_string(ledger_path) {
        Ok(text) => serde_json::from_str(&text)
            .with_context(|| format!("reading the health ledger {}", ledger_path.display()))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => HealthLedger::default(),
        Err(error) => {
            return Err(anyhow!(
                "reading the health ledger {}: {error}",
                ledger_path.display()
            ));
        }
    };
    let plan = check.plan;
    let at = check.at.to_rfc3339_opts(SecondsFormat::Secs, true);
    let entry = ledger.packs.entry(plan.qualified.clone()).or_default();
    entry.last_checked_at = Some(at.clone());
    entry.last_outcome = Some(check.outcome.to_string());
    entry.last_reason = check.reason.map(str::to_string);
    entry.last_hash = Some(plan.hash.clone());
    let raised = match check.outcome {
        "broken" => {
            let state = match entry.broken.take() {
                Some(state) if state.hash == plan.hash => state,
                _ => BrokenState {
                    hash: plan.hash.clone(),
                    since: at.clone(),
                    runs: 0,
                    raised: None,
                },
            };
            let mut state = state;
            state.runs += 1;
            let raised = raise_for(plan, check, &at, &state, sinks)?;
            if let Some(raised) = &raised {
                let mut kept = raised.clone();
                kept.new = false;
                state.raised = Some(kept);
            }
            entry.broken = Some(state);
            raised
        }
        "pass" => {
            if let Some(Raised {
                kind,
                id,
                publisher: Some(publisher),
                ..
            }) = entry.broken.take().and_then(|state| state.raised)
            {
                if kind == "publisher_issue" {
                    sinks.issues.resolve(&publisher, &id, &at)?;
                }
            }
            None
        }
        _ => None,
    };
    write_atomically(ledger_path, &serde_json::to_vec_pretty(&ledger)?)?;
    Ok(raised)
}

fn raise_for(
    plan: &PackPlan,
    check: &CheckResult<'_>,
    at: &str,
    state: &BrokenState,
    sinks: &Sinks<'_>,
) -> Result<Option<Raised>> {
    match &plan.owner {
        PackOwner::Publisher { publisher } => {
            let issue = PublisherIssue {
                id: publisher_issue_id(&plan.qualified, &plan.hash),
                publisher: publisher.clone(),
                pack: plan.qualified.clone(),
                extension_identity: plan.extension_identity.clone(),
                pack_hash: plan.hash.clone(),
                source: plan.source.clone(),
                outcome: "broken".to_string(),
                reason: check.reason.map(str::to_string),
                health_check_script: plan.script.clone(),
                health_check_url: plan.url.to_string(),
                first_seen: state.since.clone(),
                last_seen: at.to_string(),
                runs: 1,
                resolved_at: None,
            };
            let filed = sinks.issues.file(&issue)?;
            Ok(Some(Raised {
                kind: "publisher_issue".to_string(),
                id: filed.id,
                new: filed.new,
                location: filed.location,
                publisher: Some(publisher.clone()),
            }))
        }
        PackOwner::Workspace {
            workspace,
            source_dir,
        } => {
            // Raised once per broken version, even after its draft was
            // launched (and so left the drafts table).
            if let Some(raised) = &state.raised {
                return Ok(Some(raised.clone()));
            }
            let task = RepairTask {
                id: repair_task_id(workspace, &plan.qualified),
                workspace: workspace.clone(),
                source_dir: source_dir.clone(),
                pack: plan.qualified.clone(),
                pack_hash: plan.hash.clone(),
                prompt: repair_prompt(plan, source_dir, check.reason, &check.at, check.report),
            };
            let filed = sinks.repairs.raise(&task)?;
            Ok(Some(Raised {
                kind: "repair_task".to_string(),
                id: filed.id,
                new: filed.new,
                location: filed.location,
                publisher: None,
            }))
        }
        PackOwner::Unknown => Ok(None),
    }
}

/// The ledger's path in the Extensions store root.
pub fn ledger_path() -> PathBuf {
    ah_extensions::extensions_store_root().join(HEALTH_LEDGER)
}

/// Write `bytes` to `path` through a temporary file in the same directory
/// and a rename, so a reader never sees half a file.
fn write_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().ok_or_else(|| anyhow!("{} has no parent", path.display()))?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)
        .with_context(|| format!("creating a temporary file in {}", dir.display()))?;
    temp.write_all(bytes)?;
    temp.write_all(b"\n")?;
    temp.as_file().sync_all()?;
    temp.persist(path)
        .map_err(|error| anyhow!("writing {}: {}", path.display(), error.error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// A repair sink that remembers what it raised, keyed by id like the
    /// drafts table; `launch` removes a draft as launching it does.
    #[derive(Default)]
    struct FakeRepairs {
        open: RefCell<BTreeMap<String, RepairTask>>,
        raised: RefCell<Vec<String>>,
    }

    impl FakeRepairs {
        fn launch(&self, id: &str) {
            self.open.borrow_mut().remove(id);
        }
    }

    impl RepairTaskSink for FakeRepairs {
        fn raise(&self, task: &RepairTask) -> Result<Filed> {
            let new = !self.open.borrow().contains_key(&task.id);
            if new {
                self.open.borrow_mut().insert(task.id.clone(), task.clone());
                self.raised.borrow_mut().push(task.id.clone());
            }
            Ok(Filed {
                id: task.id.clone(),
                new,
                location: "fake".into(),
            })
        }
    }

    fn plan(owner: PackOwner, hash: &str) -> PackPlan {
        PackPlan {
            id: "pack-shop-tools-shop".into(),
            qualified: "shop-tools/shop".into(),
            hash: hash.into(),
            extension_identity: "shop-tools@1.0.0+blake3:00".into(),
            source: "unsigned".into(),
            owner,
            script: "search".into(),
            url: Url::parse("https://shop.example/").unwrap(),
            domains: vec!["shop.example".into()],
            operator_only: false,
            retries: 1,
            timeout_secs: 60,
        }
    }

    fn check<'a>(plan: &'a PackPlan, outcome: &'a str) -> CheckResult<'a> {
        CheckResult {
            plan,
            outcome,
            reason: (outcome == "broken").then_some("script_failed"),
            at: Utc::now(),
            report: None,
        }
    }

    #[test]
    fn a_broken_workspace_pack_raises_one_repair_task_per_version() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = tmp.path().join(HEALTH_LEDGER);
        let issues = OutboxIssueSink::new(tmp.path().join("issues"));
        let repairs = FakeRepairs::default();
        let sinks = Sinks {
            issues: &issues,
            repairs: &repairs,
        };
        let owner = PackOwner::Workspace {
            workspace: tmp.path().join("ws"),
            source_dir: tmp.path().join("ws/tools/shop-tools"),
        };
        let v1 = plan(owner.clone(), "aaaa");

        let first = record_check(&ledger, &check(&v1, "broken"), &sinks).unwrap().unwrap();
        assert!(first.new && first.kind == "repair_task", "{first:?}");
        // Repeated broken runs, and runs that met a challenge or a block in
        // between, raise nothing new.
        for outcome in ["broken", "challenge", "block", "error", "broken"] {
            let again = record_check(&ledger, &check(&v1, outcome), &sinks).unwrap();
            if outcome == "broken" {
                let again = again.unwrap();
                assert!(!again.new && again.id == first.id, "{again:?}");
            } else {
                assert!(again.is_none());
            }
        }
        // Launching the draft takes it out of the drafts table; the same
        // broken version still raises nothing new.
        repairs.launch(&first.id);
        let after_launch = record_check(&ledger, &check(&v1, "broken"), &sinks).unwrap().unwrap();
        assert!(!after_launch.new);
        assert_eq!(repairs.raised.borrow().len(), 1);

        // The repair produced another version, also broken: one new task.
        let v2 = plan(owner.clone(), "bbbb");
        let second = record_check(&ledger, &check(&v2, "broken"), &sinks).unwrap().unwrap();
        assert!(second.new, "{second:?}");
        assert_eq!(repairs.raised.borrow().len(), 2);
        // ...whose draft, still open, is not doubled by a third version.
        let v3 = plan(owner, "cccc");
        let third = record_check(&ledger, &check(&v3, "broken"), &sinks).unwrap().unwrap();
        assert!(!third.new && third.id == second.id, "{third:?}");
        assert_eq!(repairs.raised.borrow().len(), 2);

        let state: HealthLedger =
            serde_json::from_str(&fs::read_to_string(&ledger).unwrap()).unwrap();
        let entry = &state.packs["shop-tools/shop"];
        assert_eq!(entry.broken.as_ref().unwrap().hash, "cccc");
        // A pass clears it.
        record_check(&ledger, &check(&v3, "pass"), &sinks).unwrap();
        let state: HealthLedger =
            serde_json::from_str(&fs::read_to_string(&ledger).unwrap()).unwrap();
        assert!(state.packs["shop-tools/shop"].broken.is_none());
    }

    #[test]
    fn a_broken_publisher_pack_files_one_issue_and_resolves_it() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = tmp.path().join(HEALTH_LEDGER);
        let outbox = tmp.path().join("issues");
        let issues = OutboxIssueSink::new(&outbox);
        let repairs = FakeRepairs::default();
        let sinks = Sinks {
            issues: &issues,
            repairs: &repairs,
        };
        let v1 = plan(
            PackOwner::Publisher {
                publisher: "fixture-publisher".into(),
            },
            "0123456789abcdef0123",
        );
        let first = record_check(&ledger, &check(&v1, "broken"), &sinks).unwrap().unwrap();
        assert!(first.new && first.kind == "publisher_issue");
        let second = record_check(&ledger, &check(&v1, "broken"), &sinks).unwrap().unwrap();
        assert!(!second.new && second.id == first.id);
        assert!(
            repairs.raised.borrow().is_empty(),
            "a publisher's pack raises no repair task"
        );

        let files: Vec<_> = fs::read_dir(outbox.join("fixture-publisher")).unwrap().collect();
        assert_eq!(files.len(), 1, "one issue per broken version");
        let issue: PublisherIssue =
            serde_json::from_str(&fs::read_to_string(&first.location).unwrap()).unwrap();
        assert_eq!(issue.runs, 2);
        assert_eq!(issue.pack_hash, v1.hash);
        assert!(issue.resolved_at.is_none());

        record_check(&ledger, &check(&v1, "pass"), &sinks).unwrap();
        let issue: PublisherIssue =
            serde_json::from_str(&fs::read_to_string(&first.location).unwrap()).unwrap();
        assert!(
            issue.resolved_at.is_some(),
            "a passing run resolves the issue"
        );
    }

    #[test]
    fn a_pack_of_unknown_owner_raises_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let issues = OutboxIssueSink::new(tmp.path().join("issues"));
        let repairs = FakeRepairs::default();
        let sinks = Sinks {
            issues: &issues,
            repairs: &repairs,
        };
        let v1 = plan(PackOwner::Unknown, "aaaa");
        let raised = record_check(
            &tmp.path().join(HEALTH_LEDGER),
            &check(&v1, "broken"),
            &sinks,
        )
        .unwrap();
        assert!(raised.is_none());
        assert!(!tmp.path().join("issues").exists());
    }

    #[test]
    fn pack_ids_fold_to_profile_characters() {
        assert_eq!(pack_check_id("Shop_Tools", "shop"), "pack-shop-tools-shop");
        let long = pack_check_id(&"x".repeat(60), "shop");
        assert_eq!(long.len(), 52);
        assert_ne!(long, pack_check_id(&"x".repeat(61), "shop"));
        agent_browser_profiles::validate_profile_name(&format!("real-sites-{long}")).unwrap();
        assert_eq!(
            publisher_issue_id("shop-tools/shop", "0123456789abcdef99"),
            "shop-tools-shop-0123456789abcdef"
        );
        let a = repair_task_id(Path::new("/ws/a"), "shop-tools/shop");
        assert_eq!(a, repair_task_id(Path::new("/ws/a"), "shop-tools/shop"));
        assert_ne!(a, repair_task_id(Path::new("/ws/b"), "shop-tools/shop"));
        assert!(uuid::Uuid::parse_str(&a).is_ok());
    }
}
