// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah accounts rotate`: point one Claude Code configuration directory at the
//! least-spent account the operator already holds (milestone AL38 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! A **low-level** operation, which is why `--home <dir>` is required and has
//! no default: the command rewrites the active login of whatever directory it
//! is given, and inferring that directory from the environment is how one
//! rewrites the wrong one.
//!
//! It joins three things that already exist and models none of them again:
//!
//! 1. **The pick** is the Multi-Account Selection Policy
//!    (`ah_credentials::selection::score_account`, through
//!    [`ah_credentials::claude_rotation::pick_claude_account`]), fed the
//!    account-limits store so its weekly-pressure and five-hour-risk terms
//!    decide what "least spent" means. No selection logic lives here.
//! 2. **The write** is the store Claude Code reads for that directory
//!    (`specs/Remote-LLM-Proxy-Placeholder-Logins.md` § Store): the login
//!    Keychain item on macOS, the 0600 `.credentials.json` on Linux and as
//!    the documented macOS fallback.
//! 3. **The pickup** is Claude Code's own: an instance sharing the directory
//!    adopts a login another instance wrote (2.1.286 and later). This command
//!    signals nothing and restarts nothing.
//!
//! **It mints nothing.** The credential written is the selected account's own
//! sealed `claudeAiOauth`, already in the operator's store. There is no login
//! automation and no browser OAuth here.
//!
//! **Overriding the pick.** `--account <LABEL>` skips the policy and rotates
//! to exactly that account. The operator's explicit choice wins: an account
//! the policy would have excluded, or one the store says is out of quota
//! right now, is still written, with a warning that says which. Only an
//! impossible rotation is refused — an account that is not in the registry,
//! is not a Claude account, is encrypted, or holds no claude.ai login, since
//! there would be nothing to write.
//!
//! **The environment override.** A set `CLAUDE_CODE_OAUTH_TOKEN`, `ANTHROPIC_AUTH_TOKEN`
//! or `ANTHROPIC_API_KEY` outranks the written login, so the rotation would
//! be written and then ignored. The command reports that rather than letting
//! it look as though nothing happened.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Args;
use serde_json::{Value, json};

use ah_credentials::AgentSoftware;
use ah_credentials::claude_rotation::{
    ClaudeCredentialForm, ClaudeLoginStore, RotationPick, claude_credential_form,
    claude_login_store, claude_oauth_identity, claude_oauth_of, overriding_env_vars,
    pick_claude_account, with_claude_oauth,
};

use crate::config::ConfigResult;

/// `ah accounts rotate --home <dir>`.
#[derive(Debug, Clone, Args)]
pub struct RotateArgs {
    /// The Claude Code configuration directory to rotate — what
    /// `CLAUDE_CONFIG_DIR` names for the instances that share it. Required:
    /// this command rewrites the active login of the directory it is given,
    /// so it never guesses one.
    #[arg(long, value_name = "DIR")]
    pub home: PathBuf,
    /// Rotate to exactly this account instead of letting the selection
    /// policy choose: a registry account name, an alias, or
    /// `claude:<name>`. An explicit choice wins — an account the policy
    /// would have passed over, or one that is out of quota right now, is
    /// still written, with a warning saying so.
    #[arg(long, value_name = "LABEL")]
    pub account: Option<String>,
    /// Choose and report, writing nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// Print one JSON object and nothing else on stdout.
    #[arg(long)]
    pub json: bool,
}

/// Where the rotation was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriteTarget {
    /// The macOS login Keychain item named in [`ClaudeLoginStore`]. Only the
    /// macOS store writes it.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Keychain,
    /// The `.credentials.json` of the directory.
    File,
    /// `--dry-run`: nothing was written.
    None,
    /// The account holds a `claude setup-token`, which is delivered in the
    /// launch environment and is not of the store's OAuth shape, so the
    /// directory's login was deliberately left alone.
    Environment,
}

impl WriteTarget {
    fn as_str(self) -> &'static str {
        match self {
            WriteTarget::Keychain => "keychain",
            WriteTarget::File => "file",
            WriteTarget::None => "none",
            WriteTarget::Environment => "environment",
        }
    }
}

/// What the command decided to rotate to, from either path.
#[derive(Debug)]
struct Selection {
    /// The ranking, in the shape the report renders. For an override it
    /// holds the one chosen account, with the runners-up and exclusions the
    /// policy would have reported left empty: the policy did not decide.
    pick: RotationPick,
    /// Set when `--account` chose, and what it asked for.
    overridden: Option<String>,
    /// What is true of the choice but did not stop it: the policy would have
    /// excluded it, or the store says it is out of quota now. An override is
    /// the operator's call, so these inform rather than refuse.
    warnings: Vec<String>,
}

impl Selection {
    fn from_pick(pick: RotationPick) -> Self {
        Self {
            pick,
            overridden: None,
            warnings: Vec::new(),
        }
    }
}

/// The account `wanted` names, as the operator's explicit choice.
///
/// Refuses only an impossible rotation — not in the registry, not a Claude
/// account — because there would be nothing to write. Everything the policy
/// holds against the account becomes a warning: the explicit choice wins,
/// which is the whole point of the flag.
fn override_selection(
    wanted: &str,
    candidates: &[ah_credentials::AccountCandidate],
    weights: &ah_credentials::PolicyWeights,
    limits: &dyn ah_credentials::LimitSnapshotSource,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Selection> {
    // `claude:work` and `work` both name the Claude account `work`; an alias
    // does too, as every other account argument accepts.
    let bare = wanted
        .strip_prefix(&format!("{}:", AgentSoftware::Claude.cli_arg()))
        .unwrap_or(wanted);
    let (index, candidate) = candidates
        .iter()
        .enumerate()
        .find(|(_, candidate)| {
            candidate.account.name == bare
                || candidate.account.aliases.iter().any(|alias| alias == bare)
        })
        .with_context(|| {
            let known: Vec<&str> =
                candidates.iter().map(|candidate| candidate.account.name.as_str()).collect();
            format!(
                "no Claude account '{wanted}' is in the registry; it holds {}",
                if known.is_empty() {
                    "none".to_string()
                } else {
                    known.join(", ")
                }
            )
        })?;

    let mut warnings = Vec::new();
    let score = ah_credentials::score_account(candidate, weights, now, None, index);
    if score.is_none() {
        warnings.push(format!(
            "the selection policy would not have chosen '{}': it is inactive, expired, in \
             back-off, or at its concurrency cap. Rotating to it anyway because --account was \
             given",
            candidate.account.name
        ));
    }
    // Out of quota right now is the case the operator asked to be warned
    // about rather than stopped by.
    let account_id =
        ah_account_limits::account_id(candidate.account.agent, &candidate.account.name);
    if let Some(window) = limits.exhausted_window(&account_id, now.timestamp_millis()) {
        let until = window
            .reset_at
            .map(|reset| format!(" until {}", reset.to_rfc3339()))
            .unwrap_or_default();
        warnings.push(format!(
            "'{}' is itself out of quota{until} by the last reading; rotating to it anyway \
             because --account was given",
            candidate.account.name
        ));
    }

    Ok(Selection {
        pick: RotationPick {
            chosen: ah_credentials::claude_rotation::ScoredAccount {
                account_name: candidate.account.name.clone(),
                // The policy's score when it has one; an excluded account has
                // none, and reporting 0 would read as "scored lowest" rather
                // than "not scored".
                score: score.unwrap_or(f64::NAN),
                // As the policy reads them: a superseded 5-hour row (an
                // absent 5-hour limit, AL48-SEL) is never reported as a share.
                readings: ah_credentials::claude_rotation::PickReadings::of(&candidate.limits),
                concurrent_sessions: candidate.concurrent_sessions,
            },
            // The policy did not rank anything here.
            runners_up: Vec::new(),
            excluded: Vec::new(),
        },
        overridden: Some(wanted.to_string()),
        warnings,
    })
}

impl RotateArgs {
    /// Run the command.
    pub async fn run(self, config: &ConfigResult) -> Result<()> {
        let credentials = crate::credentials::commands::credentials_config_for(config)?;
        let home = self.resolved_home()?;
        let store = claude_login_store(&home, default_claude_home().as_deref());

        // 1. The pick, from the registry and the account-limits store.
        let registry = ah_credentials::storage::load_registry(&credentials)
            .await
            .context("reading the account registry")?;
        let claude: Vec<ah_credentials::Account> = registry
            .accounts
            .into_iter()
            .filter(|account| account.agent == AgentSoftware::Claude)
            .collect();
        if claude.is_empty() {
            bail!(
                "no Claude account is in the registry; add one with `ah accounts add` or \
                 `ah credentials import claude` before rotating"
            );
        }
        let (limits, limits_note) = limit_snapshots().await;
        let candidates = ah_credentials::candidates_with_live_counts(
            &claude,
            // Live counts need the daemon's session registry; a rotation is
            // an operator action on one directory, so the concurrency term
            // sees no load rather than a wrong one. The cap still applies to
            // whatever the registry's telemetry records.
            &ah_credentials::LiveSessionCounts::new(),
            limits.as_ref(),
        );
        let now = chrono::Utc::now();
        let weights = ah_credentials::PolicyWeights::default();
        let selection = match self.account.as_deref() {
            Some(wanted) => {
                override_selection(wanted, &candidates, &weights, limits.as_ref(), now)?
            }
            None => {
                let pick =
                    pick_claude_account(&candidates, &weights, now, None).with_context(|| {
                        format!(
                            "every one of the {} Claude account(s) is excluded by the selection \
                             policy (inactive, expired, in back-off, or at its concurrency cap); \
                             pass --account <LABEL> to rotate to one anyway",
                            claude.len()
                        )
                    })?;
                Selection::from_pick(pick)
            }
        };
        let pick = &selection.pick;

        // 2. What is active now, for the report and for idempotence.
        let existing = read_existing(&store).await;
        let prior = existing.as_ref().and_then(claude_oauth_of).and_then(claude_oauth_identity);

        // 3. The credential to write: the selected account's own sealed login.
        let chosen = claude
            .iter()
            .find(|account| account.name == pick.chosen.account_name)
            .expect("the pick names a registry account");
        let payload = ah_credentials::storage::read_account_credentials(&credentials, chosen, None)
            .await
            .with_context(|| {
                format!(
                    "reading the stored credential of '{}' (an encrypted account cannot be \
                     rotated without its passphrase)",
                    chosen.name
                )
            })?;
        // Which credential the account holds decides how it reaches an
        // instance, and whether the directory's store is the right place at
        // all (`specs/Remote-LLM-Proxy-Placeholder-Logins.md` § Store).
        let form = claude_credential_form(&payload);
        let (oauth, fresh_identity, unchanged, target) = match form {
            ClaudeCredentialForm::ClaudeAiOauth => {
                let oauth = claude_oauth_of(&payload)
                    .cloned()
                    .expect("the form says this payload holds a login");
                let identity = claude_oauth_identity(&oauth);
                let unchanged = existing
                    .as_ref()
                    .and_then(claude_oauth_of)
                    .is_some_and(|current| current == &oauth);
                let target = if self.dry_run || unchanged {
                    WriteTarget::None
                } else {
                    write_login(&store, existing.as_ref(), &oauth).await?
                };
                (Some(oauth), identity, unchanged, target)
            }
            // A setup token is delivered as `CLAUDE_CODE_OAUTH_TOKEN` in the
            // launch environment, not as the directory's `claudeAiOauth`
            // (whose OAuth shape it does not have), and `ah agent start`
            // already refuses to write the bare token there. It also
            // outranks whatever the store holds (§ Precedence), so writing
            // the store for such an account would be both malformed and
            // pointless. The command selects it and says how it is used.
            ClaudeCredentialForm::SetupToken => (None, None, false, WriteTarget::Environment),
            ClaudeCredentialForm::Neither => bail!(
                "'{}' holds neither a claude.ai login (`claudeAiOauth`) nor a setup token \
                 (`CLAUDE_CODE_OAUTH_TOKEN`); an API key is presented by the proxy, not by a \
                 configuration directory's login, so there is nothing to rotate to",
                chosen.name
            ),
        };
        let _ = &oauth;

        let overrides = overriding_env_vars(|name| std::env::var(name).ok());
        self.report(
            &store,
            &selection,
            form,
            prior.as_deref(),
            fresh_identity.as_deref(),
            target,
            unchanged,
            &overrides,
            limits_note,
        )
    }

    /// The directory, which must exist: a rotation into a directory Claude
    /// Code has never used would leave a login no instance reads.
    fn resolved_home(&self) -> Result<PathBuf> {
        let home = &self.home;
        let metadata = std::fs::symlink_metadata(home)
            .with_context(|| format!("--home {} cannot be read", home.display()))?;
        if !metadata.is_dir() {
            bail!("--home {} is not a directory", home.display());
        }
        // Canonical, so the Keychain suffix is the one Claude Code computed
        // for the same directory reached by another path.
        home.canonicalize()
            .with_context(|| format!("resolving --home {}", home.display()))
    }

    #[allow(clippy::too_many_arguments)]
    fn report(
        &self,
        store: &ClaudeLoginStore,
        selection: &Selection,
        form: ClaudeCredentialForm,
        prior: Option<&str>,
        chosen_identity: Option<&str>,
        target: WriteTarget,
        unchanged: bool,
        overrides: &[&'static str],
        limits_note: Option<&'static str>,
    ) -> Result<()> {
        use std::io::Write as _;
        let pick = &selection.pick;
        let readings = |account: &ah_credentials::claude_rotation::ScoredAccount| {
            let share = |value: Option<u8>| match value {
                Some(percent) => format!("{percent}%"),
                None => "unknown".to_string(),
            };
            // An account with no 5-hour limit (AL48-SEL, milestone AL52) has
            // no 5-hour share to report: `fiveHour` is null, not "unknown",
            // and `fiveHourLimit` says why.
            let five_hour = if account.readings.no_five_hour_cap() {
                Value::Null
            } else {
                Value::from(share(account.readings.five_hour_used_percent))
            };
            json!({
                "account": account.account_name,
                "score": account.score,
                "fiveHourUsedPercent": account.readings.five_hour_used_percent,
                "weeklyUsedPercent": account.readings.weekly_used_percent,
                "fiveHour": five_hour,
                "fiveHourLimit": account.readings.five_hour_limit.as_str(),
                "weekly": share(account.readings.weekly_used_percent),
            })
        };
        if self.json {
            let view = json!({
                "home": store.home,
                // `auto` when the policy chose, `override` when --account did.
                "selection": if selection.overridden.is_some() { "override" } else { "auto" },
                "requestedAccount": selection.overridden,
                "chosen": readings(&pick.chosen),
                "chosenIdentity": chosen_identity,
                "priorIdentity": prior,
                "runnersUp": pick.runners_up.iter().map(readings).collect::<Vec<_>>(),
                "excluded": pick.excluded,
                "selectionWarnings": selection.warnings,
                "credentialForm": match form {
                    ClaudeCredentialForm::ClaudeAiOauth => "claude-ai-oauth",
                    ClaudeCredentialForm::SetupToken => "setup-token",
                    ClaudeCredentialForm::Neither => "neither",
                },
                "deliveredBy": match form {
                    ClaudeCredentialForm::SetupToken => "CLAUDE_CODE_OAUTH_TOKEN",
                    _ => "store",
                },
                "wroteTo": target.as_str(),
                "changed": matches!(target, WriteTarget::Keychain | WriteTarget::File),
                "alreadyActive": unchanged,
                "overridingEnvVars": overrides,
                "limitsNote": limits_note,
            });
            writeln!(std::io::stdout(), "{view}")?;
            return Ok(());
        }

        let mut out = std::io::stdout();
        let share = |value: Option<u8>| match value {
            Some(percent) => format!("{percent}% used"),
            None => "usage unknown".to_string(),
        };
        // `5h 40% used`, or `no 5h cap` for an account with no 5-hour limit
        // (AL48-SEL): its superseded share is never printed.
        let five_hour = |readings: &ah_credentials::claude_rotation::PickReadings| {
            if readings.no_five_hour_cap() {
                "no 5h cap".to_string()
            } else {
                format!("5h {}", share(readings.five_hour_used_percent))
            }
        };
        writeln!(
            out,
            "{}: {} '{}' ({}, weekly {})",
            store.home.display(),
            if selection.overridden.is_some() {
                "rotating to"
            } else {
                "selected"
            },
            pick.chosen.account_name,
            five_hour(&pick.chosen.readings),
            share(pick.chosen.readings.weekly_used_percent),
        )?;
        if selection.overridden.is_some() {
            writeln!(out, "  chosen by --account, not by the selection policy")?;
        }
        match prior {
            Some(prior) => writeln!(out, "  was: {prior}")?,
            None => writeln!(out, "  was: no login stored for this directory")?,
        }
        if let Some(identity) = chosen_identity {
            writeln!(out, "  now: {identity}")?;
        }
        if target == WriteTarget::Environment {
            // Not a failure, and not a silent no-op either: the account is
            // usable, by a different mechanism than this directory's store.
            writeln!(
                out,
                "  this is a `claude setup-token` account. It is not of the store's OAuth shape, \
                 so the directory's login was left unchanged; a setup token is delivered in the \
                 environment instead, where it also outranks the stored login:"
            )?;
            writeln!(
                out,
                "    CLAUDE_CODE_OAUTH_TOKEN=<the token of '{}'>  (ah credentials status names it)",
                pick.chosen.account_name
            )?;
            writeln!(
                out,
                "  an already-running instance does not pick that up: the variable is read at \
                 start, so start the instance with it set"
            )?;
        } else if unchanged {
            writeln!(
                out,
                "  '{}' was already active; nothing written",
                pick.chosen.account_name
            )?;
        } else if self.dry_run {
            writeln!(out, "  --dry-run: nothing written")?;
        } else {
            writeln!(out, "  written to the {}", target.as_str())?;
        }
        if !pick.runners_up.is_empty() {
            let behind: Vec<String> = pick
                .runners_up
                .iter()
                .map(|account| {
                    format!(
                        "{} ({})",
                        account.account_name,
                        five_hour(&account.readings)
                    )
                })
                .collect();
            writeln!(out, "  behind it: {}", behind.join(", "))?;
        }
        if !pick.excluded.is_empty() {
            writeln!(
                out,
                "  excluded by the policy: {} (inactive, expired, in back-off, at the \
                 concurrency cap, or held at a limit)",
                pick.excluded.join(", ")
            )?;
        }
        for warning in &selection.warnings {
            writeln!(out, "  WARNING: {warning}")?;
        }
        if let Some(note) = limits_note {
            writeln!(out, "  {note}")?;
        }
        if !overrides.is_empty() {
            writeln!(
                out,
                "  WARNING: {} is set in this environment and outranks the stored login, so a \
                 Claude Code instance that inherits it keeps using that credential and ignores \
                 this rotation. Unset it where the instance runs.",
                overrides.join(" and ")
            )?;
        }
        Ok(())
    }
}

/// This user's default Claude configuration directory (`~/.claude`), when a
/// home directory is known.
fn default_claude_home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".claude"))
}

/// The account-limits store's windows, and a note when there are none: the
/// pick then rests on health and round-robin alone, which the operator must
/// be told rather than left to infer from a surprising choice.
async fn limit_snapshots() -> (
    std::sync::Arc<dyn ah_credentials::LimitSnapshotSource>,
    Option<&'static str>,
) {
    let path = ah_server::recorder::default_daemon_db_path();
    let loaded = async {
        let pool = ah_local_db::connection::open_sqlite_read_only(&path).await.ok()?;
        let store = ah_local_db::AccountLimitStore::new(&pool);
        ah_credentials::StoreLimitSnapshots::load(&store, ah_local_db::DEFAULT_TENANT_ID)
            .await
            .ok()
    }
    .await;
    match loaded {
        Some(snapshots) => (std::sync::Arc::new(snapshots), None),
        None => (
            std::sync::Arc::new(ah_credentials::StoreLimitSnapshots::default()),
            Some(
                "no account-limits readings were available, so the choice rests on account \
                 health alone; start the daemon and let it collect to choose by usage",
            ),
        ),
    }
}

/// The stored document of `store`, from whichever place holds it.
async fn read_existing(store: &ClaudeLoginStore) -> Option<Value> {
    if let Some(document) = read_keychain(store).await {
        return Some(document);
    }
    let bytes = tokio::fs::read(&store.file).await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Whether this is a test run that must leave the login Keychain alone
/// ([`ah_domain_types::test_harness::os_keyring_refusal`]): the Keychain then
/// holds no item as far as rotation is concerned, so it reads and writes the
/// credentials file, the documented fallback, instead of the developer's own
/// Claude login.
#[cfg(target_os = "macos")]
fn keychain_refused_under_test() -> bool {
    match ah_domain_types::test_harness::os_keyring_refusal() {
        Some(refusal) => {
            tracing::warn!("Claude login rotation: {refusal}");
            true
        }
        None => false,
    }
}

/// The login document of the first Keychain candidate that holds one.
#[cfg(target_os = "macos")]
async fn read_keychain(store: &ClaudeLoginStore) -> Option<Value> {
    if keychain_refused_under_test() {
        return None;
    }
    for service in &store.keychain_services {
        let output = tokio::process::Command::new("/usr/bin/security")
            .args(["find-generic-password", "-s", service, "-w"])
            .output()
            .await
            .ok()?;
        if !output.status.success() {
            continue;
        }
        let raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if let Ok(document) = serde_json::from_str::<Value>(&raw) {
            return Some(document);
        }
    }
    None
}

#[cfg(not(target_os = "macos"))]
async fn read_keychain(_store: &ClaudeLoginStore) -> Option<Value> {
    None
}

/// Write the login into the store, preferring the Keychain on macOS when an
/// item is already there.
async fn write_login(
    store: &ClaudeLoginStore,
    existing: Option<&Value>,
    oauth: &Value,
) -> Result<WriteTarget> {
    let document = with_claude_oauth(existing, oauth);
    #[cfg(target_os = "macos")]
    {
        if let Some(service) = existing_keychain_service(store).await {
            // `-U` updates the item in place, which keeps the access list
            // Claude Code created it with. Creating one instead would give it
            // this binary's access list, and Claude Code would be prompted on
            // its next read — the opposite of the point. So the Keychain is
            // written only when its item is already there, and a directory
            // with none falls to the file, which is the documented fallback.
            let body = serde_json::to_string(&document).context("serialising the login")?;
            let status = tokio::process::Command::new("/usr/bin/security")
                .args([
                    "add-generic-password",
                    "-U",
                    "-s",
                    &service,
                    "-a",
                    &keychain_account(store).await.unwrap_or_default(),
                    "-w",
                    &body,
                ])
                .status()
                .await
                .context("running /usr/bin/security to update the login Keychain")?;
            if status.success() {
                return Ok(WriteTarget::Keychain);
            }
            // A locked or unreachable login Keychain (an SSH session, most
            // often) is the documented case for the file fallback.
        }
    }
    write_credentials_file(&store.file, &document).await?;
    Ok(WriteTarget::File)
}

/// The Keychain candidate that already holds an item, if any.
#[cfg(target_os = "macos")]
async fn existing_keychain_service(store: &ClaudeLoginStore) -> Option<String> {
    if keychain_refused_under_test() {
        return None;
    }
    for service in &store.keychain_services {
        let status = tokio::process::Command::new("/usr/bin/security")
            .args(["find-generic-password", "-s", service])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await
            .ok()?;
        if status.success() {
            return Some(service.clone());
        }
    }
    None
}

/// The item's account attribute, kept as it is so the update matches the one
/// item rather than creating a second.
#[cfg(target_os = "macos")]
async fn keychain_account(store: &ClaudeLoginStore) -> Option<String> {
    let service = existing_keychain_service(store).await?;
    let output = tokio::process::Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", &service])
        .output()
        .await
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("\"acct\"<blob>=") {
            return Some(rest.trim().trim_matches('"').to_string());
        }
    }
    None
}

/// Replace `path` with `document` at mode 0600, atomically: a reader never
/// sees a half-written login.
async fn write_credentials_file(path: &Path, document: &Value) -> Result<()> {
    let body = serde_json::to_vec_pretty(document).context("serialising the login")?;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let staging = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name().and_then(|name| name.to_str()).unwrap_or("credentials.json"),
        std::process::id()
    ));
    tokio::fs::write(&staging, &body)
        .await
        .with_context(|| format!("writing {}", staging.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        tokio::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o600))
            .await
            .with_context(|| format!("setting the mode of {}", staging.display()))?;
    }
    tokio::fs::rename(&staging, path)
        .await
        .with_context(|| format!("publishing {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The file is replaced at 0600 with the login set and every other member
    /// kept, and no staging file is left behind.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_credentials_file_is_replaced_privately_and_keeps_other_members() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(".credentials.json");
        let existing = json!({
            "claudeAiOauth": {"accessToken": "AL38-old"},
            "mcpOAuth": {"server": {"accessToken": "AL38-mcp"}},
        });
        tokio::fs::write(&path, serde_json::to_vec(&existing).expect("json"))
            .await
            .expect("seed");

        let document = with_claude_oauth(Some(&existing), &json!({"accessToken": "AL38-new"}));
        write_credentials_file(&path, &document).await.expect("write");

        let read: Value =
            serde_json::from_slice(&tokio::fs::read(&path).await.expect("read")).expect("json");
        assert_eq!(read["claudeAiOauth"]["accessToken"], "AL38-new");
        assert_eq!(read["mcpOAuth"]["server"]["accessToken"], "AL38-mcp");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = tokio::fs::metadata(&path).await.expect("metadata").permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "the login is owner-only");
        }
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .expect("read dir")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "no staging file left: {leftovers:?}");
    }

    fn claude(
        name: &str,
        aliases: &[&str],
        five_hour: Option<u8>,
    ) -> ah_credentials::AccountCandidate {
        let mut account = ah_credentials::Account::new(name.to_string(), AgentSoftware::Claude);
        account.status = ah_credentials::AccountStatus::Active;
        account.aliases = aliases.iter().map(|alias| (*alias).to_string()).collect();
        ah_credentials::AccountCandidate {
            account,
            limits: ah_credentials::AccountLimits {
                rolling_5h: five_hour.map(|share| ah_credentials::RateLimitInfo {
                    usage_percent: Some(share),
                    ..ah_credentials::RateLimitInfo::default()
                }),
                ..ah_credentials::AccountLimits::default()
            },
            concurrent_sessions: 0,
            overdue_target_seconds: None,
        }
    }

    fn at() -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339("2026-10-30T12:00:00Z")
            .expect("a time")
            .with_timezone(&chrono::Utc)
    }

    /// `--account` names an account by its registry name, by an alias, or
    /// with the agent prefix every other account argument accepts.
    #[test]
    #[serial_test::parallel(env)]
    fn the_override_accepts_a_name_an_alias_or_the_agent_prefix() {
        let candidates = vec![
            claude("work", &["main"], Some(10)),
            claude("spare", &[], Some(90)),
        ];
        let weights = ah_credentials::PolicyWeights::default();
        let limits = ah_credentials::StoreLimitSnapshots::default();
        for wanted in ["spare", "claude:spare"] {
            let selection =
                override_selection(wanted, &candidates, &weights, &limits, at()).expect(wanted);
            assert_eq!(selection.pick.chosen.account_name, "spare");
            assert_eq!(selection.overridden.as_deref(), Some(wanted));
            // The policy ranked nothing: the operator chose.
            assert!(selection.pick.runners_up.is_empty());
            assert!(selection.pick.excluded.is_empty());
        }
        let by_alias =
            override_selection("main", &candidates, &weights, &limits, at()).expect("alias");
        assert_eq!(by_alias.pick.chosen.account_name, "work");
        // The readings travel, so the report says what it is rotating to.
        assert_eq!(
            by_alias.pick.chosen.readings.five_hour_used_percent,
            Some(10)
        );
    }

    /// An account that is not there is refused, and the error names what is:
    /// a rotation to a nonexistent account has nothing to write.
    #[test]
    #[serial_test::parallel(env)]
    fn the_override_refuses_an_account_that_is_not_in_the_registry() {
        let candidates = vec![claude("work", &[], Some(10))];
        let weights = ah_credentials::PolicyWeights::default();
        let limits = ah_credentials::StoreLimitSnapshots::default();
        let error = override_selection("absent", &candidates, &weights, &limits, at())
            .expect_err("not in the registry");
        let text = format!("{error:#}");
        assert!(text.contains("no Claude account 'absent'"), "{text}");
        assert!(text.contains("work"), "it names what is there: {text}");
    }

    /// An account the policy would have passed over is still rotated to —
    /// the explicit choice wins — with a warning that says why it would not
    /// have been chosen.
    #[test]
    #[serial_test::parallel(env)]
    fn the_override_warns_about_an_ineligible_account_and_proceeds() {
        let weights = ah_credentials::PolicyWeights::default();
        let limits = ah_credentials::StoreLimitSnapshots::default();
        let mut inactive = claude("paused", &[], Some(0));
        inactive.account.status = ah_credentials::AccountStatus::Inactive;
        let candidates = vec![inactive, claude("work", &[], Some(10))];

        let selection =
            override_selection("paused", &candidates, &weights, &limits, at()).expect("proceeds");
        assert_eq!(selection.pick.chosen.account_name, "paused");
        assert_eq!(selection.warnings.len(), 1, "{:?}", selection.warnings);
        assert!(
            selection.warnings[0].contains("would not have chosen"),
            "{:?}",
            selection.warnings
        );
        assert!(
            selection.pick.chosen.score.is_nan(),
            "an excluded account has no score"
        );

        // An eligible account warns about nothing.
        let fine = override_selection("work", &candidates, &weights, &limits, at()).expect("fine");
        assert!(fine.warnings.is_empty());
        assert!(fine.pick.chosen.score.is_finite());
    }

    /// An account that is itself out of quota warns and proceeds, which is
    /// the case the flag exists for: the operator knows something the store
    /// does not.
    #[test]
    #[serial_test::parallel(env)]
    fn the_override_warns_about_an_exhausted_account_and_proceeds() {
        let weights = ah_credentials::PolicyWeights::default();
        let candidates = vec![claude("work", &[], Some(100))];
        let reset_at = at() + chrono::Duration::hours(2);
        let limits =
            ah_credentials::StoreLimitSnapshots::from_windows([ah_account_limits::WindowValues {
                account_id: ah_account_limits::account_id(
                    ah_credentials::AgentSoftware::Claude,
                    "work",
                ),
                agent: ah_credentials::AgentSoftware::Claude.cli_arg().to_string(),
                limit_provider: ah_account_limits::LimitProvider::Anthropic,
                window_kind: ah_account_limits::WindowKind::Rolling5h,
                scope: String::new(),
                label: None,
                used_percent: Some(100.0),
                used: None,
                limit_value: None,
                unit: None,
                status: ah_account_limits::WindowStatus::Limited,
                reset_at_ms: Some(reset_at.timestamp_millis()),
                window_seconds: Some(18_000),
                observed_at_ms: at().timestamp_millis() - 60_000,
                source: ah_account_limits::LimitSource::ProviderApi,
                source_detail: None,
                device_id: "device-al38".to_string(),
                observation_id: ah_account_limits::ObservationId::generate(1),
            }]);

        let selection =
            override_selection("work", &candidates, &weights, &limits, at()).expect("proceeds");
        assert_eq!(selection.pick.chosen.account_name, "work");
        let said: String = selection.warnings.join(" | ");
        assert!(said.contains("out of quota"), "{said}");
        assert!(said.contains("--account was given"), "{said}");
    }

    /// A setup-token account is selectable: the command must not refuse it,
    /// because it is a usable Claude account — it simply reaches an instance
    /// through `CLAUDE_CODE_OAUTH_TOKEN` rather than the directory's store,
    /// which is not of its shape. The form detection is what the command
    /// branches on, so the branch is pinned here.
    #[test]
    fn a_setup_token_account_is_a_recognised_form_not_a_refusal() {
        let setup = serde_json::json!({
            "CLAUDE_CODE_OAUTH_TOKEN": "sk-ant-oat01-AL38",
            "token_kind": "setup-token",
        });
        assert_eq!(
            ah_credentials::claude_rotation::claude_credential_form(&setup),
            ClaudeCredentialForm::SetupToken
        );
        // Which the command renders as the environment outcome, written
        // nowhere and reported as changed: false.
        assert_eq!(WriteTarget::Environment.as_str(), "environment");
        assert!(!matches!(
            WriteTarget::Environment,
            WriteTarget::Keychain | WriteTarget::File
        ));

        // A login is still the store's form, and an API key is neither.
        assert_eq!(
            ah_credentials::claude_rotation::claude_credential_form(
                &serde_json::json!({"claudeAiOauth": {"accessToken": "t"}})
            ),
            ClaudeCredentialForm::ClaudeAiOauth
        );
        assert_eq!(
            ah_credentials::claude_rotation::claude_credential_form(
                &serde_json::json!({"ANTHROPIC_API_KEY": "sk-ant-api03-x"})
            ),
            ClaudeCredentialForm::Neither
        );
    }

    /// A directory that does not exist is refused before anything is read,
    /// and so is a path that is not a directory: this command rewrites the
    /// login of whatever it is given, so it checks first.
    #[test]
    #[serial_test::parallel(env)]
    fn home_must_be_an_existing_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = RotateArgs {
            home: dir.path().join("absent"),
            account: None,
            dry_run: false,
            json: false,
        };
        assert!(missing.resolved_home().is_err());

        let file = dir.path().join("a-file");
        std::fs::write(&file, b"x").expect("write");
        let not_a_dir = RotateArgs {
            home: file,
            account: None,
            dry_run: false,
            json: false,
        };
        let error = not_a_dir.resolved_home().expect_err("not a directory");
        assert!(error.to_string().contains("is not a directory"), "{error}");

        let ok = RotateArgs {
            home: dir.path().to_path_buf(),
            account: None,
            dry_run: false,
            json: false,
        };
        assert_eq!(
            ok.resolved_home().expect("a directory"),
            dir.path().canonicalize().expect("canonical")
        );
    }
}
