// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // Build scripts must emit Cargo directives via println!

use std::{env, path::Path};

// The gate that decides whether the checked-in schema still matches the
// generated one. It lives in `src/` rather than here so the normal test suite
// can exercise it — a build script is not compiled as a test target. Keep it
// free of `[dependencies]`-only crates: a build script sees only
// `[build-dependencies]`.
#[path = "src/schema_gate.rs"]
mod schema_gate;

// The `[plugin-host]` table (Plugin Framework X10) is included from its one
// declaration rather than transcribed below: the knob table generates its
// keys, defaults, bounds and descriptions, so a transcription would be a second
// table that could drift. The file is self-contained for exactly this use (it
// needs only `std`, `serde` and `schemars`, all
// `[build-dependencies]`). `dead_code`: the build script uses only the schema,
// not the accessors the runtime crates use.
#[allow(dead_code)]
#[path = "../ah-config-types/src/plugin_host.rs"]
mod plugin_host;

// `[multiplexer.navigation]` is included from its one declaration too, so its
// bounds cannot drift from the runtime type's.
#[allow(dead_code)]
#[path = "../ah-config-types/src/multiplexer_navigation.rs"]
mod multiplexer_navigation;

// `tui.status-bar.gutter` is included from its one declaration too, so its
// bounds cannot drift from the runtime type's (see the file's header).
#[allow(dead_code)]
#[path = "../ah-config-types/src/status_bar_gutter.rs"]
mod status_bar_gutter;

// `[workspace-tools]` is included from its one declaration too, so the
// checked-in schema is generated from the runtime type (see the file's header).
#[allow(dead_code)]
#[path = "../ah-config-types/src/workspace_tools.rs"]
mod workspace_tools;

// `[agent-config]` (Shared Agent Configuration, SAC-M1) is included from its
// one declaration too: the per-layer types the runtime loader validates with.
#[allow(dead_code)]
#[path = "../ah-config-types/src/agent_config/schema.rs"]
mod agent_config_schema;

// Share the complete Manager types, including LLM policy, so build-time and
// runtime validation have the same defaults and closed nested tables.
#[allow(dead_code)]
#[path = "../ah-config-types/src/manager.rs"]
mod manager;

// The milestone policy is self-contained and shared with runtime validation.
#[allow(dead_code)]
#[path = "../ah-config-types/src/milestones.rs"]
mod milestones;

// `[fleet-balance]` (Fleet Balance FBAL-M2) is included from its one
// declaration: the file needs only `std`, `serde`, `serde_json` and `schemars`.
#[allow(dead_code)]
#[path = "../ah-config-types/src/fleet_balance.rs"]
mod fleet_balance;

// `[[inbound_policy]]` (Inbound-Agent-Policies M0) is included from its one
// declaration: the file needs only `std`, `serde`, `serde_json` and `schemars`.
#[allow(dead_code)]
#[path = "../ah-config-types/src/inbound_policy.rs"]
mod inbound_policy;

// `[starting-points.<name>]` (Named Starting Points NSP1) is included from its
// one declaration: the file needs only `std`, `serde` and `schemars`.
#[allow(dead_code)]
#[path = "../ah-config-types/src/starting_point_definitions.rs"]
mod starting_point_definitions;

// Include minimal schema types directly in the build script
// (We can't depend on other crates in build scripts, so we duplicate the essentials)
mod schema {
    use schemars::JsonSchema;
    use serde::{Deserialize, Serialize};

    /// Minimal UI enum for schema generation
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
    #[serde(rename_all = "kebab-case")]
    pub enum Ui {
        Tui,
        Webui,
    }

    /// Minimal UI root struct for schema generation
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub struct UiRoot {
        pub ui: Option<Ui>,
        pub ui_default: Option<String>,
        pub browser_automation: Option<bool>,
        pub browser_profile: Option<String>,
        pub chatgpt_username: Option<String>,
        pub codex_workspace: Option<String>,
        pub remote_server: Option<String>,
        #[serde(rename = "tui-font-style")]
        pub tui_font_style: Option<String>,
        #[serde(rename = "tui-font")]
        pub tui_font: Option<String>,
        pub log_level: Option<String>,
        pub terminal_multiplexer: Option<String>,
        pub editor: Option<String>,
        /// The interface language: a BCP 47 tag or `auto` (specs/Localization.md).
        pub locale: Option<String>,
        /// `[l10n]` (specs/Localization.md § Catalog providers).
        pub l10n: Option<L10nSection>,
        pub service_base_url: Option<String>,
        /// Deprecated alias of `workspace-tools.terminal` (`tui-user-shell`):
        /// the terminal workspace tool's command when `workspace-tools.terminal`
        /// is unset; an explicit `workspace-tools.terminal` wins.
        pub tui_user_shell: Option<String>,
    }

    /// `[l10n]` (mirrors `ah_config_types::ui::L10nSection`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct L10nSection {
        pub dir: Option<String>,
    }

    /// Minimal repo section for schema generation
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case")]
    pub struct RepoSection {
        pub supported_agents: Option<SupportedAgents>,
        #[serde(default)]
        pub init: RepoInit,
        pub llm_policy: Option<RepoLlmPolicy>,
    }

    /// `[repo.llm-policy]` (mirrors `ah_config_types::repo::RepoLlmPolicyConfig`):
    /// per-repository LLM provider/account restrictions and the trusted routing
    /// attributes. Every field is a plain string so an unknown spelling narrows to
    /// nothing rather than failing the layer.
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct RepoLlmPolicy {
        /// `open-source` | `personal` | `proprietary`; honoured only from trusted layers.
        pub classification: Option<String>,
        /// Owner/organization slug; honoured only from trusted layers.
        pub organization: Option<String>,
        /// Routing tags; honoured only from trusted layers.
        pub tags: Option<Vec<String>>,
        /// Upstream providers allowed to see the repository's code (set intersection
        /// across layers; untrusted layers may only narrow).
        pub allowed_providers: Option<Vec<String>>,
        /// Accounts (`label` or `agent:label`) allowed to see the repository's code
        /// (set intersection across layers; untrusted layers may only narrow).
        pub allowed_accounts: Option<Vec<String>>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case")]
    pub struct RepoInit {
        pub vcs: Option<String>,
        pub devenv: Option<String>,
        #[serde(default)]
        pub devcontainer: bool,
        #[serde(default)]
        pub direnv: bool,
        pub task_runner: Option<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
    #[serde(rename_all = "kebab-case")]
    pub enum SupportedAgents {
        All,
        List(Vec<String>),
    }

    /// Minimal server types for schema generation
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub struct Server {
        pub name: Option<String>,
        pub url: Option<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub struct Fleet {
        pub name: Option<String>,
        #[serde(default)]
        pub member: Vec<FleetMember>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub struct FleetMember {
        #[serde(rename = "type")]
        pub r#type: Option<String>,
        pub profile: Option<String>,
        pub url: Option<String>,
    }

    /// The deprecated `[[sandbox-profile]]` entry (mirrors
    /// `ah_config_types::server::SandboxProfile`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub struct LegacySandboxProfile {
        pub name: Option<String>,
        #[serde(rename = "type")]
        pub kind: Option<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub enum SandboxKind {
        Disabled,
        Local,
        Devcontainer,
        Vm,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub enum OverridesPolicy {
        Any,
        TightenOnly,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub enum NetworkSetting {
        None,
        Allowlist,
        Brokered,
        Host,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub enum HostViewSetting {
        Full,
        System,
        None,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub enum SandboxMode {
        Dynamic,
        Static,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub enum MmapExecPolicy {
        Allow,
        DenyWithAllowlist,
        Deny,
    }

    /// `[sandbox.limits]` (mirrors `ah_config_types::sandbox::SandboxLimits`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct SandboxLimits {
        pub pids_max: Option<u32>,
        pub memory_max: Option<String>,
        pub memory_high: Option<String>,
        pub cpu_max: Option<String>,
        pub io_max: Option<String>,
    }

    /// One `[sandbox-profiles.<name>]` table (mirrors
    /// `ah_config_types::sandbox_profiles::SandboxProfileBody`: the profile-only
    /// fields plus the `[sandbox]` key set without `profile` and `sudo`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct SandboxProfileBody {
        pub description: Option<String>,
        pub kind: Option<SandboxKind>,
        pub extends: Option<String>,
        pub overrides: Option<OverridesPolicy>,
        pub network: Option<NetworkSetting>,
        pub egress_allowlist: Option<Vec<String>>,
        pub host_view: Option<HostViewSetting>,
        pub image: Option<String>,
        pub vm_orchestrator: Option<String>,
        pub vm_guest_os: Option<String>,
        pub mode: Option<SandboxMode>,
        pub debug: Option<bool>,
        pub allow_network: Option<bool>,
        pub containers: Option<bool>,
        pub vm: Option<bool>,
        pub allow_kvm: Option<bool>,
        pub rw_paths: Option<Vec<String>>,
        pub overlay_paths: Option<Vec<String>>,
        pub blacklist_paths: Option<Vec<String>>,
        pub tmpfs_size: Option<String>,
        pub limits: Option<SandboxLimits>,
        pub mmap_exec_policy: Option<MmapExecPolicy>,
        pub mmap_exec_allowlist: Option<Vec<String>>,
        pub allow_escape: Option<bool>,
    }

    /// One `[execution-profiles.<name>]` table (mirrors
    /// `ah_config_types::execution_profiles::ExecutionProfileBody`). Nested
    /// objects whose full shape lives in another crate (`sandbox`, `sudo`,
    /// `secret-shielding`, `agents`, the REST-spelled objects) are recorded as
    /// objects here; the real schema in `config-core::schema` checks them. No
    /// `concurrency` key: overlap belongs to the caller.
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct ExecutionProfileBody {
        pub description: Option<String>,
        pub workspace: Option<String>,
        pub snapshot_preference: Option<Vec<String>>,
        pub projects: Option<Vec<String>>,
        pub repositories: Option<Vec<String>>,
        pub repository_source: Option<std::collections::BTreeMap<String, serde_json::Value>>,
        pub workspace_path: Option<String>,
        pub sandbox_profile: Option<String>,
        pub sandbox: Option<std::collections::BTreeMap<String, serde_json::Value>>,
        pub sudo: Option<std::collections::BTreeMap<String, serde_json::Value>>,
        pub secret_shielding: Option<std::collections::BTreeMap<String, serde_json::Value>>,
        pub starting_point: Option<String>,
        pub working_copy_mode: Option<String>,
        pub agent: Option<String>,
        pub model: Option<String>,
        pub agents: Option<Vec<std::collections::BTreeMap<String, serde_json::Value>>>,
        pub task_executor: Option<std::collections::BTreeMap<String, serde_json::Value>>,
        pub extras: Option<std::collections::BTreeMap<String, serde_json::Value>>,
        pub auto_answer: Option<Vec<String>>,
        pub workspace_template: Option<String>,
        pub capabilities: Option<Vec<String>>,
        pub credential_refs: Option<Vec<String>>,
        pub data_sources: Option<Vec<String>>,
        pub tools: Option<ProfileTools>,
        pub network: Option<ProfileNetwork>,
        pub allow_lower_tier_sandbox: Option<bool>,
        pub allow_wildcard_egress: Option<bool>,
        pub runtime: Option<std::collections::BTreeMap<String, serde_json::Value>>,
        pub executor: Option<ProfileExecutor>,
        pub budget: Option<ProfileBudget>,
        pub max_runtime: Option<String>,
        pub delivery: Option<ProfileDelivery>,
        pub sub_sessions: Option<std::collections::BTreeMap<String, serde_json::Value>>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct ProfileTools {
        pub adapter_installs: Option<Vec<String>>,
        pub per_adapter: Option<std::collections::BTreeMap<String, Vec<String>>>,
        pub network_agnostic: Option<Vec<String>>,
        pub external_mcp: Option<Vec<String>>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct ProfileNetwork {
        pub mode: NetworkSetting,
        pub allowlist: Option<Vec<String>>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct ProfileExecutor {
        pub requires: Option<Vec<serde_json::Value>>,
        pub required_hosts: Option<Vec<String>>,
        pub optional_hosts: Option<Vec<String>>,
        pub fleet: Option<std::collections::BTreeMap<String, serde_json::Value>>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "lowercase")]
    pub enum ProfileBudgetUnit {
        Tokens,
        Usd,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct ProfileBudget {
        pub unit: Option<ProfileBudgetUnit>,
        pub total: f64,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub enum ProfileDeliveryMode {
        MetadataCommits,
        NotifyOnly,
        Pr,
        Branch,
        Patch,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct ProfileDelivery {
        pub mode: Option<ProfileDeliveryMode>,
        pub target_branch: Option<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub struct Rendezvous {
        pub url: Option<String>,
    }

    /// Session-sharing audience scope (mirrors `ah_config_types::sharing::ShareScope`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
    #[serde(rename_all = "snake_case")]
    pub enum ShareScope {
        OrgMembers,
        SignedIn,
        AnyoneWithLink,
    }

    /// Operator opt-in extending external-share redaction beyond secrets
    /// (mirrors `ah_config_types::sharing::RedactCategories`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct RedactCategories {
        #[serde(default)]
        pub file_paths: bool,
        #[serde(default)]
        pub file_content: bool,
        #[serde(default)]
        pub tool_output: bool,
    }

    /// Minimal sharing section for schema generation
    /// (mirrors `ah_config_types::sharing::SharingConfig`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct Sharing {
        pub share_base_url: Option<String>,
        pub default_scope: Option<ShareScope>,
        pub max_scope: Option<ShareScope>,
        #[serde(default)]
        pub redact_categories: RedactCategories,
    }

    // Mirrors `ah_config_types::ui::TuiSection` and its parts, docs included
    // (they are the schema's descriptions).
    /// `[tui]` configuration: the terminal UI's own sections
    /// (`specs/Session-Viewer-Status-Bar.md` § Configuration).
    #[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct TuiSection {
        /// `[tui.status-bar]`: the session viewer's status row.
        pub status_bar: Option<StatusBarConfig>,
    }

    /// `[tui.status-bar]` (`specs/Session-Viewer-Status-Bar.md` § Configuration).
    /// The keys live in the user configuration; the viewer reads them from the
    /// user file alone.
    #[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct StatusBarConfig {
        /// Which figure the `cost` and `cost-rate` widgets show; the cost
        /// popup's **Show real cost** checkbox writes it (default `real`).
        pub cost: Option<StatusBarCost>,
        /// The spending rate's trailing window, 1 to 5 minutes (default `5m`;
        /// `specs/LLM-Request-Capture.md` LRC-AREQ2 "Spending rate").
        pub cost_rate_window: Option<CostRateWindow>,
        /// The blank columns at the two ends of the native views' status row:
        /// `"auto"` (the default) measures them from the third-party agent's own
        /// screen (SVSB-AREQ5); `<n>` sets both ends, `[<left>, <right>]` each,
        /// 0 to 4.
        pub gutter: Option<super::status_bar_gutter::StatusBarGutter>,
        /// The widgets the status row shows, in order, in every view: widget
        /// names in braces separated by spaces, each optionally with its
        /// priority after a colon (`{cost:80}`, 0 to 99, a higher priority kept
        /// longer); up to two `{spacer}`s split it into the left, centre and
        /// right groups (SVSB-AREQ8, SVSB-AREQ14, SVSB-AREQ15).
        /// Unset: each view's default template.
        pub template: Option<String>,
        /// The native live recorder's template; wins over `template`.
        pub template_native_live: Option<String>,
        /// The native post-record viewer's template; wins over `template`.
        pub template_post_record: Option<String>,
        /// The Agent Activity view's template; wins over `template`.
        pub template_activity: Option<String>,
    }

    /// `tui.status-bar.cost`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub enum StatusBarCost {
        /// The real cost (an API-key account's API-equivalent cost, a plan
        /// account's plan cost).
        Real,
        /// The API-equivalent cost at list prices.
        ApiEquivalent,
    }

    /// `tui.status-bar.cost-rate-window`: whole minutes from 1 to 5.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
    pub enum CostRateWindow {
        #[serde(rename = "1m")]
        OneMinute,
        #[serde(rename = "2m")]
        TwoMinutes,
        #[serde(rename = "3m")]
        ThreeMinutes,
        #[serde(rename = "4m")]
        FourMinutes,
        #[serde(rename = "5m")]
        FiveMinutes,
    }

    /// Minimal inbound-email section for schema generation
    /// (mirrors `ah_config_types::inbound_email::InboundEmailConfig`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct InboundEmail {
        /// Dedicated inbound mail domain; addresses are `{slug}.{purpose}@<mail-domain>`.
        /// Mutually exclusive with `address-template`.
        pub mail_domain: Option<String>,
        /// Self-hosted address template using `{slug}` and `{purpose}`, e.g.
        /// `agents+{slug}.{purpose}@example.com`. Mutually exclusive with `mail-domain`.
        pub address_template: Option<String>,
        /// Largest raw message (bytes) the server's inbound message API accepts;
        /// default 26214400 (25 MiB).
        pub max_message_bytes: Option<u64>,
        /// Allowed clock difference (seconds) of an inbound message API signature
        /// timestamp; default 300.
        pub signature_window_seconds: Option<u64>,
        /// Front-door rate limit (requests per minute) of one inbound message API
        /// adapter key; default 3000.
        pub adapter_requests_per_minute: Option<u64>,
        /// A dedicated catch-all mailbox the server polls over IMAP (self-hosted).
        pub imap: Option<InboundEmailImap>,
        /// Deployment-defined login sender profiles, added to the built-in
        /// `claude`, `openai`, `cursor`, `google-forwarding-confirmation`,
        /// `yahoo-forwarding-confirmation` and `proton-forwarding-confirmation`
        /// (which cannot be redefined);
        /// default none.
        pub login_sender_profiles: Option<Vec<InboundEmailLoginSenderProfile>>,
        /// How many login mailboxes one user may set up (1 to 1000); default 50.
        pub max_login_mailboxes_per_user: Option<u64>,
    }

    /// A deployment-defined login sender profile for schema generation
    /// (mirrors `ah_config_types::inbound_email::LoginSenderProfileConfig`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct InboundEmailLoginSenderProfile {
        /// Profile name a pending login names (lowercase, `[a-z0-9]` joined by `-`).
        pub name: String,
        /// Authenticated (DKIM signing) sender domains the profile accepts.
        pub sender_domains: Vec<String>,
        /// A substring the login mail's subject must contain.
        pub subject_contains: Option<String>,
    }

    /// The header naming the original envelope recipient of a message in the
    /// IMAP catch-all mailbox (only its topmost occurrence is read).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    // reason: the variants are header names (Delivered-To, X-Original-To, …),
    // which all end in "To"; the suffix is the meaning, not noise.
    #[allow(clippy::enum_variant_names)]
    pub enum InboundEmailImapRecipientHeader {
        DeliveredTo,
        XOriginalTo,
        EnvelopeTo,
        XForwardedTo,
    }

    /// Minimal inbound-email IMAP table for schema generation
    /// (mirrors `ah_config_types::inbound_email::InboundEmailImapConfig`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct InboundEmailImap {
        /// IMAP server host name.
        pub host: String,
        /// IMAP server port; default 993 with TLS, 143 without.
        pub port: Option<u16>,
        /// Implicit TLS (IMAPS); default true.
        pub tls: Option<bool>,
        /// Login user name of the catch-all mailbox (the password is the runtime
        /// secret AH_INBOUND_EMAIL_IMAP_PASSWORD).
        pub username: String,
        /// Folder to poll; default INBOX.
        pub mailbox: Option<String>,
        /// Header naming the original envelope recipient; default delivered-to.
        pub recipient_header: Option<InboundEmailImapRecipientHeader>,
        /// Seconds between polls (5 to 3600); default 30.
        pub poll_interval_seconds: Option<u64>,
    }

    /// Where the history master key may be kept
    /// (mirrors `ah_config_types::history::HistoryKeyStorage`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub enum HistoryKeyStorage {
        OsStore,
        File,
    }

    /// An indexing feature of the history store
    /// (mirrors `ah_config_types::history::HistoryIndexFeature`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub enum HistoryIndexFeature {
        Words,
        IdentifierParts,
        VocabularyTrigrams,
        FullTrigrams,
    }

    /// Minimal import section for schema generation
    /// (mirrors `ah_config_types::import::ImportConfig`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct Import {
        /// Whether this host uploads its native sessions with `ah session
        /// import --upload` (default true; false uploads nothing).
        pub upload: Option<bool>,
        /// The server to import into: a [servers.<name>] name or an http(s)
        /// URL (default: the default enrollment's server).
        pub server: Option<String>,
        /// Native session paths never imported: a path (and everything under
        /// it) or a glob pattern; a leading ~/ is the home directory.
        pub exclude: Option<Vec<String>>,
        /// Sessions converted and uploaded at once, 1 to 16 (default 2).
        pub concurrency: Option<u32>,
        /// Upload rate limit in bytes per second (default 4194304; 0 is
        /// unlimited).
        pub max_upload_bytes_per_second: Option<u64>,
        /// Run at the idle IO priority and a lowered CPU priority (default true).
        pub low_priority: Option<bool>,
        /// The longest one session's conversion may take, in seconds
        /// (default 600; 0 is no limit).
        pub conversion_time_limit_secs: Option<u64>,
    }

    /// Minimal history section for schema generation
    /// (mirrors `ah_config_types::history::HistoryConfig`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct History {
        /// Where the chat history master key may be kept: "os-store" (default;
        /// the OS credential store, a 0600 key file only on Linux without a
        /// Secret Service) or "file" (a 0600 key file; Linux only).
        pub key_storage: Option<HistoryKeyStorage>,
        /// The indexing and search features the history store builds:
        /// "words" (always on), "identifier-parts", "vocabulary-trigrams",
        /// "full-trigrams". Absent, the store keeps what it has (a new store
        /// builds words and full trigrams); a change rebuilds the affected
        /// index tables.
        pub index_features: Option<Vec<HistoryIndexFeature>>,
    }

    /// What a human UI needs to read a source's content
    /// (mirrors `ah_config_types::data_sources::HumanAccess`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub enum HumanAccess {
        Open,
        StepUp,
        Locked,
    }

    /// A step-up method (mirrors `ah_config_types::data_sources::StepUpMethod`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub enum StepUpMethod {
        OsUserPresence,
        Passkey,
        HistoryPassphrase,
    }

    /// A byte count (mirrors `ah_config_types::data_sources::ByteCount`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(untagged)]
    pub enum ByteCount {
        Bytes(u64),
        Text(String),
    }

    /// Minimal read budget for schema generation
    /// (mirrors `ah_config_types::data_sources::ReadBudgetConfig`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct ReadBudget {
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

    /// An endpoint's protocol
    /// (mirrors `ah_config_types::data_sources::EndpointProtocol`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub enum EndpointProtocol {
        Postgres,
        Mysql,
        Redis,
        Http,
        Grpc,
        Tls,
    }

    /// TLS on an endpoint's upstream connection
    /// (mirrors `ah_config_types::data_sources::UpstreamTlsMode`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub enum UpstreamTlsMode {
        Verify,
        Disable,
    }

    /// Whether a session may be granted a data source
    /// (mirrors `ah_config_types::data_sources::AgentAccess`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub enum AgentAccess {
        Never,
        Granted,
    }

    /// Minimal data-source section for schema generation
    /// (mirrors `ah_config_types::data_sources::DataSourceAccessConfig`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct DataSourceAccess {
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
        pub read_budget: Option<ReadBudget>,
        /// A directory source's path (`~` is the home directory). Directories
        /// only, and only from the user's own layers.
        pub path: Option<String>,
        /// Whether a granted directory may be exposed read-write (default
        /// `false`). Directories only.
        pub writable: Option<bool>,
        /// An endpoint's protocol (`postgres`, `http`, `grpc`, `tls`).
        /// Endpoints only, and only from the user's own layers.
        pub protocol: Option<EndpointProtocol>,
        /// Where an endpoint's broker connects, never a credential.
        /// Endpoints only, and only from the user's own layers.
        pub upstream: Option<String>,
        /// The credential the broker presents upstream, as a reference
        /// (`vault:<name>`), never a value. Endpoints only.
        pub credential: Option<String>,
        /// TLS on the broker's upstream connection. Endpoints only.
        pub upstream_tls: Option<UpstreamTlsMode>,
        /// An extra trust anchor (absolute path to a PEM file) for the
        /// upstream's certificate. Endpoints only.
        pub upstream_ca: Option<String>,
        /// For `http` and `grpc` endpoints: the header that carries the
        /// credential (default `authorization`).
        pub auth_header: Option<String>,
        /// Refuse every operation that may write (default `true`).
        /// Inspectable endpoints only (not `tls`).
        pub read_only: Option<bool>,
        /// Glob allowlist of the operations admitted without approval.
        /// Inspectable endpoints only.
        pub allowed_operations: Option<Vec<String>>,
        /// Let a human approve an operation outside the allowlist (default
        /// `false`). Inspectable endpoints only.
        pub allow_dynamic: Option<bool>,
    }

    /// The protocol a custom LLM provider speaks
    /// (mirrors `ah_config_types::custom_llm_providers::CustomLlmProviderApi`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub enum CustomLlmProviderApi {
        OpenaiCompatible,
        AnthropicCompatible,
    }

    /// Minimal custom LLM provider section for schema generation
    /// (mirrors `ah_config_types::custom_llm_providers::CustomLlmProviderConfig`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct CustomLlmProvider {
        /// The LLM API's base URL (`http://` or `https://`, no credentials, query
        /// or fragment).
        #[schemars(regex(pattern = r"^https?://[^/?#@\s]+(/[^?#\s]*)?$"))]
        pub base_url: String,
        /// The protocol it speaks.
        pub api: CustomLlmProviderApi,
    }

    /// The adapter that reads a history account (mirrors
    /// `ah_config_types::data_sources::history_accounts::HistoryPlatform`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub enum HistoryPlatform {
        Slack,
        SlackExport,
        DiscordExport,
        TelegramExport,
        WhatsappExport,
        Gmail,
        Outlook,
        Imap,
        Github,
        Gitlab,
        AppleMessages,
    }

    /// IMAP transport security (mirrors
    /// `ah_config_types::data_sources::history_accounts::ImapSecurity`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub enum ImapSecurity {
        Tls,
        None,
    }

    /// Minimal history account for schema generation (mirrors
    /// `ah_config_types::data_sources::history_accounts::HistoryAccountConfig`).
    /// Defined only by layers that may widen (SDS9).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct HistoryAccount {
        /// The adapter that reads the account.
        pub platform: Option<HistoryPlatform>,
        /// `vault:<name>`: the vault service credential the adapter signs in
        /// with; never a value.
        #[schemars(regex(pattern = r"^vault:[A-Za-z0-9][A-Za-z0-9._-]*$"))]
        pub credential: Option<String>,
        /// The provider's account id the credential must sign in as (an export
        /// or a local store: the account's name, required).
        pub account: Option<String>,
        /// The API base URL (https://, or http:// to a loopback host).
        pub api_base: Option<String>,
        /// The IMAP server's host name.
        pub host: Option<String>,
        /// The IMAP server's port (default 993).
        pub port: Option<u16>,
        /// IMAP transport security (tls, the default, or none on loopback).
        pub security: Option<ImapSecurity>,
        /// The IMAP login name.
        pub username: Option<String>,
        /// The IMAP mailboxes to read (default ["INBOX"]).
        pub mailboxes: Option<Vec<String>>,
        /// The GitHub repositories (owner/name) or GitLab projects (group/name)
        /// to read.
        pub repositories: Option<Vec<String>>,
        /// The export directory or file, or the local store.
        pub path: Option<String>,
        /// The author names that are the user in an export.
        pub self_names: Option<Vec<String>>,
        /// Pages one sync fetches at most (default 20).
        pub max_pages: Option<u32>,
    }

    /// Minimal step-up section for schema generation
    /// (mirrors `ah_config_types::data_sources::StepUpConfig`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct StepUp {
        /// The methods a user may step up with (default: all three).
        pub methods: Option<Vec<StepUpMethod>>,
        /// How long a step-up grant lasts (default `15m`, between `1m` and `12h`).
        pub lifetime: Option<String>,
    }

    /// Minimal screen activity section for schema generation
    /// (mirrors `ah_config_types::screen_activity::ScreenActivityConfig`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct ScreenActivity {
        /// While true, no capture building block reads the screen (default false).
        /// A repository or workspace layer may pause capture, never resume it.
        pub paused: Option<bool>,
        /// What the capture building blocks never capture, beyond the exclusions
        /// that are always on (secure text fields, private browser windows,
        /// capture-protected surfaces).
        pub exclusions: Option<ScreenActivityExclusions>,
    }

    /// Minimal screen activity exclusions for schema generation (mirrors
    /// `ah_config_types::screen_activity::ScreenActivityExclusionsConfig`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct ScreenActivityExclusions {
        /// Applications never captured: an application id, bundle id or
        /// application (X11 `WM_CLASS`) name, matched case-insensitively, `*`
        /// matching any run of characters.
        pub deny_apps: Option<Vec<String>>,
        /// Browser windows never captured, by URL: `host`, `host:port`,
        /// `host/path-prefix` or a full `scheme://host[:port][/path]`; a host
        /// covers its subdomains.
        pub deny_urls: Option<Vec<String>>,
    }

    /// Minimal remote LLM proxy section for schema generation
    /// (mirrors `ah_config_types::llm_proxy::LlmProxyConfig`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct LlmProxy {
        /// The remote LLM proxy's https:// origin (`llm-api-proxy serve-remote`).
        /// Setting it turns remote mode on for agent launches.
        #[schemars(regex(pattern = r"^https://[^/?#@\s]+/?$"))]
        pub url: Option<String>,
        /// The Agent Harbor server that issues this device's proxy token and
        /// vouches for the proxy's CA fingerprint: a [servers.<name>] catalog name
        /// or a server URL. Default: the server `ah login` resolves.
        #[schemars(length(min = 1))]
        pub server: Option<String>,
        /// Optional pin of the proxy CA certificate's fingerprint (hex SHA-256 of
        /// its DER encoding); it must agree with the fingerprint the server reports.
        #[schemars(regex(pattern = r"^[0-9A-Fa-f]{64}$"))]
        pub ca_sha256: Option<String>,
        /// Allow requesting a device or service proxy token from a server whose
        /// URL is plain http:// to a non-loopback host (default false).
        pub allow_plain_http: Option<bool>,
        /// For a hub `ah server start` runs: commit each usage record the
        /// remote proxy posts as a database row before answering (default
        /// false). Taken only from the layers the server's operator controls.
        pub persist_usage: Option<bool>,
        /// With persist-usage on, the days a stored usage record is kept after
        /// it was written (at least 1; default 30).
        #[schemars(range(min = 1))]
        pub usage_retention_days: Option<u32>,
        /// The root of the local capture directories, one per session
        /// (LLM-Request-Capture.md LRC-AREQ8): an absolute path. Default: the
        /// user's cache directory (~/.cache/agent-harbor/request-capture on
        /// Linux). Taken only from the layers the operator controls.
        #[schemars(regex(pattern = r"^(/|[A-Za-z]:[\\/]|\\\\)"))]
        pub capture_dir: Option<String>,
        /// The cap, in bytes, on the request bodies a session's capture
        /// directory keeps for the recorder's fallback; the oldest are evicted
        /// first, each logged (at least 1; default 2 GiB).
        #[schemars(range(min = 1))]
        pub capture_max_bytes: Option<u64>,
        /// The cap, in bytes, on every session's capture directory under the
        /// root together (LRC-AREQ9): past it each launch removes the oldest
        /// closed sessions' directories first, each logged, never a live one
        /// (at least 1; default 10 GiB).
        #[schemars(range(min = 1))]
        pub capture_total_max_bytes: Option<u64>,
        /// The days a closed session's capture directory is kept after its last
        /// write; the next launch removes it (at least 1; default 30).
        #[schemars(range(min = 1))]
        pub capture_retention_days: Option<u32>,
        /// Keep each request's whole body in the session's requests.jsonl and
        /// write the per-request plaintext/ files, for request fixtures
        /// (default false: metadata only, no per-request file).
        pub request_fixtures: Option<bool>,
        /// Agents (names as --agent takes them) that launch directly with the
        /// device's own login even when remote mode is on (default none).
        pub direct_agents: Option<Vec<String>>,
        /// What a remote-mode launch does when the proxy has no account for the
        /// agent (remote_proxy_no_account): fail (default) or direct.
        pub unserved_agents: Option<LlmProxyUnservedAgents>,
    }

    /// `llm-proxy.unserved-agents` values (mirrors
    /// `ah_config_types::llm_proxy::UnservedAgents`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub enum LlmProxyUnservedAgents {
        /// The launch fails.
        Fail,
        /// The launch falls back to a direct launch, announced on stderr.
        Direct,
    }

    /// Minimal breakage reports section for schema generation (mirrors
    /// `ah_config_types::breakage_reports::BreakageReportsConfig`). Every key is
    /// security-critical: a repository scope may turn reporting off, never on,
    /// and its endpoint is ignored.
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct BreakageReports {
        /// Send breakage reports to the Agent Harbor maintainers (default false).
        /// Set by `ah breakage-reports enable`, which also records consent; true
        /// without a consent receipt sends nothing.
        pub enabled: Option<bool>,
        /// Build, aggregate and log reports, but never send them (default false).
        pub dry_run: Option<bool>,
        /// The ingest endpoint (the report route). Honoured only from trusted
        /// scopes.
        pub endpoint: Option<String>,
        /// Subsystems allowed to report (default: every registered one); an
        /// untrusted scope may only remove entries.
        pub subsystems: Option<Vec<String>>,
    }

    /// `semantic-index.embedding-provider` values (mirrors
    /// `ah_config_types::semantic_index::EmbeddingProviderKind`).
    #[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub enum EmbeddingProviderKind {
        /// The local ONNX model, run in-process (the default).
        Local,
        /// An OpenAI-compatible embeddings endpoint named by `embedding-endpoint`
        /// in a trusted scope.
        OpenaiCompatible,
        /// No embeddings: keyword search only, and `ah search` says so.
        None,
    }

    /// Minimal Semantic Index section for schema generation (mirrors
    /// `ah_config_types::semantic_index::SemanticIndexConfig`).
    /// `embedding-endpoint` and the `embedding-api-key-*` references are
    /// honoured only from trusted scopes.
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct SemanticIndex {
        /// The index backend; only "sqlite" is implemented.
        pub backend: Option<String>,
        /// The index database, relative to the repository root.
        pub db_path: Option<String>,
        /// Where embeddings come from (default local).
        pub embedding_provider: Option<EmbeddingProviderKind>,
        /// The model: a local model name, or the model an endpoint is asked for.
        pub embedding_model: Option<String>,
        /// The model's vector dimension; required with an endpoint.
        pub embedding_dim: Option<u32>,
        /// The OpenAI-compatible API base URL. Honoured only from trusted scopes.
        pub embedding_endpoint: Option<String>,
        /// The environment variable holding the endpoint's bearer token.
        /// Honoured only from trusted scopes.
        pub embedding_api_key_env: Option<String>,
        /// The file holding the endpoint's bearer token. Honoured only from
        /// trusted scopes.
        pub embedding_api_key_file: Option<String>,
        /// The weight of keyword ranking in hybrid fusion (default 0.5).
        pub bm25_weight: Option<f64>,
        /// The weight of vector ranking in hybrid fusion (default 0.5).
        pub vector_weight: Option<f64>,
        /// Results `ah search` returns without --limit (default 10).
        pub max_results: Option<u32>,
        /// Words per chunk (default 512).
        pub chunk_size: Option<u32>,
        /// Words repeated between the windows of a long section (default 64).
        pub chunk_overlap: Option<u32>,
    }

    /// `repository-fetcher.filter` values (mirrors
    /// `ah_config_types::repository_fetcher::FetcherFilter`).
    #[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
    pub enum FetcherFilter {
        /// Commits and trees only; blobs fetched on demand
        /// (<https://git-scm.com/docs/partial-clone>).
        #[serde(rename = "blob:none")]
        BlobNone,
        /// Every object (full mirrors).
        #[serde(rename = "none")]
        None,
    }

    /// `repository-fetcher.mirror-location` values (mirrors
    /// `ah_config_types::repository_fetcher::FetcherMirrorLocation`).
    #[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    pub enum FetcherMirrorLocation {
        /// Daemon-owned bare mirrors.
        Daemon,
        /// The user's existing Reprobuild clone caches, with daemon-owned mirrors
        /// for the remotes that have none. Refused on a multi-tenant server.
        ReprobuildClones,
    }

    /// Minimal repository fetcher section for schema generation (mirrors
    /// `ah_config_types::repository_fetcher::RepositoryFetcherConfig`, field
    /// for field and with the same descriptions). Every key is
    /// security-critical (`TrustedScopesOnly`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct RepositoryFetcher {
        /// Background fetching (default on). Off: no rounds; the model keeps its
        /// last state, shown as not being refreshed.
        pub enabled: Option<bool>,
        /// Round interval of an active remote, a positive duration (default 5m on
        /// the daemon, 1m on a server).
        pub interval: Option<String>,
        /// Round interval of a dormant remote, a positive duration (default 1h).
        pub dormant_interval: Option<String>,
        /// How recently a checkout must have been used for its remotes to be
        /// active, a positive duration (default 7d).
        pub active_window: Option<String>,
        /// Rounds at once, at least 1 (default 4).
        #[schemars(range(min = 1))]
        pub max_concurrent: Option<u32>,
        /// Rounds at once against one host, at least 1 (default 2).
        #[schemars(range(min = 1))]
        pub max_per_host: Option<u32>,
        /// Kill a probe after this; also the longest wait for a Reprobuild pool's
        /// lock. A positive duration (default 60s).
        pub probe_timeout: Option<String>,
        /// Kill a fetch after this, a positive duration (default 10m).
        pub fetch_timeout: Option<String>,
        /// Longest wait after failures, a positive duration (default 1h).
        pub max_backoff: Option<String>,
        /// Partial-clone filter of daemon-owned mirrors (default blob:none on the
        /// daemon, none on a server).
        pub filter: Option<FetcherFilter>,
        /// Remotes (canonical form, e.g. github.com/org/*) or local paths never
        /// fetched (default none).
        pub exclude: Option<Vec<String>>,
        /// Delete a daemon-owned mirror (or, in a Reprobuild pool, the fetcher's
        /// own refs) whose remote has been out of the set this long. A positive
        /// duration (default 30d).
        pub mirror_retention: Option<String>,
        /// Where remotes are fetched: daemon-owned bare mirrors, or the user's
        /// existing Reprobuild clone caches (default daemon).
        pub mirror_location: Option<FetcherMirrorLocation>,
        /// The absolute path of the .../reprobuild/clones directory for
        /// reprobuild-clones (default: Reprobuild's cache-root resolution).
        pub reprobuild_clones_root: Option<String>,
    }

    /// Minimal badges section for schema generation (mirrors
    /// `ah_config_types::badges::BadgesConfig`, field for field and with the
    /// same descriptions). Both keys are security-critical
    /// (`TrustedScopesOnly`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct Badges {
        /// How often the periodic merge detector folds its candidates again,
        /// runs a full pass and retries undelivered observations; at least 10s
        /// (default 1m). A fetch that moves a watched remote is judged at once.
        pub merge_detector_interval: Option<String>,
        /// The oldest request the periodic merge detector watches, by when a
        /// session first opened it; positive and at most 90d (default 90d).
        pub merge_detector_lookback: Option<String>,
    }

    /// Whether a session popup link from `os` asks first (mirrors
    /// `ah_config_types::intents::SessionPopupFromLinks`).
    #[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case")]
    pub enum SessionPopupFromLinks {
        /// The popup opens with no confirmation (the operator's default, D3).
        #[default]
        Open,
        /// Agent Harbor asks before it opens the popup.
        Ask,
    }

    /// `[intents.from-links]`: how links from the operating system's URL handler
    /// and `ah open` are decided.
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct IntentsFromLinks {
        /// Whether a session popup link asks before it opens the popup
        /// (default `open`; `ask` turns a confirmation on).
        pub session_popup: Option<SessionPopupFromLinks>,
    }

    /// Minimal intents section for schema generation (mirrors
    /// `ah_config_types::intents::IntentsConfig`, field for field and with the
    /// same descriptions). Its one key is security-critical (`Ladder`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct Intents {
        /// `[intents.from-links]`.
        pub from_links: Option<IntentsFromLinks>,
    }

    /// Minimal VCS activity metrics section for schema generation (mirrors
    /// `ah_config_types::vcs_activity_metrics::VcsActivityMetricsConfig`,
    /// field for field and with the same descriptions). Every key is
    /// security-critical (`TrustedScopesOnly`).
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct VcsActivityMetrics {
        /// Count every author's commits and lines from the repository state
        /// fetcher's mirrors at all, the local `ah vcs-activity` report included
        /// (default false).
        pub enabled: Option<bool>,
        /// Repositories counted, as globs over their canonical form
        /// (github.com/org/*; `*` stays within one path component, `**` crosses
        /// them); default ["**"].
        pub include_repos: Option<Vec<String>>,
        /// Repositories never counted, as globs over their canonical form
        /// (default none).
        pub exclude_repos: Option<Vec<String>>,
        /// The most commits a pass reads (diffs), 1 to 100000 (default 2000); the
        /// rest wait for the next pass and are reported as backlog.
        #[schemars(range(min = 1, max = 100000))]
        pub max_commits_per_pass: Option<u32>,
        /// The least time between two passes, at least 10s (default 5m).
        pub min_pass_interval: Option<String>,
        /// The surfaces the series are exported to: "otlp", the daemon's OTLP
        /// exporter of [telemetry.otel] ("prometheus" is accepted once the
        /// daemon's Prometheus surface exists); default none, so nothing leaves
        /// the machine.
        pub export: Option<Vec<VcsActivityExportSurface>>,
        /// How often every exported series is recorded again, unchanged, so a
        /// Prometheus backend keeps it fresh: at least 5s and below 5m (default
        /// 60s).
        pub refresh_interval: Option<String>,
        /// The most per-author series exported (default 20000); past it whole
        /// (repository, author) pairs are dropped, least active first, and
        /// counted in ah_vcs_activity_series_dropped.
        #[schemars(range(min = 1))]
        pub max_series: Option<u32>,
        /// The author label of an author no registry entry names: "email" (the
        /// normalized email, the default), "other" (the one label _unresolved)
        /// or "drop" (not exported).
        pub unresolved_authors: Option<VcsActivityUnresolvedAuthors>,
        /// Author labels exported, as globs (`*` matches any characters);
        /// default ["*"].
        pub include_authors: Option<Vec<String>>,
        /// Author labels never exported, as globs (default none); their changes
        /// are still deduplicated against.
        pub exclude_authors: Option<Vec<String>>,
        /// The authors of the registry's configuration source, by author key
        /// (`[vcs-activity-metrics.authors.<key>]`): each with its display name,
        /// emails, OpenPGP and SSH signing keys and forge accounts. Configuration
        /// wins every conflict with the other sources.
        pub authors: Option<std::collections::BTreeMap<String, VcsActivityAuthorConfig>>,
        /// Ask GitHub and GitLab for the accounts and public signing keys of the
        /// authors counted and for the user's own verified emails, once a day
        /// and when a pass finds an unknown email (default false). The one part
        /// of VCS activity metrics that calls a network API; it takes effect
        /// only with enabled = true.
        pub forge_import: Option<bool>,
        /// The most requests one import run sends each forge, 1 to 5000 (default
        /// 100); a forge's rate-limit headers stop a run sooner.
        #[schemars(range(min = 1, max = 5000))]
        pub forge_import_max_requests: Option<u32>,
        /// The GitHub REST API base URL (default https://api.github.com); https,
        /// or http to a loopback host only.
        pub forge_import_github_api_url: Option<String>,
        /// The environment variable holding the GitHub import's token (a
        /// reference, never the token); without one the import is
        /// unauthenticated and skips the user's own emails.
        pub forge_import_github_token_env: Option<String>,
        /// The absolute path (or ~/ path) of the file holding the GitHub
        /// import's token.
        pub forge_import_github_token_file: Option<String>,
        /// The GitLab REST API base URL (default https://gitlab.com/api/v4);
        /// https, or http to a loopback host only.
        pub forge_import_gitlab_api_url: Option<String>,
        /// The environment variable holding the GitLab import's token (a
        /// reference, never the token).
        pub forge_import_gitlab_token_env: Option<String>,
        /// The absolute path (or ~/ path) of the file holding the GitLab
        /// import's token.
        pub forge_import_gitlab_token_file: Option<String>,
    }

    /// Mirrors `ah_config_types::vcs_activity_metrics::VcsActivityAuthorConfig`.
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct VcsActivityAuthorConfig {
        /// The author's name for display (`ah vcs-activity authors list`); never
        /// exported.
        pub display_name: Option<String>,
        /// The author's commit email addresses (matched trimmed and without
        /// regard to case, after the repository's .mailmap).
        pub emails: Option<Vec<String>>,
        /// The author's OpenPGP signing keys: a fingerprint (40 or 64 hex) or a
        /// 16-hex key id, with or without 0x and spaces.
        pub openpgp_keys: Option<Vec<String>>,
        /// The author's SSH signing keys, as SHA256: fingerprints (what
        /// `ssh-keygen -l` prints).
        pub ssh_keys: Option<Vec<String>>,
        /// The author's forge accounts: "github:<numeric id>", "gitlab:<numeric
        /// id>" (gitlab.com) or "gitlab:<host>:<numeric id>".
        pub forge_accounts: Option<Vec<String>>,
    }

    /// Mirrors `ah_config_types::vcs_activity_metrics::ExportSurface`.
    #[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "lowercase")]
    pub enum VcsActivityExportSurface {
        /// The daemon's OTLP exporter (`[telemetry.otel]`).
        Otlp,
        /// The daemon's Prometheus surface; refused until it exists (VAM-M5).
        Prometheus,
    }

    /// Mirrors `ah_config_types::vcs_activity_metrics::UnresolvedAuthors`.
    #[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "lowercase")]
    pub enum VcsActivityUnresolvedAuthors {
        /// The normalized email (`_invalid` for one outside RFC 5322 `atext`).
        Email,
        /// The one label `_unresolved`.
        Other,
        /// Not exported (still deduplicated against).
        Drop,
    }

    /// The root configuration schema
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case", deny_unknown_fields)]
    pub struct SchemaRoot {
        #[serde(flatten)]
        pub ui: UiRoot,
        pub repo: Option<RepoSection>,
        #[serde(default)]
        pub milestones: Option<super::milestones::MilestonesConfig>,
        #[serde(default, rename = "manager_agent")]
        #[schemars(schema_with = "super::manager::optional_manager_agent_schema")]
        pub manager_agent: Option<super::manager::ManagerAgentConfig>,
        #[serde(default, rename = "fleet_manager")]
        #[schemars(schema_with = "super::manager::optional_fleet_manager_schema")]
        pub fleet_manager: Option<super::manager::FleetManagerConfig>,
        #[serde(default)]
        pub server: Vec<Server>,
        #[serde(default)]
        pub fleet: Vec<Fleet>,
        #[serde(default, rename = "sandbox-profile")]
        pub sandbox_profile: Vec<LegacySandboxProfile>,
        #[serde(rename = "sandbox-profiles")]
        pub sandbox_profiles: Option<std::collections::BTreeMap<String, SandboxProfileBody>>,
        #[serde(rename = "execution-profiles")]
        pub execution_profiles: Option<std::collections::BTreeMap<String, ExecutionProfileBody>>,
        // Mirrors `SchemaRoot::starting_points`: the definition tables'
        // shape; their field-by-field refusals are `ah-named-starting-points`'s.
        #[serde(default, rename = "starting-points")]
        pub starting_points: Option<
            std::collections::BTreeMap<
                String,
                super::starting_point_definitions::StartingPointDefinitionBody,
            >,
        >,
        pub rendezvous: Option<Rendezvous>,
        pub sharing: Option<Sharing>,
        pub tui: Option<TuiSection>,
        // Mirrors `SchemaRoot::workspace_tools` (attributes included).
        #[serde(default, rename = "workspace-tools")]
        #[schemars(with = "super::workspace_tools::WorkspaceToolsConfig")]
        pub workspace_tools: Option<super::workspace_tools::WorkspaceToolsConfig>,
        #[serde(rename = "inbound-email")]
        pub inbound_email: Option<InboundEmail>,
        // Mirrors `SchemaRoot::inbound_policy` (attributes included).
        #[serde(default, rename = "inbound_policy")]
        pub inbound_policy: Option<Vec<super::inbound_policy::InboundPolicyEntry>>,
        // Mirrors `SchemaRoot::fleet_balance` (attributes included).
        #[serde(default, rename = "fleet-balance")]
        pub fleet_balance: Option<super::fleet_balance::FleetBalanceConfig>,
        pub history: Option<History>,
        pub import: Option<Import>,
        #[serde(rename = "data-sources")]
        pub data_sources: Option<std::collections::BTreeMap<String, DataSourceAccess>>,
        #[serde(rename = "history-accounts")]
        pub history_accounts: Option<std::collections::BTreeMap<String, HistoryAccount>>,
        #[serde(rename = "llm-providers")]
        pub llm_providers: Option<std::collections::BTreeMap<String, CustomLlmProvider>>,
        #[serde(rename = "step-up")]
        pub step_up: Option<StepUp>,
        #[serde(rename = "screen-activity")]
        pub screen_activity: Option<ScreenActivity>,
        #[serde(rename = "llm-proxy")]
        pub llm_proxy: Option<LlmProxy>,
        #[serde(rename = "breakage-reports")]
        pub breakage_reports: Option<BreakageReports>,
        #[serde(rename = "semantic-index")]
        pub semantic_index: Option<SemanticIndex>,
        #[serde(rename = "repository-fetcher")]
        pub repository_fetcher: Option<RepositoryFetcher>,
        pub badges: Option<Badges>,
        #[serde(rename = "vcs-activity-metrics")]
        pub vcs_activity_metrics: Option<VcsActivityMetrics>,
        pub intents: Option<Intents>,
        // Mirrors `SchemaRoot::agent_config` (attributes included).
        #[serde(default, rename = "agent-config")]
        #[schemars(with = "super::agent_config_schema::AgentConfigSection")]
        pub agent_config: Option<super::agent_config_schema::AgentConfigSection>,
        // Mirrors `SchemaRoot::plugin_host` exactly (attributes included).
        // `ah-plugin-host`'s `tests/layered_config.rs`
        // (`the_schema_and_the_specs_cover_exactly_the_knobs`) compares the
        // generated snapshot's table with the runtime `SchemaRoot`'s.
        #[serde(default, rename = "plugin-host")]
        pub plugin_host: Option<super::plugin_host::PluginHostPolicyConfig>,
        /// `[multiplexer.navigation]`, read into this key when its layer loads
        /// (`ah_config_types::multiplexer_navigation::normalize_layer`): the
        /// user's commands that focus a session's pane the multiplexer backend
        /// cannot reach. See
        /// `specs/Terminal-Multiplexers/TUI-Multiplexers-Overview.md` § External
        /// focus commands.
        #[serde(default, rename = "multiplexer-navigation")]
        pub multiplexer_navigation: Option<super::multiplexer_navigation::MultiplexerNavigation>,
        #[serde(default)]
        pub enforced: Vec<String>,
    }
}

fn main() {
    // Generate schema from SchemaRoot with inlined subschemas for cleaner output
    let settings =
        schemars::r#gen::SchemaSettings::draft2019_09().with(|s| s.inline_subschemas = true);
    let r#gen = settings.into_generator();
    let root_schema = r#gen.into_root_schema_for::<schema::SchemaRoot>();
    let mut generated = serde_json::to_value(root_schema).unwrap();
    // The 18 agent tables share their per-agent forms; written once
    // (`schema_gate::factor_agent_forms`, SAC-M12).
    schema_gate::factor_agent_forms(&mut generated);

    // Read expected schema if it exists
    let manifest_dir = env::var("CARGO_MANIFEST_DIR").unwrap();
    let expected_path = Path::new(&manifest_dir)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("specs")
        .join("config.schema.expected.json");

    // Verify — never silently rewrite. `specs/config.schema.expected.json` is
    // tracked, and a build script that edits a tracked file makes every
    // cargo-invoking pre-commit hook a potential source of
    // "files were modified by this hook".
    //
    // `AH_UPDATE_GENERATED=1` (i.e. `just regen-config-schema`) is the
    // deliberate regeneration path.
    let update = env::var_os(schema_gate::UPDATE_ENV_VAR).is_some_and(|value| !value.is_empty());
    match schema_gate::verify_or_update(&expected_path, generated, update) {
        Ok(schema_gate::GateOutcome::Verified) => {}
        Ok(schema_gate::GateOutcome::Regenerated) => {
            println!(
                "cargo:warning=regenerated {}",
                schema_gate::EXPECTED_SCHEMA_PATH
            );
        }
        Ok(schema_gate::GateOutcome::SkippedOutsideRepository) => {
            // A vendored or packaged copy of this crate does not ship `specs/`.
            // Building it must still work; there is simply nothing to verify.
        }
        Err(message) => {
            // Cargo surfaces a build script's stderr verbatim under
            // "--- stderr" when it exits non-zero, which keeps the message
            // readable. A panic would bury it in backtrace noise instead.
            eprintln!("\n{message}");
            std::process::exit(1);
        }
    }

    println!("cargo:rerun-if-changed=src/schema.rs");
    println!("cargo:rerun-if-changed=src/schema_gate.rs");
    println!("cargo:rerun-if-changed=../ah-config-types/src/plugin_host.rs");
    println!("cargo:rerun-if-changed=../ah-config-types/src/manager.rs");
    println!("cargo:rerun-if-changed=../ah-config-types/src/status_bar_gutter.rs");
    println!("cargo:rerun-if-changed=../ah-config-types/src/multiplexer_navigation.rs");
    println!("cargo:rerun-if-changed=../ah-config-types/src/workspace_tools.rs");
    println!("cargo:rerun-if-changed=../ah-config-types/src/agent_config/schema.rs");
    println!("cargo:rerun-if-changed={}", expected_path.display());
    // Without this, toggling the variable would not re-run the build script and
    // `just regen-config-schema` would be a silent no-op on an up-to-date build.
    println!("cargo:rerun-if-env-changed={}", schema_gate::UPDATE_ENV_VAR);
}
