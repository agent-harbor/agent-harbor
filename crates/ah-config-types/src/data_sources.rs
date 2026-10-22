// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Human access to sensitive data sources: the `[data-sources.<kind>]` keys
//! that govern reads through the daemon (`human-access`, `masking`,
//! `read-budget`) and the `[step-up]` section
//! (`specs/Sensitive-Data-Sources.md` § "Configuration", § "Step-up",
//! § "Read budgets", § "Masking").
//!
//! ```toml
//! [data-sources.llm-chat-history]
//! human-access = "step-up"            # open (default) | step-up | locked
//! masking = true                      # default true
//! read-budget = { sessions-per-hour = 20, snippets-per-hour = 500, bytes-per-hour = "2MiB" }
//!
//! [step-up]
//! methods = ["os-user-presence", "passkey", "history-passphrase"]   # default: all three
//! lifetime = "15m"                    # default 15m, at most 12h
//! ```
//!
//! Only the two history sources the daemon serves today are accepted
//! (`llm-chat-history`, `session-history`). The agent-facing keys of the same
//! tables (`agent-access`, `allowed-providers`, `allowed-accounts`) and
//! per-account partitions are not part of this schema yet, so a key this crate
//! does not know is an error rather than a silently ignored policy.
//!
//! **Untrusted layers may only narrow.** These keys are security controls. A
//! repository's in-tree `.agents/config.toml` is attacker-supplied when the
//! repository is cloned, so [`DataAccessPolicy::from_layers`] lets a layer of
//! tier [`ConfigScopeTier::Untrusted`] make each value stricter (raise
//! `human-access`, turn masking on, lower a budget, drop a step-up method,
//! shorten the lifetime) and ignores, and reports, every relaxation it
//! attempts. Every other tier sets the value outright, as ordinary precedence
//! does (the policy-floor table in `crate::policy_floor`).

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::duration::parse_config_duration;
use crate::policy_floor::ConfigScopeTier;

/// The data source of web LLM conversations and `ah ask` consultations.
pub const LLM_CHAT_HISTORY_SOURCE: &str = "llm-chat-history";
/// The data source of coding-session transcripts and recordings.
pub const SESSION_HISTORY_SOURCE: &str = "session-history";
/// The sources this schema accepts under `[data-sources]`.
pub const KNOWN_SOURCES: &[&str] = &[LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE];

/// Default step-up grant lifetime (`specs/Sensitive-Data-Sources.md` § "Step-up").
pub const DEFAULT_STEP_UP_LIFETIME: Duration = Duration::from_secs(15 * 60);
/// Shortest accepted `[step-up] lifetime`.
pub const MIN_STEP_UP_LIFETIME: Duration = Duration::from_secs(60);
/// Longest accepted `[step-up] lifetime`: the lifetime of a UI credential, so a
/// grant never outlives the credential it is bound to.
pub const MAX_STEP_UP_LIFETIME: Duration = Duration::from_secs(12 * 60 * 60);

/// Default transcripts a principal may fetch per hour without a step-up.
pub const DEFAULT_SESSIONS_PER_HOUR: u64 = 30;
/// Default search and list results with content snippets per hour.
pub const DEFAULT_SNIPPETS_PER_HOUR: u64 = 1000;
/// Default content bytes served per hour (4 MiB).
pub const DEFAULT_BYTES_PER_HOUR: u64 = 4 * 1024 * 1024;

/// `human-access`: what a human UI needs to read a source's content.
///
/// Ordered weakest first; [`Self::rank`] is the order the narrow-only rule
/// compares.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum HumanAccess {
    /// An authenticated UI reads within the read budget.
    #[default]
    Open,
    /// Every content read needs a live step-up grant (SDS-AREQ8).
    StepUp,
    /// The source key is wrapped by the history passphrase and unavailable
    /// until unlocked. Until the lockable history key exists, the daemon
    /// enforces it as `step-up` restricted to the history passphrase.
    Locked,
}

impl HumanAccess {
    /// Position on the weakest-first ladder.
    pub const fn rank(self) -> u8 {
        match self {
            Self::Open => 0,
            Self::StepUp => 1,
            Self::Locked => 2,
        }
    }

    /// The configuration spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::StepUp => "step-up",
            Self::Locked => "locked",
        }
    }

    /// The stricter of two values.
    pub fn strictest(self, other: Self) -> Self {
        if other.rank() > self.rank() {
            other
        } else {
            self
        }
    }
}

/// A way for the user to confirm a step-up (`[step-up] methods`).
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum StepUpMethod {
    /// Touch ID or the login password through LocalAuthentication on macOS,
    /// Windows Hello on Windows. Not available on other platforms.
    OsUserPresence,
    /// A WebAuthn passkey registered for step-up.
    Passkey,
    /// The history passphrase.
    HistoryPassphrase,
}

impl StepUpMethod {
    /// Every method, in configuration order.
    pub const ALL: &'static [Self] =
        &[Self::OsUserPresence, Self::Passkey, Self::HistoryPassphrase];

    /// The configuration and wire spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OsUserPresence => "os-user-presence",
            Self::Passkey => "passkey",
            Self::HistoryPassphrase => "history-passphrase",
        }
    }

    /// Parse the wire spelling.
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|method| method.as_str() == raw)
    }
}

/// A byte count: a bare integer, or digits with a `B`, `KiB`, `MiB` or `GiB`
/// suffix (`"2MiB"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ByteCount {
    Bytes(u64),
    Text(String),
}

impl ByteCount {
    /// The number of bytes.
    ///
    /// # Errors
    ///
    /// When the text is not digits followed by an optional `B`, `KiB`, `MiB` or
    /// `GiB` (no spaces, no fractions), or overflows.
    pub fn bytes(&self) -> Result<u64, String> {
        match self {
            Self::Bytes(value) => Ok(*value),
            Self::Text(raw) => parse_byte_count(raw),
        }
    }
}

fn parse_byte_count(raw: &str) -> Result<u64, String> {
    let value = raw.trim();
    let digits_end = value.find(|c: char| !c.is_ascii_digit()).unwrap_or(value.len());
    let (digits, unit) = value.split_at(digits_end);
    if digits.is_empty() {
        return Err(format!(
            "{raw:?} is not a byte count (digits with an optional B, KiB, MiB or GiB suffix)"
        ));
    }
    let multiplier: u64 = match unit {
        "" | "B" => 1,
        "KiB" => 1024,
        "MiB" => 1024 * 1024,
        "GiB" => 1024 * 1024 * 1024,
        _ => {
            return Err(format!(
                "{raw:?} is not a byte count (digits with an optional B, KiB, MiB or GiB suffix)"
            ));
        }
    };
    digits
        .parse::<u64>()
        .ok()
        .and_then(|count| count.checked_mul(multiplier))
        .ok_or_else(|| format!("{raw:?} is too large"))
}

/// `read-budget = { … }`: content a principal may read per sliding hour
/// without a step-up.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ReadBudgetConfig {
    /// Session transcripts fetched per hour.
    pub sessions_per_hour: Option<u64>,
    /// Search and list results carrying content snippets per hour.
    pub snippets_per_hour: Option<u64>,
    /// Content bytes served per hour (`"2MiB"` or a bare integer).
    pub bytes_per_hour: Option<ByteCount>,
}

/// `[data-sources.<kind>]`: the human-access keys of one source.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct DataSourceAccessConfig {
    /// `open` (default), `step-up` or `locked`.
    pub human_access: Option<HumanAccess>,
    /// Mask secrets in content responses (default `true`).
    pub masking: Option<bool>,
    /// The per-principal read budget.
    pub read_budget: Option<ReadBudgetConfig>,
}

/// `[step-up]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct StepUpConfig {
    /// The methods a user may step up with (default: all three).
    pub methods: Option<Vec<StepUpMethod>>,
    /// How long a step-up grant lasts (default `15m`, between `1m` and `12h`).
    pub lifetime: Option<String>,
}

/// The effective read budget of a source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadBudget {
    pub sessions_per_hour: u64,
    pub snippets_per_hour: u64,
    pub bytes_per_hour: u64,
}

impl Default for ReadBudget {
    fn default() -> Self {
        Self {
            sessions_per_hour: DEFAULT_SESSIONS_PER_HOUR,
            snippets_per_hour: DEFAULT_SNIPPETS_PER_HOUR,
            bytes_per_hour: DEFAULT_BYTES_PER_HOUR,
        }
    }
}

impl ReadBudget {
    /// The per-dimension minimum.
    pub fn strictest(self, other: Self) -> Self {
        Self {
            sessions_per_hour: self.sessions_per_hour.min(other.sessions_per_hour),
            snippets_per_hour: self.snippets_per_hour.min(other.snippets_per_hour),
            bytes_per_hour: self.bytes_per_hour.min(other.bytes_per_hour),
        }
    }
}

/// The effective human-access policy of one source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceAccessPolicy {
    pub human_access: HumanAccess,
    pub masking: bool,
    pub read_budget: ReadBudget,
}

impl Default for SourceAccessPolicy {
    fn default() -> Self {
        Self {
            human_access: HumanAccess::Open,
            masking: true,
            read_budget: ReadBudget::default(),
        }
    }
}

impl SourceAccessPolicy {
    /// The stricter policy on every key, for an endpoint that serves several
    /// sources at once.
    pub fn strictest(self, other: Self) -> Self {
        Self {
            human_access: self.human_access.strictest(other.human_access),
            masking: self.masking || other.masking,
            read_budget: self.read_budget.strictest(other.read_budget),
        }
    }
}

/// The effective `[step-up]` policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepUpPolicy {
    /// Allowed methods, deduplicated, in [`StepUpMethod::ALL`] order.
    pub methods: Vec<StepUpMethod>,
    pub lifetime: Duration,
}

impl Default for StepUpPolicy {
    fn default() -> Self {
        Self {
            methods: StepUpMethod::ALL.to_vec(),
            lifetime: DEFAULT_STEP_UP_LIFETIME,
        }
    }
}

/// The resolved human data-access policy: per-source settings and the
/// step-up policy. Built by [`Self::from_layers`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DataAccessPolicy {
    sources: BTreeMap<String, SourceAccessPolicy>,
    step_up: StepUpPolicy,
    /// Relaxations an untrusted layer attempted and that were ignored, as
    /// `"<scope tag>: <key> …"`, for the daemon to log.
    ignored: Vec<String>,
}

impl DataAccessPolicy {
    /// The policy of `source`; the defaults for a source no layer configured.
    pub fn source(&self, source: &str) -> SourceAccessPolicy {
        self.sources.get(source).copied().unwrap_or_default()
    }

    /// The strictest combination of the policies of `sources`, for an endpoint
    /// that serves them all at once. The defaults when `sources` is empty.
    pub fn combined(&self, sources: &[&str]) -> SourceAccessPolicy {
        sources
            .iter()
            .map(|source| self.source(source))
            .reduce(SourceAccessPolicy::strictest)
            .unwrap_or_default()
    }

    /// The step-up policy.
    pub fn step_up(&self) -> &StepUpPolicy {
        &self.step_up
    }

    /// Relaxations an untrusted layer attempted, which were ignored.
    pub fn ignored_relaxations(&self) -> &[String] {
        &self.ignored
    }

    /// Replace one source's policy (tests and embedders that do not load
    /// configuration files).
    pub fn with_source(mut self, source: &str, policy: SourceAccessPolicy) -> Self {
        self.sources.insert(source.to_string(), policy);
        self
    }

    /// Replace the step-up policy (tests and embedders).
    pub fn with_step_up(mut self, step_up: StepUpPolicy) -> Self {
        self.step_up = step_up;
        self
    }

    /// The policy a daemon uses when its configuration cannot be read or
    /// resolved: the defaults with every known source at
    /// `human-access = "step-up"`. A broken configuration must not leave a
    /// user who asked for step-up with open access.
    pub fn fail_closed() -> Self {
        let mut policy = Self::default();
        for source in KNOWN_SOURCES {
            policy.sources.insert(
                (*source).to_string(),
                SourceAccessPolicy {
                    human_access: HumanAccess::StepUp,
                    ..SourceAccessPolicy::default()
                },
            );
        }
        policy
    }

    /// Resolve the policy from one trusted, already merged document.
    ///
    /// # Errors
    ///
    /// When a section is malformed (see [`Self::from_layers`]).
    pub fn from_resolved(resolved: &Value) -> Result<Self, String> {
        Self::from_layers([("resolved", ConfigScopeTier::Configured, resolved)])
    }

    /// Resolve the policy from configuration layers, lowest precedence first,
    /// each with its scope tag and trust tier. A layer of tier
    /// [`ConfigScopeTier::Untrusted`] may only narrow (see the module
    /// documentation); every other tier sets values outright.
    ///
    /// # Errors
    ///
    /// When a `[data-sources]` or `[step-up]` section is malformed: an unknown
    /// source or key, an invalid value, a byte count or lifetime that does not
    /// parse, or a lifetime outside `1m..=12h`. The error names the layer.
    pub fn from_layers<'a>(
        layers: impl IntoIterator<Item = (&'a str, ConfigScopeTier, &'a Value)>,
    ) -> Result<Self, String> {
        let mut policy = Self::default();
        for (tag, tier, document) in layers {
            let narrow_only = matches!(tier, ConfigScopeTier::Untrusted);
            policy.apply_layer(tag, narrow_only, document)?;
        }
        Ok(policy)
    }

    fn apply_layer(
        &mut self,
        tag: &str,
        narrow_only: bool,
        document: &Value,
    ) -> Result<(), String> {
        if let Some(section) = document.get("data-sources").filter(|v| !v.is_null()) {
            let sources: BTreeMap<String, DataSourceAccessConfig> =
                serde_json::from_value(section.clone())
                    .map_err(|e| format!("{tag}: invalid [data-sources] section: {e}"))?;
            for (name, config) in sources {
                if !KNOWN_SOURCES.contains(&name.as_str()) {
                    return Err(format!(
                        "{tag}: unknown data source `{name}` in [data-sources]; the configurable \
                         sources are {}",
                        KNOWN_SOURCES.join(", ")
                    ));
                }
                let current = self.source(&name);
                let next = self.apply_source(tag, &name, narrow_only, current, &config)?;
                self.sources.insert(name, next);
            }
        }
        if let Some(section) = document.get("step-up").filter(|v| !v.is_null()) {
            let config: StepUpConfig = serde_json::from_value(section.clone())
                .map_err(|e| format!("{tag}: invalid [step-up] section: {e}"))?;
            self.apply_step_up(tag, narrow_only, &config)?;
        }
        Ok(())
    }

    fn apply_source(
        &mut self,
        tag: &str,
        name: &str,
        narrow_only: bool,
        mut current: SourceAccessPolicy,
        config: &DataSourceAccessConfig,
    ) -> Result<SourceAccessPolicy, String> {
        let key = |field: &str| format!("data-sources.{name}.{field}");
        if let Some(access) = config.human_access {
            if narrow_only && access.rank() < current.human_access.rank() {
                self.ignore(tag, &key("human-access"), access.as_str());
            } else {
                current.human_access = access;
            }
        }
        if let Some(masking) = config.masking {
            if narrow_only && !masking && current.masking {
                self.ignore(tag, &key("masking"), "false");
            } else {
                current.masking = masking;
            }
        }
        if let Some(budget) = &config.read_budget {
            let mut narrow = |field: &str, requested: Option<u64>, value: &mut u64| {
                if let Some(requested) = requested {
                    if narrow_only && requested > *value {
                        self.ignore(
                            tag,
                            &key(&format!("read-budget.{field}")),
                            &requested.to_string(),
                        );
                    } else {
                        *value = requested;
                    }
                }
            };
            narrow(
                "sessions-per-hour",
                budget.sessions_per_hour,
                &mut current.read_budget.sessions_per_hour,
            );
            narrow(
                "snippets-per-hour",
                budget.snippets_per_hour,
                &mut current.read_budget.snippets_per_hour,
            );
            let bytes = budget
                .bytes_per_hour
                .as_ref()
                .map(ByteCount::bytes)
                .transpose()
                .map_err(|e| format!("{tag}: {}: {e}", key("read-budget.bytes-per-hour")))?;
            narrow(
                "bytes-per-hour",
                bytes,
                &mut current.read_budget.bytes_per_hour,
            );
        }
        Ok(current)
    }

    fn apply_step_up(
        &mut self,
        tag: &str,
        narrow_only: bool,
        config: &StepUpConfig,
    ) -> Result<(), String> {
        if let Some(methods) = &config.methods {
            let mut requested: Vec<StepUpMethod> = StepUpMethod::ALL
                .iter()
                .copied()
                .filter(|method| methods.contains(method))
                .collect();
            if narrow_only {
                let widened: Vec<&str> = requested
                    .iter()
                    .filter(|method| !self.step_up.methods.contains(method))
                    .map(|method| method.as_str())
                    .collect();
                if !widened.is_empty() {
                    self.ignore(tag, "step-up.methods", &widened.join(", "));
                }
                requested.retain(|method| self.step_up.methods.contains(method));
            }
            self.step_up.methods = requested;
        }
        if let Some(raw) = &config.lifetime {
            let lifetime =
                parse_config_duration(raw).map_err(|e| format!("{tag}: step-up.lifetime: {e}"))?;
            if !(MIN_STEP_UP_LIFETIME..=MAX_STEP_UP_LIFETIME).contains(&lifetime) {
                return Err(format!(
                    "{tag}: step-up.lifetime must be between 1m and 12h, not {raw:?}"
                ));
            }
            if narrow_only && lifetime > self.step_up.lifetime {
                self.ignore(tag, "step-up.lifetime", raw);
            } else {
                self.step_up.lifetime = lifetime;
            }
        }
        Ok(())
    }

    fn ignore(&mut self, tag: &str, key: &str, value: &str) {
        self.ignored.push(format!(
            "{tag}: {key} = {value} would relax a security control and was ignored (this layer \
             may only narrow it)"
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_are_open_masked_and_budgeted() {
        let policy = DataAccessPolicy::from_resolved(&json!({})).unwrap();
        let history = policy.source(LLM_CHAT_HISTORY_SOURCE);
        assert_eq!(history, SourceAccessPolicy::default());
        assert!(history.masking);
        assert_eq!(history.human_access, HumanAccess::Open);
        assert_eq!(policy.step_up().lifetime, Duration::from_secs(900));
        assert_eq!(policy.step_up().methods, StepUpMethod::ALL.to_vec());
    }

    #[test]
    fn parses_every_key_and_combines_strictest() {
        let policy = DataAccessPolicy::from_resolved(&json!({
            "data-sources": {
                "llm-chat-history": {
                    "human-access": "step-up",
                    "read-budget": { "sessions-per-hour": 2, "bytes-per-hour": "2MiB" }
                },
                "session-history": {
                    "masking": false,
                    "read-budget": { "snippets-per-hour": 7, "bytes-per-hour": 4096 }
                }
            },
            "step-up": { "methods": ["history-passphrase", "passkey"], "lifetime": "5m" }
        }))
        .unwrap();
        let chat = policy.source(LLM_CHAT_HISTORY_SOURCE);
        assert_eq!(chat.human_access, HumanAccess::StepUp);
        assert_eq!(chat.read_budget.sessions_per_hour, 2);
        assert_eq!(chat.read_budget.bytes_per_hour, 2 * 1024 * 1024);
        assert_eq!(
            chat.read_budget.snippets_per_hour,
            DEFAULT_SNIPPETS_PER_HOUR
        );
        let both = policy.combined(&[LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE]);
        assert_eq!(both.human_access, HumanAccess::StepUp);
        assert!(both.masking, "masking stays on when either source masks");
        assert_eq!(
            both.read_budget,
            ReadBudget {
                sessions_per_hour: 2,
                snippets_per_hour: 7,
                bytes_per_hour: 4096
            }
        );
        assert_eq!(
            policy.step_up().methods,
            vec![StepUpMethod::Passkey, StepUpMethod::HistoryPassphrase],
            "deduplicated, in canonical order"
        );
        assert_eq!(policy.step_up().lifetime, Duration::from_secs(300));
    }

    #[test]
    fn rejects_unknown_sources_keys_and_bad_values() {
        for bad in [
            json!({"data-sources": {"email": {"masking": true}}}),
            json!({"data-sources": {"llm-chat-history": {"agent-access": "never"}}}),
            json!({"data-sources": {"llm-chat-history": {"human-access": "maybe"}}}),
            json!({"data-sources": {"llm-chat-history": {"read-budget": {"bytes-per-hour": "2 MiB"}}}}),
            json!({"data-sources": {"llm-chat-history": {"read-budget": {"bytes-per-hour": "1.5MiB"}}}}),
            json!({"data-sources": {"llm-chat-history": {"read-budget": {"hours": 1}}}}),
            json!({"step-up": {"methods": ["retina"]}}),
            json!({"step-up": {"lifetime": "30s"}}),
            json!({"step-up": {"lifetime": "13h"}}),
            json!({"step-up": {"lifetime": "soon"}}),
        ] {
            assert!(
                DataAccessPolicy::from_resolved(&bad).is_err(),
                "accepted {bad}"
            );
        }
    }

    #[test]
    fn an_untrusted_layer_narrows_but_never_relaxes() {
        let user = json!({
            "data-sources": {"llm-chat-history": {
                "human-access": "step-up",
                "read-budget": {"sessions-per-hour": 10}
            }},
            "step-up": {"methods": ["passkey", "history-passphrase"], "lifetime": "10m"}
        });
        let repo = json!({
            "data-sources": {
                "llm-chat-history": {
                    "human-access": "open",
                    "masking": false,
                    "read-budget": {"sessions-per-hour": 1000, "snippets-per-hour": 3}
                },
                "session-history": {"human-access": "locked"}
            },
            "step-up": {"methods": ["os-user-presence", "passkey"], "lifetime": "12h"}
        });
        let policy = DataAccessPolicy::from_layers([
            ("user", ConfigScopeTier::Configured, &user),
            ("repo", ConfigScopeTier::Untrusted, &repo),
        ])
        .unwrap();
        let chat = policy.source(LLM_CHAT_HISTORY_SOURCE);
        assert_eq!(
            chat.human_access,
            HumanAccess::StepUp,
            "not relaxed to open"
        );
        assert!(chat.masking, "masking not turned off");
        assert_eq!(chat.read_budget.sessions_per_hour, 10, "budget not raised");
        assert_eq!(chat.read_budget.snippets_per_hour, 3, "budget lowered");
        assert_eq!(
            policy.source(SESSION_HISTORY_SOURCE).human_access,
            HumanAccess::Locked,
            "tightened"
        );
        assert_eq!(
            policy.step_up().methods,
            vec![StepUpMethod::Passkey],
            "os-user-presence not added back, history-passphrase dropped"
        );
        assert_eq!(policy.step_up().lifetime, Duration::from_secs(600));
        let ignored = policy.ignored_relaxations().join("\n");
        for key in [
            "data-sources.llm-chat-history.human-access",
            "data-sources.llm-chat-history.masking",
            "data-sources.llm-chat-history.read-budget.sessions-per-hour",
            "step-up.methods",
            "step-up.lifetime",
        ] {
            assert!(ignored.contains(key), "{key} not reported in {ignored}");
        }
        assert!(ignored.starts_with("repo: "));

        // The same document from a trusted layer relaxes.
        let trusted = DataAccessPolicy::from_layers([
            ("user", ConfigScopeTier::Configured, &user),
            ("workspace", ConfigScopeTier::Configured, &repo),
        ])
        .unwrap();
        let chat = trusted.source(LLM_CHAT_HISTORY_SOURCE);
        assert_eq!(chat.human_access, HumanAccess::Open);
        assert!(!chat.masking);
        assert_eq!(chat.read_budget.sessions_per_hour, 1000);
        assert!(trusted.ignored_relaxations().is_empty());
    }

    #[test]
    fn byte_counts_parse_strictly() {
        assert_eq!(ByteCount::Text("2MiB".into()).bytes(), Ok(2 * 1024 * 1024));
        assert_eq!(ByteCount::Text("512KiB".into()).bytes(), Ok(512 * 1024));
        assert_eq!(ByteCount::Text("1GiB".into()).bytes(), Ok(1 << 30));
        assert_eq!(ByteCount::Text("100B".into()).bytes(), Ok(100));
        assert_eq!(ByteCount::Text("100".into()).bytes(), Ok(100));
        assert_eq!(ByteCount::Bytes(7).bytes(), Ok(7));
        for bad in ["", "MiB", "2mb", "2 MiB", "-1", "99999999999999999999GiB"] {
            assert!(ByteCount::Text(bad.into()).bytes().is_err(), "{bad}");
        }
    }

    #[test]
    fn method_spellings_round_trip() {
        for method in StepUpMethod::ALL {
            assert_eq!(StepUpMethod::parse(method.as_str()), Some(*method));
            let json = serde_json::to_value(method).unwrap();
            assert_eq!(json, json!(method.as_str()));
        }
        assert_eq!(StepUpMethod::parse("pin"), None);
    }
}
