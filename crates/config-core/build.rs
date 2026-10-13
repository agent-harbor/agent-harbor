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
        pub service_base_url: Option<String>,
    }

    /// Minimal repo section for schema generation
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
    #[serde(rename_all = "kebab-case")]
    pub struct RepoSection {
        pub supported_agents: Option<SupportedAgents>,
        #[serde(default)]
        pub init: RepoInit,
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

    /// The root configuration schema
    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(rename_all = "kebab-case")]
    #[serde(deny_unknown_fields)]
    pub struct SchemaRoot {
        #[serde(flatten)]
        pub ui: UiRoot,
        pub repo: Option<RepoSection>,
        #[serde(default)]
        pub server: Vec<Server>,
        #[serde(default)]
        pub fleet: Vec<Fleet>,
        #[serde(default, rename = "sandbox-profile")]
        pub sandbox_profile: Vec<LegacySandboxProfile>,
        #[serde(rename = "sandbox-profiles")]
        pub sandbox_profiles: Option<std::collections::BTreeMap<String, SandboxProfileBody>>,
        pub rendezvous: Option<Rendezvous>,
        pub sharing: Option<Sharing>,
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
    let generated = serde_json::to_value(root_schema).unwrap();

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
    println!("cargo:rerun-if-changed={}", expected_path.display());
    // Without this, toggling the variable would not re-run the build script and
    // `just regen-config-schema` would be a silent no-op on an up-to-date build.
    println!("cargo:rerun-if-env-changed={}", schema_gate::UPDATE_ENV_VAR);
}
