// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // the review commands narrate themselves on stdout

//! An `ah review changes|codebase` invocation, resolved: which reviewers run,
//! which refusals cost nothing, the launcher and its flags, the accounts the
//! reviewers are fanned out across, and where the run lives.
//!
//! Everything here is argument resolution for the dispatcher
//! (`super::dispatch`). None of it launches anything: the launcher facts and
//! flags become the workflow task's launch envelope, which the daemon applies
//! to every reviewer session it starts.

use super::{ReviewCommonArgs, ReviewMergePolicy, ReviewPushPolicy};
use crate::agent::start::HomeIsolationMode;
use ah_domain_types::AgentSoftware;
use ah_fs_snapshots::WorkingCopyMode;
use ah_lib_loader::AhLib;
use anyhow::Context as _;
use std::collections::BTreeSet;
use std::fs;
use std::io::IsTerminal;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use super::subject::*;

pub(crate) const DEFAULT_REVIEWERS: &[&str] = &[
    "goal-adherence",
    "test-integrity",
    "security",
    "dependency-hygiene",
    "architecture",
    "duplication",
    "idioms",
    "compatibility",
    "corner-cases",
];

pub(crate) const SECURITY_SUITE_REVIEWERS: &[&str] = &[
    "security-access-control",
    "security-auth",
    "security-execution-boundaries",
    "security-injection",
    "security-secrets",
    "security-lifecycle",
];

/// The notice for the reviewed repository's own `.ah/ah-lib-overlay`, which
/// is not used: the repository under review does not choose its review's
/// prompts or loop (`specs/CLI/review.md` § "PROMPT TEMPLATE AND PROJECT
/// INSTRUCTION RULES"). `None` when there is no such directory, or when the
/// person named an overlay (`--ah-lib-overlay`, or their own configuration).
pub(crate) fn unnamed_repository_overlay(ah_lib: &AhLib, repo_root: &Path) -> Option<String> {
    let overlay = repo_root.join(".ah/ah-lib-overlay");
    if ah_lib.overlay_path().is_some() || !overlay.is_dir() {
        return None;
    }
    Some(format!(
        "ah review: not using {}: the repository under review does not choose the prompts or \
         the loop of its review. To use it, name it: --ah-lib-overlay {}",
        overlay.display(),
        overlay.display()
    ))
}

pub(crate) fn resolve_reviewers(common: &ReviewCommonArgs) -> Vec<String> {
    let mut selected = BTreeSet::new();

    if let Some(ref list) = common.reviewers {
        for name in list {
            add_reviewer_selection(&mut selected, &normalize_reviewer_name(name));
        }
    }

    add_shortcut_reviewers(common, &mut selected);

    if selected.is_empty() {
        return DEFAULT_REVIEWERS.iter().map(|name| (*name).to_string()).collect();
    }

    selected.into_iter().collect()
}

pub(crate) fn add_reviewer_selection(selected: &mut BTreeSet<String>, reviewer: &str) {
    if reviewer == "security-suite" {
        selected.extend(SECURITY_SUITE_REVIEWERS.iter().map(|name| (*name).to_string()));
    } else {
        selected.insert(reviewer.to_string());
    }
}

pub(crate) fn add_shortcut_reviewers(common: &ReviewCommonArgs, selected: &mut BTreeSet<String>) {
    let shortcuts = [
        (common.goal_adherence, "goal-adherence"),
        (common.test_integrity, "test-integrity"),
        (common.security, "security"),
        (common.security_access_control, "security-access-control"),
        (common.security_auth, "security-auth"),
        (
            common.security_execution_boundaries,
            "security-execution-boundaries",
        ),
        (common.security_injection, "security-injection"),
        (common.security_secrets, "security-secrets"),
        (common.security_lifecycle, "security-lifecycle"),
        (common.dependency_hygiene, "dependency-hygiene"),
        (common.architecture, "architecture"),
        (common.duplication, "duplication"),
        (common.performance, "performance"),
        (common.concurrency, "concurrency"),
        (common.idioms, "idioms"),
        (common.compatibility, "compatibility"),
        (common.corner_cases, "corner-cases"),
        (common.accessibility, "accessibility"),
    ];
    for (enabled, reviewer) in shortcuts {
        if enabled {
            selected.insert(reviewer.to_string());
        }
    }
    if common.security_suite {
        selected.extend(SECURITY_SUITE_REVIEWERS.iter().map(|name| (*name).to_string()));
    }
}

pub(crate) fn validate_reviewers(reviewers: &[String]) -> anyhow::Result<()> {
    for reviewer in reviewers {
        if reviewer_prompt_names(reviewer).is_none() {
            anyhow::bail!(
                "unknown built-in reviewer '{reviewer}'. Use --reviewers with one of: {}",
                all_reviewer_names().join(", ")
            );
        }
    }
    Ok(())
}

pub(crate) fn uses_remote_review_sandbox(common: &ReviewCommonArgs) -> bool {
    use ah_domain_types::sandbox::SandboxKind;
    matches!(
        review_launcher_sandbox_kind(common),
        Ok(SandboxKind::Vm | SandboxKind::Devcontainer)
    )
}

/// The sandbox kind of the review agents' launchers: `disabled` under
/// `--no-sandbox`, otherwise `--sandbox-type` (a built-in profile's kind
/// name; `remote-vm` / `remote-devcontainer` are its aliases of `vm` /
/// `devcontainer`).
///
/// # Errors
///
/// `--sandbox-type` names no sandbox kind.
pub(crate) fn review_launcher_sandbox_kind(
    common: &ReviewCommonArgs,
) -> anyhow::Result<ah_domain_types::sandbox::SandboxKind> {
    use ah_domain_types::sandbox::SandboxKind;
    if common.no_sandbox {
        return Ok(SandboxKind::Disabled);
    }
    let spelled = match common.sandbox_type.as_str() {
        "remote-vm" => "vm",
        "remote-devcontainer" => "devcontainer",
        other => other,
    };
    SandboxKind::parse(spelled).map_err(|error| {
        anyhow::anyhow!("--sandbox-type {}: {}", common.sandbox_type, error.message)
    })
}

/// Refuse an invocation whose flags contradict each other, before anything
/// exists: a refused configuration must cost nothing.
pub(crate) fn validate_review_configuration(common: &ReviewCommonArgs) -> anyhow::Result<()> {
    if common.jobs == Some(0) {
        anyhow::bail!("--jobs must be at least 1");
    }
    validate_review_execution_target(common)?;
    validate_review_completion_policy(common)?;
    Ok(())
}

/// Refuse a review campaign whose execution-target selectors the reviewer
/// launchers would silently drop.
///
/// The launch envelope (`super::dispatch::launch_envelope`) forwards
/// `--vm-orchestrator`, `--vm-guest-os`, `--vm-name` and `--starting-point` to
/// every reviewer regardless of
/// `review_launcher_sandbox_kind`, which defaults to `local`. Without this
/// check a campaign asking for VM-isolated reviewers gets N reviewers running
/// on the host instead, with nothing reported. This runs from
/// `validate_review_configuration`, which the dispatcher calls before it
/// creates the run directory, registers the run, or hands it to the loop that
/// spawns a single reviewer — so the operator gets one clear error instead of
/// N failing agents.
pub(crate) fn validate_review_execution_target(common: &ReviewCommonArgs) -> anyhow::Result<()> {
    let kind = review_launcher_sandbox_kind(common)?;
    crate::agent::start::ensure_execution_target_honors_selectors(
        kind,
        "--sandbox-type",
        kind.as_str(),
        crate::agent::start::ExecutionTargetSelectors {
            vm_orchestrator: common.vm_orchestrator.as_str(),
            vm_guest_os: common.vm_guest_os.as_str(),
            vm_name: common.vm_name.as_deref(),
            starting_point: common.starting_point.as_ref(),
        },
    )
}

pub(crate) fn validate_review_completion_policy(common: &ReviewCommonArgs) -> anyhow::Result<()> {
    if common.push_policy == ReviewPushPolicy::OnPass
        && common.merge_policy != ReviewMergePolicy::OnPass
    {
        anyhow::bail!("--push-policy on-pass requires --merge-policy on-pass");
    }

    if common.merge_policy == ReviewMergePolicy::OnPass
        && matches!(
            common.working_copy.unwrap_or(WorkingCopyMode::InPlace),
            WorkingCopyMode::InPlace
        )
    {
        anyhow::bail!(
            "--merge-policy on-pass requires an isolated reviewer working copy; \
             pass --working-copy isolated, --working-copy worktree, or --working-copy cow-overlay"
        );
    }

    Ok(())
}

pub(crate) fn effective_review_launcher_agent(agent: AgentSoftware) -> AgentSoftware {
    match agent {
        // `ah cursor` is intentionally the Cursor CLI compatibility alias;
        // `ah cursor-gui` is the separate GUI launcher.
        AgentSoftware::Cursor => AgentSoftware::CursorCli,
        other => other,
    }
}

pub(crate) fn write_owner_only_file(path: &Path, contents: impl AsRef<[u8]>) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        match fs::set_permissions(path, fs::Permissions::from_mode(0o600)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(e).with_context(|| format!("failed to restrict {}", path.display()));
            }
        }
    }

    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    let mut file = options
        .open(path)
        .with_context(|| format!("failed to open {}", path.display()))?;
    file.write_all(contents.as_ref())
        .with_context(|| format!("failed to write {}", path.display()))?;
    file.flush().with_context(|| format!("failed to flush {}", path.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("failed to restrict {}", path.display()))?;
    }

    Ok(())
}

/// Compute the per-reviewer account assignment for the campaign.
///
/// Returns a vector of length `reviewers.len()`. Each entry is either:
/// - `Some(name)` — this reviewer should launch with `--account NAME`;
/// - `None` — this reviewer doesn't get a pre-resolved account; the
///   per-launcher (M9) resolver will pick one when the reviewer runs.
///
/// Resolution order:
/// 1. `--account NAME` (explicit single account) → every reviewer pinned
///    to NAME, regardless of how many active accounts the registry has.
///    Back-compat with the pre-`balanced` behaviour.
/// 2. Effective strategy = `balanced` (`auto` is its alias; from `--accounts-strategy`,
///    configured credentials strategy, or the `review codebase` default)
///    AND the registry has 2+ active accounts for `common.agent` → the
///    launcher's admission-aware selection with one slot per reviewer
///    ([`fan_out_accounts_via_policy`]): the reviewers spread across the
///    accounts in score order, each account's live sessions and the
///    reviewers placed before it counted against its concurrency bound, and
///    no reviewer placed on an account the admission gate refused.
/// 3. Otherwise → return all `None`s. The per-launcher resolver handles
///    single-account selection for each reviewer independently.
///
/// Registry load failures are logged but do not fail the campaign;
/// the function returns all `None`s and per-launcher resolution takes
/// over. This keeps the registry from becoming a hard dependency of
/// every review run.
///
/// Under a repository LLM policy (`repo_policy`, the policy of the reviewed
/// repository's governed set, `RAR-AREQ4`) an explicit `--account` outside the
/// permitted accounts is refused before any reviewer is spawned, and the fan-out
/// only ever assigns permitted accounts (preferred ones first). Each reviewer's
/// launcher enforces the same policy again for the accounts it resolves itself.
pub(crate) async fn resolve_per_reviewer_accounts(
    mode: ReviewSubjectKind,
    common: &ReviewCommonArgs,
    reviewers: &[String],
    repo_policy: Option<&ah_credentials::config::EffectiveRepoLlmPolicy>,
) -> anyhow::Result<Vec<Option<String>>> {
    // Rule 1: explicit --account pins every reviewer — if the reviewed
    // repositories permit it.
    if let Some(account) = common.account.as_ref() {
        // A label (checked in `dispatch::resolve`, before the run starts) is
        // matched by policy in its canonical spelling.
        let token = crate::agent::account_resolution::LaunchAccount::parse(account)?.lookup_key();
        if let Some(policy) = repo_policy.filter(|policy| !policy.permits_token(&token)) {
            anyhow::bail!(
                "{}: --account {account} is not permitted by the reviewed repositories [{}]; \
                 permitted accounts: [{}]",
                ah_credentials::config::DISJOINT_REPOSITORY_LLM_POLICY_CODE,
                policy.governed_repositories.join(", "),
                policy
                    .permitted_accounts
                    .iter()
                    .map(|account| account.qualified())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        return Ok(vec![Some(account.clone()); reviewers.len()]);
    }

    // Determine the effective strategy.
    let mut credentials_config = match load_credentials_config() {
        Ok(cfg) => cfg,
        Err(err) => {
            tracing::debug!(
                "credentials config unavailable for review fan-out ({err:#}); \
                 deferring to per-launcher resolution"
            );
            return Ok(vec![None; reviewers.len()]);
        }
    };
    credentials_config.selection_strategy =
        effective_review_account_strategy(mode, common, credentials_config.selection_strategy);

    // Rule 3a: only `balanced` (alias `auto`) triggers the multi-slot fan-out path. Other
    // strategies (Default / RoundRobin / HighestLimit) are designed
    // around single-account selection and are deferred to the
    // per-launcher resolver, which will rotate / pick per reviewer
    // exactly as it does today.
    if credentials_config.selection_strategy != ah_credentials::SelectionStrategy::Balanced {
        return Ok(vec![None; reviewers.len()]);
    }

    // Load the registry. Failure here is non-fatal — defer to the
    // per-launcher path so the campaign isn't blocked on a missing
    // registry directory in dev environments.
    let registry = ah_credentials::AccountRegistry::new(credentials_config.clone());
    if let Err(err) = registry.load().await {
        // The cause is withheld (`3d48bd312`): `ah_credentials::Error` renders
        // its source, and `Error::Toml` quotes the offending line of
        // `accounts.toml` verbatim — a line that can itself be a secret. Only
        // the variant-derived classification is logged.
        tracing::debug!(
            error_kind = err.public_classification(),
            "credentials registry load failed for review fan-out; \
             deferring to per-launcher resolution"
        );
        return Ok(vec![None; reviewers.len()]);
    }

    let active_accounts = registry.active_accounts_for_agent(&common.agent).await;
    // The live sessions per account, as a launch reads them: this device's
    // daemon session registry and the load other devices report for the same
    // accounts (decision Q86). Without a daemon database the counts are
    // empty, as for a lone launcher.
    let affinity = crate::agent::session_affinity::LaunchAccountAffinity::open(
        crate::agent::session_affinity::LaunchAccountAffinity::daemon_db_path().as_deref(),
        None,
    )
    .await;
    let mut live_session_counts = affinity.live_session_counts(None).await;
    affinity.add_other_devices_load(&mut live_session_counts, common.agent).await;
    // The accounts' usage windows (the daemon database's account limits
    // store, AL9). Like the registry, best effort: without them the policy
    // scores as it does with no telemetry, and the admission stage holds an
    // account with no reading to the smaller of the configured cap and 2.
    let refusal = crate::daemon::direct_db_open::direct_daemon_db_open_refusal(
        "reading the accounts' usage windows",
        crate::daemon::direct_db_open::DirectDbOpen::Primary,
    );
    if let Some(refusal) = &refusal {
        tracing::debug!(%refusal, "account pick: scoring without usage windows");
    }
    let limits = match ah_local_db::Database::default_daemon_path() {
        Ok(_) if refusal.is_some() => ah_credentials::StoreLimitSnapshots::default(),
        Ok(path) => ah_credentials::StoreLimitSnapshots::load_daemon_database(&path)
            .await
            .unwrap_or_else(|err| {
                tracing::debug!(
                    error = %err,
                    "account limits store unreadable; review fan-out scores without usage"
                );
                ah_credentials::StoreLimitSnapshots::default()
            }),
        Err(_) => ah_credentials::StoreLimitSnapshots::default(),
    };
    let result = fan_out_accounts_via_policy(
        &credentials_config,
        &common.agent,
        reviewers,
        &active_accounts,
        &live_session_counts,
        &limits,
        repo_policy,
    )
    .await?;
    tracing::info!(
        reviewers = reviewers.len(),
        active_accounts = active_accounts.len(),
        assigned = result.iter().filter(|x| x.is_some()).count(),
        "Resolved per-reviewer accounts via SelectionStrategy::Balanced fan-out"
    );
    Ok(result)
}

pub(crate) fn effective_review_account_strategy(
    mode: ReviewSubjectKind,
    common: &ReviewCommonArgs,
    configured_strategy: ah_credentials::SelectionStrategy,
) -> ah_credentials::SelectionStrategy {
    if let Some(strategy_override) = common.accounts_strategy {
        return strategy_override;
    }

    if matches!(mode, ReviewSubjectKind::Codebase)
        && configured_strategy == ah_credentials::SelectionStrategy::Default
    {
        return ah_credentials::SelectionStrategy::Balanced;
    }

    configured_strategy
}

/// Given the agent and the *already-loaded* active accounts, fan the
/// reviewers out across accounts and return a per-reviewer assignment
/// vector. Extracted so the policy branch is testable without setting up an
/// AccountRegistry or a daemon database on disk.
///
/// The assignment is an implicit choice, planned once before any reviewer
/// starts; the reviewers' launchers receive it as `--account-hint`
/// ([`super::dispatch::launch_envelope_with_accounts`]) and re-check it at
/// their own bind, since the review loop starts reviewers in waves. It is
/// bounded here too, exactly as a launch's own choice is
/// (`specs/Credentials-Management.md` § Five-hour admission, "Every binding
/// path", `MAS-INV7`, `MAS-CON1`): the admission-aware selection of the
/// launcher for one slot per reviewer
/// ([`crate::agent::credential_selection::select_credentials_for_slots`]),
/// with the accounts' live sessions (`live_session_counts`), their usage
/// windows (`limits`, the 5-hour and weekly gates) and the operator's
/// `[credentials.selection]` in `config` (the configured cap and the overdue
/// boost). Each reviewer's slot counts the reviewers placed before it; none is
/// bound to an account at its concurrency bound or to one the gate refused.
/// The fan-out is the operator's launch of `ah review codebase` in a terminal,
/// so it selects as an interactive launch (an assumption pending approval,
/// EWS9 S3): a reviewer that no account can take within its bound goes above
/// one only by the logged `cap_override` (or the gate's logged override when
/// the gate refuses every account), never silently.
///
/// With a repository policy the accounts it excludes are removed before the
/// fan-out (so a reviewer is never assigned one), `preferred-accounts` rank
/// first, and an account list the policy filters to nothing is the
/// fail-closed [`ah_credentials::NoPermittedAccountError`].
pub(crate) async fn fan_out_accounts_via_policy(
    config: &ah_credentials::CredentialsConfig,
    agent: &ah_credentials::AgentSoftware,
    reviewers: &[String],
    active_accounts: &[ah_credentials::Account],
    live_session_counts: &ah_credentials::LiveSessionCounts,
    limits: &dyn ah_credentials::LimitSnapshotSource,
    repo_policy: Option<&ah_credentials::config::EffectiveRepoLlmPolicy>,
) -> anyhow::Result<Vec<Option<String>>> {
    let permitted = match repo_policy {
        Some(policy) => {
            let candidates = ah_credentials::candidates_with_live_counts(
                active_accounts,
                live_session_counts,
                limits,
            );
            ah_credentials::filter_candidates_by_repo_policy(&candidates, policy, agent)?
                .candidates
                .len()
        }
        None => active_accounts.len(),
    };
    // With 0 or 1 (permitted) active accounts there's nothing to fan out;
    // single-account semantics are simpler to reason about via the
    // per-launcher resolver, which applies the same policy and bound.
    if permitted < 2 {
        return Ok(vec![None; reviewers.len()]);
    }
    let selected = crate::agent::credential_selection::select_credentials_for_slots(
        config,
        agent,
        active_accounts,
        repo_policy,
        live_session_counts,
        limits,
        ah_credentials::LaunchClass::Interactive,
        reviewers.len(),
    )
    .await?;
    let mut result = vec![None; reviewers.len()];
    for (slot, choice) in selected.into_iter().enumerate() {
        if slot < result.len() {
            result[slot] = Some(choice.account.name);
        }
    }
    Ok(result)
}

/// The repository LLM policy of the repositories a review reads: the governed
/// set of the workspace `repo_root` belongs to (`RAR-AREQ4`, auxiliary calls).
/// `None` when no policy applies.
pub(crate) async fn review_repo_policy(
    repo_root: &std::path::Path,
) -> anyhow::Result<Option<ah_credentials::config::EffectiveRepoLlmPolicy>> {
    let credentials_config = load_credentials_config()?;
    Ok(
        crate::agent::repo_llm_policy::resolve_launch_repo_policy(repo_root, &credentials_config)
            .await
            .context("resolving the reviewed repositories' LLM policy")?
            .map(|resolved| resolved.session.policy),
    )
}

/// Load `CredentialsConfig` for the running process.
///
/// The base-directory RULE is no longer duplicated here: it lives in
/// `ah_core::ah_base_config_dir`. This wrapper stays local only so the review
/// path does not have to depend on `agent/start.rs` internals — previously it
/// also carried its own copy of the resolution, which is how the four copies
/// drifted onto a `/tmp` fallback that is not a real location on Windows.
pub(crate) fn load_credentials_config() -> anyhow::Result<ah_credentials::CredentialsConfig> {
    let base_config_dir = ah_core::ah_base_config_dir()
        .context("could not determine the Agent Harbor configuration directory")?;
    let mut config =
        ah_credentials::CredentialsConfig::default().with_base_config_dir(base_config_dir);
    // The review fan-out selects accounts (`select_assignments_*` over the
    // balanced strategy), so it needs the operator's
    // `[credentials.selection]` like a launch does (`MAS-INV7`).
    config.selection = crate::agent::credential_selection::configured_selection();
    Ok(config)
}

pub(crate) fn effective_review_allow_network(common: &ReviewCommonArgs) -> Option<bool> {
    common.allow_network.or_else(|| (!common.no_sandbox).then_some(true))
}

pub(crate) fn home_isolation_arg(mode: HomeIsolationMode) -> &'static str {
    match mode {
        HomeIsolationMode::Isolated => "isolated",
        HomeIsolationMode::Host => "host",
    }
}

pub(crate) fn starting_point_arg(
    mode: &ah_domain_types::starting_point::StartingPointMode,
) -> String {
    use ah_domain_types::starting_point::StartingPointMode;

    match mode {
        StartingPointMode::Auto => "auto".to_string(),
        StartingPointMode::Clean => "clean".to_string(),
        StartingPointMode::Dirty => "dirty".to_string(),
        StartingPointMode::Specific(id) => id.as_str().to_owned(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LauncherCommand {
    pub(crate) subcommand: &'static str,
    pub(crate) extra_args: &'static [&'static str],
    // Cap applied to the default `--jobs` when `--working-copy` selects
    // isolation. `None` means "no agent-imposed cap" (use reviewer count).
    // Claude is capped because the bundled Node binary's API client tends
    // to wrap upstream 429s as "ConnectionRefused" once a host runs too
    // many sessions at once (observed during the 2026-05-30 platform
    // security campaign — see review-system-findings.md Bug F).
    pub(crate) max_default_concurrent: Option<usize>,
}

pub(crate) fn launcher_for_agent(agent: AgentSoftware) -> anyhow::Result<LauncherCommand> {
    let launcher = match agent {
        AgentSoftware::Codex => LauncherCommand {
            subcommand: "codex",
            extra_args: &[],
            max_default_concurrent: None,
        },
        AgentSoftware::Claude => LauncherCommand {
            subcommand: "claude",
            extra_args: &[],
            max_default_concurrent: Some(2),
        },
        AgentSoftware::Copilot => LauncherCommand {
            subcommand: "copilot",
            // Pin Copilot to the catalog-provisioned version: it otherwise
            // self-updates into a user dir and runs that (observed live:
            // a 1.0.83 pin running 1.0.85). Unlike Claude Code, Copilot has
            // no environment-variable disable — `COPILOT_NO_AUTO_UPDATE` is
            // ignored — so the launcher passes the CLI flag it does honour.
            extra_args: &["--no-auto-update"],
            max_default_concurrent: None,
        },
        AgentSoftware::Gemini => LauncherCommand {
            subcommand: "gemini",
            extra_args: &[],
            max_default_concurrent: None,
        },
        AgentSoftware::Opencode => LauncherCommand {
            subcommand: "opencode",
            extra_args: &[],
            max_default_concurrent: None,
        },
        AgentSoftware::Qwen => LauncherCommand {
            subcommand: "qwen",
            extra_args: &[],
            max_default_concurrent: None,
        },
        AgentSoftware::CursorCli => LauncherCommand {
            subcommand: "cursor",
            extra_args: &[],
            max_default_concurrent: None,
        },
        AgentSoftware::Cursor => LauncherCommand {
            subcommand: "cursor",
            extra_args: &[],
            max_default_concurrent: None,
        },
        AgentSoftware::Goose => LauncherCommand {
            subcommand: "goose",
            extra_args: &[],
            max_default_concurrent: None,
        },
        AgentSoftware::Grok => LauncherCommand {
            subcommand: "grok",
            extra_args: &[],
            max_default_concurrent: None,
        },
        AgentSoftware::Muse => LauncherCommand {
            subcommand: "muse",
            extra_args: &[],
            max_default_concurrent: None,
        },
        AgentSoftware::Zcode => LauncherCommand {
            subcommand: "zcode",
            extra_args: &[],
            max_default_concurrent: None,
        },
        AgentSoftware::MinimaxCode => LauncherCommand {
            subcommand: "minimax-code",
            extra_args: &[],
            max_default_concurrent: None,
        },
        AgentSoftware::AntiGravity => LauncherCommand {
            subcommand: "agy",
            extra_args: &[],
            max_default_concurrent: None,
        },
        AgentSoftware::Antigravity => LauncherCommand {
            subcommand: "antigravity",
            extra_args: &[],
            max_default_concurrent: None,
        },
        AgentSoftware::Amp => LauncherCommand {
            subcommand: "amp",
            extra_args: &[],
            max_default_concurrent: None,
        },
        AgentSoftware::CloudCodex => LauncherCommand {
            subcommand: "codex",
            extra_args: &["--cloud"],
            max_default_concurrent: None,
        },
        AgentSoftware::CloudCopilot => LauncherCommand {
            subcommand: "copilot",
            // See the local Copilot entry: pin to the provisioned version.
            extra_args: &["--cloud", "--no-auto-update"],
            max_default_concurrent: None,
        },
        AgentSoftware::CloudCursor => LauncherCommand {
            subcommand: "cursor",
            extra_args: &["--cloud"],
            max_default_concurrent: None,
        },
        AgentSoftware::Acp => {
            anyhow::bail!(
                "ah review launches each reviewer through an agent's direct launcher (`ah claude`, \
                 `ah codex`, …); --agent acp is not supported here"
            );
        }
    };
    Ok(launcher)
}

/// A review run's id: its run directory's name.
///
/// Every site that needs the id derives it here, so the banner, the report
/// store, the coordinator branch and the notification cannot disagree about what
/// a run is called.
pub(crate) fn review_run_id(run_dir: &Path) -> &str {
    run_dir.file_name().and_then(|name| name.to_str()).unwrap_or("review")
}

/// The run's artifact coordinates as paths.
///
/// One list, used by both the `--verbose` banner and the stored report, so the
/// two cannot drift.
pub(crate) fn review_artifact_coordinate_paths(run_dir: &Path) -> Vec<(&'static str, PathBuf)> {
    vec![
        ("run directory", run_dir.to_path_buf()),
        ("plan", run_dir.join("parallel-reviewers.json")),
        ("archived reports", run_dir.join("reports")),
        ("agent activity", run_dir.join("recording-daemon")),
    ]
}

/// The artifact paths `--verbose` prints, and that `ah session report
/// --artifacts` records.
///
/// These are debugging coordinates, not the advertised interface. Each one is
/// the directory or file that *is* the thing, never a glob: a glob is where the
/// previous banner went wrong, because `ah-review-*.json` was correct only for
/// the in-place working-copy mode and silently empty in every other.
pub(crate) fn review_artifact_coordinates(
    run_dir: &Path,
    concurrency: usize,
) -> Vec<(&'static str, String)> {
    let mut coordinates: Vec<(&'static str, String)> = review_artifact_coordinate_paths(run_dir)
        .into_iter()
        .map(|(label, path)| (label, path.display().to_string()))
        .collect();
    if concurrency > 1 && review_uses_multiplexer(std::io::stdout().is_terminal()) {
        coordinates.push((
            "live panes",
            format!(
                "tmux{} capture-pane -p -t ah-review-{}",
                std::env::var("AH_TMUX_SOCKET")
                    .map(|socket| format!(" -L {socket}"))
                    .unwrap_or_default(),
                review_run_id(run_dir),
            ),
        ));
    }
    coordinates
}

pub(crate) fn review_run_dir(common: &ReviewCommonArgs, repo_root: &Path) -> PathBuf {
    // A detached child is pinned to the directory its launcher already created,
    // registered a session for, and printed the id of. Minting a fresh UUID here
    // would make that id name nothing, which for a detached run — reachable only
    // by its id — is the worst outcome available.
    if let Some(pinned) = crate::detach::detached_child_run_dir() {
        return pinned;
    }
    match &common.output_dir {
        Some(path) if path.is_absolute() => path.clone(),
        Some(path) => repo_root.join(path),
        None => repo_root
            .join("target")
            .join("ah-review")
            .join(uuid::Uuid::new_v4().to_string()),
    }
}

pub(crate) fn display_arg(arg: &str) -> String {
    if arg
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '/' | '=' | ':'))
    {
        arg.to_string()
    } else {
        format!("{arg:?}")
    }
}

/// Environment variable marking a shell an agent, not a person, is at —
/// modelled on Nix's `IN_NIX_SHELL` — so commands can drop interface
/// affordances that only a watching human benefits from, and a launching
/// command can hand an agent caller coordinates instead of the foreground.
///
/// Read, and written by no Agent Harbor launch today: the session bootstrap
/// meant to export it into the shells Agent Harbor spawns for agents is
/// unshipped (`specs/Agent-Notification-Channel.md` § "Lifecycle"). It reaches
/// a process from an agent harness or an operator that sets it, and is
/// inherited from there — including into a daemon an agent's command started,
/// and so into every agent that daemon launches.
pub const IN_AGENT_SHELL_ENV: &str = "IN_AGENT_SHELL";

/// Explicit override for the reviewer multiplexer decision. Truthy skips the
/// multiplexer, falsy forces it, unset falls through to detection.
pub(crate) const AH_REVIEW_NO_MUX_ENV: &str = "AH_REVIEW_NO_MUX";

/// Whether reviewer panes should be laid out in a terminal multiplexer.
///
/// Panes exist to be watched. With nothing attached to a terminal they cost a
/// tmux server, a geometry that must accommodate every reviewer, and — worst for
/// a supervising agent — they keep a dead reviewer looking alive, because the
/// pane and its process tree outlive the work.
///
/// Precedence, most specific first:
///
/// 1. `AH_REVIEW_NO_MUX` — explicit, and can force panes back on.
/// 2. `IN_AGENT_SHELL` — an agent's shell; no human is watching.
/// 3. stdout being a terminal.
///
/// `stdout` rather than stdin: a run launched with redirected input but a live
/// terminal is still being watched, while one whose stdout is a pipe or a file
/// is not.
pub(crate) fn review_uses_multiplexer(stdout_is_terminal: bool) -> bool {
    if let Some(raw) = std::env::var_os(AH_REVIEW_NO_MUX_ENV) {
        return !env_flag_is_truthy(&raw.to_string_lossy());
    }
    if std::env::var_os(IN_AGENT_SHELL_ENV).is_some() {
        return false;
    }
    stdout_is_terminal
}

/// Truthiness for the override, accepting the spellings an operator or a script
/// is likely to use. An unrecognised value is treated as truthy, since setting
/// the variable at all expresses intent — except for the explicit negatives.
pub(crate) fn env_flag_is_truthy(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "" | "0" | "false" | "no" | "off"
    )
}

pub(crate) fn shell_escape(value: &str) -> String {
    if value.is_empty() {
        return "''".to_string();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub(crate) fn normalize_reviewer_name(name: &str) -> String {
    name.trim().replace('_', "-").to_ascii_lowercase()
}

pub(crate) fn all_reviewer_names() -> Vec<&'static str> {
    vec![
        "goal-adherence",
        "test-integrity",
        "security",
        "security-suite",
        "security-access-control",
        "security-auth",
        "security-execution-boundaries",
        "security-injection",
        "security-secrets",
        "security-lifecycle",
        "dependency-hygiene",
        "architecture",
        "duplication",
        "performance",
        "concurrency",
        "idioms",
        "compatibility",
        "corner-cases",
        "accessibility",
    ]
}

pub(crate) fn reviewer_prompt_names(reviewer: &str) -> Option<Vec<&'static str>> {
    match reviewer {
        "goal-adherence" => Some(vec!["Goal-Adherence-Reviewer"]),
        "test-integrity" => Some(vec!["Test-Integrity-Reviewer"]),
        "security" => Some(vec!["Security-Reviewer"]),
        "security-access-control" => Some(vec![
            "Security-Reviewer",
            "Security-Access-Control-Reviewer",
        ]),
        "security-auth" => Some(vec!["Security-Reviewer", "Security-Auth-Reviewer"]),
        "security-execution-boundaries" => Some(vec![
            "Security-Reviewer",
            "Security-Execution-Boundaries-Reviewer",
        ]),
        "security-injection" => Some(vec!["Security-Reviewer", "Security-Injection-Reviewer"]),
        "security-secrets" => Some(vec!["Security-Reviewer", "Security-Secrets-Reviewer"]),
        "security-lifecycle" => Some(vec!["Security-Reviewer", "Security-Lifecycle-Reviewer"]),
        "dependency-hygiene" => Some(vec!["Dependency-Hygiene-Reviewer"]),
        "architecture" => Some(vec!["Architecture-Layering-Reviewer"]),
        "duplication" => Some(vec!["Duplication-DRY-Reviewer"]),
        "performance" => Some(vec!["Performance-Reviewer"]),
        "concurrency" => Some(vec!["Concurrency-Reviewer"]),
        "idioms" => Some(vec!["Idioms-Conventions-Reviewer"]),
        "compatibility" => Some(vec!["Compatibility-Policy-Reviewer"]),
        "corner-cases" => Some(vec!["Corner-Cases-Reviewer"]),
        "accessibility" => Some(vec!["Accessibility-Reviewer"]),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;
    use crate::implement::LoopMode;
    use ah_domain_types::starting_point::StartingPointMode;

    /// Run the review pre-flight the way the dispatcher does.
    fn review_preflight(common: &ReviewCommonArgs) -> anyhow::Result<()> {
        validate_review_configuration(common)
    }

    const REVIEW_IMAGE_ARTIFACT_STARTING_POINT_ID: &str =
        "sp-artifact-sha256-c97aba93962f6aad6afeedd30701086982c7cadd47d93e592d2b96822df337d7";

    #[test]
    #[serial_test::parallel(env)]
    fn review_refuses_vm_selectors_when_the_launcher_sandbox_is_local() {
        let log = create_review_test_log("vm-selectors-refused-on-local-launcher");
        let _failure_log = ReviewFailureLog(log.clone());

        let mut common = common_args();
        common.vm_orchestrator = "qemu".to_string();
        common.vm_guest_os = "linux".to_string();
        common.vm_name = Some("ah-review-vm".to_string());
        assert_eq!(
            review_launcher_sandbox_kind(&common).expect("a kind"),
            ah_domain_types::sandbox::SandboxKind::Local
        );

        let error = review_preflight(&common)
            .expect_err("VM selectors with a local reviewer sandbox must be refused");
        let message = format!("{error:#}");
        assert!(message.contains("--vm-orchestrator qemu"), "{message}");
        assert!(message.contains("--vm-guest-os linux"), "{message}");
        assert!(message.contains("--vm-name ah-review-vm"), "{message}");
        assert!(
            message.contains("the host-local sandbox (--sandbox-type local)"),
            "{message}"
        );
        assert!(message.contains("Pass --sandbox-type vm"), "{message}");

        append_review_test_log(&log, "local reviewer sandbox refused the VM selectors");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn review_refuses_vm_selectors_when_the_reviewer_sandbox_is_disabled() {
        let log = create_review_test_log("vm-selectors-refused-with-no-sandbox");
        let _failure_log = ReviewFailureLog(log.clone());

        let mut common = common_args();
        common.no_sandbox = true;
        common.vm_orchestrator = "qemu".to_string();

        let error =
            review_preflight(&common).expect_err("VM selectors with --no-sandbox must be refused");
        let message = format!("{error:#}");
        assert!(message.contains("--vm-orchestrator qemu"), "{message}");
        assert!(
            message.contains("the host itself (no sandbox is enabled)"),
            "{message}"
        );
        assert!(
            message.contains("Enable the sandbox and pass --sandbox-type vm"),
            "{message}"
        );

        append_review_test_log(&log, "--no-sandbox reviewer refused the VM selectors");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn review_refuses_vm_selectors_on_a_devcontainer_launcher() {
        let log = create_review_test_log("vm-selectors-refused-on-devcontainer-launcher");
        let _failure_log = ReviewFailureLog(log.clone());

        let mut common = common_args();
        common.sandbox_type = "devcontainer".to_string();
        common.vm_orchestrator = "qemu".to_string();

        let error = review_preflight(&common)
            .expect_err("VM-only selectors on a devcontainer launcher must be refused");
        let message = format!("{error:#}");
        assert!(message.contains("--vm-orchestrator qemu"), "{message}");
        assert!(
            message.contains("a devcontainer executor (--sandbox-type devcontainer)"),
            "{message}"
        );

        append_review_test_log(&log, "devcontainer launcher refused the VM-only selector");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn review_accepts_vm_selectors_on_vm_and_remote_vm_launchers() {
        let log = create_review_test_log("vm-selectors-accepted-on-vm-launcher");
        let _failure_log = ReviewFailureLog(log.clone());

        // `remote-vm` is the alias `review_launcher_sandbox_kind` normalizes to
        // `vm`; both spellings must be accepted.
        for sandbox_type in ["vm", "remote-vm"] {
            let mut common = common_args();
            common.sandbox_type = sandbox_type.to_string();
            common.vm_orchestrator = "qemu".to_string();
            common.vm_guest_os = "linux".to_string();
            common.vm_name = Some("ah-review-vm".to_string());
            common.starting_point = Some(StartingPointMode::Specific(
                ah_domain_types::starting_point::StartingPointId::new(
                    REVIEW_IMAGE_ARTIFACT_STARTING_POINT_ID,
                ),
            ));
            review_preflight(&common)
                .unwrap_or_else(|error| panic!("{sandbox_type} must be accepted: {error:#}"));
        }

        append_review_test_log(&log, "vm and remote-vm launchers accepted the VM selectors");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn review_refuses_an_image_artifact_starting_point_on_a_local_launcher() {
        let log = create_review_test_log("image-artifact-starting-point-refused-on-local-launcher");
        let _failure_log = ReviewFailureLog(log.clone());

        let mut common = common_args();
        common.starting_point = Some(StartingPointMode::Specific(
            ah_domain_types::starting_point::StartingPointId::new(
                REVIEW_IMAGE_ARTIFACT_STARTING_POINT_ID,
            ),
        ));

        let error = review_preflight(&common).expect_err(
            "an image-artifact starting point with a local reviewer sandbox must be refused",
        );
        let message = format!("{error:#}");
        assert!(
            message.contains(&format!(
                "--starting-point {REVIEW_IMAGE_ARTIFACT_STARTING_POINT_ID}"
            )),
            "{message}"
        );
        assert!(
            message.contains("requires a VM or devcontainer execution target"),
            "{message}"
        );

        append_review_test_log(
            &log,
            "image-artifact starting point refused on local launcher",
        );
    }

    /// The over-refusal guard: MODE selectors and filesystem-snapshot ids drive
    /// host-local workspace provisioning and must survive untouched.
    #[test]
    #[serial_test::parallel(env)]
    fn review_keeps_accepting_starting_point_modes_on_a_local_launcher() {
        let log = create_review_test_log("starting-point-modes-accepted-on-local-launcher");
        let _failure_log = ReviewFailureLog(log.clone());

        for mode in [
            StartingPointMode::Auto,
            StartingPointMode::Clean,
            StartingPointMode::Dirty,
            StartingPointMode::Specific(ah_domain_types::starting_point::StartingPointId::new(
                "sp-host-19af3c-7",
            )),
        ] {
            let mut common = common_args();
            common.starting_point = Some(mode.clone());
            review_preflight(&common)
                .unwrap_or_else(|error| panic!("{mode:?} must stay accepted: {error:#}"));
        }

        append_review_test_log(&log, "MODE selectors and snapshot ids not over-refused");
    }

    fn common_args() -> ReviewCommonArgs {
        ReviewCommonArgs {
            loop_mode: LoopMode::Rigid,
            resolution_check: None,
            reviewers: None,
            focus: Vec::new(),
            security: false,
            security_suite: false,
            security_auth: false,
            security_access_control: false,
            security_execution_boundaries: false,
            security_injection: false,
            security_secrets: false,
            security_lifecycle: false,
            test_integrity: false,
            goal_adherence: false,
            dependency_hygiene: false,
            architecture: false,
            duplication: false,
            performance: false,
            concurrency: false,
            idioms: false,
            compatibility: false,
            corner_cases: false,
            accessibility: false,
            agent: AgentSoftware::Claude,
            model: None,
            account: None,
            accounts_strategy: None,
            no_sandbox: false,
            sandbox_type: "local".to_string(),
            allow_network: None,
            allow_containers: None,
            allow_vms: None,
            allow_kvm: None,
            vm_orchestrator: "auto".to_string(),
            vm_guest_os: "auto".to_string(),
            vm_name: None,
            starting_point: None,
            web: false,
            jobs: None,
            merge_policy: ReviewMergePolicy::Manual,
            push_policy: ReviewPushPolicy::Never,
            multiplexer: None,
            working_copy: None,
            fs_snapshots: crate::tui::FsSnapshotsType::Auto,
            home_isolation: HomeIsolationMode::Isolated,
            output_dir: None,
            prompt_dir: None,
            keep_workspaces: false,
            print_prompts: false,
            dry_run: false,
            verbose: false,
            slow_threshold: None,
            detach: crate::common_agent_flags::DetachFlags::default(),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn push_on_pass_requires_auto_merge_policy() {
        let mut args = common_args();
        args.push_policy = ReviewPushPolicy::OnPass;
        args.working_copy = Some(WorkingCopyMode::Worktree);

        let err = validate_review_completion_policy(&args)
            .expect_err("push-on-pass without auto merge must be rejected");
        let message = format!("{err:#}");
        assert!(
            message.contains("--push-policy on-pass requires --merge-policy on-pass"),
            "error should explain the policy dependency: {message}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn auto_merge_policy_requires_isolated_working_copy() {
        let mut args = common_args();
        args.merge_policy = ReviewMergePolicy::OnPass;
        args.working_copy = Some(WorkingCopyMode::InPlace);

        let err = validate_review_completion_policy(&args)
            .expect_err("auto merge in an in-place review must be rejected");
        let message = format!("{err:#}");
        assert!(
            message.contains("--merge-policy on-pass requires an isolated reviewer working copy"),
            "error should name the unsafe in-place combination: {message}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn auto_merge_and_push_policy_accepts_isolated_working_copy() {
        let mut args = common_args();
        args.merge_policy = ReviewMergePolicy::OnPass;
        args.push_policy = ReviewPushPolicy::OnPass;
        args.working_copy = Some(WorkingCopyMode::Worktree);

        validate_review_completion_policy(&args)
            .expect("auto merge plus push is valid with isolated workspaces");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn default_reviewers_match_non_conditional_set() {
        let args = common_args();
        assert_eq!(
            resolve_reviewers(&args),
            DEFAULT_REVIEWERS.iter().map(|name| (*name).to_string()).collect::<Vec<_>>()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn shortcut_reviewers_select_and_dedupe_reviewers() {
        let mut args = common_args();
        args.security = true;
        args.test_integrity = true;
        args.reviewers = Some(vec!["security".to_string(), "corner_cases".to_string()]);

        assert_eq!(
            resolve_reviewers(&args),
            vec![
                "corner-cases".to_string(),
                "security".to_string(),
                "test-integrity".to_string()
            ]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn security_suite_expands_to_focused_reviewers() {
        let mut args = common_args();
        args.security_suite = true;

        assert_eq!(
            resolve_reviewers(&args),
            vec![
                "security-access-control".to_string(),
                "security-auth".to_string(),
                "security-execution-boundaries".to_string(),
                "security-injection".to_string(),
                "security-lifecycle".to_string(),
                "security-secrets".to_string(),
            ]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn review_changes_cli_accepts_grok_agent() {
        use clap::Parser;

        let cli = crate::on_ah_main_stack(move || {
            crate::Cli::try_parse_from(["ah", "review", "changes", "--agent", "grok", "--security"])
        })
        .expect("ah review changes --agent grok should parse");

        let command = cli.command.expect("command");
        let crate::Commands::Review(super::super::ReviewArgs {
            command: super::super::ReviewCommand::Changes(args),
        }) = command
        else {
            panic!("expected review changes command");
        };
        assert_eq!(args.common.agent, AgentSoftware::Grok);
        assert!(args.common.security);
    }

    /// Every agent `ah review` accepts is launched through a subcommand that
    /// exists, so no reviewer can fail as an unknown command (Muse campaign
    /// M4: `--agent muse` was refused until `ah muse` existed, and now runs
    /// through it).
    #[test]
    #[serial_test::parallel(env)]
    fn every_review_launcher_names_an_existing_subcommand() {
        let subcommands: Vec<String> = crate::on_ah_main_stack(|| {
            use clap::CommandFactory;
            crate::Cli::command()
                .get_subcommands()
                .flat_map(|command| {
                    std::iter::once(command.get_name().to_string())
                        .chain(command.get_all_aliases().map(str::to_string))
                })
                .collect()
        });
        for agent in AgentSoftware::all() {
            let Ok(launcher) = launcher_for_agent(*agent) else {
                continue;
            };
            assert!(
                subcommands.iter().any(|name| name == launcher.subcommand),
                "ah review launches {agent:?} as `ah {}`, which is not a subcommand",
                launcher.subcommand
            );
        }
        let muse = launcher_for_agent(AgentSoftware::Muse).expect("ah review --agent muse");
        assert_eq!(muse.subcommand, "muse");
        let mcode = launcher_for_agent(AgentSoftware::MinimaxCode)
            .expect("ah review --agent minimax-code (MiniMax Code M6)");
        assert_eq!(mcode.subcommand, "minimax-code");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn jobs_zero_is_rejected() {
        let mut args = common_args();
        args.jobs = Some(0);

        let error = validate_review_configuration(&args).expect_err("jobs rejected");
        assert!(
            error.to_string().contains("--jobs must be at least 1"),
            "{error:?}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn default_review_run_dir_is_under_repo_target() {
        let args = common_args();
        let run_dir = review_run_dir(&args, Path::new("/workspace/repo"));

        assert!(run_dir.starts_with("/workspace/repo/target/ah-review"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn relative_review_output_dir_resolves_under_repo_root() {
        let mut args = common_args();
        args.output_dir = Some(PathBuf::from("target/ah-review/run-123"));

        let run_dir = review_run_dir(&args, Path::new("/workspace/repo"));

        assert_eq!(
            run_dir,
            PathBuf::from("/workspace/repo/target/ah-review/run-123")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn absolute_review_output_dir_is_preserved() {
        let mut args = common_args();
        args.output_dir = Some(PathBuf::from("/tmp/ah-review/run-123"));

        let run_dir = review_run_dir(&args, Path::new("/workspace/repo"));

        assert_eq!(run_dir, PathBuf::from("/tmp/ah-review/run-123"));
    }

    /// With a terminal attached, panes are what a human came for.
    #[test]
    #[serial_test::serial(env)]
    fn a_terminal_gets_the_multiplexer() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _no_mux = TestEnvVarGuard::remove(AH_REVIEW_NO_MUX_ENV);
        let _agent = TestEnvVarGuard::remove(IN_AGENT_SHELL_ENV);
        assert!(review_uses_multiplexer(true));
    }

    /// With stdout redirected there is nobody to look at a pane, and a pane keeps
    /// a dead reviewer looking alive — the failure that cost this campaign
    /// thirteen hours before the recordings were consulted.
    #[test]
    #[serial_test::serial(env)]
    fn a_redirected_stdout_skips_the_multiplexer() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _no_mux = TestEnvVarGuard::remove(AH_REVIEW_NO_MUX_ENV);
        let _agent = TestEnvVarGuard::remove(IN_AGENT_SHELL_ENV);
        assert!(!review_uses_multiplexer(false));
    }

    /// An AH-spawned agent shell skips the multiplexer even on a terminal: the
    /// terminal belongs to the outer session, not to this nested run.
    #[test]
    #[serial_test::serial(env)]
    fn an_agent_shell_skips_the_multiplexer_even_on_a_terminal() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _no_mux = TestEnvVarGuard::remove(AH_REVIEW_NO_MUX_ENV);
        let _agent = TestEnvVarGuard::set(IN_AGENT_SHELL_ENV, "review");
        assert!(!review_uses_multiplexer(true));
    }

    /// The explicit override wins over both, in both directions — including
    /// forcing panes back on inside an agent shell, which is how a developer
    /// watches a nested run.
    #[test]
    #[serial_test::serial(env)]
    fn the_explicit_override_beats_detection_in_both_directions() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _agent = TestEnvVarGuard::set(IN_AGENT_SHELL_ENV, "review");

        let _forced_off = TestEnvVarGuard::set(AH_REVIEW_NO_MUX_ENV, "1");
        assert!(
            !review_uses_multiplexer(true),
            "truthy override must skip the mux"
        );
        drop(_forced_off);

        let _forced_on = TestEnvVarGuard::set(AH_REVIEW_NO_MUX_ENV, "0");
        assert!(
            review_uses_multiplexer(false),
            "a falsy override must force panes even with no terminal and inside an agent shell"
        );
    }

    /// The override accepts the spellings a script is likely to use, and an
    /// unrecognised value counts as intent to disable rather than being ignored.
    #[test]
    #[serial_test::parallel(env)]
    fn the_override_accepts_the_usual_spellings() {
        for falsy in ["0", "false", "no", "off", "OFF", " 0 ", ""] {
            assert!(!env_flag_is_truthy(falsy), "{falsy:?} should be falsy");
        }
        for truthy in ["1", "true", "yes", "on", "please"] {
            assert!(env_flag_is_truthy(truthy), "{truthy:?} should be truthy");
        }
    }

    fn make_active_account(name: &str) -> ah_credentials::Account {
        let mut account =
            ah_credentials::Account::new(name.to_string(), ah_credentials::AgentSoftware::Claude);
        account.status = ah_credentials::AccountStatus::Active;
        account
    }

    #[test]
    #[serial_test::parallel(env)]
    fn codebase_default_account_strategy_is_auto_without_override() {
        let args = common_args();
        assert_eq!(
            effective_review_account_strategy(
                ReviewSubjectKind::Codebase,
                &args,
                ah_credentials::SelectionStrategy::Default,
            ),
            ah_credentials::SelectionStrategy::Balanced
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn changes_default_account_strategy_stays_default_without_override() {
        let args = common_args();
        assert_eq!(
            effective_review_account_strategy(
                ReviewSubjectKind::Changes,
                &args,
                ah_credentials::SelectionStrategy::Default,
            ),
            ah_credentials::SelectionStrategy::Default
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn explicit_account_strategy_override_wins_for_codebase() {
        let mut args = common_args();
        args.accounts_strategy = Some(ah_credentials::SelectionStrategy::Default);
        assert_eq!(
            effective_review_account_strategy(
                ReviewSubjectKind::Codebase,
                &args,
                ah_credentials::SelectionStrategy::Balanced,
            ),
            ah_credentials::SelectionStrategy::Default
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn configured_non_default_strategy_wins_for_codebase() {
        let args = common_args();
        assert_eq!(
            effective_review_account_strategy(
                ReviewSubjectKind::Codebase,
                &args,
                ah_credentials::SelectionStrategy::RoundRobin,
            ),
            ah_credentials::SelectionStrategy::RoundRobin
        );
    }

    /// A credentials configuration over a fresh AH home (the rotation state
    /// the scored selection reads), with no `[credentials.selection]`: the
    /// launcher's cap of 2.
    fn fan_out_config(home: &tempfile::TempDir) -> ah_credentials::CredentialsConfig {
        ah_credentials::CredentialsConfig {
            ah_home_override: Some(home.path().to_path_buf()),
            ..ah_credentials::CredentialsConfig::default()
        }
    }

    /// The fan-out of `reviewers` over `accounts` with no live session and no
    /// reading.
    async fn fan_out_unloaded(
        reviewers: &[String],
        accounts: &[ah_credentials::Account],
        repo_policy: Option<&ah_credentials::config::EffectiveRepoLlmPolicy>,
    ) -> anyhow::Result<Vec<Option<String>>> {
        let home = tempfile::tempdir().expect("tempdir");
        fan_out_accounts_via_policy(
            &fan_out_config(&home),
            &ah_credentials::AgentSoftware::Claude,
            reviewers,
            accounts,
            &ah_credentials::LiveSessionCounts::new(),
            &ah_credentials::InMemoryLimitSnapshots::new(),
            repo_policy,
        )
        .await
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn fan_out_returns_all_none_when_fewer_than_two_active_accounts() {
        let reviewers = vec!["r1".to_string(), "r2".to_string(), "r3".to_string()];

        // Empty registry → all None (per-launcher path handles single-account).
        let result = fan_out_unloaded(&reviewers, &[], None).await.expect("nothing refused");
        assert_eq!(result, vec![None, None, None]);

        // Single account → still all None (the per-launcher OnlyAccount
        // fast path will pick it).
        let one = vec![make_active_account("solo")];
        let result = fan_out_unloaded(&reviewers, &one, None).await.expect("nothing refused");
        assert_eq!(result, vec![None, None, None]);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn fan_out_distributes_six_reviewers_across_three_accounts_two_each() {
        let reviewers: Vec<String> = (0..6).map(|i| format!("reviewer-{i}")).collect();
        let accounts = vec![
            make_active_account("a"),
            make_active_account("b"),
            make_active_account("c"),
        ];
        let result = fan_out_unloaded(&reviewers, &accounts, None).await.expect("nothing refused");
        assert_eq!(result.len(), 6);
        // Each named account should receive exactly two slots (cap=2 by
        // default, three accounts, six slots → 2-2-2).
        let mut counts: std::collections::HashMap<&str, u32> = std::collections::HashMap::new();
        for entry in &result {
            let name = entry.as_deref().expect("every slot must be assigned in 6/3 case");
            *counts.entry(name).or_insert(0) += 1;
        }
        assert_eq!(counts.get("a"), Some(&2), "{counts:?}");
        assert_eq!(counts.get("b"), Some(&2), "{counts:?}");
        assert_eq!(counts.get("c"), Some(&2), "{counts:?}");
    }

    // =========================================================================
    // SEL-T-136 at the `ah review codebase` fan-out (EWS9 S3, MUT-120). The
    // fan-out plans each reviewer's account (which its launcher re-checks at
    // its bind as `--account-hint`; `account_resolution`'s
    // `a_later_wave_reviewer_rechecks_its_planned_account_at_its_bind`), and
    // the plan itself places no reviewer above an account's concurrency bound
    // (the configured `max-concurrent-per-account`, 2 when unset as here;
    // each reviewer placed counting against it) and none onto an account the
    // 5-hour or the weekly gate refused; a reviewer no account can take within
    // its bound goes above one only by the logged `cap_override` (an
    // interactive launch, the operator's `ah review codebase`).
    //
    // No mocks: the production fan-out and selection library over readings
    // seeded in memory, the live counts as the daemon registry reports them,
    // and a temporary AH home for the rotation state.
    // =========================================================================

    /// The fan-out of `reviewers` over `accounts` under `live` and `limits`,
    /// with what it logged at WARN.
    async fn fan_out_logged(
        config: &ah_credentials::CredentialsConfig,
        reviewers: usize,
        accounts: &[ah_credentials::Account],
        live: &[(&str, u32)],
        limits: &ah_credentials::InMemoryLimitSnapshots,
    ) -> (Vec<String>, String) {
        let reviewers: Vec<String> = (0..reviewers).map(|i| format!("reviewer-{i}")).collect();
        let live: ah_credentials::LiveSessionCounts =
            live.iter().map(|(name, count)| ((*name).to_string(), *count)).collect();
        let (result, logged) =
            crate::agent::credential_selection::warnings_while(fan_out_accounts_via_policy(
                config,
                &ah_credentials::AgentSoftware::Claude,
                &reviewers,
                accounts,
                &live,
                limits,
                None,
            ))
            .await;
        let assigned = result
            .expect("the fan-out assigns")
            .into_iter()
            .map(|account| account.expect("every reviewer is assigned"))
            .collect();
        (assigned, logged)
    }

    /// How many of `assigned` went to `name`.
    fn reviewers_on(assigned: &[String], name: &str) -> usize {
        assigned.iter().filter(|account| *account == name).count()
    }

    /// The fan-out binds no reviewer to an account at its bound, to one the
    /// 5-hour gate refuses or to one the weekly gate refuses: the four
    /// reviewers go two by two to the two accounts with room, and nothing is
    /// overridden. Control: below its bound the account that was at it takes
    /// a reviewer again (one slot, its bound counting the session it holds).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_review_fan_out_keeps_the_cap_and_the_gate() {
        use crate::agent::credential_selection::binding_path_fixtures::*;
        let home = tempfile::tempdir().expect("tempdir");
        let config = fan_out_config(&home);
        let mut limits = ah_credentials::InMemoryLimitSnapshots::new();
        let accounts = [
            with_room(&mut limits, "at-cap"),
            refused_by_the_five_hour_gate(&mut limits, "refused-5h"),
            refused_by_the_weekly_gate(&mut limits, "refused-weekly"),
            with_room(&mut limits, "room-1"),
            with_room(&mut limits, "room-2"),
        ];
        let live = [("at-cap", 2), ("refused-5h", 1), ("refused-weekly", 1)];
        let counts: ah_credentials::LiveSessionCounts =
            live.iter().map(|(name, count)| ((*name).to_string(), *count)).collect();
        // The premises, through the scored selection: each account stops a
        // scheduled launch for the reason it stands for, and the accounts with
        // room take one.
        let causes = [
            (
                "at-cap",
                Some(ah_credentials::CONCURRENCY_CAP_DEFERRED_CAUSE),
            ),
            ("refused-5h", Some("five_hour_admission")),
            ("refused-weekly", Some("weekly_admission")),
            ("room-1", None),
            ("room-2", None),
        ];
        for (account, (name, cause)) in accounts.iter().zip(causes) {
            assert_eq!(account.name, name);
            assert_eq!(
                scheduled_wait_cause(&config, account, &counts, &limits).await,
                cause,
                "{name}"
            );
        }

        let (assigned, logged) = fan_out_logged(&config, 4, &accounts, &live, &limits).await;
        assert_eq!(assigned.len(), 4, "vacuity: every reviewer was placed");
        assert_eq!(reviewers_on(&assigned, "room-1"), 2, "{assigned:?}");
        assert_eq!(reviewers_on(&assigned, "room-2"), 2, "{assigned:?}");
        for refused in ["at-cap", "refused-5h", "refused-weekly"] {
            assert_eq!(
                reviewers_on(&assigned, refused),
                0,
                "{refused}: {assigned:?}"
            );
        }
        assert!(!logged.contains("override"), "{logged}");

        // Control: with one session (below its bound of 2) the same account
        // takes a reviewer, and only one.
        let below = [("at-cap", 1), ("refused-5h", 1), ("refused-weekly", 1)];
        let (assigned, logged) = fan_out_logged(&config, 5, &accounts, &below, &limits).await;
        assert_eq!(reviewers_on(&assigned, "at-cap"), 1, "{assigned:?}");
        assert_eq!(reviewers_on(&assigned, "room-1"), 2, "{assigned:?}");
        assert_eq!(reviewers_on(&assigned, "room-2"), 2, "{assigned:?}");
        assert!(!logged.contains("override"), "{logged}");
    }

    /// More reviewers than the bounds hold: each reviewer counts the ones
    /// placed before it, so the accounts fill to their bound (the configured
    /// cap, 3 here, not the shipped 2) and every reviewer past it is bound
    /// only by the logged `cap_override`. (With an account the gate refuses
    /// among them, the gate's own logged override applies instead, as for any
    /// interactive launch nothing admits: `#mas-admission` § When no account
    /// passes.)
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_review_fan_out_goes_past_the_bound_only_by_the_logged_cap_override() {
        use crate::agent::credential_selection::binding_path_fixtures::*;
        let home = tempfile::tempdir().expect("tempdir");
        let mut config = fan_out_config(&home);
        config.selection = Some(ah_credentials::config::CredentialSelectionConfig {
            max_concurrent_per_account: Some(3),
            ..Default::default()
        });
        let mut limits = ah_credentials::InMemoryLimitSnapshots::new();
        let accounts = [with_room(&mut limits, "x"), with_room(&mut limits, "y")];
        // Room for 3 + 1 = 4 reviewers within the bounds.
        let live = [("y", 2)];
        let (assigned, logged) = fan_out_logged(&config, 6, &accounts, &live, &limits).await;
        assert_eq!(assigned.len(), 6, "vacuity: every reviewer was placed");
        assert_eq!(
            reviewers_on(&assigned, "x") + reviewers_on(&assigned, "y"),
            6,
            "{assigned:?}"
        );
        // The first four fill the bounds: 3 on x, 1 on y.
        assert_eq!(reviewers_on(&assigned[..4], "x"), 3, "{assigned:?}");
        assert_eq!(reviewers_on(&assigned[..4], "y"), 1, "{assigned:?}");
        // The other two each went past a bound with a logged cap_override.
        let overrides: Vec<&str> =
            logged.lines().filter(|line| line.contains("cap_override")).collect();
        assert_eq!(overrides.len(), 2, "{logged}");
        assert!(
            overrides.iter().all(|line| line.contains("WARN")),
            "{logged}"
        );
    }

    /// An excess slot the fan-out cannot place within any bound is overridden,
    /// not silently dropped: 8 reviewers over 2 accounts at the cap of 2 bind
    /// 4 within the bounds and 4 above them, each above-bound one logged.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn fan_out_overrides_the_cap_for_slots_beyond_capacity() {
        let home = tempfile::tempdir().expect("tempdir");
        let config = fan_out_config(&home);
        let accounts = vec![make_active_account("a"), make_active_account("b")];
        let (assigned, logged) = fan_out_logged(
            &config,
            8,
            &accounts,
            &[],
            &ah_credentials::InMemoryLimitSnapshots::new(),
        )
        .await;
        assert_eq!(assigned.len(), 8);
        assert_eq!(reviewers_on(&assigned[..4], "a"), 2, "{assigned:?}");
        assert_eq!(reviewers_on(&assigned[..4], "b"), 2, "{assigned:?}");
        assert_eq!(
            logged.lines().filter(|line| line.contains("cap_override")).count(),
            4,
            "{logged}"
        );
    }

    /// RAR3 (`RAR-AREQ4`, `ah review`): reviewers are only ever assigned
    /// accounts the reviewed repositories permit, and an explicit `--account`
    /// outside them is refused before any reviewer is spawned.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn review_accounts_stay_inside_the_repository_policy() {
        use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef};
        use ah_credentials::config::{
            ConfiguredAccount, GovernedRepo, RepoLlmPolicyConfig, resolve_effective_repo_llm_policy,
        };
        let accounts = vec![
            make_active_account("personal-claude"),
            make_active_account("corp-claude"),
            make_active_account("corp-claude-2"),
        ];
        let configured: Vec<ConfiguredAccount> =
            accounts.iter().map(ConfiguredAccount::from_account).collect();
        let policy = resolve_effective_repo_llm_policy(
            &[GovernedRepo::new("company-a-api").with_layer(
                ScopeRef::new("workspace-file", ConfigScopeTier::Configured),
                RepoLlmPolicyConfig {
                    allowed_accounts: Some(vec!["corp-claude".into(), "corp-claude-2".into()]),
                    ..RepoLlmPolicyConfig::default()
                },
            )],
            &[],
            &configured,
        )
        .expect("permits the corporate accounts");
        let reviewers: Vec<String> = (0..4).map(|i| format!("reviewer-{i}")).collect();
        let result = fan_out_unloaded(&reviewers, &accounts, Some(&policy))
            .await
            .expect("two permitted accounts");
        let assigned: Vec<&str> = result.iter().map(|a| a.as_deref().expect("assigned")).collect();
        assert!(!assigned.contains(&"personal-claude"), "{assigned:?}");
        assert_eq!(assigned.iter().filter(|a| **a == "corp-claude").count(), 2);
        assert_eq!(
            assigned.iter().filter(|a| **a == "corp-claude-2").count(),
            2
        );

        // Only the excluded account is active: refused, not deferred.
        let refused = fan_out_unloaded(&reviewers, &accounts[..1], Some(&policy))
            .await
            .expect_err("no permitted account");
        let refused = refused
            .downcast_ref::<ah_credentials::NoPermittedAccountError>()
            .expect("the fail-closed policy refusal");
        assert_eq!(refused.candidates, vec!["personal-claude"]);

        // An explicit --account outside the policy is refused up front.
        let mut common = common_args();
        common.account = Some("personal-claude".to_string());
        let error = resolve_per_reviewer_accounts(
            ReviewSubjectKind::Codebase,
            &common,
            &reviewers,
            Some(&policy),
        )
        .await
        .expect_err("excluded explicit account");
        assert!(
            error.to_string().contains("disjoint-repository-llm-policy"),
            "{error}"
        );
        common.account = Some("corp-claude".to_string());
        assert_eq!(
            resolve_per_reviewer_accounts(
                ReviewSubjectKind::Codebase,
                &common,
                &reviewers,
                Some(&policy),
            )
            .await
            .expect("permitted explicit account"),
            vec![Some("corp-claude".to_string()); 4]
        );
    }
}
