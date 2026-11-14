// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sensitive data sources: the `[data-sources.<kind>[:<partition>]]` tables and
//! the `[step-up]` section (`specs/Sensitive-Data-Sources.md` § "Data
//! sources", § "Configuration", § "Directory sources", § "Step-up", § "Read
//! budgets", § "Masking", and the "as implemented" sections of SDS6 and SDS7).
//!
//! ```toml
//! [data-sources.llm-chat-history]
//! agent-access = "granted"            # never (default) | granted
//! allowed-providers = ["anthropic", "custom:home-llm"]
//! allowed-accounts = ["claude:personal"]
//! human-access = "step-up"            # open (default) | step-up | locked
//! masking = true                      # default true
//! read-budget = { sessions-per-hour = 20, snippets-per-hour = 500, bytes-per-hour = "2MiB" }
//!
//! [data-sources."llm-chat-history:gemini:alice@corp.example"]
//! allowed-accounts = ["google:corp"]  # a partition only narrows its source
//!
//! [data-sources."directory:finance"]
//! path = "~/Documents/Finance"
//! agent-access = "granted"
//! allowed-accounts = ["custom:home-llm"]
//! writable = false
//!
//! [step-up]
//! methods = ["os-user-presence", "passkey", "history-passphrase"]   # default: all three
//! lifetime = "15m"                    # default 15m, at most 12h
//! ```
//!
//! **Sources.** A source is a history kind (`llm-chat-history`,
//! `session-history`, `messages`, `email`, `forums`), optionally partitioned by account
//! (`<kind>:<partition>`), a directory (`directory:<name>`), or an
//! authenticated endpoint (`endpoint:<name>`, SDS10; see [`endpoints`]), or an
//! Agent Browser Profile a session may drive through the daemon's browser
//! host (`browser-profile:<name>`, `specs/Browser-Automation/Browser-Command.md`
//! § "From inside a sandbox"). An unknown kind or key is an error, so a
//! policy is never silently ignored.
//!
//! **Only the user's and the organization's layers may widen.** Every key here is a
//! security-critical key of [`crate::policy_floor`] (`data-sources.*.<field>`,
//! `step-up.*`), and the layers are folded in precedence order by
//! [`crate::policy_floor::narrow_layer`]. A layer for which
//! [`crate::policy_floor::data_source_layer_may_widen`] is false (the
//! repository and workspace layers, and every untrusted layer) may only make
//! each value stricter: refuse agents a source, narrow its providers or
//! accounts, raise `human-access`, turn masking on, lower a budget, drop a
//! step-up method, shorten the lifetime. A relaxation it attempts is ignored
//! and reported ([`DataAccessPolicy::ignored_relaxations`]). A directory's
//! `path` is set only by a layer that may widen: a repository that could move a
//! granted directory would choose what the session sees. An endpoint's
//! definition (`protocol`, `upstream`, `credential`, …) follows the same rule.
//! A partition inherits its source's effective policy and may only narrow it,
//! from any layer.

pub mod endpoints;
pub mod history_accounts;

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use ah_domain_types::DataSourceGovernance;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use endpoints::{
    CredentialReference, DEFAULT_ENDPOINT_ROWS_PER_HOUR, EndpointBudget, EndpointProtocol,
    EndpointSource, EndpointUpstream, OperationPattern, UpstreamTlsMode, endpoint_url_env,
};

use crate::duration::parse_config_duration;
use crate::policy_floor::{
    ConfigScopeTier, ScopeRef, SecurityCriticalKey, SecurityValue, data_source_layer_may_widen,
    intersect_policy_token_lists, narrow_layer,
};

/// The data source of web LLM conversations and `ah ask` consultations.
pub const LLM_CHAT_HISTORY_SOURCE: &str = "llm-chat-history";
/// The data source of coding-session transcripts and recordings.
pub const SESSION_HISTORY_SOURCE: &str = "session-history";
/// Team chat and personal messaging, written by the history adapters (SDS9).
pub const MESSAGES_SOURCE: &str = "messages";
/// Mailboxes, written by the e-mail history adapters (SDS9).
pub const EMAIL_SOURCE: &str = "email";
/// Forum, issue-tracker and code-review threads, written by the history
/// adapters (SDS9).
pub const FORUMS_SOURCE: &str = "forums";
/// Screen activity archives (SDS16), partitioned by trust mode
/// (`screen-activity:personal`, `screen-activity:agent-session`,
/// `screen-activity:org-monitored`). The archive is a sensitive data source
/// read through the daemon (SAA-AREQ6), so it is governed exactly like a
/// history kind.
pub const SCREEN_ACTIVITY_SOURCE: &str = "screen-activity";
/// The trust modes a `screen-activity` source may be partitioned by. A
/// partition that is not one of these is rejected, so a typo cannot silently
/// resolve to a governed-but-nonexistent archive.
pub const SCREEN_ACTIVITY_TRUST_MODES: &[&str] = &["personal", "agent-session", "org-monitored"];
/// The kind prefix of a directory source (`directory:<name>`).
pub const DIRECTORY_KIND: &str = "directory";
/// The kind prefix of an authenticated endpoint (`endpoint:<name>`, SDS10).
pub const ENDPOINT_KIND: &str = "endpoint";
/// The kind prefix of an Agent Browser Profile (`browser-profile:<name>`): a
/// session granted it may drive that profile through the daemon's browser
/// host (`specs/Browser-Automation/Browser-Command.md` § "From inside a
/// sandbox"). The profile's cookies stay in the daemon's host; the session
/// gets only what its scripts read from the pages.
pub const BROWSER_PROFILE_KIND: &str = "browser-profile";
/// The names an Agent Browser Profile may have, as `agent-browser-profiles`
/// accepts them (`PROFILE_NAME_PATTERN` there): a lowercase slug of letters,
/// digits, `-`, `_`, `@` and `.`, at most 63 characters, without `..`.
pub fn valid_browser_profile_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    name.len() <= 63
        && !name.contains("..")
        && (first.is_ascii_lowercase() || first.is_ascii_digit())
        && chars.all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '@' | '.')
        })
}
/// The sources the daemon serves through its history endpoints: Agent
/// Harbor's own two (SDS8), the adapters' three (SDS9), and the screen
/// activity archive (SDS16).
pub const KNOWN_SOURCES: &[&str] = &[
    LLM_CHAT_HISTORY_SOURCE,
    SESSION_HISTORY_SOURCE,
    MESSAGES_SOURCE,
    EMAIL_SOURCE,
    FORUMS_SOURCE,
    SCREEN_ACTIVITY_SOURCE,
];
/// The history-style kinds, each of which may be partitioned: the five history
/// kinds by account, and `screen-activity` by trust mode (SDS16).
pub const HISTORY_KINDS: &[&str] = &[
    LLM_CHAT_HISTORY_SOURCE,
    SESSION_HISTORY_SOURCE,
    MESSAGES_SOURCE,
    EMAIL_SOURCE,
    FORUMS_SOURCE,
    SCREEN_ACTIVITY_SOURCE,
];
/// The longest accepted source name, so a hostile configuration cannot make
/// every audit record and token carry an unbounded string.
pub const MAX_SOURCE_NAME_LEN: usize = 256;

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

/// A parsed source name (`llm-chat-history`, `email:alice@corp.example`,
/// `directory:finance`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DataSourceName {
    /// A history kind, optionally one account's partition of it.
    History {
        /// One of [`HISTORY_KINDS`].
        kind: &'static str,
        /// The partition (`gemini:alice@corp.example`), when the name has one.
        partition: Option<String>,
    },
    /// A directory source.
    Directory {
        /// The directory's name (`finance`).
        name: String,
    },
    /// An authenticated endpoint (SDS10).
    Endpoint {
        /// The endpoint's name (`analytics-db`).
        name: String,
    },
    /// An Agent Browser Profile the session may drive through the daemon.
    BrowserProfile {
        /// The profile's name (`acme-procurement`).
        name: String,
    },
}

impl DataSourceName {
    /// Parse a source name.
    ///
    /// # Errors
    ///
    /// An empty, overlong or non-printable name; an unknown kind; a directory
    /// or endpoint name outside `[a-z0-9][a-z0-9._-]*` (at most 64
    /// characters), or a partitioned directory or endpoint; an empty
    /// partition.
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.is_empty() || raw.len() > MAX_SOURCE_NAME_LEN {
            return Err(format!(
                "data source names are 1 to {MAX_SOURCE_NAME_LEN} characters long"
            ));
        }
        if raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(format!(
                "data source {raw:?} contains whitespace or a control character"
            ));
        }
        let (kind, rest) = match raw.split_once(':') {
            Some((kind, rest)) => (kind, Some(rest)),
            None => (raw, None),
        };
        if kind == DIRECTORY_KIND {
            let name = rest.unwrap_or_default();
            let valid = !name.is_empty()
                && name.len() <= 64
                && name
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
                && name.chars().all(|c| {
                    c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-')
                });
            if !valid {
                return Err(format!(
                    "directory source {raw:?} must be `directory:<name>` with a name of lowercase \
                     letters, digits, `.`, `_` and `-` (and no partition)"
                ));
            }
            return Ok(Self::Directory {
                name: name.to_string(),
            });
        }
        if kind == ENDPOINT_KIND {
            let name = rest.unwrap_or_default();
            if !endpoints::valid_endpoint_name(name) {
                return Err(format!(
                    "endpoint source {raw:?} must be `endpoint:<name>` with a name of lowercase \
                     letters, digits, `.`, `_` and `-` (and no partition)"
                ));
            }
            return Ok(Self::Endpoint {
                name: name.to_string(),
            });
        }
        if kind == BROWSER_PROFILE_KIND {
            let name = rest.unwrap_or_default();
            if !valid_browser_profile_name(name) {
                return Err(format!(
                    "browser profile source {raw:?} must be `browser-profile:<name>` with an \
                     Agent Browser Profile name (lowercase letters, digits, `-`, `_`, `@` and \
                     `.`, at most 63 characters, no `..`)"
                ));
            }
            return Ok(Self::BrowserProfile {
                name: name.to_string(),
            });
        }
        let Some(kind) = HISTORY_KINDS.iter().copied().find(|known| *known == kind) else {
            return Err(format!(
                "unknown data source `{raw}`; the source kinds are {}, {DIRECTORY_KIND}:<name>, \
                 {ENDPOINT_KIND}:<name>, {BROWSER_PROFILE_KIND}:<name>",
                HISTORY_KINDS.join(", ")
            ));
        };
        match rest {
            None => Ok(Self::History {
                kind,
                partition: None,
            }),
            Some("") => Err(format!("data source {raw:?} has an empty partition")),
            // A `screen-activity` partition is a trust mode (SDS16), a closed
            // set — reject a typo rather than govern a nonexistent archive.
            Some(partition)
                if kind == SCREEN_ACTIVITY_SOURCE
                    && !SCREEN_ACTIVITY_TRUST_MODES.contains(&partition) =>
            {
                Err(format!(
                    "screen-activity source {raw:?} must be partitioned by a trust mode ({})",
                    SCREEN_ACTIVITY_TRUST_MODES.join(", ")
                ))
            }
            Some(partition) => Ok(Self::History {
                kind,
                partition: Some(partition.to_string()),
            }),
        }
    }

    /// The canonical spelling.
    pub fn as_string(&self) -> String {
        match self {
            Self::History {
                kind,
                partition: None,
            } => (*kind).to_string(),
            Self::History {
                kind,
                partition: Some(partition),
            } => format!("{kind}:{partition}"),
            Self::Directory { name } => format!("{DIRECTORY_KIND}:{name}"),
            Self::Endpoint { name } => format!("{ENDPOINT_KIND}:{name}"),
            Self::BrowserProfile { name } => format!("{BROWSER_PROFILE_KIND}:{name}"),
        }
    }

    /// The source a partition belongs to (`llm-chat-history` for
    /// `llm-chat-history:gemini:a@example.test`); `None` for a source that is
    /// not a partition.
    pub fn base(&self) -> Option<String> {
        match self {
            Self::History {
                kind,
                partition: Some(_),
            } => Some((*kind).to_string()),
            Self::History {
                partition: None, ..
            }
            | Self::Directory { .. }
            | Self::Endpoint { .. }
            | Self::BrowserProfile { .. } => None,
        }
    }

    /// Whether this is a directory source.
    pub fn is_directory(&self) -> bool {
        matches!(self, Self::Directory { .. })
    }

    /// Whether this is an endpoint source.
    pub fn is_endpoint(&self) -> bool {
        matches!(self, Self::Endpoint { .. })
    }

    /// Whether this is a browser profile source.
    pub fn is_browser_profile(&self) -> bool {
        matches!(self, Self::BrowserProfile { .. })
    }
}

/// `agent-access`: whether a session may be granted a source.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum AgentAccess {
    /// No session can be granted the source (the default).
    #[default]
    Never,
    /// Only sessions whose launch grants it (`data-sources` in the execution
    /// profile) may read it.
    Granted,
}

impl AgentAccess {
    /// The configuration spelling (also the policy-floor ladder rung).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Never => "never",
            Self::Granted => "granted",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        [Self::Never, Self::Granted].into_iter().find(|access| access.as_str() == raw)
    }
}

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

    fn parse(raw: &str) -> Option<Self> {
        [Self::Open, Self::StepUp, Self::Locked]
            .into_iter()
            .find(|access| access.as_str() == raw)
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
    /// Result rows an agent session reads from a `postgres` endpoint per
    /// hour. Endpoints only.
    pub rows_per_hour: Option<u64>,
}

/// `[data-sources.<source>]`: the keys of one source.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct DataSourceAccessConfig {
    /// `never` (default) or `granted`: whether a session may be granted the
    /// source.
    pub agent_access: Option<AgentAccess>,
    /// The LLM providers the source's content may reach (`anthropic`,
    /// `custom:<id>`, …). Absent: unrestricted.
    pub allowed_providers: Option<Vec<String>>,
    /// The LLM accounts the source's content may reach (`personal`,
    /// `claude:personal`, `custom:<id>`). Absent: unrestricted.
    pub allowed_accounts: Option<Vec<String>>,
    /// `open` (default), `step-up` or `locked`. Not for directories.
    pub human_access: Option<HumanAccess>,
    /// Mask secrets in content responses (default `true`). Not for
    /// directories.
    pub masking: Option<bool>,
    /// The per-principal read budget. Not for directories.
    pub read_budget: Option<ReadBudgetConfig>,
    /// A directory source's path (`~` is the home directory). Directories
    /// only, and never from a repository or workspace layer.
    pub path: Option<String>,
    /// Whether a granted directory may be exposed read-write (default
    /// `false`). Directories only.
    pub writable: Option<bool>,
    /// An endpoint's protocol (`postgres`, `http`, `grpc`, `tls`). Endpoints
    /// only, and only from the user's own layers.
    pub protocol: Option<EndpointProtocol>,
    /// Where an endpoint's broker connects: `postgres://<user>@<host>[:<port>][/<db>]`,
    /// an `http(s)://` base URL, or `<host>:<port>` for `tls`; never a
    /// credential. Endpoints only, and only from the user's own layers.
    pub upstream: Option<String>,
    /// The credential the broker presents upstream, as a reference
    /// (`vault:<name>`), never a value. Endpoints only, and only from the
    /// user's own layers.
    pub credential: Option<String>,
    /// `verify` (default for a non-loopback upstream) or `disable` (default
    /// for a loopback one): TLS on the broker's upstream connection.
    /// `postgres` and `http`/`grpc` endpoints only, from the user's own
    /// layers.
    pub upstream_tls: Option<UpstreamTlsMode>,
    /// An extra trust anchor (an absolute path to a PEM file) for the
    /// upstream's certificate. Endpoints only, from the user's own layers.
    pub upstream_ca: Option<String>,
    /// For `http` and `grpc` endpoints: the header that carries the
    /// credential (default `authorization`, sent as `Bearer <secret>`).
    pub auth_header: Option<String>,
    /// Refuse every operation that may write (default `true`). Inspectable
    /// endpoints only (not `tls`).
    pub read_only: Option<bool>,
    /// Glob allowlist of the operations admitted without approval (default:
    /// none). Inspectable endpoints only.
    pub allowed_operations: Option<Vec<String>>,
    /// Let the agent request an operation outside the allowlist, which a
    /// human approves through the Approval Bus (default `false`).
    /// Inspectable endpoints only.
    pub allow_dynamic: Option<bool>,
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

/// The effective agent-facing policy of one source (SDS7): whether sessions
/// may be granted it, and the LLM governance its content carries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceAgentPolicy {
    pub agent_access: AgentAccess,
    /// The providers the content may reach; `None` is unrestricted.
    pub allowed_providers: Option<Vec<String>>,
    /// The account tokens the content may reach; `None` is unrestricted.
    pub allowed_accounts: Option<Vec<String>>,
}

impl SourceAgentPolicy {
    /// A source offered to granted sessions without LLM restrictions (tests
    /// and embedders).
    pub fn granted() -> Self {
        Self {
            agent_access: AgentAccess::Granted,
            ..Self::default()
        }
    }

    /// The governance snapshot a session records when `source` joins its
    /// governing set.
    pub fn governance(&self, source: &str) -> DataSourceGovernance {
        DataSourceGovernance {
            source: source.to_string(),
            allowed_providers: self.allowed_providers.clone(),
            allowed_accounts: self.allowed_accounts.clone(),
        }
    }

    /// The stricter policy on every key: `never` wins, the lists intersect.
    pub fn strictest(&self, other: &Self) -> Self {
        let intersect =
            |a: &Option<Vec<String>>, b: &Option<Vec<String>>, qualified: bool| match (a, b) {
                (None, None) => None,
                (Some(list), None) | (None, Some(list)) => Some(list.clone()),
                (Some(a), Some(b)) => Some(intersect_policy_token_lists(
                    [a.as_slice(), b.as_slice()],
                    qualified,
                )),
            };
        Self {
            agent_access: if self.agent_access == AgentAccess::Never
                || other.agent_access == AgentAccess::Never
            {
                AgentAccess::Never
            } else {
                AgentAccess::Granted
            },
            allowed_providers: intersect(&self.allowed_providers, &other.allowed_providers, false),
            allowed_accounts: intersect(&self.allowed_accounts, &other.allowed_accounts, true),
        }
    }
}

/// A directory source with a path from a layer that may set it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectorySource {
    /// `directory:<name>`.
    pub source: String,
    /// The directory, absolute, `~` expanded.
    pub path: PathBuf,
    /// Whether a grant may expose it read-write.
    pub writable: bool,
    /// Its agent-facing policy.
    pub agent: SourceAgentPolicy,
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

/// The current value of every security-critical key of one source, as the
/// policy floor sees them while the layers are folded.
#[derive(Debug, Clone)]
struct SourceValues {
    agent_access: SecurityValue,
    allowed_providers: Option<SecurityValue>,
    allowed_accounts: Option<SecurityValue>,
    human_access: SecurityValue,
    masking: SecurityValue,
    sessions_per_hour: SecurityValue,
    snippets_per_hour: SecurityValue,
    bytes_per_hour: SecurityValue,
    writable: SecurityValue,
    path: Option<PathBuf>,
    /// Endpoint policy keys (SDS10).
    read_only: SecurityValue,
    allow_dynamic: SecurityValue,
    allowed_operations: Option<SecurityValue>,
    rows_per_hour: SecurityValue,
    /// Endpoint definition keys, from layers that may widen only.
    definition: EndpointDefinition,
    /// The inspection keys some layer set (`read-only`, …), so a `tls`
    /// endpoint that sets one is rejected whichever layer set it.
    inspection_keys_set: Vec<&'static str>,
}

/// An endpoint's definition keys as the layers that may set them left them.
#[derive(Debug, Clone, Default)]
struct EndpointDefinition {
    protocol: Option<EndpointProtocol>,
    upstream: Option<String>,
    credential: Option<String>,
    upstream_tls: Option<UpstreamTlsMode>,
    upstream_ca: Option<PathBuf>,
    auth_header: Option<String>,
}

impl Default for SourceValues {
    fn default() -> Self {
        let budget = ReadBudget::default();
        Self {
            read_only: SecurityValue::Bool(true),
            allow_dynamic: SecurityValue::Bool(false),
            // An allowlist arms an endpoint: absent means nothing is
            // admitted without approval, so a narrow-only layer starts from
            // the empty list and cannot add to it.
            allowed_operations: Some(SecurityValue::List(Vec::new())),
            rows_per_hour: SecurityValue::Count(DEFAULT_ENDPOINT_ROWS_PER_HOUR),
            definition: EndpointDefinition::default(),
            inspection_keys_set: Vec::new(),
            agent_access: SecurityValue::text(AgentAccess::Never.as_str()),
            allowed_providers: None,
            allowed_accounts: None,
            human_access: SecurityValue::text(HumanAccess::Open.as_str()),
            masking: SecurityValue::Bool(true),
            sessions_per_hour: SecurityValue::Count(budget.sessions_per_hour),
            snippets_per_hour: SecurityValue::Count(budget.snippets_per_hour),
            bytes_per_hour: SecurityValue::Count(budget.bytes_per_hour),
            writable: SecurityValue::Bool(false),
            path: None,
        }
    }
}

fn as_list(value: &Option<SecurityValue>) -> Option<Vec<String>> {
    match value {
        Some(SecurityValue::List(items)) => Some(items.clone()),
        Some(SecurityValue::Text(text)) => Some(vec![text.clone()]),
        // Mis-shaped values never reach here from a parsed layer; reading
        // them as "nothing allowed" is the fail-closed answer.
        Some(SecurityValue::Bool(_) | SecurityValue::Count(_)) => Some(Vec::new()),
        None => None,
    }
}

fn as_count(value: &SecurityValue, fallback: u64) -> u64 {
    match value {
        SecurityValue::Count(count) => *count,
        _ => fallback,
    }
}

fn as_bool(value: &SecurityValue, fallback: bool) -> bool {
    match value {
        SecurityValue::Bool(flag) => *flag,
        _ => fallback,
    }
}

fn as_text(value: &SecurityValue) -> &str {
    match value {
        SecurityValue::Text(text) => text,
        _ => "",
    }
}

impl SourceValues {
    fn human(&self) -> SourceAccessPolicy {
        let defaults = SourceAccessPolicy::default();
        SourceAccessPolicy {
            // An off-ladder value cannot come from a parsed layer; reading it
            // as the strictest rung is the fail-closed answer.
            human_access: HumanAccess::parse(as_text(&self.human_access))
                .unwrap_or(HumanAccess::Locked),
            masking: as_bool(&self.masking, defaults.masking),
            read_budget: ReadBudget {
                sessions_per_hour: as_count(&self.sessions_per_hour, 0),
                snippets_per_hour: as_count(&self.snippets_per_hour, 0),
                bytes_per_hour: as_count(&self.bytes_per_hour, 0),
            },
        }
    }

    fn agent(&self) -> SourceAgentPolicy {
        SourceAgentPolicy {
            agent_access: AgentAccess::parse(as_text(&self.agent_access))
                .unwrap_or(AgentAccess::Never),
            allowed_providers: as_list(&self.allowed_providers),
            allowed_accounts: as_list(&self.allowed_accounts),
        }
    }

    /// The endpoint these values define (SDS10): `Ok(None)`, reported, when
    /// no layer that may define it gave it a protocol, an upstream and a
    /// credential (it is then neither offered nor brokered).
    ///
    /// # Errors
    ///
    /// An invalid definition: an unparsable upstream or credential
    /// reference, inspection keys on a `tls` endpoint, a key that does not
    /// apply to the protocol, or a plaintext upstream that would carry the
    /// credential off the host.
    fn endpoint(
        &self,
        source: &str,
        ignored: &mut Vec<String>,
    ) -> Result<Option<EndpointSource>, String> {
        let definition = &self.definition;
        let (Some(protocol), Some(upstream), Some(credential)) = (
            definition.protocol,
            definition.upstream.as_deref(),
            definition.credential.as_deref(),
        ) else {
            ignored.push(format!(
                "data-sources.{source}: no layer that may define an endpoint gave it a protocol, \
                 an upstream and a credential, so it is not offered to any session"
            ));
            return Ok(None);
        };
        let name = source.strip_prefix("endpoint:").unwrap_or(source).to_string();
        if !protocol.is_supported() {
            return Err(format!(
                "data-sources.{source}.protocol: the {} broker is not supported yet",
                protocol.as_str()
            ));
        }
        if !protocol.is_inspectable() && !self.inspection_keys_set.is_empty() {
            return Err(format!(
                "data-sources.{source}: a tls endpoint forwards an opaque stream and cannot \
                 enforce {}; remove them",
                self.inspection_keys_set.join(", ")
            ));
        }
        if self.inspection_keys_set.contains(&"read-budget.rows-per-hour")
            && protocol != EndpointProtocol::Postgres
        {
            return Err(format!(
                "data-sources.{source}.read-budget.rows-per-hour applies only to postgres endpoints"
            ));
        }
        if definition.auth_header.is_some()
            && !matches!(protocol, EndpointProtocol::Http | EndpointProtocol::Grpc)
        {
            return Err(format!(
                "data-sources.{source}.auth-header applies only to http and grpc endpoints"
            ));
        }
        let upstream = endpoints::parse_upstream(protocol, upstream)
            .map_err(|e| format!("data-sources.{source}.upstream: {e}"))?;
        let credential = CredentialReference::parse(credential)
            .map_err(|e| format!("data-sources.{source}.credential: {e}"))?;
        let upstream_tls = match (protocol, &upstream) {
            (EndpointProtocol::Tls, _) => {
                if definition.upstream_tls == Some(UpstreamTlsMode::Disable) {
                    return Err(format!(
                        "data-sources.{source}.upstream-tls: a tls endpoint always uses TLS"
                    ));
                }
                UpstreamTlsMode::Verify
            }
            (_, EndpointUpstream::Http { scheme, .. }) => {
                let implied = if scheme == "https" {
                    UpstreamTlsMode::Verify
                } else {
                    UpstreamTlsMode::Disable
                };
                if definition.upstream_tls.is_some_and(|mode| mode != implied) {
                    return Err(format!(
                        "data-sources.{source}.upstream-tls contradicts the upstream's scheme"
                    ));
                }
                if implied == UpstreamTlsMode::Disable
                    && !upstream.is_loopback()
                    && definition.upstream_tls != Some(UpstreamTlsMode::Disable)
                {
                    return Err(format!(
                        "data-sources.{source}.upstream: a plaintext http upstream off this host \
                         would carry the credential in the clear; use https, or set \
                         upstream-tls = \"disable\" to accept that"
                    ));
                }
                implied
            }
            _ => definition.upstream_tls.unwrap_or(if upstream.is_loopback() {
                UpstreamTlsMode::Disable
            } else {
                UpstreamTlsMode::Verify
            }),
        };
        let mut allowed_operations = Vec::new();
        for raw in as_list(&self.allowed_operations).unwrap_or_default() {
            allowed_operations.push(
                OperationPattern::parse(&raw)
                    .map_err(|e| format!("data-sources.{source}.allowed-operations: {e}"))?,
            );
        }
        Ok(Some(EndpointSource {
            source: source.to_string(),
            name,
            protocol,
            upstream,
            credential,
            upstream_tls,
            upstream_ca: definition.upstream_ca.clone(),
            auth_header: definition
                .auth_header
                .clone()
                .unwrap_or_else(|| "authorization".to_string()),
            // A tls endpoint inspects nothing; recording it as read-only
            // would claim a control that does not exist.
            read_only: protocol.is_inspectable() && as_bool(&self.read_only, true),
            allowed_operations,
            allow_dynamic: protocol.is_inspectable() && as_bool(&self.allow_dynamic, false),
            budget: EndpointBudget {
                rows_per_hour: as_count(&self.rows_per_hour, 0),
                bytes_per_hour: as_count(&self.bytes_per_hour, 0),
            },
            agent: self.agent(),
        }))
    }
}

/// The resolved data-source policy: per-source human and agent settings, the
/// directory sources, and the step-up policy. Built by [`Self::from_layers`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DataAccessPolicy {
    sources: BTreeMap<String, SourceAccessPolicy>,
    agents: BTreeMap<String, SourceAgentPolicy>,
    directories: BTreeMap<String, DirectorySource>,
    endpoints: BTreeMap<String, EndpointSource>,
    /// SDS9: the accounts the daemon's history adapters read.
    history_accounts: history_accounts::HistoryAccounts,
    step_up: StepUpPolicy,
    /// Relaxations a narrow-only layer attempted and that were ignored, as
    /// `"<scope tag>: <key> …"`, for the daemon to log.
    ignored: Vec<String>,
}

impl DataAccessPolicy {
    /// The human-access policy of `source` exactly as configured; the
    /// defaults for a source no layer configured.
    pub fn source(&self, source: &str) -> SourceAccessPolicy {
        self.sources.get(source).copied().unwrap_or_default()
    }

    /// The configured sources that are partitions of `base`.
    fn partitions_of<'a, T>(
        map: &'a BTreeMap<String, T>,
        base: &'a str,
    ) -> impl Iterator<Item = (&'a String, &'a T)> + 'a {
        map.iter().filter(move |(name, _)| {
            name.strip_prefix(base).is_some_and(|rest| rest.starts_with(':'))
        })
    }

    /// The strictest combination of the human-access policies of `sources`
    /// **and of each one's partitions**, for an endpoint that serves them all
    /// at once (the daemon cannot yet tell which partition an item belongs
    /// to, so a read of a source is a read of all of them). The defaults
    /// when `sources` is empty.
    pub fn combined(&self, sources: &[&str]) -> SourceAccessPolicy {
        sources
            .iter()
            .flat_map(|source| {
                std::iter::once(self.source(source))
                    .chain(Self::partitions_of(&self.sources, source).map(|(_, policy)| *policy))
            })
            .reduce(SourceAccessPolicy::strictest)
            .unwrap_or_default()
    }

    /// The agent-facing policy of `source` exactly as configured; `never`
    /// for a source no layer configured.
    pub fn agent_policy(&self, source: &str) -> SourceAgentPolicy {
        if let Some(directory) = self.directories.get(source) {
            return directory.agent.clone();
        }
        if source.starts_with("directory:") {
            // A directory without a usable path is not offered to anyone.
            return SourceAgentPolicy::default();
        }
        if let Some(endpoint) = self.endpoints.get(source) {
            return endpoint.agent.clone();
        }
        if source.starts_with("endpoint:") {
            // An endpoint without a complete definition is not offered.
            return SourceAgentPolicy::default();
        }
        self.agents.get(source).cloned().unwrap_or_default()
    }

    /// The agent-facing policy a read of `source` is judged by: the source's
    /// own and every partition's, combined strictly (see [`Self::combined`]).
    pub fn read_policy(&self, source: &str) -> SourceAgentPolicy {
        Self::partitions_of(&self.agents, source)
            .fold(self.agent_policy(source), |policy, (_, partition)| {
                policy.strictest(partition)
            })
    }

    /// Whether a session may be granted `source` at all.
    pub fn offers_to_agents(&self, source: &str) -> bool {
        self.agent_policy(source).agent_access == AgentAccess::Granted
    }

    /// The directory sources with a usable path, by name.
    pub fn directories(&self) -> impl Iterator<Item = &DirectorySource> {
        self.directories.values()
    }

    /// One directory source.
    pub fn directory(&self, source: &str) -> Option<&DirectorySource> {
        self.directories.get(source)
    }

    /// The endpoint sources with a complete definition, by name.
    pub fn endpoints(&self) -> impl Iterator<Item = &EndpointSource> {
        self.endpoints.values()
    }

    /// SDS9: the accounts the daemon's history adapters read
    /// (`[history-accounts.<name>]`).
    pub fn history_accounts(&self) -> &history_accounts::HistoryAccounts {
        &self.history_accounts
    }

    /// Replace the history accounts (tests and embedders).
    pub fn with_history_accounts(mut self, accounts: history_accounts::HistoryAccounts) -> Self {
        self.history_accounts = accounts;
        self
    }

    /// One endpoint source.
    pub fn endpoint(&self, source: &str) -> Option<&EndpointSource> {
        self.endpoints.get(source)
    }

    /// Add or replace an endpoint source (tests and embedders).
    pub fn with_endpoint(mut self, endpoint: EndpointSource) -> Self {
        self.endpoints.insert(endpoint.source.clone(), endpoint);
        self
    }

    /// The step-up policy.
    pub fn step_up(&self) -> &StepUpPolicy {
        &self.step_up
    }

    /// Relaxations a narrow-only layer attempted, which were ignored.
    pub fn ignored_relaxations(&self) -> &[String] {
        &self.ignored
    }

    /// Replace one source's human-access policy (tests and embedders that do
    /// not load configuration files).
    pub fn with_source(mut self, source: &str, policy: SourceAccessPolicy) -> Self {
        self.sources.insert(source.to_string(), policy);
        self
    }

    /// Replace one source's agent-facing policy (tests and embedders).
    pub fn with_agent_policy(mut self, source: &str, policy: SourceAgentPolicy) -> Self {
        self.agents.insert(source.to_string(), policy);
        self
    }

    /// Add or replace a directory source (tests and embedders).
    pub fn with_directory(mut self, directory: DirectorySource) -> Self {
        self.directories.insert(directory.source.clone(), directory);
        self
    }

    /// Replace the step-up policy (tests and embedders).
    pub fn with_step_up(mut self, step_up: StepUpPolicy) -> Self {
        self.step_up = step_up;
        self
    }

    /// The policy a daemon uses when its configuration cannot be read or
    /// resolved: every history source at `human-access = "step-up"` and every
    /// source refused to agents (`agent-access = "never"` is the default). A
    /// broken configuration must not leave a user who asked for step-up with
    /// open access, nor offer agents a source the user restricted.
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
    /// each with its scope tag and trust tier. A layer that may not widen
    /// ([`data_source_layer_may_widen`]: an untrusted layer, or a repository or
    /// workspace layer) may only narrow (see the module documentation).
    ///
    /// # Errors
    ///
    /// When a `[data-sources]` or `[step-up]` section is malformed: an unknown
    /// source or key, a key that does not apply to the source's kind, an
    /// invalid value, a byte count or lifetime that does not parse, a lifetime
    /// outside `1m..=12h`, or a directory path that is not absolute. The error
    /// names the layer.
    pub fn from_layers<'a>(
        layers: impl IntoIterator<Item = (&'a str, ConfigScopeTier, &'a Value)>,
    ) -> Result<Self, String> {
        // Parse every layer first, so a malformed later layer fails the whole
        // resolution rather than leaving a half-applied policy.
        let layers: Vec<(&str, ConfigScopeTier, &Value)> = layers.into_iter().collect();
        let mut parsed: Vec<ParsedLayer> = Vec::new();
        for (tag, tier, document) in layers.iter().copied() {
            parsed.push(ParsedLayer::parse(tag, tier, document)?);
        }
        // SDS9: the history adapters' accounts, defined only by layers that
        // may widen (`history_accounts`).
        let history_accounts = history_accounts::HistoryAccounts::from_layers(layers)?;

        let mut ignored = Vec::new();
        let mut values: BTreeMap<String, SourceValues> = BTreeMap::new();
        // Sources first, then partitions on top of their source's result: a
        // partition inherits the effective policy, whatever layer set it.
        for layer in &parsed {
            for (name, config) in layer.sources.iter().filter(|(name, _)| name.base().is_none()) {
                let entry = values.entry(name.as_string()).or_default();
                fold_source(layer, name, config, layer.may_widen, entry, &mut ignored);
            }
        }
        let bases = values.clone();
        for layer in &parsed {
            for (name, config) in layer.sources.iter() {
                let Some(base) = name.base() else { continue };
                let entry = values
                    .entry(name.as_string())
                    .or_insert_with(|| bases.get(&base).cloned().unwrap_or_default());
                fold_source(layer, name, config, false, entry, &mut ignored);
            }
        }

        let mut policy = Self {
            ignored,
            ..Self::default()
        };
        for (name, source_values) in values {
            if name.starts_with("directory:") {
                match &source_values.path {
                    Some(path) => {
                        policy.directories.insert(
                            name.clone(),
                            DirectorySource {
                                source: name,
                                path: path.clone(),
                                writable: as_bool(&source_values.writable, false),
                                agent: source_values.agent(),
                            },
                        );
                    }
                    None => policy.ignored.push(format!(
                        "data-sources.{name}: no layer that may set a directory's path set one, \
                         so the directory is not offered to any session"
                    )),
                }
                continue;
            }
            if name.starts_with("endpoint:") {
                if let Some(endpoint) = source_values.endpoint(&name, &mut policy.ignored)? {
                    policy.endpoints.insert(name, endpoint);
                }
                continue;
            }
            policy.sources.insert(name.clone(), source_values.human());
            policy.agents.insert(name, source_values.agent());
        }
        // Each endpoint's URL travels in its own environment variable; two
        // names that map to one variable would let one shadow the other.
        let mut variables: BTreeMap<String, &str> = BTreeMap::new();
        for endpoint in policy.endpoints.values() {
            if let Some(other) = variables.insert(endpoint.url_env(), &endpoint.source) {
                return Err(format!(
                    "[data-sources]: {other} and {} would both be passed as {}; rename one",
                    endpoint.source,
                    endpoint.url_env()
                ));
            }
        }

        let mut step_up = StepUpValues::default();
        for layer in &parsed {
            if let Some(config) = &layer.step_up {
                step_up.fold(layer, config, &mut policy.ignored)?;
            }
        }
        policy.step_up = step_up.resolve();
        policy.ignored.extend(history_accounts.ignored().iter().cloned());
        policy.history_accounts = history_accounts;
        Ok(policy)
    }
}

/// One configuration layer's `[data-sources]` and `[step-up]`, parsed.
struct ParsedLayer {
    tag: String,
    may_widen: bool,
    sources: Vec<(DataSourceName, DataSourceAccessConfig)>,
    step_up: Option<StepUpConfig>,
}

impl ParsedLayer {
    fn parse(tag: &str, tier: ConfigScopeTier, document: &Value) -> Result<Self, String> {
        let may_widen = data_source_layer_may_widen(&ScopeRef::new(tag, tier));
        let mut sources = Vec::new();
        if let Some(section) = document.get("data-sources").filter(|v| !v.is_null()) {
            let raw: BTreeMap<String, DataSourceAccessConfig> =
                serde_json::from_value(section.clone())
                    .map_err(|e| format!("{tag}: invalid [data-sources] section: {e}"))?;
            for (raw_name, config) in raw {
                let name = DataSourceName::parse(&raw_name)
                    .map_err(|e| format!("{tag}: [data-sources]: {e}"))?;
                validate_keys_for_kind(tag, &name, &config)?;
                sources.push((name, config));
            }
        }
        let step_up = match document.get("step-up").filter(|v| !v.is_null()) {
            Some(section) => Some(
                serde_json::from_value::<StepUpConfig>(section.clone())
                    .map_err(|e| format!("{tag}: invalid [step-up] section: {e}"))?,
            ),
            None => None,
        };
        let layer = Self {
            tag: tag.to_string(),
            may_widen,
            sources,
            step_up,
        };
        layer.validate_values()?;
        Ok(layer)
    }
}

/// Reject keys that do not apply to a source's kind, so a policy that would be
/// silently ignored is a configuration error instead.
fn validate_keys_for_kind(
    tag: &str,
    name: &DataSourceName,
    config: &DataSourceAccessConfig,
) -> Result<(), String> {
    let source = name.as_string();
    let rows = config.read_budget.as_ref().and_then(|b| b.rows_per_hour);
    let endpoint_keys = [
        (config.protocol.is_some(), "protocol"),
        (config.upstream.is_some(), "upstream"),
        (config.credential.is_some(), "credential"),
        (config.upstream_tls.is_some(), "upstream-tls"),
        (config.upstream_ca.is_some(), "upstream-ca"),
        (config.auth_header.is_some(), "auth-header"),
        (config.read_only.is_some(), "read-only"),
        (config.allowed_operations.is_some(), "allowed-operations"),
        (config.allow_dynamic.is_some(), "allow-dynamic"),
        (rows.is_some(), "read-budget.rows-per-hour"),
    ];
    if name.is_endpoint() {
        let sessions = config.read_budget.as_ref().and_then(|b| b.sessions_per_hour);
        let snippets = config.read_budget.as_ref().and_then(|b| b.snippets_per_hour);
        for (set, key) in [
            (config.human_access.is_some(), "human-access"),
            (config.masking.is_some(), "masking"),
            (config.path.is_some(), "path"),
            (config.writable.is_some(), "writable"),
            (sessions.is_some(), "read-budget.sessions-per-hour"),
            (snippets.is_some(), "read-budget.snippets-per-hour"),
        ] {
            if set {
                return Err(format!(
                    "{tag}: data-sources.{source}.{key} does not apply to an endpoint source: \
                     agents reach it through its broker, not through the daemon's history \
                     endpoints"
                ));
            }
        }
        if let Some(protocol) = config.protocol.filter(|p| !p.is_supported()) {
            return Err(format!(
                "{tag}: data-sources.{source}.protocol: the {} broker is not supported yet",
                protocol.as_str()
            ));
        }
        if let Some(credential) = &config.credential {
            CredentialReference::parse(credential)
                .map_err(|e| format!("{tag}: data-sources.{source}.credential: {e}"))?;
        }
        if let Some(header) = &config.auth_header {
            endpoints::parse_auth_header(header)
                .map_err(|e| format!("{tag}: data-sources.{source}.auth-header: {e}"))?;
        }
        for raw in config.allowed_operations.iter().flatten() {
            OperationPattern::parse(raw)
                .map_err(|e| format!("{tag}: data-sources.{source}.allowed-operations: {e}"))?;
        }
    } else if let Some((_, key)) = endpoint_keys.iter().find(|(set, _)| *set) {
        return Err(format!(
            "{tag}: data-sources.{source}.{key} applies only to endpoint sources"
        ));
    }
    if name.is_browser_profile() {
        // A browser profile is driven through the daemon's browser host, not
        // read through its history endpoints or mounted: only `agent-access`
        // applies (the profile's per-site modes live in its own
        // metadata.json, `specs/Agent-Browsers/Agent-Browser-Profiles.md`).
        for (set, key) in [
            (config.human_access.is_some(), "human-access"),
            (config.masking.is_some(), "masking"),
            (config.read_budget.is_some(), "read-budget"),
            (config.path.is_some(), "path"),
            (config.writable.is_some(), "writable"),
            (config.allowed_providers.is_some(), "allowed-providers"),
            (config.allowed_accounts.is_some(), "allowed-accounts"),
        ] {
            if set {
                return Err(format!(
                    "{tag}: data-sources.{source}.{key} does not apply to a browser profile \
                     source: only agent-access does"
                ));
            }
        }
        return Ok(());
    }
    if name.is_endpoint() {
        // The shared keys below (agent-access, the LLM lists) apply.
    } else if name.is_directory() {
        for (set, key) in [
            (config.human_access.is_some(), "human-access"),
            (config.masking.is_some(), "masking"),
            (config.read_budget.is_some(), "read-budget"),
        ] {
            if set {
                return Err(format!(
                    "{tag}: data-sources.{source}.{key} does not apply to a directory source: \
                     the sandbox serves a directory, so its reads do not pass through the daemon"
                ));
            }
        }
    } else {
        for (set, key) in [
            (config.path.is_some(), "path"),
            (config.writable.is_some(), "writable"),
        ] {
            if set {
                return Err(format!(
                    "{tag}: data-sources.{source}.{key} applies only to directory sources"
                ));
            }
        }
    }
    for (list, key) in [
        (&config.allowed_providers, "allowed-providers"),
        (&config.allowed_accounts, "allowed-accounts"),
    ] {
        if let Some(tokens) = list {
            if let Some(bad) = tokens.iter().find(|token| {
                token.trim().is_empty()
                    || token.chars().any(|c| c.is_control() || c.is_whitespace())
            }) {
                return Err(format!(
                    "{tag}: data-sources.{source}.{key}: {bad:?} is not a provider or account name"
                ));
            }
        }
    }
    Ok(())
}

/// The absolute path a directory source's `path` names.
fn directory_path(raw: &str) -> Result<PathBuf, String> {
    let expanded = shellexpand::tilde(raw).into_owned();
    let path = Path::new(&expanded);
    if !path.is_absolute() {
        return Err(format!("{raw:?} is not an absolute path (or `~/…`)"));
    }
    if path.components().any(|component| matches!(component, Component::ParentDir)) {
        return Err(format!("{raw:?} contains `..`"));
    }
    Ok(path.to_path_buf())
}

/// Fold one layer's table for one source into its current values.
fn fold_source(
    layer: &ParsedLayer,
    name: &DataSourceName,
    config: &DataSourceAccessConfig,
    may_widen: bool,
    values: &mut SourceValues,
    ignored: &mut Vec<String>,
) {
    let source = name.as_string();
    let mut step = |key: SecurityCriticalKey,
                    field: &str,
                    current: &mut Option<SecurityValue>,
                    requested: SecurityValue| {
        let outcome = narrow_layer(key, current.as_ref(), &requested, may_widen);
        if let Some(rejected) = outcome.rejected {
            ignored.push(format!(
                "{}: data-sources.{source}.{field} = {rejected} would relax a security control \
                 and was ignored (this layer may only narrow it)",
                layer.tag
            ));
        }
        *current = outcome.value;
    };
    // The ordered keys always have a value (their default); wrap them so the
    // one fold function serves both shapes.
    let mut ordered = |key, field: &str, current: &mut SecurityValue, requested| {
        let mut slot = Some(current.clone());
        step(key, field, &mut slot, requested);
        if let Some(value) = slot {
            *current = value;
        }
    };
    if let Some(access) = config.agent_access {
        ordered(
            SecurityCriticalKey::DataSourceAgentAccess,
            "agent-access",
            &mut values.agent_access,
            SecurityValue::text(access.as_str()),
        );
    }
    if let Some(access) = config.human_access {
        ordered(
            SecurityCriticalKey::DataSourceHumanAccess,
            "human-access",
            &mut values.human_access,
            SecurityValue::text(access.as_str()),
        );
    }
    if let Some(masking) = config.masking {
        ordered(
            SecurityCriticalKey::DataSourceMasking,
            "masking",
            &mut values.masking,
            SecurityValue::Bool(masking),
        );
    }
    if let Some(writable) = config.writable {
        ordered(
            SecurityCriticalKey::DataSourceWritable,
            "writable",
            &mut values.writable,
            SecurityValue::Bool(writable),
        );
    }
    if let Some(budget) = &config.read_budget {
        if let Some(count) = budget.sessions_per_hour {
            ordered(
                SecurityCriticalKey::DataSourceReadBudgetSessions,
                "read-budget.sessions-per-hour",
                &mut values.sessions_per_hour,
                SecurityValue::Count(count),
            );
        }
        if let Some(count) = budget.snippets_per_hour {
            ordered(
                SecurityCriticalKey::DataSourceReadBudgetSnippets,
                "read-budget.snippets-per-hour",
                &mut values.snippets_per_hour,
                SecurityValue::Count(count),
            );
        }
        if let Some(bytes) = &budget.bytes_per_hour {
            // Validated before folding (`ParsedLayer::validate_values`), so an
            // unparsable count cannot reach here.
            if let Ok(count) = bytes.bytes() {
                ordered(
                    SecurityCriticalKey::DataSourceReadBudgetBytes,
                    "read-budget.bytes-per-hour",
                    &mut values.bytes_per_hour,
                    SecurityValue::Count(count),
                );
            }
        }
        if let Some(count) = budget.rows_per_hour {
            ordered(
                SecurityCriticalKey::DataSourceReadBudgetRows,
                "read-budget.rows-per-hour",
                &mut values.rows_per_hour,
                SecurityValue::Count(count),
            );
        }
    }
    // SDS10: an endpoint's policy keys narrow like every other; which of the
    // inspection keys some layer set is remembered, so a `tls` endpoint that
    // sets one is rejected whichever layer did.
    let mut inspected = |key: &'static str| {
        if !values.inspection_keys_set.contains(&key) {
            values.inspection_keys_set.push(key);
        }
    };
    if config.read_only.is_some() {
        inspected("read-only");
    }
    if config.allow_dynamic.is_some() {
        inspected("allow-dynamic");
    }
    if config.allowed_operations.is_some() {
        inspected("allowed-operations");
    }
    if let Some(budget) = &config.read_budget {
        if budget.rows_per_hour.is_some() {
            inspected("read-budget.rows-per-hour");
        }
        if budget.bytes_per_hour.is_some() && name.is_endpoint() {
            inspected("read-budget.bytes-per-hour");
        }
    }
    if let Some(read_only) = config.read_only {
        ordered(
            SecurityCriticalKey::DataSourceReadOnly,
            "read-only",
            &mut values.read_only,
            SecurityValue::Bool(read_only),
        );
    }
    if let Some(allow_dynamic) = config.allow_dynamic {
        ordered(
            SecurityCriticalKey::DataSourceAllowDynamic,
            "allow-dynamic",
            &mut values.allow_dynamic,
            SecurityValue::Bool(allow_dynamic),
        );
    }
    if let Some(operations) = &config.allowed_operations {
        step(
            SecurityCriticalKey::DataSourceAllowedOperations,
            "allowed-operations",
            &mut values.allowed_operations,
            SecurityValue::List(operations.iter().map(|op| op.trim().to_string()).collect()),
        );
    }
    let normalize = |tokens: &Vec<String>, lowercase: bool| -> Vec<String> {
        tokens
            .iter()
            .map(|token| {
                let token = token.trim();
                if lowercase {
                    token.to_ascii_lowercase()
                } else {
                    token.to_string()
                }
            })
            .collect()
    };
    if let Some(providers) = &config.allowed_providers {
        step(
            SecurityCriticalKey::DataSourceAllowedProviders,
            "allowed-providers",
            &mut values.allowed_providers,
            SecurityValue::List(normalize(providers, true)),
        );
    }
    if let Some(accounts) = &config.allowed_accounts {
        step(
            SecurityCriticalKey::DataSourceAllowedAccounts,
            "allowed-accounts",
            &mut values.allowed_accounts,
            SecurityValue::List(normalize(accounts, false)),
        );
    }
    if let Some(raw) = &config.path {
        if !layer.may_widen {
            // Never from a narrow-only layer: moving a granted directory
            // chooses what the session sees.
            ignored.push(format!(
                "{}: data-sources.{source}.path may not be set by a repository or workspace \
                 layer and was ignored",
                layer.tag
            ));
        } else {
            // Validated before folding (`ParsedLayer::validate_values`).
            if let Ok(path) = directory_path(raw) {
                values.path = Some(path);
            }
        }
    }
    // SDS10: an endpoint's definition says which service receives the
    // user's credential, so like a directory's path it comes only from a
    // layer that may widen.
    let definition_keys = [
        (config.protocol.is_some(), "protocol"),
        (config.upstream.is_some(), "upstream"),
        (config.credential.is_some(), "credential"),
        (config.upstream_tls.is_some(), "upstream-tls"),
        (config.upstream_ca.is_some(), "upstream-ca"),
        (config.auth_header.is_some(), "auth-header"),
    ];
    if !layer.may_widen {
        for (set, key) in definition_keys {
            if set {
                ignored.push(format!(
                    "{}: data-sources.{source}.{key} defines an endpoint, which a repository or \
                     workspace layer may not do, and was ignored",
                    layer.tag
                ));
            }
        }
        return;
    }
    let definition = &mut values.definition;
    if let Some(protocol) = config.protocol {
        definition.protocol = Some(protocol);
    }
    if let Some(upstream) = &config.upstream {
        definition.upstream = Some(upstream.trim().to_string());
    }
    if let Some(credential) = &config.credential {
        definition.credential = Some(credential.trim().to_string());
    }
    if let Some(mode) = config.upstream_tls {
        definition.upstream_tls = Some(mode);
    }
    if let Some(raw) = &config.upstream_ca {
        // Validated before folding.
        if let Ok(path) = directory_path(raw) {
            definition.upstream_ca = Some(path);
        }
    }
    if let Some(raw) = &config.auth_header {
        // Validated before folding.
        if let Ok(header) = endpoints::parse_auth_header(raw) {
            definition.auth_header = Some(header);
        }
    }
}

/// The step-up keys while the layers are folded.
#[derive(Debug, Clone)]
struct StepUpValues {
    methods: SecurityValue,
    lifetime: SecurityValue,
}

impl Default for StepUpValues {
    fn default() -> Self {
        Self {
            methods: SecurityValue::list(StepUpMethod::ALL.iter().map(|m| m.as_str())),
            lifetime: SecurityValue::Count(DEFAULT_STEP_UP_LIFETIME.as_secs()),
        }
    }
}

impl StepUpValues {
    fn fold(
        &mut self,
        layer: &ParsedLayer,
        config: &StepUpConfig,
        ignored: &mut Vec<String>,
    ) -> Result<(), String> {
        let tag = &layer.tag;
        let mut apply = |key: SecurityCriticalKey,
                         field: &str,
                         current: &mut SecurityValue,
                         requested: SecurityValue| {
            let outcome = narrow_layer(key, Some(current), &requested, layer.may_widen);
            if let Some(rejected) = outcome.rejected {
                ignored.push(format!(
                    "{tag}: step-up.{field} = {rejected} would relax a security control and was \
                     ignored (this layer may only narrow it)"
                ));
            }
            if let Some(value) = outcome.value {
                *current = value;
            }
        };
        if let Some(methods) = &config.methods {
            let requested: Vec<&str> = StepUpMethod::ALL
                .iter()
                .filter(|method| methods.contains(method))
                .map(|method| method.as_str())
                .collect();
            apply(
                SecurityCriticalKey::StepUpMethods,
                "methods",
                &mut self.methods,
                SecurityValue::list(requested),
            );
        }
        if let Some(raw) = &config.lifetime {
            let lifetime =
                parse_config_duration(raw).map_err(|e| format!("{tag}: step-up.lifetime: {e}"))?;
            if !(MIN_STEP_UP_LIFETIME..=MAX_STEP_UP_LIFETIME).contains(&lifetime) {
                return Err(format!(
                    "{tag}: step-up.lifetime must be between 1m and 12h, not {raw:?}"
                ));
            }
            apply(
                SecurityCriticalKey::StepUpLifetime,
                "lifetime",
                &mut self.lifetime,
                SecurityValue::Count(lifetime.as_secs()),
            );
        }
        Ok(())
    }

    fn resolve(&self) -> StepUpPolicy {
        let methods = match &self.methods {
            SecurityValue::List(items) => StepUpMethod::ALL
                .iter()
                .copied()
                .filter(|method| items.iter().any(|item| item == method.as_str()))
                .collect(),
            _ => Vec::new(),
        };
        StepUpPolicy {
            methods,
            lifetime: Duration::from_secs(as_count(
                &self.lifetime,
                DEFAULT_STEP_UP_LIFETIME.as_secs(),
            )),
        }
    }
}

impl ParsedLayer {
    /// Validate what folding cannot report: byte counts and directory paths.
    fn validate_values(&self) -> Result<(), String> {
        for (name, config) in &self.sources {
            let source = name.as_string();
            if let Some(bytes) = config.read_budget.as_ref().and_then(|b| b.bytes_per_hour.as_ref())
            {
                bytes.bytes().map_err(|e| {
                    format!(
                        "{}: data-sources.{source}.read-budget.bytes-per-hour: {e}",
                        self.tag
                    )
                })?;
            }
            if let Some(raw) = &config.path {
                directory_path(raw)
                    .map_err(|e| format!("{}: data-sources.{source}.path: {e}", self.tag))?;
            }
            if let Some(raw) = &config.upstream_ca {
                directory_path(raw)
                    .map_err(|e| format!("{}: data-sources.{source}.upstream-ca: {e}", self.tag))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
