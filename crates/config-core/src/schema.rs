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

    /// Milestone complexity mapping and per-entry specification approval policy.
    #[serde(default)]
    pub milestones: Option<ah_config_types::milestones::MilestonesConfig>,

    /// Organization, people, and grants sections (`[org]`, `[[org.roles]]`,
    /// `[[org.people]]`, `[org.escalation]`, `[org.spend]`).
    /// See `specs/Organizational-Context.md` §"`org` configuration schema"
    /// and `specs/Configuration.md` §"Organization, People, and Grants as
    /// Configuration". Consumed by `ah-org-context` via `OrgContext::from_config`.
    pub org: Option<ah_config_types::org::OrgConfig>,
    /// `[capability_policy]` of a workspace or repository file: entries that
    /// may only make a capability's effect stricter
    /// (`specs/Interactive-Login-Requests.md` APR-AREQ10).
    #[serde(rename = "capability_policy")]
    pub capability_policy: Option<ah_config_types::capability_policy::CapabilityPolicyFileConfig>,

    /// Hierarchical spend policy (`[spend]`, `[spend.departments.<dept>]`).
    /// See `specs/Spend-Circuit-Breakers.md` §"Declarative Budget Configuration".
    /// Unknown keys inside it fail the layer, never producing an uncapped policy.
    #[serde(default)]
    #[schemars(with = "ah_config_types::spend::SpendPolicyConfig")]
    pub spend: Option<ah_config_types::spend::SpendPolicyConfig>,

    /// `ah cloud`, the Claude Code for web integration (`[cloud]`;
    /// `specs/3rd-Party-Agents/Claude-Code-Web.md` § Registry). Its own schema,
    /// as for `sandbox`, so a misspelled key inside it is reported by name.
    #[serde(default)]
    #[schemars(with = "ah_config_types::cloud::CloudConfig")]
    pub cloud: Option<ah_config_types::cloud::CloudConfig>,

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

    /// Active Proxy options (`[active-proxy]`): today the asynchronous
    /// question rewrite (`[active-proxy.rewrite-sync-questions]`). See
    /// `specs/Active-Proxy.md` § "Asynchronous question rewrite".
    #[serde(default, rename = "active-proxy")]
    pub active_proxy: Option<ah_config_types::active_proxy::ActiveProxyConfig>,

    /// OpenTelemetry export (`[telemetry.otel]`): the OTLP exporter, its
    /// turnkey vendor preset and content controls. See
    /// `specs/OpenTelemetry-Observability-Export.md` § "Turnkey Vendor Presets
    /// & Configuration". The table is validated (fail-closed on inline
    /// credentials) by `ah_config_types::telemetry::OtelConfig::validate`
    /// when it is used, so a refused table names the key and its reference
    /// form rather than failing the whole layer here.
    #[serde(default)]
    pub telemetry: Option<ah_config_types::telemetry::TelemetryConfig>,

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

    /// Manager context, autonomy, persistent campaigns and LLM policy.
    /// Other pre-existing Manager loop-driver keys remain accepted.
    #[serde(default, rename = "manager_agent")]
    #[schemars(schema_with = "ah_config_types::manager::optional_manager_agent_schema")]
    pub manager_agent: Option<ah_config_types::llm_policy::ManagerAgentConfig>,

    /// Server-started fleet Manager session configuration.
    #[serde(default, rename = "fleet_manager")]
    #[schemars(schema_with = "ah_config_types::manager::optional_fleet_manager_schema")]
    pub fleet_manager: Option<ah_config_types::manager::FleetManagerConfig>,

    /// Sudo-broker configuration (scoped, audited on-the-fly privileged access).
    /// See `specs/Sandboxing/Sudo-Broker.md` for details.
    pub sudo: Option<ah_config_types::sudo::SudoConfig>,

    /// AH backend used for cross-machine AgentHarborFS rendezvous lookups.
    pub rendezvous: Option<ah_config_types::rendezvous::RendezvousConfig>,

    /// Session-sharing origin and audience-scope policy.
    /// See `specs/Session-Sharing.md` §"Custom Domains and Permalink Base URL".
    pub sharing: Option<ah_config_types::sharing::SharingConfig>,

    /// The terminal UI's sections: `[tui.status-bar]`, the session viewer's
    /// status row (`specs/Session-Viewer-Status-Bar.md` § Configuration).
    pub tui: Option<ah_config_types::ui::TuiSection>,

    /// The tools the session TUI opens in a task's workspace
    /// (`[workspace-tools]`: `terminal`, `changes`, `editor`, `placement`).
    /// See `specs/Configuration.md` § `[workspace-tools]` Section; resolved,
    /// with the `tui-user-shell` alias, by
    /// `ah_config_types::workspace_tools::WorkspaceToolsKeys::resolve`. The
    /// schema is the section's own, as for `sandbox`, so a misspelled key
    /// inside it is reported by name.
    #[serde(default, rename = "workspace-tools")]
    #[schemars(with = "ah_config_types::workspace_tools::WorkspaceToolsConfig")]
    pub workspace_tools: Option<ah_config_types::workspace_tools::WorkspaceToolsConfig>,

    /// Inbound-email (agent mailbox) address model: `inbound-email.mail-domain`
    /// or `inbound-email.address-template`. See `specs/Communication-Channels.md`
    /// §"Inbound email: agent mailboxes" and `specs/Configuration.md`
    /// §"`[inbound-email]` Section"; parsed by
    /// `ah_credentials::inbound_address::AddressTemplate::from_config`.
    #[serde(default, rename = "inbound-email")]
    pub inbound_email: Option<ah_config_types::inbound_email::InboundEmailConfig>,

    /// `[[inbound_policy]]`: inbound agent policies, each a match and a
    /// session template. See `specs/Inbound-Agent-Policies.md` § "The
    /// template's fields" and `ah_config_types::inbound_policy`.
    ///
    /// The key is snake_case in the files (`[[inbound_policy]]`, as the spec
    /// writes it), so it is renamed out of the root's kebab-case: without the
    /// rename the schema published `inbound-policy`, the files' key matched no
    /// property, and its entries were never validated.
    #[serde(default, rename = "inbound_policy")]
    pub inbound_policy: Option<Vec<ah_config_types::inbound_policy::InboundPolicyEntry>>,

    /// The fleet balance model's settings (`[fleet-balance]`): the burn
    /// priors `burn-prior.five-hour` and `burn-prior.weekly`. See
    /// `specs/Fleet-Balance/Balance-Model.md` § Inference supply `I`; read by
    /// the daemon from the host's layers.
    #[serde(default, rename = "fleet-balance")]
    pub fleet_balance: Option<ah_config_types::fleet_balance::FleetBalanceConfig>,

    /// Inbox ordering (`[inbox]`): `default-priority`, the level of a session
    /// created without one. See `specs/Inbox-Prioritization.md` §Configuration.
    #[serde(default)]
    pub inbox: Option<ah_config_types::inbox::InboxConfig>,

    /// The captcha-solver provider of `ah browser` (`[captcha-solver]`):
    /// none by default; used only for a session holding the captcha
    /// capability. See `specs/Browser-Automation/Browser-Command.md`
    /// §"Solving a captcha"; resolved by
    /// `ah_config_types::captcha_solver::resolve_captcha_solver`, which
    /// ignores a repository or workspace layer's section.
    #[serde(default, rename = "captcha-solver")]
    pub captcha_solver: Option<ah_config_types::captcha_solver::CaptchaSolverSection>,

    /// The agent notification channel (`[notifications]`): the `session.slow`
    /// thresholds and the bounds on the LLM API proxy's re-arm of an ended
    /// monitor watch (`monitor-rearm-min-interval`, `monitor-rearm-max`). See
    /// `specs/Configuration.md` § "`[notifications]` Section". The section's
    /// own object schema (not `anyOf [section, null]`), so a misspelled key
    /// is reported by name. The same key also carries `ah task
    /// --notifications <yes|no>`'s scalar toggle, which the schema admits
    /// ([`ah_config_types::notifications::notifications_key_schema`]); the
    /// table is read by `NotificationsConfig::from_resolved`.
    #[serde(default)]
    #[schemars(schema_with = "ah_config_types::notifications::notifications_key_schema")]
    pub notifications: Option<serde_json::Value>,

    /// Agent upgrades (`[upgrades]`): `agent-policy`, `wait-for-background`
    /// and per-agent `policy`. See `specs/Live-Upgrades.md` § Policy.
    #[serde(default)]
    pub upgrades: Option<ah_config_types::upgrades::UpgradesConfig>,

    /// Chat and session history: where its master key may be kept
    /// (`[history] key-storage`). See
    /// `specs/Encrypted-Chat-History-Database.md` § "Key storage".
    #[serde(default)]
    pub history: Option<ah_config_types::history::HistoryConfig>,

    /// Importing this host's native agent sessions into a central server
    /// (`[import]`: `upload`, `server`, `exclude`, `concurrency`,
    /// `max-upload-bytes-per-second`, `low-priority`,
    /// `conversion-time-limit-secs`). See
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

    /// `[semantic-index]`: the Semantic Index and its embedding provider
    /// (`specs/Semantic-Index.md` § Configuration). `embedding-endpoint` and
    /// the `embedding-api-key-*` references are security-critical; see
    /// `ah_config_types::semantic_index`.
    #[serde(default, rename = "semantic-index")]
    #[schemars(with = "ah_config_types::semantic_index::SemanticIndexConfig")]
    pub semantic_index: Option<ah_config_types::semantic_index::SemanticIndexConfig>,

    /// `[repository-fetcher]`: the repository state fetcher of the daemon
    /// (`specs/Repository-State-Fetcher.md` § "Configuration"). Every key is
    /// security-critical (`TrustedScopesOnly`), and the daemon reads the
    /// section only from the system, managed and user files; see
    /// `ah_config_types::repository_fetcher`. The section's own schema (not
    /// `anyOf [section, null]`), so a misspelled key is reported by name.
    #[serde(default, rename = "repository-fetcher")]
    #[schemars(with = "ah_config_types::repository_fetcher::RepositoryFetcherConfig")]
    pub repository_fetcher: Option<ah_config_types::repository_fetcher::RepositoryFetcherConfig>,

    /// `[badges]`: the periodic git merge detector of the daemon
    /// (`specs/Configuration.md` § "`[badges]` Section", badge M6). Both keys
    /// are security-critical (`TrustedScopesOnly`), and the daemon reads the
    /// section only from the system, managed and user files; see
    /// `ah_config_types::badges`. The section's own schema (not
    /// `anyOf [section, null]`), so a misspelled key is reported by name.
    #[serde(default)]
    #[schemars(with = "ah_config_types::badges::BadgesConfig")]
    pub badges: Option<ah_config_types::badges::BadgesConfig>,

    /// `[vcs-activity-metrics]`: the VCS activity metrics consumer of the
    /// daemon (`specs/Configuration.md` § "`[vcs-activity-metrics]`
    /// Section", VAM-M1). Every key is security-critical
    /// (`TrustedScopesOnly`), and the daemon reads the section only from the
    /// system, managed and user files; see
    /// `ah_config_types::vcs_activity_metrics`. The section's own schema (not
    /// `anyOf [section, null]`), so a misspelled key is reported by name.
    #[serde(default, rename = "vcs-activity-metrics")]
    #[schemars(with = "ah_config_types::vcs_activity_metrics::VcsActivityMetricsConfig")]
    pub vcs_activity_metrics:
        Option<ah_config_types::vcs_activity_metrics::VcsActivityMetricsConfig>,

    /// `[intents]`: how `agent-harbor://` intents from links are decided
    /// (`specs/Intents.md` § Open a session popup). Its one key,
    /// `intents.from-links.session-popup`, is security-critical on the ladder
    /// `open` < `ask`; see `ah_config_types::intents`. The section's own
    /// schema, so a misspelled key is reported by name.
    #[serde(default)]
    #[schemars(with = "ah_config_types::intents::IntentsConfig")]
    pub intents: Option<ah_config_types::intents::IntentsConfig>,

    /// Shared Agent Configuration (`[agent-config]`): slash commands,
    /// instructions and rules, skills, MCP servers, subagents, hooks,
    /// permissions and session settings, declared once and translated into
    /// each launched agent's native form. See
    /// `specs/Shared-Agent-Configuration/README.md`. Every key is task-scoped,
    /// and the section is read only through
    /// `ah_config_types::agent_config::resolve_agent_config`, which applies
    /// its merge, monotonic and consent rules over every layer. The section's
    /// own schema, so a misspelled key is reported by name.
    #[serde(default, rename = "agent-config")]
    #[schemars(with = "ah_config_types::agent_config::AgentConfigSection")]
    pub agent_config: Option<ah_config_types::agent_config::AgentConfigSection>,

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

    /// `[multiplexer.navigation]`, read into this key when its layer loads
    /// (`ah_config_types::multiplexer_navigation::normalize_layer`): the
    /// user's commands that focus a session's pane the multiplexer backend
    /// cannot reach. See
    /// `specs/Terminal-Multiplexers/TUI-Multiplexers-Overview.md` § External
    /// focus commands.
    #[serde(default, rename = "multiplexer-navigation")]
    pub multiplexer_navigation:
        Option<ah_config_types::multiplexer_navigation::MultiplexerNavigation>,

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
    /// Named starting-point definitions (`[starting-points.<name>]`): a
    /// workspace or a subset of one, its materializer, recipe, cache algebra
    /// and tracked refs. Read only from the workspace file and the DB
    /// workspace layer, and validated field by field (each refusal with its
    /// own reason) by `ah-named-starting-points`. See
    /// `specs/Named-Starting-Points.md` § "Definition".
    #[serde(default, rename = "starting-points")]
    pub starting_points: Option<
        std::collections::BTreeMap<
            String,
            ah_config_types::starting_point_definitions::StartingPointDefinitionBody,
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

#[cfg(test)]
mod manager_config_tests {
    use std::io::Write;
    struct TestLog {
        file: std::fs::File,
        path: std::path::PathBuf,
    }
    impl TestLog {
        fn new() -> Self {
            let root =
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.result/fm1-tests");
            std::fs::create_dir_all(&root).unwrap();
            let (file, path) = tempfile::Builder::new()
                .prefix("manager-config-")
                .suffix(".log")
                .tempfile_in(root)
                .unwrap()
                .keep()
                .unwrap();
            Self { file, path }
        }
        fn record(&mut self, value: impl std::fmt::Debug) {
            writeln!(self.file, "{value:#?}").unwrap();
        }
    }
    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let _ = writeln!(
                    std::io::stderr(),
                    "FM1 config test log: {} ({} bytes)",
                    self.path.display(),
                    self.file.metadata().map(|m| m.len()).unwrap_or(0)
                );
            }
        }
    }

    // No mocks: run the ordinary runtime validator and the canonically generated
    // build-time schema over identical inputs, then use the real shared types.
    #[test]
    fn test_milestones_spec_approval_config_schemas() {
        use ah_config_types::milestones::SpecApprovalMode;
        let mut log = TestLog::new();
        let checked_in: serde_json::Value =
            serde_json::from_str(include_str!("../../../specs/config.schema.expected.json"))
                .unwrap();
        let validator = jsonschema::JSONSchema::options()
            .with_draft(jsonschema::Draft::Draft202012)
            .compile(&checked_in)
            .unwrap();
        for (value, expected) in [
            (serde_json::json!({}), true),
            (serde_json::json!({"milestones": null}), true),
            (serde_json::json!({"milestones": {}}), true),
            (
                serde_json::json!({"milestones": {"spec-approval": "required"}}),
                true,
            ),
            (
                serde_json::json!({"milestones": {"spec-approval": "advisory", "complexity-tiers": {"large": "operator-tier"}}}),
                true,
            ),
            (
                serde_json::json!({"milestones": {"spec-approval": "optional"}}),
                false,
            ),
            (
                serde_json::json!({"milestones": {"spec-approval": false}}),
                false,
            ),
            (
                serde_json::json!({"milestones": {"spec-approval": null}}),
                false,
            ),
            (
                serde_json::json!({"milestones": {"spec-approval": {"required": null}}}),
                false,
            ),
            (
                serde_json::json!({"milestones": {"spec-approval": {"advisory": null}}}),
                false,
            ),
            (
                serde_json::json!({"milestones": {"spec-approvals": "required"}}),
                false,
            ),
            (
                serde_json::json!({"milestones": {"complexity-tiers": {"large": 1}}}),
                false,
            ),
            (serde_json::json!({"milestones": []}), false),
            (serde_json::json!({"milestones": "advisory"}), false),
            (serde_json::json!({"milestones": true}), false),
        ] {
            let faults = crate::loader::schema_faults(&value);
            let build_result = validator
                .validate(&value)
                .map_err(|errors| errors.map(|error| error.to_string()).collect::<Vec<_>>());
            let typed = serde_json::from_value::<super::SchemaRoot>(value.clone());
            log.record((&value, &faults, &build_result, &typed));
            assert_eq!(faults.is_empty(), expected, "runtime {value}");
            assert_eq!(build_result.is_ok(), expected, "build {value}");
            assert_eq!(typed.is_ok(), expected, "serde {value}");
            if expected {
                let config = typed.unwrap().milestones.unwrap_or_default();
                let advisory = value.pointer("/milestones/spec-approval").and_then(|v| v.as_str())
                    == Some("advisory");
                assert_eq!(
                    config.spec_approval,
                    if advisory {
                        SpecApprovalMode::Advisory
                    } else {
                        SpecApprovalMode::Required
                    }
                );
                assert_eq!(
                    config.tier_for_complexity("LARGE"),
                    if advisory {
                        Some("operator-tier")
                    } else {
                        None
                    }
                );
            }
        }
    }

    // No mocks: both generated schemas validate real TOML documents, followed
    // by deserialization into the production types used by ordinary loading.
    #[test]
    fn test_manager_config_sections_deserialization_and_defaults() {
        use ah_config_types::manager::{DistillationApproval, DistillationMode, TriageMode};
        let mut log = TestLog::new();
        let checked_in: serde_json::Value =
            serde_json::from_str(include_str!("../../../specs/config.schema.expected.json"))
                .unwrap();
        let build_validator = jsonschema::JSONSchema::options()
            .with_draft(jsonschema::Draft::Draft202012)
            .compile(&checked_in)
            .unwrap();
        let validate = |value: &serde_json::Value, expected: bool, log: &mut TestLog| {
            let faults = crate::loader::schema_faults(value);
            log.record((&value, &faults));
            assert_eq!(faults.is_empty(), expected, "runtime schema: {faults:?}");
            if let Err(errors) = build_validator.validate(value) {
                let errors: Vec<_> = errors.map(|error| error.to_string()).collect();
                log.record(&errors);
                assert!(!expected, "build-time schema: {errors:?}");
            } else {
                assert!(expected, "build-time schema accepted {value}");
            }
        };
        // These sections were already optional in production JSON layers.
        // Missing and explicit null must both remain accepted, including the
        // legacy nullable LLM policy nested under a present Manager table.
        for absent in [
            serde_json::json!({}),
            serde_json::json!({"manager_agent": null, "fleet_manager": null}),
        ] {
            validate(&absent, true, &mut log);
            let root: super::SchemaRoot = serde_json::from_value(absent).unwrap();
            log.record(&root);
            assert!(root.manager_agent.is_none());
            assert!(root.fleet_manager.is_none());
        }
        let null_policy = serde_json::json!({"manager_agent": {"llm-policy": null}});
        validate(&null_policy, true, &mut log);
        let root: super::SchemaRoot = serde_json::from_value(null_policy).unwrap();
        assert!(root.manager_agent.unwrap().llm_policy.is_none());
        for section in ["manager_agent", "fleet_manager"] {
            let mut invalid = serde_json::json!({});
            invalid[section] = false.into();
            validate(&invalid, false, &mut log);
            assert!(serde_json::from_value::<super::SchemaRoot>(invalid).is_err());
        }
        let defaults = serde_json::json!({"manager_agent": {}, "fleet_manager": {}});
        validate(&defaults, true, &mut log);
        let root: super::SchemaRoot = serde_json::from_value(defaults).unwrap();
        log.record(&root);
        let manager = root.manager_agent.unwrap();
        assert_eq!(
            manager.context.workspace_index_path,
            ".ah/workspace-index.md"
        );
        assert_eq!(manager.context.manager_journal_dir, ".ah/manager-journal");
        assert_eq!(
            manager.context.manager_behavior_paths,
            ["AGENTS.md", ".ah/manager"]
        );
        assert_eq!(manager.autonomy.autonomy_doc_path, ".ah/autonomy.md");
        assert!(manager.autonomy.track_operator_response_latency);
        assert!(manager.autonomy.track_concurrent_sessions);
        assert_eq!(manager.campaign.context_token_budget, 150_000);
        assert_eq!(manager.campaign.manager_journal_window_tokens, 30_000);
        assert_eq!(manager.campaign.conversation_stickiness_secs, 1_800);
        assert_eq!(manager.distillation.mode, DistillationMode::Both);
        assert_eq!(
            manager.distillation.approval,
            DistillationApproval::PostHocReview
        );
        let fleet = root.fleet_manager.unwrap();
        assert!(!fleet.enabled);
        assert_eq!(fleet.workspaces, ["*"]);
        assert_eq!(fleet.context_token_budget, 200_000);
        assert_eq!(fleet.manager_journal_window_tokens, 40_000);
        assert_eq!(fleet.conversation_stickiness_secs, 1_800);
        assert_eq!(fleet.agent, "claude");
        assert_eq!(fleet.model, "opus");
        assert_eq!(fleet.manager_journal_dir, None);
        assert_eq!(fleet.journal_dir(&manager.context), ".ah/manager-journal");

        let value = crate::loader::parse_toml_to_json(
            r#"
[manager_agent]
enabled = true
heartbeat_interval_secs = 14400
max_memory_entries_per_session = 20
max_semantic_results = 5
context_budget_tokens = 8000
[manager_agent.heartbeat]
stuck_threshold_multiplier = 2.0
error_escalation_count = 3
idle_reminder_secs = 7200
completion_notify = true
[manager_agent.routing]
always_cite_specs = true
include_past_decisions = true
max_cited_specs = 5
max_past_decisions = 3
[manager_agent.llm-policy]
triage-mode = "manifest-only"
allowed-providers = ["anthropic"]
allowed-accounts = ["work"]
[manager_agent.context]
workspace-index-path = "custom/index.md"
manager-journal-dir = "custom/journal"
manager-behavior-paths = ["OPERATIONS.md"]
[manager_agent.autonomy]
autonomy-doc-path = "custom/autonomy.md"
track-operator-response-latency = false
track-concurrent-sessions = false
[manager_agent.campaign]
context-token-budget = 155000
manager-journal-window-tokens = 35000
conversation-stickiness-secs = 1900
[manager_agent.distillation]
mode = "fork"
approval = "require-approval"
[fleet_manager]
enabled = true
workspaces = ["work"]
context-token-budget = 205000
manager-journal-window-tokens = 45000
conversation-stickiness-secs = 2000
agent = "codex"
model = "custom"
"#,
        )
        .unwrap();
        validate(&value, true, &mut log);
        let root: super::SchemaRoot = serde_json::from_value(value.clone()).unwrap();
        log.record(&root);
        let manager = root.manager_agent.unwrap();
        assert_eq!(manager.context.workspace_index_path, "custom/index.md");
        assert_eq!(manager.context.manager_journal_dir, "custom/journal");
        assert_eq!(manager.context.manager_behavior_paths, ["OPERATIONS.md"]);
        assert_eq!(manager.autonomy.autonomy_doc_path, "custom/autonomy.md");
        assert!(!manager.autonomy.track_operator_response_latency);
        assert!(!manager.autonomy.track_concurrent_sessions);
        assert_eq!(manager.campaign.context_token_budget, 155_000);
        assert_eq!(manager.campaign.manager_journal_window_tokens, 35_000);
        assert_eq!(manager.campaign.conversation_stickiness_secs, 1_900);
        assert_eq!(manager.distillation.mode, DistillationMode::Fork);
        assert_eq!(
            manager.distillation.approval,
            DistillationApproval::RequireApproval
        );
        let policy = manager.llm_policy.as_ref().unwrap();
        assert_eq!(policy.triage_mode, Some(TriageMode::ManifestOnly));
        assert_eq!(
            policy.allowed_providers.as_deref(),
            Some(["anthropic".to_string()].as_slice())
        );
        assert_eq!(
            policy.allowed_accounts.as_deref(),
            Some(["work".to_string()].as_slice())
        );
        let mut fleet = root.fleet_manager.unwrap();
        assert!(fleet.enabled);
        assert_eq!(fleet.workspaces, ["work"]);
        assert_eq!(fleet.context_token_budget, 205_000);
        assert_eq!(fleet.manager_journal_window_tokens, 45_000);
        assert_eq!(fleet.conversation_stickiness_secs, 2_000);
        assert_eq!(fleet.agent, "codex");
        assert_eq!(fleet.model, "custom");
        assert_eq!(fleet.journal_dir(&manager.context), "custom/journal");
        fleet.manager_journal_dir = Some("fleet/journal".into());
        assert_eq!(fleet.journal_dir(&manager.context), "fleet/journal");

        for section in [
            "context",
            "autonomy",
            "campaign",
            "distillation",
            "llm-policy",
        ] {
            let mut invalid = value.clone();
            invalid["manager_agent"][section]["misspelled-path"] = "bad".into();
            validate(&invalid, false, &mut log);
            assert!(serde_json::from_value::<super::SchemaRoot>(invalid.clone()).is_err());
            let error = crate::loader::validate_against_schema(&invalid).unwrap_err().to_string();
            assert!(
                error.contains(&format!("manager_agent.{section}")),
                "{error}"
            );
            // Existing nullable LLM policy reports its enclosing anyOf path.
            // The new concrete tables must also identify the unexpected key.
            if section != "llm-policy" {
                assert!(error.contains("misspelled-path"), "{error}");
            }
        }
        let mut invalid = value.clone();
        invalid["fleet_manager"]["misspelled-path"] = "bad".into();
        validate(&invalid, false, &mut log);
        let error = crate::loader::validate_against_schema(&invalid).unwrap_err().to_string();
        assert!(
            error.contains("fleet_manager") && error.contains("misspelled-path"),
            "{error}"
        );
        assert!(serde_json::from_value::<super::SchemaRoot>(invalid).is_err());
        for (section, key) in [
            ("context", "workspace-index-path"),
            ("context", "manager-behavior-paths"),
            ("autonomy", "track-concurrent-sessions"),
            ("campaign", "context-token-budget"),
            ("distillation", "mode"),
        ] {
            let mut invalid = value.clone();
            invalid["manager_agent"][section][key] = serde_json::json!({"wrong": "type"});
            validate(&invalid, false, &mut log);
            let error = crate::loader::validate_against_schema(&invalid).unwrap_err().to_string();
            assert!(
                error.contains(&format!("manager_agent.{section}.{key}")),
                "{error}"
            );
            assert!(serde_json::from_value::<super::SchemaRoot>(invalid).is_err());
        }
        let mut invalid = value.clone();
        invalid["fleet_manager"]["context-token-budget"] = "wrong-type".into();
        validate(&invalid, false, &mut log);
        let error = crate::loader::validate_against_schema(&invalid).unwrap_err().to_string();
        assert!(
            error.contains("fleet_manager.context-token-budget"),
            "{error}"
        );
        assert!(serde_json::from_value::<super::SchemaRoot>(invalid).is_err());
        for (section, key, options) in [
            (
                "distillation",
                "mode",
                vec!["fork", "inline", "both", "off"],
            ),
            (
                "distillation",
                "approval",
                vec!["post-hoc-review", "require-approval"],
            ),
            (
                "llm-policy",
                "triage-mode",
                vec!["intersection", "manifest-only"],
            ),
        ] {
            for option in options {
                let mut valid = value.clone();
                valid["manager_agent"][section][key] = option.into();
                validate(&valid, true, &mut log);
                serde_json::from_value::<super::SchemaRoot>(valid).unwrap();
            }
            let mut invalid = value.clone();
            invalid["manager_agent"][section][key] = "invalid".into();
            validate(&invalid, false, &mut log);
            let error = crate::loader::validate_against_schema(&invalid).unwrap_err().to_string();
            let path = if section == "llm-policy" {
                format!("manager_agent.{section}")
            } else {
                format!("manager_agent.{section}.{key}")
            };
            assert!(error.contains(&path), "{error}");
            assert!(serde_json::from_value::<super::SchemaRoot>(invalid).is_err());
        }
    }

    /// `tui.status-bar.gutter` (`specs/Session-Viewer-Status-Bar.md`
    /// SVSB-AREQ5, § Configuration): both schemas accept `"auto"`, an integer
    /// 0 to 4 and a pair of them, and reject every other value, naming the
    /// `[tui]` table; ordinary loading deserializes the same values. No mocks: real
    /// TOML documents through the runtime and the checked-in schema.
    #[test]
    fn test_status_bar_gutter_values() {
        let mut log = TestLog::new();
        let checked_in: serde_json::Value =
            serde_json::from_str(include_str!("../../../specs/config.schema.expected.json"))
                .unwrap();
        let build_validator = jsonschema::JSONSchema::options()
            .with_draft(jsonschema::Draft::Draft202012)
            .compile(&checked_in)
            .unwrap();
        let document = |value: &str| {
            crate::loader::parse_toml_to_json(&format!("[tui.status-bar]\ngutter = {value}\n"))
                .unwrap()
        };
        for accepted in ["\"auto\"", "0", "4", "[0, 4]", "[2, 1]"] {
            let json = document(accepted);
            let faults = crate::loader::schema_faults(&json);
            log.record((accepted, &faults));
            assert!(faults.is_empty(), "{accepted}: {faults:?}");
            assert!(build_validator.is_valid(&json), "{accepted}");
            serde_json::from_value::<super::SchemaRoot>(json).unwrap();
        }
        for rejected in [
            "5",
            "-1",
            "\"wide\"",
            "[1]",
            "[1, 2, 3]",
            "[0, 5]",
            "1.5",
            "true",
        ] {
            let json = document(rejected);
            log.record((rejected, crate::loader::schema_faults(&json)));
            assert!(!build_validator.is_valid(&json), "{rejected}");
            let error = crate::loader::validate_against_schema(&json).unwrap_err().to_string();
            // The nullable `[tui]` table reports its enclosing path.
            assert!(
                error.starts_with("Config schema validation failed: tui"),
                "{rejected}: {error}"
            );
            assert!(
                serde_json::from_value::<super::SchemaRoot>(json).is_err(),
                "{rejected}"
            );
        }
    }
}
