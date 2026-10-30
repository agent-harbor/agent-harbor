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
//! **The override.** A set `CLAUDE_CODE_OAUTH_TOKEN`, `ANTHROPIC_AUTH_TOKEN`
//! or `ANTHROPIC_API_KEY` outranks the written login, so the rotation would
//! be written and then ignored. The command reports that rather than letting
//! it look as though nothing happened.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Args;
use serde_json::{Value, json};

use ah_credentials::AgentSoftware;
use ah_credentials::claude_rotation::{
    ClaudeLoginStore, RotationPick, claude_login_store, claude_oauth_identity, claude_oauth_of,
    overriding_env_vars, pick_claude_account, with_claude_oauth,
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
    /// The macOS login Keychain item named in [`ClaudeLoginStore`].
    Keychain,
    /// The `.credentials.json` of the directory.
    File,
    /// `--dry-run`: nothing was written.
    None,
}

impl WriteTarget {
    fn as_str(self) -> &'static str {
        match self {
            WriteTarget::Keychain => "keychain",
            WriteTarget::File => "file",
            WriteTarget::None => "none",
        }
    }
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
        let pick = pick_claude_account(
            &candidates,
            &ah_credentials::PolicyWeights::default(),
            now,
            None,
        )
        .with_context(|| {
            format!(
                "every one of the {} Claude account(s) is excluded by the selection policy \
                 (inactive, expired, in back-off, or at its concurrency cap)",
                claude.len()
            )
        })?;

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
        let oauth = claude_oauth_of(&payload).cloned().with_context(|| {
            format!(
                "'{}' stores no claude.ai login (`claudeAiOauth`); only an account signed in to \
                 claude.ai can be rotated into a configuration directory",
                chosen.name
            )
        })?;
        let fresh_identity = claude_oauth_identity(&oauth);

        // Already active: say so and write nothing.
        let unchanged = existing
            .as_ref()
            .and_then(claude_oauth_of)
            .is_some_and(|current| current == &oauth);

        let target = if self.dry_run || unchanged {
            WriteTarget::None
        } else {
            write_login(&store, existing.as_ref(), &oauth).await?
        };

        let overrides = overriding_env_vars(|name| std::env::var(name).ok());
        self.report(
            &store,
            &pick,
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
        pick: &RotationPick,
        prior: Option<&str>,
        chosen_identity: Option<&str>,
        target: WriteTarget,
        unchanged: bool,
        overrides: &[&'static str],
        limits_note: Option<&'static str>,
    ) -> Result<()> {
        use std::io::Write as _;
        let readings = |account: &ah_credentials::claude_rotation::ScoredAccount| {
            let share = |value: Option<u8>| match value {
                Some(percent) => format!("{percent}%"),
                None => "unknown".to_string(),
            };
            json!({
                "account": account.account_name,
                "score": account.score,
                "fiveHourUsedPercent": account.readings.five_hour_used_percent,
                "weeklyUsedPercent": account.readings.weekly_used_percent,
                "fiveHour": share(account.readings.five_hour_used_percent),
                "weekly": share(account.readings.weekly_used_percent),
            })
        };
        if self.json {
            let view = json!({
                "home": store.home,
                "chosen": readings(&pick.chosen),
                "chosenIdentity": chosen_identity,
                "priorIdentity": prior,
                "runnersUp": pick.runners_up.iter().map(readings).collect::<Vec<_>>(),
                "excluded": pick.excluded,
                "wroteTo": target.as_str(),
                "changed": target != WriteTarget::None,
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
        writeln!(
            out,
            "{}: selected '{}' (5h {}, weekly {})",
            store.home.display(),
            pick.chosen.account_name,
            share(pick.chosen.readings.five_hour_used_percent),
            share(pick.chosen.readings.weekly_used_percent),
        )?;
        match prior {
            Some(prior) => writeln!(out, "  was: {prior}")?,
            None => writeln!(out, "  was: no login stored for this directory")?,
        }
        if let Some(identity) = chosen_identity {
            writeln!(out, "  now: {identity}")?;
        }
        if unchanged {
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
                        share(account.readings.five_hour_used_percent)
                    )
                })
                .collect();
            writeln!(out, "  behind it: {}", behind.join(", "))?;
        }
        if !pick.excluded.is_empty() {
            writeln!(
                out,
                "  excluded by the policy: {} (inactive, expired, in back-off or at the \
                 concurrency cap)",
                pick.excluded.join(", ")
            )?;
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

/// The login document of the first Keychain candidate that holds one.
#[cfg(target_os = "macos")]
async fn read_keychain(store: &ClaudeLoginStore) -> Option<Value> {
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

    /// A directory that does not exist is refused before anything is read,
    /// and so is a path that is not a directory: this command rewrites the
    /// login of whatever it is given, so it checks first.
    #[test]
    fn home_must_be_an_existing_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = RotateArgs {
            home: dir.path().join("absent"),
            dry_run: false,
            json: false,
        };
        assert!(missing.resolved_home().is_err());

        let file = dir.path().join("a-file");
        std::fs::write(&file, b"x").expect("write");
        let not_a_dir = RotateArgs {
            home: file,
            dry_run: false,
            json: false,
        };
        let error = not_a_dir.resolved_home().expect_err("not a directory");
        assert!(error.to_string().contains("is not a directory"), "{error}");

        let ok = RotateArgs {
            home: dir.path().to_path_buf(),
            dry_run: false,
            json: false,
        };
        assert_eq!(
            ok.resolved_home().expect("a directory"),
            dir.path().canonicalize().expect("canonical")
        );
    }
}
