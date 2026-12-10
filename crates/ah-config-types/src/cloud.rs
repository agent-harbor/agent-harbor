// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `[cloud]` section: `ah cloud`, the Claude Code for web integration
//! (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Registry (CLD-AREQ1)",
//! "Reaching the hub"; `specs/Configuration.md`).
//!
//! ```toml
//! [cloud]
//! registry-server = ""   # the [servers.<name>] holding the hub's registry; empty = local only
//!
//! [cloud.events]          # the `ah cloud watch` event sinks (CLD-M4)
//! silent-after = "30m"
//! coordinator-command = ["sh", "-c", "ai --record-event --type \"$AH_CLOUD_EVENT_KIND\" --summary \"$AH_CLOUD_EVENT_SUMMARY\""]
//! attention-log = "~/.local/state/fleet-attention/cloud-mgr/events.log"
//! limit-follow-up = true
//!
//! [[cloud.approval.rules]] # what `ah cloud approve` may allow (CLD-M4)
//! repo = "github.com/metacraft-labs/accounting-pm"
//! tools = ["Bash"]
//! commands = ["cargo test", "cargo test *"]
//! auto = false
//!
//! [cloud.preflight]       # `ah cloud preflight` (CLD-M3)
//! canary-repository = "example-org/cloud-canary"
//!
//! [cloud.launch]          # `ah cloud preflight` and `ah cloud launch` (CLD-M3)
//! preflight-max-age = "6h"
//! canary-timeout = "15m"
//! min-spacing = "20s"
//! max-in-flight = 1
//! max-load = 16.0
//! launch-timeout = "3m"
//! clones-dir = "~/.local/state/agent-harbor/cloud-clones"
//! headroom-floor = 0.05
//! session-share = 0.003
//!
//! [cloud.accounts.zk-example-com]   # one account (CLD-M3)
//! claude-config-dir = "~/.local/state/agent-harbor/cloud-accounts/zk-example-com"
//! limits-account = "claude:zk-example-com"
//! headroom-floor = 0.1
//! session-share = 0.004
//! ```
//!
//! The whole section is read from the user configuration only (as
//! `credentials.account-limits.sync-server` is): a repository's
//! `.agents/config.toml` does not choose where this device's session
//! records go, which commands the watcher runs, or what a cloud session of
//! that same repository may be allowed to run. `registry-server` names a
//! `[servers.<name>]` catalog entry, never a URL. Spec:
//! `specs/3rd-Party-Agents/Claude-Code-Web.md` § "Design: events and waiting
//! states (CLD-M4)".

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The section's top-level key.
pub const SECTION: &str = "cloud";

/// The dotted key of [`CloudConfig::registry_server`].
pub const REGISTRY_SERVER_KEY: &str = "cloud.registry-server";

/// The dotted key of [`CloudPreflightConfig::canary_repository`].
pub const CANARY_REPOSITORY_KEY: &str = "cloud.preflight.canary-repository";

/// The `[cloud]` section.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CloudConfig {
    /// The `[servers.<name>]` whose cloud-session registry this device shares
    /// its records with and reads with `ah cloud list --registry`; empty or
    /// absent is none (the registry is local only).
    ///
    /// Key: `cloud.registry-server`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_server: Option<String>,

    /// The `ah cloud watch` event sinks and timings.
    ///
    /// Key: `cloud.events`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<CloudEventsConfig>,

    /// The repository policy `ah cloud approve` and the watcher's automatic
    /// answers apply.
    ///
    /// Key: `cloud.approval`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<CloudApprovalConfig>,

    /// The preflight's own settings: the canary repository.
    ///
    /// Key: `cloud.preflight`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preflight: Option<CloudPreflightConfig>,

    /// The launcher and the preflight: the host gate's limits, the
    /// preflight's validity and the usage policy's defaults.
    ///
    /// Key: `cloud.launch`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<CloudLaunchConfig>,

    /// The accounts the launcher may use, by label.
    ///
    /// Key: `cloud.accounts`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accounts: Option<BTreeMap<String, CloudAccountConfig>>,
}

/// `[cloud.preflight]`: `ah cloud preflight`
/// (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Design: preflight,
/// launcher and depletion policy (CLD-M3)").
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CloudPreflightConfig {
    /// The GitHub repository, as `owner/name`, in which the canary session
    /// pushes and deletes `claude/canary-<account>` (and in which a usage
    /// probe runs). The operator designates it: a private repository with
    /// the Claude GitHub app installed. No default: unset, the `canary`
    /// check fails closed and names this key, since the preflight never
    /// chooses or creates a repository.
    ///
    /// Key: `cloud.preflight.canary-repository`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canary_repository: Option<String>,
}

/// The canary repository's clone URL, `https://github.com/<owner>/<name>`,
/// from the value of [`CANARY_REPOSITORY_KEY`]. `Err` is the refusal, naming
/// the key: the value is unset or empty, or it is not exactly `owner/name`
/// (a URL, a host, a third segment or a `.git` suffix is refused rather than
/// guessed at).
pub fn canary_repository_url(value: Option<&str>) -> Result<String, String> {
    let value = value.map(str::trim).filter(|v| !v.is_empty()).ok_or_else(|| {
        format!(
            "no canary repository is configured ({CANARY_REPOSITORY_KEY}); the canary fails closed"
        )
    })?;
    let segment_ok = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    match value.split_once('/') {
        Some((owner, name)) if segment_ok(owner) && segment_ok(name) && !name.ends_with(".git") => {
            Ok(format!("https://github.com/{owner}/{name}"))
        }
        _ => Err(format!(
            "{CANARY_REPOSITORY_KEY} must be a GitHub repository as owner/name, not {value:?}"
        )),
    }
}

/// `[cloud.launch]`: `ah cloud preflight` and `ah cloud launch`
/// (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Design: preflight,
/// launcher and depletion policy (CLD-M3)").
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CloudLaunchConfig {
    /// How old a passing preflight may be for a launch (default `6h`).
    ///
    /// Key: `cloud.launch.preflight-max-age`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preflight_max_age: Option<String>,
    /// How long the canary (and a usage probe) may take (default `15m`).
    ///
    /// Key: `cloud.launch.canary-timeout`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canary_timeout: Option<String>,
    /// The least time between two launch starts on the host (default `20s`).
    ///
    /// Key: `cloud.launch.min-spacing`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_spacing: Option<String>,
    /// Launches running at once on the host (default 1).
    ///
    /// Key: `cloud.launch.max-in-flight`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_in_flight: Option<u32>,
    /// The one-minute load average above which a launch is refused
    /// (default: the number of logical CPUs).
    ///
    /// Key: `cloud.launch.max-load`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_load: Option<f64>,
    /// The bound of one `claude --cloud` run (default `3m`).
    ///
    /// Key: `cloud.launch.launch-timeout`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_timeout: Option<String>,
    /// How long a launch follows its new session until the sandbox is
    /// provisioned or refused (default `60s`).
    ///
    /// Key: `cloud.launch.provision-wait`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provision_wait: Option<String>,
    /// Where the shared clones live (default
    /// `<state dir>/cloud-clones`; a leading `~/` is the home
    /// directory).
    ///
    /// Key: `cloud.launch.clones-dir`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clones_dir: Option<String>,
    /// The headroom a window keeps (default `0.05`).
    ///
    /// Key: `cloud.launch.headroom-floor`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headroom_floor: Option<f64>,
    /// The share of the `seven_day` window one session is expected to use
    /// before calibration (default `0.003`).
    ///
    /// Key: `cloud.launch.session-share`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_share: Option<f64>,
    /// An account holding a banked reset that expires within this long is
    /// drained first (default `24h`; CLD-AREQ10, CLD-AREQ17).
    ///
    /// Key: `cloud.launch.drain-horizon`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drain_horizon: Option<String>,
    /// The most sessions one account runs at once, so that several accounts
    /// drain together (default 4; CLD-AREQ10).
    ///
    /// Key: `cloud.launch.max-running-per-account`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_running_per_account: Option<u32>,
    /// The cloud environment a launched session runs in, for every account
    /// that names none: an environment id (`env_…`) or the name of exactly
    /// one of the account's environments (`ah-cloud`). Unset: Claude Code's
    /// own choice, the account's first `anthropic_cloud` environment.
    ///
    /// Key: `cloud.launch.environment`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
}

/// `[cloud.accounts.<label>]`: one account the launcher may use.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CloudAccountConfig {
    /// The account's own Claude config dir (default
    /// `<state dir>/cloud-accounts/<label>`; never `~/.claude`).
    ///
    /// Key: `cloud.accounts.<label>.claude-config-dir`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_config_dir: Option<String>,
    /// The account in `ah account-limits` (`claude:<name>`), the second
    /// source of usage readings.
    ///
    /// Key: `cloud.accounts.<label>.limits-account`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits_account: Option<String>,
    /// This account's headroom floor (overrides `cloud.launch.headroom-floor`).
    ///
    /// Key: `cloud.accounts.<label>.headroom-floor`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headroom_floor: Option<f64>,
    /// This account's session share before calibration (overrides
    /// `cloud.launch.session-share`).
    ///
    /// Key: `cloud.accounts.<label>.session-share`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_share: Option<f64>,
    /// The account's Agent Harbor browser profile, signed in to claude.ai
    /// (`ah browser-profiles`): the web session `ah cloud resets` reads the
    /// account's banked resets and claims them through (CLD-AREQ12,
    /// CLD-AREQ17).
    ///
    /// Key: `cloud.accounts.<label>.browser-profile`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_profile: Option<String>,
    /// This account's cap on running sessions (overrides
    /// `cloud.launch.max-running-per-account`).
    ///
    /// Key: `cloud.accounts.<label>.max-running`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_running: Option<u32>,
    /// This account's cloud environment (overrides
    /// `cloud.launch.environment`): an id or a name.
    ///
    /// Key: `cloud.accounts.<label>.environment`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
}

/// `[cloud.events]`: where `ah cloud watch` delivers its events, and its
/// timings.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CloudEventsConfig {
    /// How long a running session may show no new event before it is
    /// published as silent (a duration such as `30m`; default `30m`).
    ///
    /// Key: `cloud.events.silent-after`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub silent_after: Option<String>,

    /// The coordinator sink: an argv list run once per event, with no shell,
    /// the event JSON on stdin and `AH_CLOUD_EVENT_KIND`,
    /// `AH_CLOUD_EVENT_SUMMARY`, `AH_CLOUD_SESSION_ID` and
    /// `AH_CLOUD_BATCH_ID` in its environment. Absent is the default sink,
    /// the fleet's `ai --record-event` when `ai` is on `PATH`; an empty list
    /// turns the sink off.
    ///
    /// Key: `cloud.events.coordinator-command`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinator_command: Option<Vec<String>>,

    /// The fleet-attention sink: the `events.log` file a fleet-attention
    /// manager reads (a leading `~/` is the home directory). Empty or absent
    /// is none.
    ///
    /// Key: `cloud.events.attention-log`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention_log: Option<String>,

    /// Whether a `waiting-limit` session gets the follow-up message once its
    /// reset time passed (default `true`).
    ///
    /// Key: `cloud.events.limit-follow-up`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_follow_up: Option<bool>,
}

/// `[cloud.approval]`: the rules under which a pending tool approval of a
/// cloud session may be allowed. No rule allows nothing; denying is always
/// allowed.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CloudApprovalConfig {
    /// The rules, first match wins.
    ///
    /// Key: `cloud.approval.rules`
    #[serde(default)]
    pub rules: Vec<CloudApprovalRule>,
}

/// One `[[cloud.approval.rules]]` entry.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CloudApprovalRule {
    /// The repository as `host/owner/name` (`github.com/org/repo`), or
    /// `host/owner/*` for every repository of the owner.
    pub repo: String,
    /// The tools this rule may approve (`Bash`, `Edit`, …).
    #[serde(default)]
    pub tools: Vec<String>,
    /// For a shell tool: the patterns the whole command must match (`*` is
    /// any run of characters, and never matches a shell control character
    /// unless the pattern is exactly `*`).
    #[serde(default)]
    pub commands: Vec<String>,
    /// Whether `ah cloud watch` answers a matching request itself.
    #[serde(default)]
    pub auto: bool,
}

impl CloudConfig {
    /// The configured registry server: the trimmed name, `None` when unset
    /// or empty.
    pub fn registry_server(&self) -> Option<&str> {
        self.registry_server.as_deref().map(str::trim).filter(|name| !name.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_and_approval_rules_parse_and_refuse_unknown_keys() {
        let config: CloudConfig = toml::from_str(
            r#"
            [events]
            silent-after = "45m"
            coordinator-command = ["true"]
            attention-log = "~/a.log"
            limit-follow-up = false

            [[approval.rules]]
            repo = "github.com/o/r"
            tools = ["Bash"]
            commands = ["cargo test *"]
            auto = true
            "#,
        )
        .unwrap();
        let events = config.events.unwrap();
        assert_eq!(events.silent_after.as_deref(), Some("45m"));
        assert_eq!(events.limit_follow_up, Some(false));
        let rules = config.approval.unwrap().rules;
        assert_eq!(rules.len(), 1);
        assert!(rules[0].auto);
        assert!(toml::from_str::<CloudConfig>("[events]\nsilent = \"1m\"").is_err());
        assert!(
            toml::from_str::<CloudConfig>("[[approval.rules]]\nrepo = \"x\"\nallow = 1").is_err()
        );
    }

    #[test]
    fn launch_and_accounts_parse_and_refuse_unknown_keys() {
        let config: CloudConfig = toml::from_str(
            r#"
            [preflight]
            canary-repository = "o/canary"

            [launch]
            max-in-flight = 2
            max-load = 12.5
            headroom-floor = 0.1

            [accounts.zk-example-com]
            claude-config-dir = "~/a"
            limits-account = "claude:zk"
            session-share = 0.004
            "#,
        )
        .unwrap();
        assert_eq!(
            config.preflight.unwrap().canary_repository.as_deref(),
            Some("o/canary")
        );
        let launch = config.launch.unwrap();
        assert_eq!(launch.max_in_flight, Some(2));
        assert_eq!(launch.max_load, Some(12.5));
        let accounts = config.accounts.unwrap();
        assert_eq!(accounts["zk-example-com"].session_share, Some(0.004));
        assert!(toml::from_str::<CloudConfig>("[launch]\nscratch = \"x\"").is_err());
        // The canary repository is a preflight key, not a launch key.
        assert!(toml::from_str::<CloudConfig>("[launch]\nscratch-repo = \"o/r\"").is_err());
        assert!(toml::from_str::<CloudConfig>("[preflight]\ncanary = \"o/r\"").is_err());
        assert!(toml::from_str::<CloudConfig>("[accounts.a]\nfloor = 1.0").is_err());
    }

    #[test]
    fn canary_repository_is_owner_slash_name_and_fails_closed_when_unset() {
        assert_eq!(
            canary_repository_url(Some(" metacraft-labs/cloud.canary_1 ")).as_deref(),
            Ok("https://github.com/metacraft-labs/cloud.canary_1")
        );
        for unset in [None, Some(""), Some("   ")] {
            let refusal = canary_repository_url(unset).unwrap_err();
            assert!(refusal.contains(CANARY_REPOSITORY_KEY), "{refusal}");
            assert!(refusal.contains("fails closed"), "{refusal}");
        }
        for malformed in [
            "cloud-canary",
            "https://github.com/o/r",
            "github.com/o/r",
            "o/r/extra",
            "o/r.git",
            "/r",
            "o/",
            "o/..",
            "o r/n",
        ] {
            let refusal = canary_repository_url(Some(malformed)).unwrap_err();
            assert!(
                refusal.contains(CANARY_REPOSITORY_KEY),
                "{malformed}: {refusal}"
            );
        }
    }

    #[test]
    fn an_empty_registry_server_is_local_only() {
        let config: CloudConfig = toml::from_str("registry-server = \"  \"").unwrap();
        assert_eq!(config.registry_server(), None);
        let config: CloudConfig = toml::from_str("registry-server = \" hub \"").unwrap();
        assert_eq!(config.registry_server(), Some("hub"));
        assert!(toml::from_str::<CloudConfig>("registry-servr = \"hub\"").is_err());
    }
}
