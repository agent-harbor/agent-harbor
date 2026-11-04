// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Schema root definition for configuration validation.
//!
//! This module defines the single strongly-typed structure that represents the
//! canonical shape of the entire configuration. This type is used only for
//! schema generation and validation - actual configuration access is done
//! through distributed typed views.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The root configuration schema that defines the shape of all possible configuration.
/// This type is used for schema generation and validation only.
///
/// UI-related fields are flattened from UiRoot, while nested sections like repo
/// remain as direct fields. Collections stay at known top-level keys.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[serde(deny_unknown_fields)]
pub struct SchemaRoot {
    /// UI-related configuration gets flattened into root properties
    #[serde(flatten)]
    pub ui: ah_config_types::ui::UiRoot,

    /// Keep path-local sections as fields (not flattened):
    pub repo: Option<ah_config_types::repo::RepoSection>,

    /// Organization, people, and grants sections (`[org]`, `[[org.roles]]`,
    /// `[[org.people]]`, `[org.escalation]`, `[org.spend]`).
    /// See `specs/Organizational-Context.md` §"`org` configuration schema"
    /// and `specs/Configuration.md` §"Organization, People, and Grants as
    /// Configuration". Consumed by `ah-org-context` via `OrgContext::from_config`.
    pub org: Option<ah_config_types::org::OrgConfig>,

    /// Research/ask-expert configuration section.
    /// Configures defaults for the `ah agent ask-expert` command.
    pub research: Option<ah_config_types::research::ResearchConfig>,

    /// Sandbox configuration for Linux local sandboxing.
    /// See `specs/Sandboxing/Local-Sandboxing-on-Linux.md` for details.
    ///
    /// The schema is the section's own (not `anyOf [section, null]`, which a
    /// TOML document can never be null for anyway), so a misspelled key inside
    /// `[sandbox]` is reported by name rather than as "matches none of the
    /// permitted shapes".
    #[serde(default)]
    #[schemars(with = "ah_config_types::sandbox::SandboxConfig")]
    pub sandbox: Option<ah_config_types::sandbox::SandboxConfig>,

    /// Outbound Secret Shielding manifest.
    /// See `specs/Outbound-Secret-Shielding.md` for details.
    #[serde(default, rename = "secret-shielding")]
    pub secret_shielding: Option<ah_config_types::secret_shielding::SecretShieldingConfig>,

    /// Request-capture / artifact-writer profile (TPWI M17). Every key in it is
    /// security-critical and resolved by the monotonic policy floor.
    #[serde(default)]
    pub monitoring: Option<ah_config_types::monitoring::MonitoringConfig>,

    /// Session-level policy (TPWI M17): the requested session **trust class**.
    #[serde(default)]
    pub session: Option<ah_config_types::monitoring::SessionConfig>,

    /// Credential storage and broker isolation (TPWI **M18**). Every key in it is
    /// security-critical: `credentials.storage`, `credentials.broker-isolation` and
    /// `credentials.native-projection` are in
    /// [`ah_config_types::policy_floor::SecurityCriticalKey`], and
    /// `credentials.plaintext-acknowledged` is the trusted-scope opt-in the
    /// `{third_party_grant, credential_storage = plaintext}` invariant overrides.
    ///
    /// The section exists because this root is `deny_unknown_fields`: a key with no
    /// schema makes the whole file fail to load, so an invariant over keys nobody can
    /// write is an invariant over nothing.
    ///
    /// The schema is the section's own rather than `anyOf [section, null]`, for
    /// the reason given on `sandbox`: a misspelled key inside `[credentials]` is
    /// then reported by name instead of as "matches none of the permitted shapes".
    #[serde(default)]
    #[schemars(with = "ah_config_types::credential_storage::CredentialsConfig")]
    pub credentials: Option<ah_config_types::credential_storage::CredentialsConfig>,

    /// `[manager_agent]`: only `[manager_agent.llm-policy]` is typed here (RAR2,
    /// `RAR-AREQ5`) — the Manager's own provider/account policy for manifest-only
    /// triage of a workspace whose repositories have disjoint policies. The
    /// section's other keys belong to the Manager Agent loop driver
    /// (`specs/Manager-Agent.md` §"Configuration"), so the table stays open.
    #[serde(default, rename = "manager_agent")]
    pub manager_agent: Option<ah_config_types::llm_policy::ManagerAgentConfig>,

    /// Sudo-broker configuration (scoped, audited on-the-fly privileged access).
    /// See `specs/Sandboxing/Sudo-Broker.md` for details.
    pub sudo: Option<ah_config_types::sudo::SudoConfig>,

    /// AH backend used for cross-machine AgentHarborFS rendezvous lookups.
    pub rendezvous: Option<ah_config_types::rendezvous::RendezvousConfig>,

    /// Session-sharing origin and audience-scope policy.
    /// See `specs/Session-Sharing.md` §"Custom Domains and Permalink Base URL".
    pub sharing: Option<ah_config_types::sharing::SharingConfig>,

    /// Inbound-email (agent mailbox) address model: `inbound-email.mail-domain`
    /// or `inbound-email.address-template`. See `specs/Communication-Channels.md`
    /// §"Inbound email: agent mailboxes" and `specs/Configuration.md`
    /// §"`[inbound-email]` Section"; parsed by
    /// `ah_credentials::inbound_address::AddressTemplate::from_config`.
    #[serde(default, rename = "inbound-email")]
    pub inbound_email: Option<ah_config_types::inbound_email::InboundEmailConfig>,

    /// Inbox ordering (`[inbox]`): `default-priority`, the level of a session
    /// created without one. See `specs/Inbox-Prioritization.md` §Configuration.
    #[serde(default)]
    pub inbox: Option<ah_config_types::inbox::InboxConfig>,

    /// Chat and session history: where its master key may be kept
    /// (`[history] key-storage`). See
    /// `specs/Encrypted-Chat-History-Database.md` § "Key storage".
    #[serde(default)]
    pub history: Option<ah_config_types::history::HistoryConfig>,

    /// Importing this host's native agent sessions into a central server
    /// (`[import]`: `upload`, `server`, `exclude`, `concurrency`,
    /// `max-upload-bytes-per-second`, `low-priority`). See
    /// `specs/Fleet-Session-Archive.md` §3 and `specs/Configuration.md`
    /// § "`[import]` Section".
    #[serde(default)]
    pub import: Option<ah_config_types::import::ImportConfig>,

    /// `[data-sources.<kind>[:<partition>]]`: a sensitive data source's policy
    /// for agents (`agent-access`, `allowed-providers`, `allowed-accounts`) and
    /// human UIs (`human-access`, `masking`, `read-budget`), and a directory
    /// source's `path` and `writable`. See `specs/Sensitive-Data-Sources.md`
    /// § "Configuration"; resolved, with repository and workspace layers only
    /// narrowing, by
    /// `ah_config_types::data_sources::DataAccessPolicy::from_layers`.
    #[serde(default, rename = "data-sources")]
    pub data_sources: Option<
        std::collections::BTreeMap<String, ah_config_types::data_sources::DataSourceAccessConfig>,
    >,

    /// `[history-accounts.<name>]`: the accounts the daemon's history
    /// adapters read into the `messages`, `email` and `forums` sources (SDS9).
    /// Defined only by layers that may widen. See
    /// `ah_config_types::data_sources::history_accounts` and
    /// `specs/Sensitive-Data-Sources.md` § "History adapters as implemented
    /// (SDS9)".
    #[serde(default, rename = "history-accounts")]
    pub history_accounts: Option<
        std::collections::BTreeMap<
            String,
            ah_config_types::data_sources::history_accounts::HistoryAccountConfig,
        >,
    >,

    /// `[llm-providers.<id>]`: custom (self-hosted) LLM providers, named
    /// `custom:<id>` in the routing vocabulary (SDS7). See
    /// `ah_config_types::custom_llm_providers`.
    #[serde(default, rename = "llm-providers")]
    pub llm_providers: Option<
        std::collections::BTreeMap<
            String,
            ah_config_types::custom_llm_providers::CustomLlmProviderConfig,
        >,
    >,

    /// `[step-up]`: the step-up methods a user may confirm with and how long a
    /// grant lasts. See `specs/Sensitive-Data-Sources.md` § "Step-up".
    #[serde(default, rename = "step-up")]
    pub step_up: Option<ah_config_types::data_sources::StepUpConfig>,

    /// `[screen-activity]`: whether screen capture is paused and what it never
    /// captures (`exclusions.deny-apps`, `exclusions.deny-urls`). See
    /// `specs/Screen-Activity-Archive.md` § "Capture building blocks as
    /// implemented (SDS15)"; resolved, with repository and workspace layers
    /// only narrowing, by
    /// `ah_config_types::screen_activity::CaptureExclusionConfig::from_layers`.
    #[serde(default, rename = "screen-activity")]
    pub screen_activity: Option<ah_config_types::screen_activity::ScreenActivityConfig>,

    /// `[llm-proxy]`: the remote LLM API proxy agent launches route through
    /// (`url`), the Agent Harbor server that vouches for it (`server`) and an
    /// optional CA fingerprint pin (`ca-sha256`). See
    /// `specs/Remote-LLM-Proxy-Launch.md` § "Client side" and `specs/Configuration.md`
    /// §"`[llm-proxy]` Section". The section's own schema (not `anyOf
    /// [section, null]`), so a misspelled key is reported by name.
    #[serde(default, rename = "llm-proxy")]
    #[schemars(with = "ah_config_types::llm_proxy::LlmProxyConfig")]
    pub llm_proxy: Option<ah_config_types::llm_proxy::LlmProxyConfig>,

    /// `[breakage-reports]`: opt-in breakage reports to the Agent Harbor
    /// maintainers. Every key is security-critical; see
    /// `ah_config_types::breakage_reports` and
    /// `specs/Breakage-Ingestion-API.md` § Configuration keys. The section's own
    /// schema (not `anyOf [section, null]`), so a misspelled key is reported by
    /// name.
    #[serde(default, rename = "breakage-reports")]
    #[schemars(with = "ah_config_types::breakage_reports::BreakageReportsConfig")]
    pub breakage_reports: Option<ah_config_types::breakage_reports::BreakageReportsConfig>,

    /// Experimental, off-by-default feature gates.
    /// `experimental.plugins` is the master gate for the Plugin Framework.
    /// See `specs/Plugin-Framework.md`.
    pub experimental: Option<ah_config_types::experimental::ExperimentalConfig>,

    /// Registered project materializer descriptors, keyed by ID. Honoured only
    /// from trusted layers (the registry in `ah-project-materializer` filters
    /// by provenance); the schema here makes a malformed entry fail its
    /// layer's load. See `specs/Workspace-Repositories.md` §"Project
    /// materializer protocol".
    #[serde(default, rename = "project-materializers")]
    pub project_materializers: Option<ah_config_types::project_materializers::ProjectMaterializers>,

    // The trusted `[plugin-host]` policy (Plugin Framework X10): restart,
    // crash-window, circuit, deadline, I/O and resource limits for every plugin
    // child an owner supervises. Settable only from trusted scopes;
    // `ah_plugin_host::config::effective_policy` refuses it from a repository's
    // `.agents/config*.toml`. See `specs/Configuration.md` §"`[plugin-host]`
    // Section" and `specs/Plugin-Framework.md` §"Trusted `[plugin-host]` policy".
    //
    // A plain comment, not a doc comment, on purpose: a field's doc comment
    // would replace the table's own schema description (generated from the knob
    // table in `ah_config_types::plugin_host`), and `build.rs`'s mirror of this
    // field would have to repeat it word for word.
    #[serde(default, rename = "plugin-host")]
    pub plugin_host: Option<ah_config_types::plugin_host::PluginHostPolicyConfig>,

    /// Collections stay at known top-level keys
    #[serde(default)]
    pub server: Vec<ah_config_types::server::Server>,
    #[serde(default)]
    pub fleet: Vec<ah_config_types::server::Fleet>,
    /// Named sandbox profiles (`[sandbox-profiles.<name>]`): reusable sandbox
    /// presets that merge field by field across every layer. See
    /// `specs/Sandboxing/Sandbox-Profile-Catalog.md`; the catalog and resolver
    /// are `ah_config_types::sandbox_profiles`.
    #[serde(default, rename = "sandbox-profiles")]
    pub sandbox_profiles: Option<
        std::collections::BTreeMap<String, ah_config_types::sandbox_profiles::SandboxProfileBody>,
    >,
    /// Named execution profiles (`[execution-profiles.<name>]`): how one run
    /// executes, shared by every launch path. Merged field by field across
    /// layers by `ah-execution-profiles` (grants intersected, never unioned).
    /// There is no `concurrency` key: overlap belongs to the caller. See
    /// `specs/Execution-Profiles.md`.
    #[serde(default, rename = "execution-profiles")]
    pub execution_profiles: Option<
        std::collections::BTreeMap<
            String,
            ah_config_types::execution_profiles::ExecutionProfileBody,
        >,
    >,
    /// Deprecated: the legacy `[[sandbox-profile]]` list (`name`, `type`), read
    /// by the catalog as `[sandbox-profiles.<name>] kind = <type>` with a
    /// deprecation warning naming the file.
    #[serde(default, rename = "sandbox-profile")]
    pub sandbox_profile: Vec<ah_config_types::server::SandboxProfile>,

    /// Fleet control defaults and predefined follower sets for driver binaries.
    #[serde(default)]
    pub fleetctl: Option<ah_config_types::fleetctl::FleetCtlConfig>,
    #[serde(default, rename = "fleet-followers")]
    pub fleet_followers: Vec<ah_config_types::fleetctl::FleetFollowers>,

    /// LLM provider presets for configuring agent LLM backends.
    ///
    /// Pre-configured LLM provider settings (URL, API key) that can be
    /// saved as named presets and selected from the TUI's Advanced Launch Options.
    #[serde(default, rename = "llm-provider")]
    pub llm_provider: Vec<ah_config_types::llm_provider::LlmProviderPreset>,

    /// Optional: a system-only key to declare enforced dotted keys
    #[serde(default)]
    pub enforced: Vec<String>,
}
