// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials import --from-browser`: the 1:1 multi-profile personal
//! browser import (Credential-Automation M20; spec
//! `specs/Credential-Minting-and-Sync.md` § "Syncing Existing Browser Profiles
//! and Batch Multi-Account Onboarding" and `specs/Browser-Session-Migration.md`
//! § "Collector B").
//!
//! This is the write side of the read-only scan: it takes the scan's discovered
//! `(browser, profile, provider)` rows as its selection input and maps each
//! selected pair **1:1** to
//!
//! 1. a distinct Agent Harbor Credential Registry account (`<provider>-<slug>`),
//!    never merging several accounts into a single `default` profile;
//! 2. a dedicated managed Agent Browser Profile under the profiles base
//!    directory, whose `metadata.json` records the login expectation and a
//!    `sourceBrowserProfile` provenance block so a later `--refresh` can re-read
//!    the same source without re-prompting; and
//! 3. a vault-sealed browser session: the decrypted cookies are written into
//!    the managed profile and the profile is sealed into the vault.
//!
//! The planning and the decrypt-at-the-source collection are the reusable,
//! unit-tested halves in
//! [`browser_credentials_migration::import`]; this module is the orchestration
//! that touches the registry, the profiles directory and the vault, and renders
//! the per-profile, per-provider outcomes.
//!
//! `--mint-tokens` (M20 chunk 3) then mints a CLI token per newly imported
//! claude pair by driving the provider's consent page in that pair's own managed
//! profile over CDP ([`crate::credentials::cdp_consent`]), strictly one profile
//! at a time, and probes each token so two imports of the same subscription are
//! reported as `duplicate-org` instead of stored twice. Email-forwarding setup
//! (`--setup-email-forwarding`) is a later chunk.

#![allow(clippy::disallowed_methods)] // CLI is allowed to print to stdout/stderr

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use agent_browser_profiles::{
    AuthMethod, AuthenticatedOrigin, LoginExpectation, ProfileMetadata, SourceBrowserProfile,
    resolve_base_dir,
};
use ah_credentials::storage::write_account_credentials;
use ah_credentials::{
    Account, AccountRegistry, AccountStatus, AgentSoftware, CredentialKind, CredentialsConfig,
};
use ah_vault::Vault;
use anyhow::{Context, Result, bail};
use browser_credentials_migration::import::{
    CollectError, ImportSelection, PlannedImport, collect_session_bundle, plan_import,
};
use browser_credentials_migration::scan::{BrowserScanReport, scan_browsers};
use browser_credentials_migration::session::{DeviceBoundPolicy, Migratability, SessionBundle};
use browser_credentials_migration::{
    BrowserFamily, Cookie, CookieExpiry, CookieValue, CookieWriter, SameSite,
    chromium::ChromiumCookieStore,
};
use chrono::Utc;
use serde_json::json;

use crate::credentials::cdp_consent::{CdpMintSettings, ProfileSource, mint_in_profile};
use crate::credentials::mint::{MintProvider, claude_token_credential, store_minted_account};
use crate::credentials::scan::{BROWSER_HOME_ENV, resolve_locations};
use crate::credentials::vault_bridge;
use crate::credentials::vault_unlock::{self, PromptPolicy};

/// Schema tag of the `--json` import report.
const IMPORT_REPORT_SCHEMA: &str = "ah-browser-import/v1";

/// Parsed `ah credentials import --from-browser` arguments.
#[derive(Debug, Clone)]
pub struct ImportFromBrowserArgs {
    /// `<BROWSER:PROFILE>` selector (e.g. `Chrome:Default`), when given.
    pub selector: Option<String>,
    /// Import every discovered profile.
    pub all_profiles: bool,
    /// Restrict to one provider (`claude`, `chatgpt`, …).
    pub provider: Option<String>,
    /// Re-read recorded sources and refresh the sealed sessions instead of
    /// importing new ones.
    pub refresh: bool,
    /// Resolve browser locations under this directory (tests, mounted homes);
    /// env `AH_PERSONAL_BROWSER_HOME`, flag wins.
    pub browser_home: Option<PathBuf>,
    /// Vault passphrase for sealing (flag → `AH_VAULT_PASSPHRASE` → prompt).
    pub vault_passphrase: Option<String>,
    /// Show what would happen without writing anything.
    pub dry_run: bool,
    /// Mint a CLI token per newly imported claude pair (CM3).
    pub mint_tokens: bool,
    /// Consent page, probe, browser and window settings for `mint_tokens`.
    pub mint_cdp: CdpMintSettings,
    /// Emit the `ah-browser-import/v1` JSON document.
    pub json: bool,
}

/// What happened to one `(profile, provider)` pair.
#[derive(Debug, Clone)]
struct Outcome {
    browser: String,
    profile_dir: String,
    provider: String,
    slug: String,
    status: OutcomeStatus,
    detail: String,
    /// The source profile's human-chosen name (`Personal`), resolved from the
    /// browser's `Local State`; `None` when unknown or for a refresh row.
    profile_name: Option<String>,
    /// The source profile's signed-in email, resolved the same way.
    email: Option<String>,
    sealed_object: Option<String>,
    /// The `--mint-tokens` result for this pair, when one was attempted.
    mint: Option<MintOutcome>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutcomeStatus {
    Imported,
    Refreshed,
    WouldImport,
    Skipped,
    Failed,
}

impl OutcomeStatus {
    fn as_str(self) -> &'static str {
        match self {
            OutcomeStatus::Imported => "imported",
            OutcomeStatus::Refreshed => "refreshed",
            OutcomeStatus::WouldImport => "would-import",
            OutcomeStatus::Skipped => "skipped",
            OutcomeStatus::Failed => "failed",
        }
    }
}

/// Run `ah credentials import --from-browser`.
pub async fn run_import_from_browser(
    config: &CredentialsConfig,
    args: ImportFromBrowserArgs,
) -> Result<()> {
    let base_dir = resolve_base_dir()
        .map_err(|e| anyhow::anyhow!("resolve Agent Browser Profiles directory: {e}"))?;

    if args.mint_tokens && args.refresh {
        bail!(
            "--mint-tokens applies to newly imported profiles; it cannot be combined with --refresh"
        );
    }
    let mut outcomes = if args.refresh {
        refresh_existing(config, &args, &base_dir).await?
    } else {
        import_new(config, &args, &base_dir).await?
    };
    if args.mint_tokens {
        mint_tokens(config, &args, &mut outcomes).await;
    }

    render(&outcomes, args.json)?;

    // A run that failed to seal or write a selected pair exits non-zero so a
    // script knows the vault does not hold everything that was asked for.
    if outcomes.iter().any(|o| o.status == OutcomeStatus::Failed) {
        bail!(
            "{} browser session(s) could not be imported; see the report above",
            outcomes.iter().filter(|o| o.status == OutcomeStatus::Failed).count()
        );
    }
    // A requested mint that failed is a failure too; the session import itself
    // stays done. `duplicate-org` and `skipped` are reports, not failures.
    let failed_mints = outcomes
        .iter()
        .filter(|o| o.mint.as_ref().is_some_and(|m| m.status == MintStatus::Failed))
        .count();
    if failed_mints > 0 {
        bail!("{failed_mints} token mint(s) failed; see the report above");
    }
    Ok(())
}

/// Import newly selected `(profile, provider)` pairs.
async fn import_new(
    config: &CredentialsConfig,
    args: &ImportFromBrowserArgs,
    base_dir: &Path,
) -> Result<Vec<Outcome>> {
    let selection = ImportSelection {
        all_profiles: args.all_profiles,
        browser_profile: match &args.selector {
            Some(spec) => Some(parse_selector(spec)?),
            None => None,
        },
        provider: args.provider.clone(),
    };
    if !selection.has_source() {
        bail!(
            "nothing selected: pass a browser profile (e.g. `--from-browser Chrome:Default`) or \
             `--all-profiles`"
        );
    }

    let locations = resolve_locations(resolve_browser_home(args))?;
    let report: BrowserScanReport = scan_browsers(&locations, Utc::now());
    let plan = plan_import(&report, &selection);

    let mut outcomes = Vec::new();
    for skip in &plan.skipped {
        outcomes.push(Outcome {
            browser: skip.browser_name.clone(),
            profile_dir: skip.profile_dir.clone(),
            provider: skip.service.clone().unwrap_or_else(|| "-".to_string()),
            slug: "-".to_string(),
            status: OutcomeStatus::Skipped,
            detail: skip.reason.clone(),
            profile_name: None,
            email: None,
            sealed_object: None,
            mint: None,
        });
    }

    // Collect every bundle first, then seal them all under one vault unlock so
    // the keystore and the vault are each opened once for the whole batch.
    let mut created: Vec<(PlannedImport, String)> = Vec::new();
    let policy = DeviceBoundPolicy::default();
    let executor = executor_id();

    for target in &plan.planned {
        match import_one(config, target, base_dir, &policy, &executor, args.dry_run).await {
            Ok(ImportStep::DryRun) => outcomes.push(Outcome {
                browser: target.browser_name.clone(),
                profile_dir: target.profile_dir.clone(),
                provider: target.service.clone(),
                slug: target.slug.clone(),
                status: OutcomeStatus::WouldImport,
                detail: format!(
                    "would create account and profile '{}' from {} / {}",
                    target.slug, target.browser_name, target.profile_dir
                ),
                profile_name: target.display_name.clone(),
                email: target.email.clone(),
                sealed_object: None,
                mint: None,
            }),
            Ok(ImportStep::Created { profile_dir }) => {
                created.push((target.clone(), profile_dir));
            }
            Err(e) => outcomes.push(Outcome {
                browser: target.browser_name.clone(),
                profile_dir: target.profile_dir.clone(),
                provider: target.service.clone(),
                slug: target.slug.clone(),
                status: skip_or_fail(&e),
                detail: format!("{e:#}"),
                profile_name: target.display_name.clone(),
                email: target.email.clone(),
                sealed_object: None,
                mint: None,
            }),
        }
    }

    if !created.is_empty() {
        let sealed = seal_profiles(
            config,
            args.vault_passphrase.clone(),
            created.iter().map(|(_, dir)| dir.as_str()),
        );
        for (target, profile_dir) in created {
            let sealed_object = sealed.get(&profile_dir).cloned().flatten();
            outcomes.push(Outcome {
                browser: target.browser_name.clone(),
                profile_dir: target.profile_dir.clone(),
                provider: target.service.clone(),
                slug: target.slug.clone(),
                status: OutcomeStatus::Imported,
                detail: seal_detail(&profile_dir, &sealed_object),
                profile_name: target.display_name.clone(),
                email: target.email.clone(),
                sealed_object,
                mint: None,
            });
        }
    }

    Ok(outcomes)
}

/// Whether an `import_one` error should degrade to a skip (the source simply
/// had nothing to import) or a hard failure (something was expected and could
/// not be written).
fn skip_or_fail(error: &anyhow::Error) -> OutcomeStatus {
    if error.downcast_ref::<CollectError>().is_some() {
        return OutcomeStatus::Skipped;
    }
    OutcomeStatus::Failed
}

enum ImportStep {
    DryRun,
    Created { profile_dir: String },
}

/// Import one planned pair: collect the session, create the account and the
/// managed profile, and record provenance. Sealing is done by the batch caller.
async fn import_one(
    config: &CredentialsConfig,
    target: &PlannedImport,
    base_dir: &Path,
    policy: &DeviceBoundPolicy,
    executor: &str,
    dry_run: bool,
) -> Result<ImportStep> {
    let family = parse_family(&target.family)?;

    // Collect and normalize the source session first: a pair that yields no
    // migratable session must not create an account or a profile.
    let bundle = collect_session_bundle(
        &target.profile_path,
        family,
        &target.service,
        executor,
        policy,
    )?;
    if bundle.migratability != Migratability::Migratable {
        bail!(CollectError::NoCookies(target.service.clone()));
    }

    if dry_run {
        return Ok(ImportStep::DryRun);
    }

    let agent = provider_agent(&target.service)?;

    // 1:1 guard: refuse to clobber an account or a managed profile that
    // already exists for this slug.
    let registry = AccountRegistry::new(config.clone());
    registry.load().await?;
    if !registry.is_name_available_for_agent(&target.slug, &agent).await {
        bail!(
            "account '{}' already exists for {}; re-run with `--refresh` to update it",
            target.slug,
            agent.cli_arg()
        );
    }
    let profile_dir = base_dir.join(&target.slug);
    if profile_dir.join("metadata.json").exists() {
        bail!(
            "Agent Browser Profile '{}' already exists; re-run with `--refresh` to update it",
            target.slug
        );
    }

    write_managed_profile(&profile_dir, target, &bundle)?;

    let mut account = Account::new(target.slug.clone(), agent);
    account.status = AccountStatus::Active;
    account.last_used = Utc::now();
    account.browser_profile = Some(target.slug.clone());
    account.credential_kind = Some(CredentialKind::BrowserSession);
    registry.add_account(account.clone()).await?;
    registry.save().await?;
    // The name is stored again: a removal of it recorded while the vault was
    // locked must not be sealed over the imported account.
    crate::credentials::vault_bridge::drop_pending_removal(config, &account.name, &account.agent)?;

    // The registry key file holds only a non-secret reference to the managed
    // profile and its provenance. The session cookies live in the profile's
    // Chromium store (0600) and, sealed, in the vault's browser-profile object;
    // they are not duplicated here in cleartext.
    let reference = json!({
        "browser_session": {
            "provider": target.service,
            "browserProfile": target.slug,
            "migratability": "migratable",
            "sourceBrowserProfile": {
                "browserId": target.browser_name,
                "displayName": target.profile_dir,
                "profileDir": target.profile_path.to_string_lossy(),
                "browserFamily": target.family,
            },
        }
    });
    write_account_credentials(config, &account, &reference, None, None)
        .await
        .context("write the browser-session account reference")?;

    Ok(ImportStep::Created {
        profile_dir: profile_dir.to_string_lossy().into_owned(),
    })
}

/// Create the managed Agent Browser Profile directory: write the decrypted
/// cookies into its Chromium store and a `metadata.json` carrying the login
/// expectation and the `sourceBrowserProfile` provenance block.
fn write_managed_profile(
    profile_dir: &Path,
    target: &PlannedImport,
    bundle: &SessionBundle,
) -> Result<()> {
    let chromium_root = profile_dir.join("browsers").join("chromium");
    let chromium_default = chromium_root.join("Default");
    std::fs::create_dir_all(&chromium_default)
        .with_context(|| format!("create {}", chromium_default.display()))?;

    let cookies = bundle_cookies(bundle);
    let default_store = ChromiumCookieStore::new(&chromium_default);
    default_store
        .write_cookies(&cookies)
        .with_context(|| format!("write cookies to {}", chromium_default.display()))?;
    let root_store = ChromiumCookieStore::new(&chromium_root);
    let _ = root_store.write_cookies(&cookies);

    let now = Utc::now();
    let origin = provider_origin(&target.service);
    let mut metadata = ProfileMetadata {
        schema_version: agent_browser_profiles::CURRENT_SCHEMA_VERSION,
        profile_name: target.slug.clone(),
        description: Some(format!(
            "Imported from {} / {} ({} session)",
            target.browser_name, target.profile_dir, target.service
        )),
        created_at: now,
        updated_at: now,
        created_by: vec!["ah-cli".to_string(), env!("CARGO_PKG_VERSION").to_string()],
        login_expectations: vec![LoginExpectation {
            origins: vec![origin.clone()],
            username: target.email.clone(),
        }],
        ..ProfileMetadata::default()
    };
    metadata.authenticated_origins.insert(
        origin,
        AuthenticatedOrigin {
            last_authenticated_at: now,
            method: AuthMethod::CookieSession,
            expires_hint: bundle.expiry_hint,
        },
    );
    metadata.set_source_browser_profile(&source_provenance(target, now));
    metadata
        .write_to(profile_dir.join("metadata.json"))
        .with_context(|| format!("write {}/metadata.json", profile_dir.display()))?;
    // A profile created after a site pack was enabled gets its rules.
    crate::browser_site_pack::apply_enabled_pack_rules(profile_dir)?;
    Ok(())
}

/// Re-read recorded sources and refresh their sealed sessions.
async fn refresh_existing(
    config: &CredentialsConfig,
    args: &ImportFromBrowserArgs,
    base_dir: &Path,
) -> Result<Vec<Outcome>> {
    let mut outcomes = Vec::new();
    let mut refreshed_dirs: Vec<String> = Vec::new();
    let policy = DeviceBoundPolicy::default();
    let executor = executor_id();

    let entries = match std::fs::read_dir(base_dir) {
        Ok(entries) => entries,
        Err(_) => return Ok(outcomes), // No profiles directory yet: nothing to refresh.
    };
    let mut profile_dirs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir() && p.join("metadata.json").is_file())
        .collect();
    profile_dirs.sort();

    for profile_dir in profile_dirs {
        let profile = match agent_browser_profiles::load_profile(&profile_dir) {
            Ok(profile) => profile,
            Err(_) => continue,
        };
        let Some(source) = profile.metadata.source_browser_profile() else {
            continue; // Not a browser-imported profile.
        };
        let Some(service) = infer_service(&profile.metadata) else {
            outcomes.push(refresh_outcome(
                &profile.name,
                "-",
                OutcomeStatus::Skipped,
                "cannot tell which provider this profile holds".to_string(),
                None,
            ));
            continue;
        };
        if let Some(provider) = &args.provider {
            if &service != provider {
                continue;
            }
        }

        let family = source
            .browser_family
            .as_deref()
            .and_then(|f| parse_family(f).ok())
            .unwrap_or(BrowserFamily::Chromium);
        let source_path = PathBuf::from(&source.profile_dir);

        if args.dry_run {
            outcomes.push(refresh_outcome(
                &profile.name,
                &service,
                OutcomeStatus::WouldImport,
                format!("would re-read {}", source.profile_dir),
                None,
            ));
            continue;
        }

        match collect_session_bundle(&source_path, family, &service, &executor, &policy) {
            Ok(bundle) if bundle.migratability == Migratability::Migratable => {
                let cookies = bundle_cookies(&bundle);
                if let Err(e) = rewrite_profile_cookies(&profile_dir, &cookies) {
                    outcomes.push(refresh_outcome(
                        &profile.name,
                        &service,
                        OutcomeStatus::Failed,
                        format!("{e:#}"),
                        None,
                    ));
                    continue;
                }
                touch_profile(&profile_dir, &profile.metadata, &source);
                refreshed_dirs.push(profile_dir.to_string_lossy().into_owned());
                outcomes.push(refresh_outcome(
                    &profile.name,
                    &service,
                    OutcomeStatus::Refreshed,
                    format!("re-read {}", source.profile_dir),
                    None,
                ));
            }
            Ok(_) => outcomes.push(refresh_outcome(
                &profile.name,
                &service,
                OutcomeStatus::Skipped,
                "source session is no longer migratable".to_string(),
                None,
            )),
            Err(e) => outcomes.push(refresh_outcome(
                &profile.name,
                &service,
                OutcomeStatus::Skipped,
                format!("{e}"),
                None,
            )),
        }
    }

    if !refreshed_dirs.is_empty() {
        let sealed = seal_profiles(
            config,
            args.vault_passphrase.clone(),
            refreshed_dirs.iter().map(String::as_str),
        );
        for outcome in &mut outcomes {
            if outcome.status == OutcomeStatus::Refreshed {
                // Match the profile dir back to the slug by its final path
                // component, not a suffix test: `ends_with(slug)` would let a
                // directory like `.../claude-work` be claimed by the slug
                // `work`, attributing the wrong sealed object.
                if let Some(obj) = refreshed_dirs
                    .iter()
                    .find(|d| {
                        Path::new(d).file_name().and_then(|n| n.to_str()) == Some(&outcome.slug)
                    })
                    .and_then(|d| sealed.get(d))
                    .cloned()
                    .flatten()
                {
                    outcome.sealed_object = Some(obj.clone());
                    outcome.detail = format!("{}; sealed as {obj}", outcome.detail);
                }
            }
        }
    }

    Ok(outcomes)
}

/// Rewrite a managed profile's cookie stores from a fresh capture.
fn rewrite_profile_cookies(profile_dir: &Path, cookies: &[Cookie]) -> Result<()> {
    let chromium_root = profile_dir.join("browsers").join("chromium");
    let chromium_default = chromium_root.join("Default");
    std::fs::create_dir_all(&chromium_default)
        .with_context(|| format!("create {}", chromium_default.display()))?;
    ChromiumCookieStore::new(&chromium_default)
        .write_cookies(cookies)
        .with_context(|| format!("rewrite cookies in {}", chromium_default.display()))?;
    let _ = ChromiumCookieStore::new(&chromium_root).write_cookies(cookies);
    Ok(())
}

/// Bump the managed profile's `updated_at` and the provenance `imported_at`.
fn touch_profile(profile_dir: &Path, metadata: &ProfileMetadata, source: &SourceBrowserProfile) {
    let mut updated = metadata.clone();
    let now = Utc::now();
    updated.updated_at = now;
    let mut source = source.clone();
    source.imported_at = Some(now);
    updated.set_source_browser_profile(&source);
    let _ = updated.write_to(profile_dir.join("metadata.json"));
}

/// Seal each managed profile directory into the vault under a single unlock.
/// Returns `dir -> Some(object id)` on success or `dir -> None` on best-effort
/// failure (never fails the import: `ah credentials push` reseals later).
fn seal_profiles<'a>(
    config: &CredentialsConfig,
    vault_passphrase: Option<String>,
    dirs: impl Iterator<Item = &'a str>,
) -> BTreeMap<String, Option<String>> {
    let dirs: Vec<String> = dirs.map(str::to_owned).collect();
    let mut result: BTreeMap<String, Option<String>> =
        dirs.iter().map(|d| (d.clone(), None)).collect();

    let credentials_dir = match config.storage_dir() {
        Ok(dir) => dir,
        Err(_) => return result,
    };
    let mut vault = Vault::open(&credentials_dir);
    if !vault.is_initialized() {
        return result;
    }
    match vault_unlock::try_unlock_vault(&mut vault, vault_passphrase, PromptPolicy::IfTerminal) {
        Ok(Some(_)) => {}
        _ => return result,
    }
    for dir in &dirs {
        if let Ok(
            vault_bridge::SealOutcome::Sealed(id) | vault_bridge::SealOutcome::Unchanged(id),
        ) = vault_bridge::seal_browser_profile(&mut vault, Path::new(dir))
        {
            result.insert(dir.clone(), Some(id));
        }
    }
    vault.lock();
    result
}

fn seal_detail(profile_dir: &str, sealed_object: &Option<String>) -> String {
    match sealed_object {
        Some(id) => format!("created profile {profile_dir}; sealed as {id}"),
        None => format!(
            "created profile {profile_dir}; not sealed into the vault yet \
             (`ah credentials push` seals it)"
        ),
    }
}

fn refresh_outcome(
    slug: &str,
    provider: &str,
    status: OutcomeStatus,
    detail: String,
    sealed_object: Option<String>,
) -> Outcome {
    Outcome {
        browser: "-".to_string(),
        profile_dir: "-".to_string(),
        provider: provider.to_string(),
        slug: slug.to_string(),
        status,
        detail,
        profile_name: None,
        email: None,
        sealed_object,
        mint: None,
    }
}

// ---------------------------------------------------------------------------
// Token minting (`--mint-tokens`, CM3)
// ---------------------------------------------------------------------------

/// What happened to one pair's token mint.
#[derive(Debug, Clone)]
struct MintOutcome {
    status: MintStatus,
    /// The registry account holding the token, once stored.
    account: Option<String>,
    /// Fingerprint of the organization the probe named (never the id).
    org_fingerprint: Option<String>,
    /// The account that already holds this organization, for a duplicate.
    duplicate_of: Option<String>,
    /// The sealed vault object of the token account.
    vault_object: Option<String>,
    detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MintStatus {
    Minted,
    DuplicateOrg,
    WouldMint,
    Skipped,
    Failed,
}

impl MintStatus {
    fn as_str(self) -> &'static str {
        match self {
            MintStatus::Minted => "minted",
            MintStatus::DuplicateOrg => "duplicate-org",
            MintStatus::WouldMint => "would-mint",
            MintStatus::Skipped => "skipped",
            MintStatus::Failed => "failed",
        }
    }
}

impl MintOutcome {
    fn new(status: MintStatus, detail: impl Into<String>) -> Self {
        Self {
            status,
            account: None,
            org_fingerprint: None,
            duplicate_of: None,
            vault_object: None,
            detail: detail.into(),
        }
    }

    fn to_json(&self) -> serde_json::Value {
        json!({
            "status": self.status.as_str(),
            "account": self.account,
            "orgFingerprint": self.org_fingerprint,
            "duplicateOf": self.duplicate_of,
            "vaultObject": self.vault_object,
            "detail": self.detail,
        })
    }
}

/// The registry account that holds a pair's minted token. The imported
/// `BrowserSession` account `<slug>` keeps its own credential.
pub(crate) fn token_account_name(slug: &str) -> String {
    format!("{slug}-token")
}

/// Mint a CLI token for each newly imported (or, on a dry run, importable)
/// pair, one profile at a time, and attach the result to its outcome.
///
/// Strictly sequential on purpose: each mint attaches a browser to exactly one
/// managed profile and ends it before the next starts, so no profile's session,
/// tab or lock is ever shared or interleaved.
async fn mint_tokens(
    config: &CredentialsConfig,
    args: &ImportFromBrowserArgs,
    outcomes: &mut [Outcome],
) {
    // (provider, organization fingerprint) -> the account that first held it.
    let mut seen: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut stored: Vec<String> = Vec::new();

    for outcome in outcomes.iter_mut() {
        let importable = matches!(
            outcome.status,
            OutcomeStatus::Imported | OutcomeStatus::WouldImport
        );
        if !importable {
            continue;
        }
        outcome.mint = Some(match outcome.provider.as_str() {
            "claude" if args.dry_run => MintOutcome::new(
                MintStatus::WouldMint,
                format!(
                    "would mint a token into '{}'",
                    token_account_name(&outcome.slug)
                ),
            ),
            "claude" => {
                mint_one(
                    config,
                    &outcome.slug,
                    &outcome.provider,
                    &args.mint_cdp,
                    &mut seen,
                    &mut stored,
                )
                .await
            }
            "chatgpt" => MintOutcome::new(
                MintStatus::Skipped,
                "codex token minting has no verified consent contract yet; run \
                 `ah credentials mint --provider codex`",
            ),
            other => MintOutcome::new(
                MintStatus::Skipped,
                format!("{other} has no CLI token to mint"),
            ),
        });
    }

    if stored.is_empty() {
        return;
    }
    let sealed = seal_token_accounts(config, args.vault_passphrase.clone(), &stored).await;
    for outcome in outcomes.iter_mut() {
        let Some(mint) = outcome.mint.as_mut() else {
            continue;
        };
        let Some(account) = mint.account.clone() else {
            continue;
        };
        mint.vault_object = sealed.get(&account).cloned().flatten();
        mint.detail = match &mint.vault_object {
            Some(id) => format!("{}; sealed as {id}", mint.detail),
            None => format!(
                "{}; not sealed into the vault yet (`ah credentials push` seals it)",
                mint.detail
            ),
        };
    }
}

/// Mint, probe and store one pair's token.
async fn mint_one(
    config: &CredentialsConfig,
    slug: &str,
    provider: &str,
    settings: &CdpMintSettings,
    seen: &mut BTreeMap<(String, String), String>,
    stored: &mut Vec<String>,
) -> MintOutcome {
    let account = token_account_name(slug);
    let minted = match mint_in_profile(&ProfileSource::Managed(slug.to_string()), settings).await {
        Ok(minted) => minted,
        Err(e) => return MintOutcome::new(MintStatus::Failed, format!("{e:#}")),
    };
    let fingerprint = minted.organization.to_string();
    let key = (provider.to_string(), fingerprint.clone());
    if let Some(first) = seen.get(&key) {
        // The same subscription reached through a second profile: keep the
        // first token, discard this one (it is dropped, and zeroed, here).
        let mut outcome = MintOutcome::new(
            MintStatus::DuplicateOrg,
            format!("same organization as '{first}'; this token was not stored"),
        );
        outcome.org_fingerprint = Some(fingerprint);
        outcome.duplicate_of = Some(first.clone());
        return outcome;
    }

    let credential = claude_token_credential(minted.token.expose().to_string());
    match store_minted_account(
        config,
        MintProvider::Claude,
        &account,
        &credential,
        Some(slug),
    )
    .await
    {
        Ok(_) => {
            seen.insert(key, account.clone());
            stored.push(account.clone());
            let mut outcome = MintOutcome::new(
                MintStatus::Minted,
                format!("stored as '{account}' (organization {fingerprint})"),
            );
            outcome.account = Some(account);
            outcome.org_fingerprint = Some(fingerprint);
            outcome
        }
        Err(e) => MintOutcome::new(
            MintStatus::Failed,
            format!("could not store the token: {e:#}"),
        ),
    }
}

/// Seal the stored token accounts under one vault unlock. Best effort, like
/// the session seal: an unavailable vault leaves them for `ah credentials push`.
async fn seal_token_accounts(
    config: &CredentialsConfig,
    vault_passphrase: Option<String>,
    accounts: &[String],
) -> BTreeMap<String, Option<String>> {
    let mut result: BTreeMap<String, Option<String>> =
        accounts.iter().map(|a| (a.clone(), None)).collect();
    let Ok(credentials_dir) = config.storage_dir() else {
        return result;
    };
    let mut vault = Vault::open(&credentials_dir);
    if !vault.is_initialized() {
        return result;
    }
    if !matches!(
        vault_unlock::try_unlock_vault(&mut vault, vault_passphrase, PromptPolicy::IfTerminal),
        Ok(Some(_))
    ) {
        return result;
    }
    if let Ok(registry) = ah_credentials::storage::load_registry(config).await {
        for name in accounts {
            let Some(account) =
                registry.find_account_by_name_and_agent(name, &AgentSoftware::Claude).cloned()
            else {
                continue;
            };
            if let Ok(
                vault_bridge::SealOutcome::Sealed(id) | vault_bridge::SealOutcome::Unchanged(id),
            ) = vault_bridge::seal_account(&mut vault, config, &account, None).await
            {
                result.insert(name.clone(), Some(id));
            }
        }
    }
    vault.lock();
    result
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

fn render(outcomes: &[Outcome], json_output: bool) -> Result<()> {
    if json_output {
        let results: Vec<_> = outcomes
            .iter()
            .map(|o| {
                let mut result = json!({
                    "browser": o.browser,
                    "profile": o.profile_dir,
                    "provider": o.provider,
                    "account": o.slug,
                    "status": o.status.as_str(),
                    "detail": o.detail,
                    "profileName": o.profile_name,
                    "email": o.email,
                    "vaultObject": o.sealed_object,
                });
                // Additive to `ah-browser-import/v1`: present only when a mint
                // was requested for the pair.
                if let Some(mint) = &o.mint {
                    result["mint"] = mint.to_json();
                }
                result
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema": IMPORT_REPORT_SCHEMA,
                // How often this run resolved the Safe Storage key: the process
                // cache makes it 0 (no encrypted cookie) or 1, never one per
                // profile (on macOS a lookup can be an interactive OS prompt).
                "keystoreUnlocks": browser_credentials_migration::chromium::keystore_unlock_count(),
                "results": results,
            }))?
        );
        return Ok(());
    }

    if outcomes.is_empty() {
        println!("No browser profiles matched the selection.");
        return Ok(());
    }
    let with_mint = outcomes.iter().any(|o| o.mint.is_some());
    let token_header = if with_mint {
        format!("{:<14} ", "TOKEN")
    } else {
        String::new()
    };
    println!(
        "{:<16} {:<12} {:<10} {:<22} {:<12} {token_header}DETAIL",
        "BROWSER", "PROFILE", "PROVIDER", "ACCOUNT", "STATUS"
    );
    for o in outcomes {
        let token = match (&o.mint, with_mint) {
            (Some(m), _) => format!("{:<14} ", m.status.as_str()),
            (None, true) => format!("{:<14} ", "-"),
            (None, false) => String::new(),
        };
        let detail = match &o.mint {
            Some(m) => format!("{}; token: {}", o.detail, m.detail),
            None => o.detail.clone(),
        };
        println!(
            "{:<16} {:<12} {:<10} {:<22} {:<12} {token}{detail}",
            o.browser,
            o.profile_dir,
            o.provider,
            o.slug,
            o.status.as_str(),
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Convert a bundle's cookies into writable Chromium cookies (plaintext, for a
/// `--password-store=basic` managed profile).
fn bundle_cookies(bundle: &SessionBundle) -> Vec<Cookie> {
    // A cookie with a null creation time makes Chromium's network service reject
    // the cookie-access report and restart (observed: "Invalid message ...
    // CookieAccessObserver", after which requests stall). The source capture
    // carries no creation time, so stamp the import time.
    let now = Utc::now().timestamp();
    bundle
        .cookies
        .iter()
        .map(|c| Cookie {
            domain: c.domain.clone(),
            name: c.name.clone(),
            path: c.path.clone(),
            value: CookieValue::Plaintext(c.value.clone()),
            expires: if c.expires > 0.0 {
                CookieExpiry::AtUnixSeconds(c.expires as i64)
            } else {
                CookieExpiry::Session
            },
            secure: c.secure,
            http_only: c.http_only,
            same_site: match c.same_site.as_str() {
                "Strict" => SameSite::Strict,
                "None" => SameSite::None,
                _ => SameSite::Lax,
            },
            created: now,
            last_accessed: now,
        })
        .collect()
}

/// `"Browser:Profile"` → `(browser, profile)`.
fn parse_selector(spec: &str) -> Result<(String, String)> {
    let (browser, profile) = spec.split_once(':').ok_or_else(|| {
        anyhow::anyhow!(
            "invalid selector '{spec}'. Expected `Browser:Profile` (e.g. `Chrome:Default`)"
        )
    })?;
    if browser.is_empty() || profile.is_empty() {
        bail!("invalid selector '{spec}'. Expected `Browser:Profile` (e.g. `Chrome:Default`)");
    }
    Ok((browser.to_string(), profile.to_string()))
}

fn resolve_browser_home(args: &ImportFromBrowserArgs) -> Option<PathBuf> {
    args.browser_home
        .clone()
        .or_else(|| std::env::var_os(BROWSER_HOME_ENV).filter(|v| !v.is_empty()).map(PathBuf::from))
}

fn parse_family(family: &str) -> Result<BrowserFamily> {
    match family.to_ascii_lowercase().as_str() {
        "chromium" => Ok(BrowserFamily::Chromium),
        "firefox" => Ok(BrowserFamily::Firefox),
        "safari" => Ok(BrowserFamily::Safari),
        other => bail!("unknown browser family '{other}'"),
    }
}

/// Map a scan provider id to the Agent Harbor agent its account is recorded as.
fn provider_agent(service: &str) -> Result<AgentSoftware> {
    Ok(match service {
        "claude" => AgentSoftware::Claude,
        "chatgpt" => AgentSoftware::Codex,
        "cursor" => AgentSoftware::CursorCli,
        "gemini" => AgentSoftware::Gemini,
        "grok" => AgentSoftware::Grok,
        other => bail!("provider '{other}' cannot be imported as a browser session"),
    })
}

/// The canonical login origin recorded for a provider's browser session.
fn provider_origin(service: &str) -> String {
    match service {
        "claude" => "https://claude.ai",
        "chatgpt" => "https://chatgpt.com",
        "cursor" => "https://cursor.com",
        "gemini" => "https://gemini.google.com",
        "grok" => "https://grok.com",
        _ => "https://example.invalid",
    }
    .to_string()
}

/// Recover which provider a managed profile holds from its authenticated
/// origins or login expectations (the inverse of [`provider_origin`]).
fn infer_service(metadata: &ProfileMetadata) -> Option<String> {
    let origins = metadata
        .authenticated_origins
        .keys()
        .cloned()
        .chain(metadata.login_expectations.iter().flat_map(|e| e.origins.iter().cloned()));
    for origin in origins {
        for service in ["claude", "chatgpt", "cursor", "gemini", "grok"] {
            if origin == provider_origin(service) {
                return Some(service.to_string());
            }
        }
    }
    None
}

fn source_provenance(target: &PlannedImport, now: chrono::DateTime<Utc>) -> SourceBrowserProfile {
    let device = gethostname::gethostname().to_string_lossy().trim().to_string();
    SourceBrowserProfile {
        browser_id: target.browser_name.clone(),
        display_name: target.profile_dir.clone(),
        profile_dir: target.profile_path.to_string_lossy().into_owned(),
        browser_family: Some(target.family.clone()),
        device: (!device.is_empty()).then_some(device),
        imported_at: Some(now),
    }
}

fn executor_id() -> String {
    let host = gethostname::gethostname().to_string_lossy().trim().to_string();
    if host.is_empty() {
        "local".to_string()
    } else {
        host
    }
}
