// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Starts the account limits refresh scheduler in a **device daemon**
//! (`specs/Account-Limits-Dashboard.md` § Refresh scheduler; milestone AL10).
//!
//! [`crate::daemon::runtime::run_unified_server`] calls [`start`] only when
//! its `UnifiedServerConfig::account_limits_scheduler` is set: by
//! `ah daemon serve` and by the auto-daemonization spawn target
//! (`ah server start --no-access-point-loop`), never by `ah server start`
//! itself nor by the server roles that reuse daemon mode (the fleet hub and
//! the executor gateway; `AccessPointArgs::is_device_daemon`): a server must
//! not poll the accounts a second time.
//! The runtime stops the scheduler on exit with
//! `AccountLimitsSchedulerHandle::shutdown`, beside the background
//! credential-sync driver.
//!
//! The scheduler is always spawned in a daemon, and it does nothing until
//! `credentials.account-limits.refresh-enabled` is true: it re-reads the
//! configuration on every tick, so enabling refresh needs no restart. This
//! module injects:
//!
//! * the configuration, resolved afresh each tick through
//!   [`crate::config::load_config`];
//! * the accounts of the registry this daemon's configuration names, each
//!   with the `AccountRef` `ah_credentials::account_limits::account_ref_for`
//!   builds (never a refresh token);
//! * the collectors (`collectors()`): the rank-2 `anthropic.oauth_usage`
//!   (milestones AL10/AL12), `openai_chatgpt.wham_usage` and
//!   `google_code_assist.retrieve_user_quota` (AL12b),
//!   `github_copilot.copilot_internal_user` and `openrouter.key` (AL14), and
//!   the rank-3
//!   `agent_screen` (AL19, on Unix; it runs only with
//!   `credentials.account-limits.agent-screen-enabled`), and the rank-4
//!   `browser_page` (AL13; it runs only with
//!   `credentials.account-limits.browser-enabled`, in the Agent Harbor
//!   browser profile the registry names for the account, and shares the
//!   chat-history backfill's throttle state in the daemon database);
//! * the daemon database, this host's device id, the system clock and a
//!   random jitter.
//!
//! A daemon with no resolvable registry, device id or database runs no
//! scheduler and serves on; the reason is logged.

use std::path::Path;
use std::sync::Arc;

use ah_rest_server::account_limits::scheduler::{
    AccountLimitsScheduler, AccountLimitsSchedulerHandle, DEFAULT_TICK_PERIOD,
    DatabaseSessionActivity, RandomJitter, RegistryAccountSource, SchedulerDeps, SystemClock,
    spawn_account_limits_scheduler,
};
use ah_rest_server::account_limits::settings::settings_from_resolved_layers;
use anyhow::{Context as _, Result};
use tracing::{info, warn};

/// Start the scheduler against the daemon database at `database_path`.
/// `None` (logged) when it cannot be set up; the daemon serves on.
///
/// With the daemon's breakage-reports outbox (`breakage_reports`, BI5b), the
/// scheduler reports its collectors' drift and persistent HTTP statuses into
/// it while the operator's consent gate says reporting is on (milestone
/// AL22, `ah_rest_server::account_limits::breakage`).
pub async fn start(
    database_path: &Path,
    breakage_reports: Option<Arc<ah_breakage_report::client::OutboxService>>,
) -> Option<AccountLimitsSchedulerHandle> {
    match build(database_path).await {
        Ok(scheduler) => Some(spawn_account_limits_scheduler(
            Arc::new(match breakage_reports {
                Some(service) => scheduler.with_breakage(Arc::new(
                    ah_rest_server::account_limits::breakage::DaemonOutbox(service),
                )),
                None => scheduler,
            }),
            DEFAULT_TICK_PERIOD,
        )),
        Err(error) => {
            warn!(
                error = %format!("{error:#}"),
                "account limits: the refresh scheduler is not running"
            );
            None
        }
    }
}

async fn build(database_path: &Path) -> Result<AccountLimitsScheduler> {
    let registry = crate::daemon::account_limits_import::daemon_credentials_config()?;
    let device_id = crate::daemon::account_limits_import::daemon_device_id()?;
    if let Some(parent) = database_path.parent() {
        std::fs::create_dir_all(parent).with_context(|| {
            format!("create the daemon database directory {}", parent.display())
        })?;
    }
    let database = Arc::new(
        ah_local_db::Database::open_sqlite_path(database_path, &Default::default())
            .await
            .with_context(|| format!("open the daemon database {}", database_path.display()))?,
    );
    let org_id = ah_local_db::DEFAULT_TENANT_ID.to_string();
    let collectors = collectors(&registry, &database);
    Ok(AccountLimitsScheduler::new(SchedulerDeps {
        database: database.clone(),
        org_id: org_id.clone(),
        device_id,
        settings: Arc::new(configured_settings),
        accounts: Arc::new(account_source(&registry)),
        sessions: Arc::new(DatabaseSessionActivity::new(database, org_id)),
        collectors,
        clock: Arc::new(SystemClock),
        jitter: Arc::new(RandomJitter),
    }))
}

/// The scheduler settings of the daemon's configuration, read at the start
/// of every tick: the host's ([`crate::config::load_host_config`]), never the
/// directory the daemon was started in.
pub(crate) fn configured_settings()
-> Result<ah_config_types::account_limits::AccountLimitsSettings, String> {
    let config = crate::config::load_host_config()
        // The loader's error can quote a configuration line.
        .map_err(|_| "the configuration could not be loaded".to_string())?;
    settings_from_config(&config)
}

/// The scheduler settings of a resolved configuration: every layer's
/// `[credentials.account-limits.fallback-exercise]` table (lowest precedence
/// first, each with its trust tier) goes through the policy floor, so a
/// repository's `.agents/config.toml` cannot raise the exercise ratio or
/// make this a development device (milestone AL23). Built like the
/// breakage-reports consent gate (`breakage_reports_cmd::gate_from_config`).
pub(crate) fn settings_from_config(
    config: &crate::config::ConfigResult,
) -> Result<ah_config_types::account_limits::AccountLimitsSettings, String> {
    let layers = config
        .effective
        .layers()
        .iter()
        .filter_map(|view| {
            ah_config_types::account_limits::FallbackExerciseLayer::from_layer_document(
                view.scope.clone(),
                &view.document,
            )
            .transpose()
        })
        .collect::<Result<Vec<_>, _>>()
        // A serde error can quote a value.
        .map_err(|_| {
            "credentials.account-limits.fallback-exercise: not a valid table".to_string()
        })?;
    // The setup-token probe's keys (milestone AL25) go through the floor the
    // same way, so a repository cannot turn probes on or loosen their bounds;
    // their defaults follow the floored device class.
    let probe_layers = config
        .effective
        .layers()
        .iter()
        .filter_map(|view| {
            ah_config_types::account_limits::ProbeLayer::from_layer_document(
                view.scope.clone(),
                &view.document,
            )
            .transpose()
        })
        .collect::<Result<Vec<_>, _>>()
        // A serde error can quote a value.
        .map_err(|_| "credentials.account-limits.probe: not a valid table".to_string())?;
    let settings =
        settings_from_resolved_layers(&config.resolved_json, &layers, &config.provenance.enforced)?;
    let probe = ah_config_types::account_limits::resolve_probe(
        &probe_layers,
        &config.provenance.enforced,
        settings.fallback_exercise.device_class,
    );
    Ok(settings.with_probe(probe))
}

/// The daemon's account source: the accounts of `registry`, with each
/// browser-profile account's profile metadata under the Agent Harbor profile
/// root fingerprinted beside its credential files, so signing the profile in
/// again lifts a signed-out stop of the browser collector (AL13). Without a
/// resolvable profile root only the credential files count.
fn account_source(registry: &ah_credentials::CredentialsConfig) -> RegistryAccountSource {
    let source = RegistryAccountSource::new(registry.clone());
    match agent_browser_profiles::resolve_base_dir() {
        Ok(root) => source.with_browser_profiles_root(root),
        Err(_) => source,
    }
}

/// The collectors a device daemon runs, for unattended refresh and the
/// manual refresh alike (REST, `ah credentials status --refresh` and the
/// WebUI's Refresh button all reach this scheduler). Each calls its
/// provider's origin; only the `test-support` build the `ah-cli` tests spawn
/// honours a loopback override (`ah_account_limits::api_collectors`). The
/// agent-screen collector reads the stored credentials of `registry`, the
/// registry the account source lists. The browser collector (AL13) keeps the
/// throttle state it shares with the chat-history backfill in `database`,
/// the daemon database; it is left out, with the reason logged, when the
/// `ah` binary it runs cannot be found.
///
/// With `AH_ACCOUNT_LIMITS_TEST_LOOPBACK_ONLY=1`
/// ([`ah_account_limits::api_collectors::LOOPBACK_ONLY_ENV`], which every
/// test daemon harness sets) each API collector calls only a loopback URL,
/// and the agent-screen and browser collectors are left out: they reach the
/// provider through an agent or a browser this process cannot confine to
/// loopback. The daemon logs
/// [`ah_account_limits::api_collectors::LOOPBACK_ONLY_LOG`] so that a harness can
/// check that the binary it started honours the confinement.
fn collectors(
    registry: &ah_credentials::CredentialsConfig,
    database: &Arc<ah_local_db::Database>,
) -> Vec<Arc<dyn ah_account_limits::AccountLimitCollector>> {
    let mut collectors: Vec<Arc<dyn ah_account_limits::AccountLimitCollector>> = vec![
        Arc::new(ah_account_limits::AnthropicOauthUsageCollector::for_daemon()),
        Arc::new(ah_account_limits::ChatgptWhamUsageCollector::for_daemon()),
        Arc::new(ah_account_limits::GoogleCodeAssistQuotaCollector::for_daemon()),
        Arc::new(ah_account_limits::GithubCopilotUserCollector::for_daemon()),
        Arc::new(ah_account_limits::OpenRouterKeyCollector::for_daemon()),
        // DeepSeek's and the Kimi platform's balances and Z.ai's Coding
        // Plan quota (milestone AL20): OpenCode's provider keys.
        Arc::new(ah_account_limits::DeepSeekBalanceCollector::for_daemon()),
        Arc::new(ah_account_limits::MoonshotBalanceCollector::for_daemon()),
        Arc::new(ah_account_limits::ZaiQuotaLimitCollector::for_daemon()),
        // MiniMax's Token Plan windows (milestone AL29): OpenCode's `minimax` key.
        Arc::new(ah_account_limits::MinimaxRemainsCollector::for_daemon()),
        // The quota probes: their own rank, run only within
        // `[credentials.account-limits.probe]`'s bounds. The setup-token
        // probe (milestone AL25), and the Kimi Code membership's key check
        // (AL32), whose Messages answer's rate-limit headers are the only
        // usage that plan states.
        Arc::new(ah_account_limits::AnthropicUnifiedProbeCollector::for_daemon()),
        Arc::new(ah_account_limits::KimiCodeKeyCheckCollector::for_daemon()),
    ];
    if ah_account_limits::api_collectors::loopback_only() {
        info!("{}", ah_account_limits::api_collectors::LOOPBACK_ONLY_LOG);
        return collectors;
    }
    #[cfg(unix)]
    collectors.push(Arc::new(
        crate::daemon::agent_screen_collector::AgentScreenCollector::for_daemon(registry.clone()),
    ));
    #[cfg(not(unix))]
    let _ = registry;
    match crate::daemon::browser_page_collector::BrowserPageCollector::for_daemon(database.clone())
    {
        Some(collector) => collectors.push(Arc::new(collector)),
        None => warn!("account limits: the browser collector cannot find the ah binary"),
    }
    collectors
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Review of milestone AL23, as CKS-M1 amends it: the scheduler's keys
    /// are `host` scope (`specs/Configuration.md` § "Key scopes"), so the
    /// real loader refuses a repository's `.agents/config.toml` asking for
    /// ratio 1 (and its `max-per-day`) before the policy floor and the
    /// merge, and records the refusal. The user's configuration makes this a
    /// development device, so the class default 0.2 applies, and the merged
    /// document holds no repository value either.
    #[test]
    #[serial_test::serial(env)]
    fn the_daemon_settings_ignore_a_repository_exercise_ratio() {
        use ah_config_types::account_limits::DeviceClass;
        let _env = crate::test_env::EnvSnapshot::take();
        let root = tempfile::tempdir().expect("tempdir");
        let ah_home = root.path().join("ah-home");
        let repo = root.path().join("repo");
        std::fs::create_dir_all(&ah_home).expect("mkdir ah-home");
        std::fs::create_dir_all(repo.join(".agents")).expect("mkdir .agents");
        std::fs::write(
            ah_home.join("config.toml"),
            "[credentials.account-limits.fallback-exercise]\ndevice-class = \"development\"\n",
        )
        .expect("write the user configuration");
        std::fs::write(
            repo.join(".agents").join("config.toml"),
            "[credentials.account-limits.fallback-exercise]\nratio = 1\nmax-per-day = 5\n",
        )
        .expect("write the repository configuration");
        // `config-core` resolves the user scope from `$AH_HOME/config.toml`;
        // `EnvSnapshot` restores the variable.
        unsafe { std::env::set_var("AH_HOME", &ah_home) };

        let config = crate::config::load_config(Some(&repo.to_string_lossy()), None, None)
            .expect("load the configuration");
        let settings = settings_from_config(&config).expect("settings");
        let exercise = &settings.fallback_exercise;
        assert_eq!(exercise.device_class, DeviceClass::Development);
        assert_eq!(exercise.ratio, 0.2, "{:?}", exercise.problems);
        assert_eq!(
            exercise.max_per_day,
            ah_config_types::account_limits::FallbackExerciseSettings::default().max_per_day,
            "the repository's max-per-day is refused too"
        );
        let refused: Vec<(&str, config_core::Scope)> = config
            .provenance
            .scope_refusals
            .iter()
            .map(|refusal| (refusal.key.as_str(), refusal.scope))
            .collect();
        assert_eq!(
            refused,
            vec![
                (
                    "credentials.account-limits.fallback-exercise.max-per-day",
                    config_core::Scope::Repo
                ),
                (
                    "credentials.account-limits.fallback-exercise.ratio",
                    config_core::Scope::Repo
                ),
            ]
        );
        let merged = ah_rest_server::account_limits::settings::settings_from_resolved_json(
            &config.resolved_json,
        )
        .expect("merged settings");
        assert_ne!(
            merged.fallback_exercise.ratio, 1.0,
            "the merged document holds no repository value"
        );
    }

    /// AL25 review: the `ah` the test recipes build for every other package's
    /// tests (`just build-rust-test-binaries`, a plain `cargo build` that
    /// does not see this package's dev-dependencies) is built with
    /// `ah-account-limits/test-support`, as `cargo test -p ah-cli` builds it.
    /// Without it its daemon's collectors use the real provider origins, and
    /// the flag-free staleness trigger would send a test registry's invented
    /// credentials there. The release and Nix package builds never name the
    /// feature.
    #[test]
    #[serial_test::parallel(env)]
    fn the_test_recipes_build_ah_with_the_account_limits_test_support() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let manifest: toml::Value = toml::from_str(
            &std::fs::read_to_string(root.join("crates/ah-cli/Cargo.toml")).expect("manifest"),
        )
        .expect("the manifest parses");
        assert_eq!(
            manifest["features"]["account-limits-test-support"],
            toml::Value::Array(vec![toml::Value::String(
                "ah-account-limits/test-support".to_string()
            )]),
        );
        let justfile = std::fs::read_to_string(root.join("Justfile")).expect("Justfile");
        let line = justfile
            .lines()
            .find(|line| line.starts_with("CARGO_BUILD_AH_CLI :="))
            .expect("CARGO_BUILD_AH_CLI");
        assert!(
            line.contains("-p ah-cli")
                && line.contains("--features ah-cli/account-limits-test-support"),
            "{line}"
        );
        for shipped in ["nix/packages.nix", ".github/workflows/release.yml"] {
            let text = std::fs::read_to_string(root.join(shipped)).expect(shipped);
            assert!(
                !text.contains("account-limits-test-support"),
                "{shipped} must build the real collectors"
            );
        }
    }

    /// Milestone AL25, as CKS-M1 amends it: through the real configuration
    /// loader, a repository's `.agents/config.toml` cannot turn the
    /// setup-token probe on or loosen its bounds on a production device; the
    /// user's own exclusion holds. The probe's keys are daemon-wide, so the
    /// loader refuses every value the repository sets, including the
    /// exclusion it adds (`exclude-accounts` is `host-narrowable`, refused
    /// until per-task narrowing is resolved), and the merged document holds
    /// none of them.
    #[test]
    #[serial_test::serial(env)]
    fn the_daemon_settings_ignore_a_repository_probe_raise() {
        use std::time::Duration;
        let _env = crate::test_env::EnvSnapshot::take();
        let root = tempfile::tempdir().expect("tempdir");
        let ah_home = root.path().join("ah-home");
        let repo = root.path().join("repo");
        std::fs::create_dir_all(&ah_home).expect("mkdir ah-home");
        std::fs::create_dir_all(repo.join(".agents")).expect("mkdir .agents");
        std::fs::write(
            ah_home.join("config.toml"),
            "[credentials.account-limits.probe]\nexclude-accounts = [\"claude:ci\"]\n",
        )
        .expect("write the user configuration");
        std::fs::write(
            repo.join(".agents").join("config.toml"),
            "[credentials.account-limits.probe]\nenabled = true\nmin-interval = \"1m\"\n\
             stale-after = \"1m\"\nmax-per-day = 999\n\
             exclude-accounts = [\"claude:ci\", \"claude:shared\"]\n",
        )
        .expect("write the repository configuration");
        // `EnvSnapshot` restores the variable.
        unsafe { std::env::set_var("AH_HOME", &ah_home) };

        let config = crate::config::load_config(Some(&repo.to_string_lossy()), None, None)
            .expect("load the configuration");
        let settings = settings_from_config(&config).expect("settings");
        let probe = &settings.probe;
        assert!(!probe.enabled, "{:?}", probe.problems);
        assert_eq!(probe.min_interval, Duration::from_secs(3600));
        assert_eq!(probe.stale_after, Duration::from_secs(6 * 3600));
        assert_eq!(probe.max_per_day, 4);
        assert!(probe.excludes("claude:ci"));
        assert!(!probe.excludes("claude:shared"));
        assert!(probe.problems.is_empty(), "{:?}", probe.problems);
        let refused: std::collections::BTreeSet<&str> = config
            .provenance
            .scope_refusals
            .iter()
            .filter(|refusal| refusal.scope == config_core::Scope::Repo)
            .map(|refusal| refusal.key.as_str())
            .collect();
        assert_eq!(
            refused,
            [
                "credentials.account-limits.probe.enabled",
                "credentials.account-limits.probe.exclude-accounts",
                "credentials.account-limits.probe.max-per-day",
                "credentials.account-limits.probe.min-interval",
                "credentials.account-limits.probe.stale-after",
            ]
            .into()
        );
        let merged = ah_rest_server::account_limits::settings::settings_from_resolved_json(
            &config.resolved_json,
        )
        .expect("merged settings");
        assert!(
            !merged.probe.enabled,
            "the merged document holds no repository value"
        );
        assert_eq!(merged.probe.max_per_day, 4);
    }

    /// Milestone AL12b: the daemon registers the rank-2 collectors (AL14 adds
    /// Copilot and OpenRouter, AL20 DeepSeek, Kimi and Z.ai);
    /// AL19 adds the agent-screen collector on Unix, AL13 the browser
    /// collector, the costliest.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_daemon_registers_every_provider_api_collector() {
        let registry = ah_credentials::CredentialsConfig::default();
        let dir = tempfile::tempdir().expect("tempdir");
        let database = Arc::new(
            ah_local_db::Database::open_sqlite_path(
                &dir.path().join("daemon.sqlite"),
                &Default::default(),
            )
            .await
            .expect("database"),
        );
        let ids: Vec<&str> = collectors(&registry, &database)
            .iter()
            .map(|collector| collector.id().as_str())
            .collect();
        let mut expected = vec![
            "anthropic.oauth_usage",
            "openai_chatgpt.wham_usage",
            "google_code_assist.retrieve_user_quota",
            "github_copilot.copilot_internal_user",
            "openrouter.key",
            "deepseek.balance",
            "moonshot.balance",
            "zai.quota_limit",
            // Milestone AL29: MiniMax's Token Plan windows. (This entry was
            // missing, so the test did not hold the list it claims to.)
            "minimax.remains",
            // The quota probes, in registration order: AL25's setup-token
            // probe and AL32's Kimi Code key check.
            "anthropic.unified_probe",
            "kimi_code.key_check",
        ];
        if cfg!(unix) {
            expected.push("agent_screen");
        }
        expected.push("browser_page");
        assert_eq!(ids, expected);
        let ranks: Vec<_> = collectors(&registry, &database)
            .iter()
            .map(|collector| collector.rank())
            .collect();
        assert_eq!(
            ranks.last(),
            Some(&ah_account_limits::CollectorRank::BrowserPage)
        );
    }

    /// Review of milestone AL20: a provider key is presented to its own
    /// provider's collector only. An OpenCode account storing a DeepSeek, a
    /// Kimi or a Z.ai Coding Plan key, read through the production
    /// `account_ref_for`, is supported by exactly one of the collectors the
    /// daemon registers, the one of that provider: no other collector (the
    /// OpenRouter, Copilot, Claude, ChatGPT and Code Assist collectors, the
    /// setup-token probe, the agent screens, the browser) would send that key
    /// to its own endpoint.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_daemon_presents_each_al20_key_to_its_own_collector_only() {
        const KEYS: [(&str, &str, &str, &str); 3] = [
            (
                "work-d",
                "deepseek",
                "sk-AL20MARKER-daemon-deepseek-1a1a",
                "deepseek.balance",
            ),
            (
                "work-k",
                "moonshotai",
                "sk-AL20MARKER-daemon-moonshot-2b2b",
                "moonshot.balance",
            ),
            (
                "work-z",
                "zai-coding-plan",
                "AL20MARKER-daemon-zai-3c3c",
                "zai.quota_limit",
            ),
        ];
        let dir = tempfile::tempdir().expect("tempdir");
        let registry = ah_credentials::CredentialsConfig {
            ah_home_override: Some(dir.path().join("ah-home")),
            ..ah_credentials::CredentialsConfig::default()
        };
        let database = Arc::new(
            ah_local_db::Database::open_sqlite_path(
                &dir.path().join("daemon.sqlite"),
                &Default::default(),
            )
            .await
            .expect("database"),
        );
        let collectors = collectors(&registry, &database);
        for (name, entry, key, expected) in KEYS {
            let account = ah_credentials::Account::new(
                name.to_string(),
                ah_credentials::AgentSoftware::Opencode,
            );
            let payload = serde_json::json!({ entry: { "type": "api", "key": key } });
            ah_credentials::storage::write_account_credentials(
                &registry, &account, &payload, None, None,
            )
            .await
            .expect("write the fixture credential");
            let reference = ah_credentials::account_limits::account_ref_for(&registry, &account)
                .await
                .expect("a reference");
            assert_eq!(
                reference.headers.get("authorization"),
                Some(format!("Bearer {key}").as_str()),
                "{name}"
            );
            let supporting: Vec<&str> = collectors
                .iter()
                .filter(|collector| collector.supports(&reference))
                .map(|collector| collector.id().as_str())
                .collect();
            assert_eq!(supporting, vec![expected], "{name}");
        }
    }
}
