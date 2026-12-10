// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration integration for credentials management

use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;

/// The account selection strategy (`credentials.selection-strategy`). It is
/// defined beside the configuration schema so the schema that validates a
/// layer and [`CredentialsConfig`], which reads it, share one closed set.
pub use ah_config_types::llm_policy::SelectionStrategy;

/// The narrow, CRED-AREQ10 override that lets a process identified as a
/// test/automation harness ([`ah_domain_types::test_harness::under_test_harness`])
/// resolve [`CredentialsConfig::storage_dir`]'s OS-default fallback anyway.
///
/// Named with the same leading-underscore "internal, unsupported hook"
/// convention as [`ah_core`]'s `_AH_TEST_HOME` (see that module's doc comment):
/// production code must never set it, and no test's ambient environment sets
/// it by accident. It is deliberately a *second* variable rather than an
/// overload of an existing one (`AH_HOME`, `_AH_TEST_HOME`) — those name an
/// isolated directory to use *instead of* the real store, which is the normal,
/// safe way to isolate a test. This one instead says "yes, I specifically mean
/// the real on-device store", so it must not be satisfiable by merely setting
/// `AH_HOME` to some truthy-looking value.
pub const REAL_CREDENTIAL_STORE_TEST_OVERRIDE_ENV: &str = "_AH_ALLOW_REAL_CREDENTIAL_STORE_IN_TEST";

/// The exact value [`REAL_CREDENTIAL_STORE_TEST_OVERRIDE_ENV`] must hold for
/// the override to take effect. A bare "1"/"true"/presence check would be
/// exactly the kind of flag a test's ambient environment (or a copy-pasted
/// `.env` file) sets without anyone meaning it; requiring this exact sentinel
/// — mirroring `ah_mux::tmux::resolve_tmux_socket`'s `TMUX_TEST_SOCKET`
/// exact-value/prefix check for the same reason — makes it something a caller
/// can only produce by reading this constant or this doc comment.
pub const REAL_CREDENTIAL_STORE_TEST_OVERRIDE_SENTINEL: &str =
    "i-mean-the-real-on-device-credential-store";

/// Whether the [`REAL_CREDENTIAL_STORE_TEST_OVERRIDE_ENV`] override is active.
fn real_credential_store_test_override_active() -> bool {
    real_credential_store_test_override_active_with(|name| std::env::var(name).ok())
}

/// [`real_credential_store_test_override_active`] with an injected lookup, so
/// the guard's unit tests do not depend on process-global environment state.
fn real_credential_store_test_override_active_with(env: impl Fn(&str) -> Option<String>) -> bool {
    env(REAL_CREDENTIAL_STORE_TEST_OVERRIDE_ENV).as_deref()
        == Some(REAL_CREDENTIAL_STORE_TEST_OVERRIDE_SENTINEL)
}

/// Credentials-related configuration section
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, Default)]
#[serde(rename_all = "kebab-case")]
pub struct CredentialsConfig {
    /// Custom storage path for credentials directory. A relative path is
    /// relative to [`Self::base_config_dir`], not to the working directory.
    /// If not set, uses the standard config directory
    pub storage_path: Option<PathBuf>,

    /// Default accounts to use when no account is specified
    /// Maps agent type to account identifier
    #[serde(default)]
    pub default_accounts: std::collections::HashMap<String, String>,

    /// Auto-verification settings
    #[serde(default)]
    pub auto_verify: AutoVerifyConfig,

    /// Usage-limit refresh settings for browser-backed provider telemetry
    #[serde(default)]
    pub usage_refresh: UsageRefreshConfig,

    /// Cryptography tunables (Argon2 + cache TTL)
    #[serde(default)]
    pub crypto: CryptoTunables,

    /// Strategy for selecting credentials when multiple accounts are available.
    /// Options: "default", "round-robin", "highest-limit"
    #[serde(default)]
    pub selection_strategy: SelectionStrategy,

    /// Enable automatic credential switching in the proxy on 401/403/429 errors.
    /// When enabled, the proxy will try alternate credentials before failing.
    /// This provides defense-in-depth alongside selection strategies.
    #[serde(default)]
    pub proxy_auto_switch: bool,

    /// `[credentials.selection]`: the scored selection's operator settings,
    /// all of which the local launcher reads: the cap on live sessions per
    /// account ([`Self::selection_weights`]) and the overdue boost's
    /// depletion target, time constant and scale
    /// ([`Self::overdue_boost_settings`]). Filled from the resolved
    /// configuration by [`selection_config_from_resolved`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<CredentialSelectionConfig>,

    /// `[credentials.minting]`: which accounts this device's daemon may mint
    /// a credential in unattended (`on-demand-accounts`,
    /// `specs/Vault-Account-Credentials-Operations.md` § Minting a credential
    /// in an existing account, decision Q85).
    #[serde(default)]
    pub minting: crate::vault_account::MintingConfig,

    /// `[credentials.passkey-import]` and `[credentials.passkey-unattended]`
    /// (`specs/Passkey-Credential-Importer.md` § Policy; PCI-M1), flattened so
    /// the two tables stay where the spec puts them.
    #[serde(flatten)]
    pub passkey: PasskeySettings,

    /// Base configuration directory (resolved by config-core)
    /// This is set when extracting from resolved configuration
    #[serde(skip)]
    pub base_config_dir: Option<PathBuf>,

    /// Override for AH_HOME (used for testing to avoid environment conflicts)
    #[serde(skip)]
    pub ah_home_override: Option<PathBuf>,
}

/// The passkey keys of `[credentials]` as the reader sees them, after the
/// trusted-layer floor.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct PasskeySettings {
    /// `[credentials.passkey-import]`: whether the passkey importer may run.
    /// Off by default; a value from an untrusted layer is ignored.
    #[serde(default)]
    pub passkey_import: PasskeyImportSettings,

    /// `[credentials.passkey-unattended]`: per provider, whether the
    /// vault-backed authenticator may sign an unattended login (decision 5).
    /// Every provider is off by default; a value from an untrusted layer is
    /// ignored.
    #[serde(default)]
    pub passkey_unattended: std::collections::BTreeMap<String, bool>,

    /// One line per passkey key whose untrusted value the policy floor
    /// ignored, naming the key and the layer and never the value. The passkey
    /// commands print these: the operator must learn that a project tried to
    /// enable a feature only they may enable.
    #[serde(skip)]
    pub floor_notices: Vec<String>,
}

/// `[credentials.passkey-import]` as the reader sees it.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct PasskeyImportSettings {
    /// `credentials.passkey-import.enabled` (default `false`).
    #[serde(default)]
    pub enabled: bool,
}

/// Auto-verification configuration
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, Default)]
#[serde(rename_all = "kebab-case")]
pub struct AutoVerifyConfig {
    /// Whether to verify credentials on startup
    #[serde(default)]
    pub on_start: bool,

    /// Interval for background verification (in seconds)
    /// None means no background verification
    pub interval: Option<u64>,
}

/// Browser-backed usage telemetry refresh configuration.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct UsageRefreshConfig {
    /// Whether unattended browser usage refresh is enabled. Also accepts
    /// `"true"`/`"false"`, which `ah config <key> <value>` writes (the
    /// configuration schema, `ah_config_types::account_limits`, admits both).
    #[serde(default, deserialize_with = "deserialize_flag")]
    pub enabled: bool,

    /// Refresh interval in seconds. Defaults to 30 minutes. Also accepts the
    /// configuration duration syntax as a string (`"1800"`, `"30m"`); a value
    /// that is not a duration reads as the default rather than failing the
    /// whole `[credentials]` section.
    #[serde(
        default = "UsageRefreshConfig::default_interval_seconds",
        deserialize_with = "deserialize_interval_seconds"
    )]
    pub interval_seconds: u64,
}

impl Default for UsageRefreshConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_seconds: Self::default_interval_seconds(),
        }
    }
}

impl UsageRefreshConfig {
    pub const fn default_interval_seconds() -> u64 {
        30 * 60
    }
}

/// `credentials.usage-refresh.enabled` as a boolean or its string spelling.
fn deserialize_flag<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    ah_config_types::account_limits::ConfigFlag::deserialize(deserializer).map(|flag| flag.value())
}

/// `credentials.usage-refresh.interval-seconds` as whole seconds or a duration
/// string; an invalid string is the default interval.
fn deserialize_interval_seconds<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<u64, D::Error> {
    let value = ah_config_types::account_limits::ConfigDurationValue::deserialize(deserializer)?;
    Ok(value
        .duration()
        .map(|duration| duration.as_secs())
        .unwrap_or_else(|_| UsageRefreshConfig::default_interval_seconds()))
}

/// The per-layer history of one floored `[credentials]` key, lowest
/// precedence first, as the policy floor's values: `storage-path` as text,
/// `on-demand-accounts` as a list, the `[credentials.crypto]` costs as
/// counts. An explicit `null` declares an absence and is skipped, and a value
/// of the wrong shape (which the schema refuses before this) is skipped too,
/// so it can never pose as a request.
fn credential_key_history(
    key: ah_config_types::policy_floor::SecurityCriticalKey,
    provenance: &config_core::provenance::Provenance,
) -> Vec<(
    ah_config_types::policy_floor::ScopeRef,
    ah_config_types::policy_floor::SecurityValue,
)> {
    credential_path_history(key, key.dotted(), provenance)
}

/// [`credential_key_history`] for one concrete spelling of `key`: a templated
/// key (`credentials.passkey-unattended.*`) has one history per concrete path
/// (`credentials.passkey-unattended.chatgpt`).
fn credential_path_history(
    key: ah_config_types::policy_floor::SecurityCriticalKey,
    path: &str,
    provenance: &config_core::provenance::Provenance,
) -> Vec<(
    ah_config_types::policy_floor::ScopeRef,
    ah_config_types::policy_floor::SecurityValue,
)> {
    use ah_config_types::policy_floor::{Monotonicity, SecurityValue};
    use serde_json::Value as Json;

    let Some(changes) = provenance.changes.get(path) else {
        return Vec::new();
    };
    changes
        .iter()
        .filter_map(|(scope, value)| {
            let value = match (key.lattice(), value) {
                (_, Json::Null) => return None,
                (Monotonicity::AtLeast, Json::Number(number)) => {
                    SecurityValue::Count(number.as_u64()?)
                }
                (Monotonicity::TrustedScopesOnly, Json::String(text)) => SecurityValue::text(text),
                (Monotonicity::TrustedScopesOnly, Json::Bool(flag)) => SecurityValue::Bool(*flag),
                (Monotonicity::TrustedScopesOnly, Json::Array(items)) => SecurityValue::List(
                    items.iter().filter_map(|item| item.as_str().map(str::to_owned)).collect(),
                ),
                _ => return None,
            };
            Some((provenance.policy_scope_ref(*scope), value))
        })
        .collect()
}

/// Log what the policy floor did to one `[credentials]` key: the scope and the
/// key, never the value (a path or an account list is the user's data).
fn report_floor(
    key: ah_config_types::policy_floor::SecurityCriticalKey,
    constraint: &ah_config_types::policy_floor::Constraint,
) {
    tracing::warn!(
        key = key.dotted(),
        constraint = ?constraint,
        "[credentials] value from an untrusted configuration scope ignored or clamped by the \
         policy floor; `ah config --explain-security` shows it"
    );
}

/// Cryptography tuning options surfaced via config
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct CryptoTunables {
    /// Argon2 memory cost in KiB (default 64 MiB)
    #[serde(default = "CryptoTunables::default_memory_kib")]
    pub memory_kib: u32,

    /// Argon2 iterations/time cost (default 3)
    #[serde(default = "CryptoTunables::default_iterations")]
    pub iterations: u32,

    /// Argon2 parallelism (lanes) (default 1)
    #[serde(default = "CryptoTunables::default_parallelism")]
    pub parallelism: u32,

    /// Session cache TTL in seconds (default 900s = 15m)
    #[serde(default = "CryptoTunables::default_cache_ttl_secs")]
    pub cache_ttl_secs: u64,
}

impl Default for CryptoTunables {
    fn default() -> Self {
        Self {
            memory_kib: crate::crypto::DEFAULT_MEMORY_KIB,
            iterations: crate::crypto::DEFAULT_ITERATIONS,
            parallelism: crate::crypto::DEFAULT_PARALLELISM,
            cache_ttl_secs: crate::crypto::DEFAULT_CACHE_TTL.as_secs(),
        }
    }
}

impl CryptoTunables {
    const fn default_memory_kib() -> u32 {
        crate::crypto::DEFAULT_MEMORY_KIB
    }
    const fn default_iterations() -> u32 {
        crate::crypto::DEFAULT_ITERATIONS
    }
    const fn default_parallelism() -> u32 {
        crate::crypto::DEFAULT_PARALLELISM
    }
    const fn default_cache_ttl_secs() -> u64 {
        crate::crypto::DEFAULT_CACHE_TTL.as_secs()
    }
}

impl CredentialsConfig {
    /// Set the base configuration directory (resolved by config-core)
    pub fn with_base_config_dir(mut self, base_dir: PathBuf) -> Self {
        self.base_config_dir = Some(base_dir);
        self
    }

    /// Extract credentials config from resolved config-core configuration
    pub fn from_resolved_config(
        resolved_json: &serde_json::Value,
        provenance: &config_core::provenance::Provenance,
        base_config_dir: PathBuf,
    ) -> crate::error::Result<Self> {
        use config_core::extract::get_at;

        // Try to extract the credentials section
        let mut config: CredentialsConfig =
            get_at(resolved_json, "credentials").unwrap_or_else(|_| CredentialsConfig::default());

        // Set the base config directory from config-core resolution
        config.base_config_dir = Some(base_config_dir);

        config.apply_trust_floor(provenance);

        Ok(config)
    }

    /// Apply the monotonic policy floor to the `[credentials]` keys an
    /// untrusted scope must not set (decided 2026-11-16,
    /// `issues/2026-10-27-repository-configuration-can-redirect-the-credential-registry-and-weaken-its-encryption.org`;
    /// `specs/Configuration.md` § "Security-critical keys and the monotonic
    /// policy floor"):
    ///
    /// - `storage-path` and `[credentials.minting] on-demand-accounts` are
    ///   honoured only from trusted scopes. An untrusted value is replaced by
    ///   the highest-precedence trusted one, or by none.
    /// - `[credentials.crypto]` `memory-kib`, `iterations` and `parallelism`
    ///   may only be raised by an untrusted scope: a lower value is clamped
    ///   to the strictest trusted value, or to the default.
    ///
    /// The merged JSON already holds the winning layer's value, so this
    /// replaces only what the floor changed, reading each key's per-layer
    /// history from `provenance`. `ah config --explain-security` reports the
    /// same keys through [`ah_config_types::policy_floor::SecurityCriticalKey`].
    fn apply_trust_floor(&mut self, provenance: &config_core::provenance::Provenance) {
        use ah_config_types::policy_floor::{
            Constraint, SecurityCriticalKey as Key, SecurityValue, apply_scope_floor,
        };

        let floor = |key: Key| -> Option<(Option<SecurityValue>, Constraint)> {
            let history = credential_key_history(key, provenance);
            if history.is_empty() {
                return None;
            }
            let (effective, constraint) =
                apply_scope_floor(&ah_config_types::policy_floor::KeyRequest { key, history });
            (constraint != Constraint::Honoured).then_some((effective, constraint))
        };

        if let Some((effective, constraint)) = floor(Key::CredentialsStoragePath) {
            self.storage_path = match effective {
                Some(SecurityValue::Text(path)) => Some(PathBuf::from(path)),
                _ => None,
            };
            report_floor(Key::CredentialsStoragePath, &constraint);
        }
        if let Some((effective, constraint)) = floor(Key::CredentialsMintingOnDemandAccounts) {
            self.minting.on_demand_accounts = match effective {
                Some(SecurityValue::List(accounts)) => accounts,
                _ => Vec::new(),
            };
            report_floor(Key::CredentialsMintingOnDemandAccounts, &constraint);
        }
        self.apply_passkey_trust_floor(provenance);
        for (key, field) in [
            (Key::CredentialsCryptoMemoryKib, &mut self.crypto.memory_kib),
            (
                Key::CredentialsCryptoIterations,
                &mut self.crypto.iterations,
            ),
            (
                Key::CredentialsCryptoParallelism,
                &mut self.crypto.parallelism,
            ),
        ] {
            if let Some((effective, constraint)) = floor(key) {
                if let Some(SecurityValue::Count(count)) = effective {
                    *field = u32::try_from(count).unwrap_or(u32::MAX);
                }
                report_floor(key, &constraint);
            }
        }
    }

    /// The trusted-layer floor of the two passkey keys
    /// (`specs/Passkey-Credential-Importer.md` § Policy, "Enabling": a project
    /// configuration cannot turn them on for a user who did not; PCI-M1).
    ///
    /// Each concrete path is floored on its own history: the importer's one
    /// key, and every `credentials.passkey-unattended.<provider>` any layer
    /// wrote. An untrusted layer's value is replaced by the highest trusted
    /// layer's, or by the default (`false`) when no trusted layer set one, and
    /// a notice naming the key and the layer is kept for the passkey commands
    /// to print.
    fn apply_passkey_trust_floor(&mut self, provenance: &config_core::provenance::Provenance) {
        use ah_config_types::policy_floor::{
            Constraint, KeyRequest, SecurityCriticalKey as Key, SecurityValue, apply_scope_floor,
        };

        let mut floor_path = |key: Key, path: &str| -> Option<bool> {
            let history = credential_path_history(key, path, provenance);
            if history.is_empty() {
                return None;
            }
            let (effective, constraint) = apply_scope_floor(&KeyRequest { key, history });
            if constraint == Constraint::Honoured {
                return None;
            }
            report_floor(key, &constraint);
            if let Constraint::UntrustedValueIgnored { by_scope, .. } = &constraint {
                self.passkey.floor_notices.push(format!(
                    "`{path}` set by the {by_scope} configuration layer is ignored: only a \
                     trusted layer (your personal configuration) may enable passkey import or \
                     unattended passkey sign-in"
                ));
            }
            Some(matches!(effective, Some(SecurityValue::Bool(true))))
        };

        let import_path = crate::passkey::policy::PASSKEY_IMPORT_ENABLED_KEY;
        let import_floored = floor_path(Key::CredentialsPasskeyImportEnabled, import_path);
        let prefix = format!("{}.", crate::passkey::policy::PASSKEY_UNATTENDED_TABLE);
        let provider_paths: Vec<String> = provenance
            .changes
            .keys()
            .filter(|path| {
                ah_config_types::policy_floor::passkey_unattended_key(path).is_some()
                    && path.starts_with(&prefix)
            })
            .cloned()
            .collect();
        let mut provider_floored = Vec::new();
        for path in provider_paths {
            if let Some(value) = floor_path(Key::CredentialsPasskeyUnattended, &path) {
                provider_floored.push((path[prefix.len()..].to_owned(), value));
            }
        }

        if let Some(enabled) = import_floored {
            self.passkey.passkey_import.enabled = enabled;
        }
        for (provider, enabled) in provider_floored {
            if enabled {
                self.passkey.passkey_unattended.insert(provider, true);
            } else {
                self.passkey.passkey_unattended.remove(&provider);
            }
        }
    }

    /// The passkey policy this configuration decides with (PCI-M1).
    pub fn passkey_policy(&self) -> crate::passkey::policy::PasskeyPolicy {
        crate::passkey::policy::PasskeyPolicy {
            import_enabled: self.passkey.passkey_import.enabled,
            unattended: self.passkey.passkey_unattended.clone(),
        }
    }

    /// Get the credentials storage directory path
    /// Precedence: storage_path > AH_HOME > base_config_dir > dirs::config_dir
    ///
    /// # CRED-AREQ10: the fourth priority is guarded
    ///
    /// The fourth priority below is the OS-default, on-device credential
    /// store (`specs/Credentials-Management.md` § Storage Structure):
    /// `~/.config/agent-harbor/credentials` on Linux,
    /// `~/Library/Application Support/agent-harbor/credentials` on macOS. It is
    /// reached only when **none** of `storage_path`, `ah_home_override`,
    /// `AH_HOME`, nor `base_config_dir` were supplied — i.e. nothing, isolated
    /// or not, informed this resolution at all. An ad-hoc or test-harness
    /// invocation that constructs `CredentialsConfig::default()` and calls
    /// `storage_dir()` straight away (skipping the config-core resolution
    /// every real `ah` command performs) lands exactly here. That is the
    /// shape of the incident CRED-AREQ10 exists to catch: a non-interactive
    /// automated process wrote placeholder accounts into two fleet devices'
    /// real credential stores because nothing redirected it away from this
    /// branch. See [`real_credential_store_test_override_active`] for the
    /// narrow escape hatch and [`ah_domain_types::test_harness`] for the
    /// detection this reuses rather than re-deriving.
    pub fn storage_dir(&self) -> Result<PathBuf, crate::Error> {
        // First priority: explicit storage path from config. A relative one
        // names a directory relative to the configuration directory
        // (`specs/Credentials-Management.md` § Credential Storage Settings),
        // never to the process's working directory: two `ah` commands started
        // from different directories must open the same registry, and one
        // started inside a repository must not read or write credential files
        // in its working tree.
        if let Some(custom_path) = &self.storage_path {
            return Ok(self.resolve_storage_path(custom_path));
        }

        // Second priority: AH_HOME environment variable (or test override)
        // Note: ah_home_override is for testing, AH_HOME is the real environment variable
        if let Some(ah_home_override) = &self.ah_home_override {
            return Ok(ah_home_override.join("credentials"));
        }
        if let Ok(ah_home) = std::env::var("AH_HOME") {
            return Ok(PathBuf::from(ah_home).join("credentials"));
        }

        // Third priority: base config directory from config-core resolution
        if let Some(base_dir) = &self.base_config_dir {
            return Ok(base_dir.join("credentials"));
        }

        // Fourth priority: fallback to the real, on-device OS-default
        // directory. CRED-AREQ10: refuse, loudly, when this process can be
        // identified as a test/automation harness rather than an interactive
        // human invocation, unless the narrow override says this is deliberate.
        // A silent redirect to some substitute directory here would hide the
        // exact defect class this guard exists to catch — a caller that never
        // isolated itself in the first place — from whoever wrote the harness,
        // so this fails the call instead.
        if ah_domain_types::test_harness::under_test_harness()
            && !real_credential_store_test_override_active()
        {
            return Err(crate::Error::Config(format!(
                "refusing to resolve the OS-default on-device credential store \
                 (~/.config/agent-harbor/credentials or its platform equivalent) from what \
                 looks like a test/automation harness (CRED-AREQ10, specs/Credential-Automation.md). \
                 Nothing isolated this call: set `credentials.storage-path`, `AH_HOME`, or pass a \
                 resolved base config directory so the real on-device store is never touched by an \
                 unattended run. If this run genuinely means to use the real on-device store, set \
                 `{REAL_CREDENTIAL_STORE_TEST_OVERRIDE_ENV}={REAL_CREDENTIAL_STORE_TEST_OVERRIDE_SENTINEL}`."
            )));
        }

        let base_dir = dirs::config_dir().ok_or_else(|| {
            crate::Error::Config("Could not determine config directory".to_string())
        })?;
        Ok(base_dir.join("agent-harbor").join("credentials"))
    }

    /// `storage-path` as [`Self::storage_dir`] uses it: an absolute path as
    /// written, a relative one joined to [`Self::base_config_dir`].
    ///
    /// Without a configuration directory (a `CredentialsConfig` built by hand
    /// rather than by [`Self::from_resolved_config`] or
    /// [`Self::with_base_config_dir`]) there is nothing to resolve a relative
    /// path against, and it is returned as written, as before.
    fn resolve_storage_path(&self, storage_path: &std::path::Path) -> PathBuf {
        match &self.base_config_dir {
            Some(base_dir) if storage_path.is_relative() => base_dir.join(storage_path),
            _ => storage_path.to_path_buf(),
        }
    }

    /// Get the accounts.toml file path
    pub fn accounts_file(&self) -> Result<PathBuf, crate::Error> {
        Ok(self.storage_dir()?.join("accounts.toml"))
    }

    /// Get the keys directory path
    pub fn keys_dir(&self) -> Result<PathBuf, crate::Error> {
        Ok(self.storage_dir()?.join("keys"))
    }

    /// Get the temp directory path
    pub fn temp_dir(&self) -> Result<PathBuf, crate::Error> {
        Ok(self.storage_dir()?.join("temp"))
    }

    /// Get the rotation state file path for tracking round-robin selection indices.
    ///
    /// This file stores per-agent rotation indices that persist across process restarts,
    /// enabling round-robin credential selection to continue from where it left off.
    pub fn rotation_state_file(&self) -> Result<PathBuf, crate::Error> {
        Ok(self.storage_dir()?.join("rotation-state.toml"))
    }

    /// The scored selection's base weights under the configured
    /// `[credentials.selection] max-concurrent-per-account`
    /// ([`crate::PolicyWeights::with_configured_cap`], the same function the
    /// proxy host uses, `MAS-INV7`).
    pub fn selection_weights(&self) -> crate::PolicyWeights {
        crate::PolicyWeights::with_configured_cap(
            self.selection
                .as_ref()
                .and_then(|selection| selection.max_concurrent_per_account),
        )
    }

    /// The overdue boost's operator settings of `[credentials.selection.overdue-boost]`
    /// (`MAS-AREQ7`): the defaults when unset, an error naming the key when the
    /// table cannot be used.
    pub fn overdue_boost_settings(
        &self,
    ) -> Result<crate::OverdueBoostSettings, crate::OverdueSettingsError> {
        crate::OverdueBoostSettings::from_config(
            self.selection.as_ref().and_then(|selection| selection.overdue_boost.as_ref()),
        )
    }

    /// Get the default account for a given agent type
    pub fn default_account_for_agent(&self, agent: &str) -> Option<&str> {
        self.default_accounts.get(agent).map(|s| s.as_str())
    }

    /// Build KDF parameters from tunables, generating a fresh salt.
    pub fn kdf_params(&self) -> crate::error::Result<crate::crypto::KdfParams> {
        crate::crypto::KdfParams::new(
            self.crypto.memory_kib,
            self.crypto.iterations,
            self.crypto.parallelism,
            None,
        )
    }

    /// Build a key cache honoring configured TTL
    pub fn key_cache(&self) -> crate::crypto::KeyCache {
        crate::crypto::KeyCache::with_ttl(std::time::Duration::from_secs(
            self.crypto.cache_ttl_secs,
        ))
    }
}

// ===========================================================================
// RAR2: repository-scoped LLM provider/account policy
// ===========================================================================

pub use crate::routing::{
    ConfiguredAccount, GovernedRepo, RepoMatchSubject, RepoPolicyLayer, RoutingLayer,
    RuleEvaluationError,
};
/// The `[credentials.selection]` table of a resolved configuration document
/// (`credentials` -> `selection`), the shared extraction both the local
/// launcher and any other reader of the resolved JSON use (`MAS-INV7`).
///
/// `None` when the table is absent. A table that does not parse as
/// [`CredentialSelectionConfig`] is reported with a warning that names the
/// table and never quotes a value of the file, and also yields `None`, so the
/// shipped defaults apply, exactly as at the proxy host.
pub fn selection_config_from_resolved(
    resolved: &serde_json::Value,
) -> Option<CredentialSelectionConfig> {
    let table = resolved.get("credentials")?.get("selection")?;
    match serde_json::from_value::<CredentialSelectionConfig>(table.clone()) {
        Ok(selection) => Some(selection),
        Err(_) => {
            tracing::warn!(
                "[credentials.selection] of the configuration is invalid; \
                 using the default cap and overdue-boost settings"
            );
            None
        }
    }
}

pub use ah_config_types::llm_policy::{
    CloakingMode, CredentialInterventionsConfig, CredentialRoutingConfig, CredentialRoutingRule,
    CredentialSelectionConfig, CredentialSwitchingConfig, DefaultUnmatchedPolicy,
    ManagerAgentConfig, ManagerLlmPolicyConfig, RoutingMatchValue, RoutingRuleMatch,
    SubstitutionPolicy, TriageMode, UpstreamLlmProvider, WaitOutThreshold,
};
pub use ah_config_types::repo::RepoLlmPolicyConfig;

use ah_config_types::policy_floor::{
    ConfigScopeTier, Constraint, KeyRequest, SecurityCriticalKey, SecurityValue, apply_scope_floor,
    intersect_policy_token_lists, policy_token_covered,
};

/// The wire code of a fail-closed repository-policy admission
/// (`Credentials-Management.md` §"Fail-closed on empty intersection").
pub const DISJOINT_REPOSITORY_LLM_POLICY_CODE: &str = "disjoint-repository-llm-policy";

/// Where one constraint on a repository came from.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "source", rename_all = "kebab-case")]
pub enum RepoConstraintOrigin {
    /// The repository's own `[repo.llm-policy]` layers (in-tree, workspace
    /// membership, DB repo/workspace, user, system), intersected.
    InlinePolicy {
        /// The dotted key (`repo.llm-policy.allowed-accounts`).
        key: String,
        /// The scopes that named it, lowest precedence first.
        scopes: Vec<String>,
        /// The effective (intersected) value.
        values: Vec<String>,
    },
    /// The first matching `[[credentials.routing.rules]]` entry of one trusted
    /// layer.
    RoutingRule {
        /// The layer's scope.
        scope: String,
        /// The rule's `name`.
        rule: String,
        /// Its 0-based position in that layer.
        index: usize,
        /// The rule's `allowed-providers`, when it sets them.
        allowed_providers: Option<Vec<String>>,
        /// The rule's `allowed-accounts`, when it sets them.
        allowed_accounts: Option<Vec<String>>,
    },
}

impl fmt::Display for RepoConstraintOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InlinePolicy {
                key,
                scopes,
                values,
            } => write!(f, "{key} = {values:?} from {}", scopes.join(" ∩ ")),
            Self::RoutingRule {
                scope,
                rule,
                allowed_providers,
                allowed_accounts,
                ..
            } => {
                write!(f, "routing rule {rule:?} ({scope} scope)")?;
                if let Some(providers) = allowed_providers {
                    write!(f, " allowed-providers = {providers:?}")?;
                }
                if let Some(accounts) = allowed_accounts {
                    write!(f, " allowed-accounts = {accounts:?}")?;
                }
                Ok(())
            }
        }
    }
}

/// The resolved policy of one governed repository.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RepoPolicyResolution {
    /// Repository id.
    pub repository: String,
    /// The trusted attributes routing rules were matched against.
    pub subject: RepoMatchSubject,
    /// Providers this repository allows (`None`: unrestricted).
    pub allowed_providers: Option<Vec<String>>,
    /// Account tokens this repository's own `[repo.llm-policy]` layers allow
    /// (`None`: unrestricted by them; routing rules are in `origins`).
    pub allowed_accounts: Option<Vec<String>>,
    /// The configured accounts (`agent:name`) this repository alone permits.
    pub permitted_accounts: Vec<String>,
    /// Every constraint and where it came from. Empty: the repository
    /// restricts nothing.
    pub origins: Vec<RepoConstraintOrigin>,
    /// Whether a trusted rule or a trusted explicit policy covers the
    /// repository (what `default-unmatched-policy = "deny"` requires).
    pub matched_trusted_policy: bool,
    /// Routing attributes an untrusted scope set and the floor ignored.
    pub ignored_untrusted_attributes: Vec<String>,
    /// Widening attempts by an untrusted scope that the floor rejected.
    pub rejected_widenings: Vec<String>,
    /// The `preferred-accounts` tokens of the rules matched for this
    /// repository, unfiltered by the configured accounts: the portable form
    /// of the policy ([`crate::remote_policy`]) carries them to a remote
    /// LLM proxy host, which evaluates them against its own accounts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preferred_accounts: Vec<String>,
}

impl RepoPolicyResolution {
    /// Whether anything restricts this repository.
    pub fn restricts(&self) -> bool {
        !self.origins.is_empty()
    }
}

/// The effective provider/account policy of a session over its governed
/// repositories (`RAR-AREQ3`):
/// $\text{EffectiveProviders}(S) = \bigcap_r \text{AllowedProviders}(r)$ and
/// $\text{EffectiveAccounts}(S) = \bigcap_r \{a \in \text{AllowedAccounts}(r) \mid \text{provider}(a) \in \text{EffectiveProviders}(S)\}$,
/// evaluated against the configured accounts.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct EffectiveRepoLlmPolicy {
    /// The governed repositories, in the order given.
    pub governed_repositories: Vec<String>,
    /// The effective providers. Every known provider when nothing restricts
    /// them (see `providers_restricted`).
    pub allowed_providers: Vec<String>,
    /// Whether any governed repository restricts providers.
    pub providers_restricted: bool,
    /// The labels of the permitted configured accounts, preferred first.
    pub allowed_accounts: Vec<String>,
    /// The permitted configured accounts, ranked: `preferred-accounts` order
    /// first, then by label and agent. Selection applies its own strategy only
    /// *within* this list, after the preferred ones.
    pub permitted_accounts: Vec<ConfiguredAccount>,
    /// The `preferred-accounts` tokens of the matched rules that name at least
    /// one permitted account, in rank order.
    pub preferred_accounts: Vec<String>,
    /// The strictest `default-unmatched-policy` of the trusted routing layers.
    pub default_unmatched_policy: DefaultUnmatchedPolicy,
    /// Routing layers ignored because their scope is untrusted.
    pub ignored_routing_scopes: Vec<String>,
    /// Per-repository resolution with constraint provenance.
    pub repositories: Vec<RepoPolicyResolution>,
}

impl EffectiveRepoLlmPolicy {
    /// Whether `account` may receive the governed repositories' content.
    pub fn permits(&self, account: &ConfiguredAccount) -> bool {
        self.permitted_accounts.contains(account)
    }

    /// The position of `account` in the ranked permitted list.
    pub fn rank(&self, account: &ConfiguredAccount) -> Option<usize> {
        self.permitted_accounts.iter().position(|a| a == account)
    }

    /// Whether the stored `account` may receive the governed repositories'
    /// content (`RAR-AREQ4`): the policy view of a registry account, checked
    /// against the ranked permitted list.
    pub fn permits_account(&self, account: &crate::types::Account) -> bool {
        self.permits(&ConfiguredAccount::from_account(account))
    }

    /// Whether requests to `provider` may carry the governed repositories'
    /// content. An unknown provider (`None`: a bring-your-own endpoint) is
    /// permitted only while no governed repository restricts providers, the
    /// same rule [`ConfiguredAccount::provider_allowed`] applies to accounts.
    pub fn permits_provider(&self, provider: Option<UpstreamLlmProvider>) -> bool {
        if !self.providers_restricted {
            return true;
        }
        provider.is_some_and(|provider| self.allowed_providers.iter().any(|p| p == provider.id()))
    }

    /// Whether any governed repository restricts providers or accounts, or a
    /// trusted `default-unmatched-policy = "deny"` is in force. When this is
    /// false every configured account is permitted and ambient (unregistered)
    /// credentials may be used as before; when it is true only an account the
    /// policy names can receive the governed content.
    pub fn restricts(&self) -> bool {
        self.providers_restricted
            || self.default_unmatched_policy == DefaultUnmatchedPolicy::Deny
            || self.repositories.iter().any(RepoPolicyResolution::restricts)
    }

    /// Whether any governed repository restricts *accounts* (an inline
    /// `allowed-accounts` or a matched routing rule's `allowed-accounts`), as
    /// opposed to providers only.
    pub fn restricts_accounts(&self) -> bool {
        self.repositories.iter().any(|repo| {
            repo.origins.iter().any(|origin| match origin {
                RepoConstraintOrigin::InlinePolicy { key, .. } => {
                    key == SecurityCriticalKey::RepoLlmPolicyAllowedAccounts.dotted()
                }
                RepoConstraintOrigin::RoutingRule {
                    allowed_accounts, ..
                } => allowed_accounts.is_some(),
            })
        })
    }

    /// The `preferred-accounts` tier of `account`: the index of the first
    /// preferred token naming it, or `preferred_accounts.len()` for a permitted
    /// account no rule prefers. Lower is preferred. Selection strategies run
    /// *within* the best tier that has an eligible account
    /// (`Credentials-Management.md` §"Declarative routing rules").
    pub fn preference_tier(&self, account: &ConfiguredAccount) -> usize {
        self.preferred_accounts
            .iter()
            .position(|token| account.matches_token(token))
            .unwrap_or(self.preferred_accounts.len())
    }

    /// Whether an account *token* (a bare label or `<agent>:<label>`, as an
    /// explicit `--account` or a contract's `associated_account` spells it)
    /// names a permitted account.
    pub fn permits_token(&self, token: &str) -> bool {
        self.permitted_accounts.iter().any(|account| account.matches_token(token))
    }

    /// The permitted accounts of one agent (`claude`, `codex`, …), ranked.
    pub fn permitted_for_agent<'a>(
        &'a self,
        agent: &'a str,
    ) -> impl Iterator<Item = &'a ConfiguredAccount> + 'a {
        self.permitted_accounts.iter().filter(move |account| account.agent == agent)
    }
}

/// Why admission failed closed.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum DisjointRepoPolicyKind {
    /// The governed repositories' allowed providers do not intersect.
    EmptyProviderIntersection,
    /// No configured account is allowed by every governed repository (the
    /// account sets are disjoint, or nothing configured satisfies them).
    NoPermittedAccount,
    /// `default-unmatched-policy = "deny"` and these repositories match no
    /// trusted rule or trusted explicit policy.
    UnmatchedRepositoryDenied {
        /// The unmatched repositories.
        repositories: Vec<String>,
    },
    /// A trusted routing rule could not be evaluated.
    InvalidRoutingRule {
        /// The layer's scope.
        scope: String,
        /// The rule's name.
        rule: String,
        /// The evaluation error (boxed: it is the rare, large variant).
        error: Box<RuleEvaluationError>,
    },
}

/// Fail-closed admission error (`disjoint-repository-llm-policy`), naming every
/// restricting repository, its allowed sets and their origins.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DisjointRepoPolicyError {
    /// What failed.
    pub kind: DisjointRepoPolicyKind,
    /// The per-repository resolutions computed before the failure.
    pub repositories: Vec<RepoPolicyResolution>,
}

impl DisjointRepoPolicyError {
    /// The stable wire code.
    pub const fn code(&self) -> &'static str {
        DISJOINT_REPOSITORY_LLM_POLICY_CODE
    }

    /// The repositories that restrict providers or accounts.
    pub fn restricting_repositories(&self) -> Vec<&str> {
        self.repositories
            .iter()
            .filter(|r| r.restricts())
            .map(|r| r.repository.as_str())
            .collect()
    }
}

impl fmt::Display for DisjointRepoPolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{DISJOINT_REPOSITORY_LLM_POLICY_CODE}: ")?;
        match &self.kind {
            DisjointRepoPolicyKind::EmptyProviderIntersection => {
                f.write_str("the governed repositories allow no common LLM provider")?
            }
            DisjointRepoPolicyKind::NoPermittedAccount => {
                f.write_str("no configured LLM account is allowed by every governed repository")?
            }
            DisjointRepoPolicyKind::UnmatchedRepositoryDenied { repositories } => write!(
                f,
                "default-unmatched-policy = \"deny\" and no trusted routing rule or trusted \
                 policy matches {}",
                repositories.join(", ")
            )?,
            DisjointRepoPolicyKind::InvalidRoutingRule { scope, rule, error } => write!(
                f,
                "routing rule {rule:?} ({scope} scope) cannot be evaluated: {} {:?}: {}",
                error.field, error.pattern, error.problem
            )?,
        }
        for repo in self.repositories.iter().filter(|r| r.restricts()) {
            write!(f, "\n  - {}:", repo.repository)?;
            for origin in &repo.origins {
                write!(f, "\n      {origin}")?;
            }
            write!(
                f,
                "\n      permits: {}",
                if repo.permitted_accounts.is_empty() {
                    "(no configured account)".to_string()
                } else {
                    repo.permitted_accounts.join(", ")
                }
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for DisjointRepoPolicyError {}

/// Resolve the effective provider/account policy over a session's governed
/// repositories (`RAR-AREQ1`..`RAR-AREQ4`).
///
/// Per repository $r$:
///
/// 1. Its `[repo.llm-policy]` layers go through the monotonic policy floor
///    ([`apply_scope_floor`]): `allowed-providers` / `allowed-accounts` intersect
///    across layers (an untrusted widening is rejected and reported), and
///    `classification` / `organization` / `tags` are taken **from trusted scopes
///    only** — the spoofing guard. A missing trusted `organization` is the owner
///    of the normalized remote URL.
/// 2. In each **trusted** routing layer the **first** rule whose `match` table
///    matches those trusted attributes applies (AND across keys); the sets of
///    different layers and the inline policy **intersect**. Untrusted routing
///    layers are ignored.
/// 3. The configured accounts $r$ permits are those whose provider is allowed
///    and that every account token list names.
///
/// Across repositories the provider sets and the permitted accounts intersect.
/// `default-unmatched-policy = "deny"` (strictest trusted layer wins) refuses a
/// repository no trusted rule or trusted explicit policy covers. Permitted
/// accounts are ranked by the matched rules' `preferred-accounts`.
pub fn resolve_effective_repo_llm_policy(
    governed_repos: &[GovernedRepo],
    routing_config: &[RoutingLayer],
    configured_accounts: &[ConfiguredAccount],
) -> Result<EffectiveRepoLlmPolicy, DisjointRepoPolicyError> {
    let (trusted_routing, ignored_routing): (Vec<&RoutingLayer>, Vec<&RoutingLayer>) =
        routing_config
            .iter()
            .partition(|layer| layer.scope.tier != ConfigScopeTier::Untrusted);
    let default_unmatched_policy = trusted_routing
        .iter()
        .filter_map(|layer| layer.routing.default_unmatched_policy)
        .max()
        .unwrap_or_default();

    let mut repositories: Vec<RepoPolicyResolution> = Vec::with_capacity(governed_repos.len());
    let mut preferred: Vec<String> = Vec::new();
    for repo in governed_repos {
        let resolved = match resolve_one_repo(repo, &trusted_routing, configured_accounts) {
            Ok(resolved) => resolved,
            Err((scope, rule, error)) => {
                return Err(DisjointRepoPolicyError {
                    kind: DisjointRepoPolicyKind::InvalidRoutingRule {
                        scope,
                        rule,
                        error: Box::new(error),
                    },
                    repositories,
                });
            }
        };
        for token in resolved.preferred {
            if !preferred.contains(&token) {
                preferred.push(token);
            }
        }
        repositories.push(resolved.resolution);
    }

    effective_policy_from_resolutions(
        governed_repos.iter().map(|r| r.id.clone()).collect(),
        repositories,
        preferred,
        configured_accounts,
        default_unmatched_policy,
        ignored_routing.iter().map(|layer| layer.scope.tag.clone()).collect(),
    )
}

/// The final phase of [`resolve_effective_repo_llm_policy`]: from the
/// per-repository resolutions (each with its `permitted_accounts` already
/// computed against `configured_accounts`), the cross-repository provider and
/// account intersection, the `preferred-accounts` ranking and the
/// fail-closed diagnoses (`RAR-AREQ3`).
///
/// Shared with [`crate::remote_policy::PortableRepoLlmPolicy::evaluate`], so a
/// remote LLM proxy host decides a policy over its own accounts exactly as a
/// local launch decides it over the device's.
pub fn effective_policy_from_resolutions(
    governed_repositories: Vec<String>,
    repositories: Vec<RepoPolicyResolution>,
    preferred: Vec<String>,
    configured_accounts: &[ConfiguredAccount],
    default_unmatched_policy: DefaultUnmatchedPolicy,
    ignored_routing_scopes: Vec<String>,
) -> Result<EffectiveRepoLlmPolicy, DisjointRepoPolicyError> {
    if default_unmatched_policy == DefaultUnmatchedPolicy::Deny {
        let unmatched: Vec<String> = repositories
            .iter()
            .filter(|r| !r.matched_trusted_policy)
            .map(|r| r.repository.clone())
            .collect();
        if !unmatched.is_empty() {
            return Err(DisjointRepoPolicyError {
                kind: DisjointRepoPolicyKind::UnmatchedRepositoryDenied {
                    repositories: unmatched,
                },
                repositories,
            });
        }
    }

    // EffectiveProviders(S): the intersection of every restricting repository.
    let restricting: Vec<&[String]> = repositories
        .iter()
        .filter_map(|repo| repo.allowed_providers.as_deref())
        .collect();
    let effective_providers: Option<Vec<String>> = (!restricting.is_empty())
        .then(|| intersect_policy_token_lists(restricting.iter().copied(), false));
    if effective_providers.as_ref().is_some_and(Vec::is_empty) {
        return Err(DisjointRepoPolicyError {
            kind: DisjointRepoPolicyKind::EmptyProviderIntersection,
            repositories,
        });
    }

    // EffectiveAccounts(S): accounts every repository permits, on an effective provider.
    let mut permitted: Vec<ConfiguredAccount> = configured_accounts
        .iter()
        .filter(|account| account.provider_allowed(effective_providers.as_deref()))
        .filter(|account| {
            let qualified = account.qualified();
            repositories.iter().all(|repo| repo.permitted_accounts.contains(&qualified))
        })
        .cloned()
        .collect();
    if permitted.is_empty() {
        return Err(DisjointRepoPolicyError {
            kind: DisjointRepoPolicyKind::NoPermittedAccount,
            repositories,
        });
    }
    permitted.dedup();

    // `preferred-accounts` tie-break: preferred first, in rule order.
    let rank = |account: &ConfiguredAccount| {
        preferred
            .iter()
            .position(|token| account.matches_token(token))
            .unwrap_or(usize::MAX)
    };
    permitted.sort_by(|a, b| {
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.agent.cmp(&b.agent))
    });
    let preferred_accounts: Vec<String> = preferred
        .into_iter()
        .filter(|token| permitted.iter().any(|account| account.matches_token(token)))
        .collect();
    let mut allowed_accounts: Vec<String> = Vec::new();
    for account in &permitted {
        if !allowed_accounts.contains(&account.name) {
            allowed_accounts.push(account.name.clone());
        }
    }

    Ok(EffectiveRepoLlmPolicy {
        governed_repositories,
        providers_restricted: effective_providers.is_some(),
        allowed_providers: effective_providers.unwrap_or_else(|| {
            UpstreamLlmProvider::ALL.iter().map(|p| p.id().to_string()).collect()
        }),
        allowed_accounts,
        permitted_accounts: permitted,
        preferred_accounts,
        default_unmatched_policy,
        ignored_routing_scopes,
        repositories,
    })
}

/// One repository's resolution plus the `preferred-accounts` tokens of its
/// matched rules.
struct OneRepo {
    resolution: RepoPolicyResolution,
    preferred: Vec<String>,
}

/// The floor's effective value for one `[repo.llm-policy]` key of a repository,
/// with any diagnostic it recorded.
fn floor_value(
    repo: &GovernedRepo,
    key: SecurityCriticalKey,
    field: impl Fn(&RepoLlmPolicyConfig) -> Option<SecurityValue>,
    ignored: &mut Vec<String>,
    rejected: &mut Vec<String>,
) -> (Option<SecurityValue>, Vec<String>) {
    let history: Vec<_> = repo
        .policy_layers
        .iter()
        .filter_map(|layer| field(&layer.policy).map(|value| (layer.scope.clone(), value)))
        .collect();
    let scopes = history.iter().map(|(scope, _)| scope.tag.clone()).collect();
    let (value, constraint) = apply_scope_floor(&KeyRequest { key, history });
    match constraint {
        Constraint::UntrustedValueIgnored { by_scope, .. } => {
            ignored.push(format!(
                "{} from the untrusted {by_scope} scope",
                key.dotted()
            ));
        }
        Constraint::WideningRejected {
            by_scope,
            rejected: entries,
            ..
        } => {
            rejected.push(format!(
                "{} entries {entries:?} from the untrusted {by_scope} scope",
                key.dotted()
            ));
        }
        Constraint::Honoured
        | Constraint::NarrowedByIntersection { .. }
        | Constraint::ClampedToScopeFloor { .. }
        | Constraint::PinnedByGrantFloor
        | Constraint::Refused(_) => {}
    }
    (value, scopes)
}

fn as_list(value: Option<SecurityValue>) -> Option<Vec<String>> {
    match value? {
        SecurityValue::List(items) => Some(items),
        SecurityValue::Text(text) => Some(vec![text]),
        SecurityValue::Bool(_) => Some(Vec::new()),
        // No repository policy key is a count; a mis-shaped value permits
        // nothing.
        SecurityValue::Count(_) => Some(Vec::new()),
    }
}

fn as_text(value: Option<SecurityValue>) -> Option<String> {
    match value? {
        SecurityValue::Text(text) => Some(text),
        SecurityValue::List(_) | SecurityValue::Bool(_) | SecurityValue::Count(_) => None,
    }
}

fn normalize_providers(list: &[String]) -> Vec<String> {
    list.iter().map(|p| p.trim().to_ascii_lowercase()).collect()
}

fn resolve_one_repo(
    repo: &GovernedRepo,
    trusted_routing: &[&RoutingLayer],
    configured_accounts: &[ConfiguredAccount],
) -> Result<OneRepo, (String, String, RuleEvaluationError)> {
    let mut ignored = Vec::new();
    let mut rejected = Vec::new();
    let list = |v: &Option<Vec<String>>| v.as_ref().map(|items| SecurityValue::List(items.clone()));
    let text = |v: &Option<String>| v.as_ref().map(|t| SecurityValue::text(t.clone()));

    let (providers, provider_scopes) = floor_value(
        repo,
        SecurityCriticalKey::RepoLlmPolicyAllowedProviders,
        |p| list(&p.allowed_providers),
        &mut ignored,
        &mut rejected,
    );
    let (accounts, account_scopes) = floor_value(
        repo,
        SecurityCriticalKey::RepoLlmPolicyAllowedAccounts,
        |p| list(&p.allowed_accounts),
        &mut ignored,
        &mut rejected,
    );
    let (classification, _) = floor_value(
        repo,
        SecurityCriticalKey::RepoLlmPolicyClassification,
        |p| text(&p.classification),
        &mut ignored,
        &mut rejected,
    );
    let (organization, _) = floor_value(
        repo,
        SecurityCriticalKey::RepoLlmPolicyOrganization,
        |p| text(&p.organization),
        &mut ignored,
        &mut rejected,
    );
    let (tags, _) = floor_value(
        repo,
        SecurityCriticalKey::RepoLlmPolicyTags,
        |p| list(&p.tags),
        &mut ignored,
        &mut rejected,
    );

    let subject = RepoMatchSubject {
        repo_id: repo.id.clone(),
        remote_url: repo.remote_url.clone(),
        path: repo.path.clone(),
        classification: as_text(classification),
        organization: as_text(organization)
            .or_else(|| repo.remote_url.as_deref().and_then(crate::routing::remote_owner)),
        tags: as_list(tags).unwrap_or_default(),
    };

    let inline_providers = as_list(providers).map(|p| normalize_providers(&p));
    let inline_accounts = as_list(accounts);
    let mut origins = Vec::new();
    if let Some(values) = &inline_providers {
        origins.push(RepoConstraintOrigin::InlinePolicy {
            key: SecurityCriticalKey::RepoLlmPolicyAllowedProviders.dotted().to_string(),
            scopes: provider_scopes,
            values: values.clone(),
        });
    }
    if let Some(values) = &inline_accounts {
        origins.push(RepoConstraintOrigin::InlinePolicy {
            key: SecurityCriticalKey::RepoLlmPolicyAllowedAccounts.dotted().to_string(),
            scopes: account_scopes,
            values: values.clone(),
        });
    }
    let trusted_inline = repo
        .policy_layers
        .iter()
        .any(|layer| layer.scope.tier != ConfigScopeTier::Untrusted && layer.policy.restricts());

    // First matching rule per trusted layer; the layers intersect.
    let mut provider_sets: Vec<Vec<String>> = inline_providers.iter().cloned().collect();
    let mut account_sets: Vec<Vec<String>> = inline_accounts.iter().cloned().collect();
    let mut preferred = Vec::new();
    let mut matched_rule = false;
    for layer in trusted_routing {
        for (index, rule) in layer.routing.rules.iter().enumerate() {
            let matched = crate::routing::rule_matches(&rule.matcher, &subject)
                .map_err(|error| (layer.scope.tag.clone(), rule.name.clone(), error))?;
            if !matched {
                continue;
            }
            matched_rule = true;
            let rule_providers = rule.allowed_providers.as_deref().map(normalize_providers);
            if let Some(p) = &rule_providers {
                provider_sets.push(p.clone());
            }
            if let Some(a) = &rule.allowed_accounts {
                account_sets.push(a.clone());
            }
            // `preferred-accounts` is a subset of the rule's `allowed-accounts`.
            for token in rule.preferred_accounts.iter().flatten() {
                let within = rule
                    .allowed_accounts
                    .as_deref()
                    .is_none_or(|allowed| policy_token_covered(token, allowed, true));
                if within && !preferred.contains(token) {
                    preferred.push(token.clone());
                }
            }
            origins.push(RepoConstraintOrigin::RoutingRule {
                scope: layer.scope.tag.clone(),
                rule: rule.name.clone(),
                index,
                allowed_providers: rule_providers,
                allowed_accounts: rule.allowed_accounts.clone(),
            });
            break;
        }
    }

    let allowed_providers = (!provider_sets.is_empty())
        .then(|| intersect_policy_token_lists(provider_sets.iter().map(Vec::as_slice), false));
    let permitted_accounts: Vec<String> = configured_accounts
        .iter()
        .filter(|account| account.provider_allowed(allowed_providers.as_deref()))
        .filter(|account| {
            account_sets
                .iter()
                .all(|tokens| tokens.iter().any(|token| account.matches_token(token)))
        })
        .map(ConfiguredAccount::qualified)
        .collect();
    // Origins without any restricting set (a rule that only matched) restrict
    // nothing; drop them from the "restricts" test but keep them for provenance.
    let restricts = !provider_sets.is_empty() || !account_sets.is_empty();
    if !restricts {
        origins.clear();
    }

    Ok(OneRepo {
        resolution: RepoPolicyResolution {
            repository: repo.id.clone(),
            subject,
            allowed_providers,
            allowed_accounts: inline_accounts,
            permitted_accounts,
            origins,
            matched_trusted_policy: matched_rule || trusted_inline,
            ignored_untrusted_attributes: ignored,
            rejected_widenings: rejected,
            preferred_accounts: preferred.clone(),
        },
        preferred,
    })
}

#[cfg(test)]
mod tests {
    /// The launcher's `[credentials.selection]` comes out of the resolved
    /// JSON: the cap reaches the weights, an absent table is `None`, and a
    /// table that does not parse is `None` (the defaults) rather than an error.
    #[test]
    fn t_selection_config_from_resolved_reads_the_table() {
        let resolved = serde_json::json!({
            "credentials": { "selection": { "max-concurrent-per-account": 25 } }
        });
        let selection = selection_config_from_resolved(&resolved).expect("the table");
        assert_eq!(selection.max_concurrent_per_account, Some(25));
        let config = CredentialsConfig {
            selection: Some(selection),
            ..Default::default()
        };
        assert_eq!(config.selection_weights().max_concurrent_per_account, 25);
        assert_eq!(
            CredentialsConfig::default().selection_weights().max_concurrent_per_account,
            2
        );
        assert!(selection_config_from_resolved(&serde_json::json!({})).is_none());
        assert!(
            selection_config_from_resolved(&serde_json::json!({ "credentials": {} })).is_none()
        );
        let misspelled = serde_json::json!({
            "credentials": { "selection": { "max-concurrent-per-acount": 25 } }
        });
        assert!(selection_config_from_resolved(&misspelled).is_none());
    }

    use super::*;
    use std::collections::HashMap;

    /// Verifies storage_dir returns custom path when set, or the
    /// `ah_home_override` path otherwise. Uses `ah_home_override` (a TempDir,
    /// never a real path) rather than reading the ambient `AH_HOME` the
    /// process happens to have been started with, so the test's outcome does
    /// not depend on the environment it runs in -- in particular, it never
    /// reaches (and so is unaffected by) the CRED-AREQ10 guard on the
    /// unconfigured OS-default fallback exercised separately below.
    #[test]
    fn test_credentials_config_storage_dir() {
        let ah_home = tempfile::TempDir::new().expect("create temp AH_HOME");

        // Test with custom storage path
        let mut config = CredentialsConfig {
            storage_path: Some("/custom/path".into()),
            default_accounts: HashMap::new(),
            auto_verify: Default::default(),
            usage_refresh: Default::default(),
            crypto: Default::default(),
            selection_strategy: Default::default(),
            proxy_auto_switch: false,
            selection: Default::default(),
            minting: Default::default(),
            passkey: Default::default(),
            base_config_dir: None,
            ah_home_override: Some(ah_home.path().to_path_buf()),
        };

        assert_eq!(
            config.storage_dir().unwrap(),
            std::path::PathBuf::from("/custom/path")
        );

        // Test without custom storage path: the second-priority
        // `ah_home_override` wins over everything below it.
        config.storage_path = None;
        assert_eq!(
            config.storage_dir().unwrap(),
            ah_home.path().join("credentials")
        );
    }

    /// Saves and restores a set of environment variables around a test body,
    /// so CRED-AREQ10 guard tests that set `NEXTEST`/`AH_TEST_HARNESS`/
    /// `AH_DEV_MODE`/the override sentinel never leak a changed value to a
    /// test that runs after them in the same process (relevant to a plain,
    /// non-nextest `cargo test`; nextest itself gives every test its own
    /// process).
    struct EnvRestore(Vec<(&'static str, Option<String>)>);

    impl EnvRestore {
        fn capture(names: &[&'static str]) -> Self {
            Self(names.iter().map(|&name| (name, std::env::var(name).ok())).collect())
        }
    }

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            for (name, value) in &self.0 {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
    }

    /// The env vars every CRED-AREQ10 guard test below touches.
    const GUARD_ENV_VARS: &[&str] = &[
        ah_domain_types::test_harness::NEXTEST_ENV,
        ah_domain_types::test_harness::AH_TEST_HARNESS_ENV,
        "AH_DEV_MODE",
        "AH_HOME",
        REAL_CREDENTIAL_STORE_TEST_OVERRIDE_ENV,
    ];

    /// A `CredentialsConfig` with nothing at all set: no `storage_path`, no
    /// `ah_home_override`, no `AH_HOME` (cleared by the caller), no
    /// `base_config_dir`. The only way to reach `storage_dir()`'s fourth
    /// priority -- the real OS-default fallback CRED-AREQ10 guards.
    fn unconfigured() -> CredentialsConfig {
        CredentialsConfig {
            storage_path: None,
            ah_home_override: None,
            base_config_dir: None,
            ..Default::default()
        }
    }

    /// CRED-AREQ10, scenario (a): a process bearing the marker cargo-nextest
    /// sets on every test process (and that a test harness driving a real
    /// `ah` binary as a subprocess inherits) must be refused when it would
    /// otherwise fall through to the real on-device credential store, with
    /// nothing having redirected it away.
    ///
    /// This is the in-process half of the proof; `ah-cli`'s
    /// `credential_store_test_harness_guard.rs` proves the same refusal
    /// through an actual `ah` subprocess, which is the shape the real
    /// incident took.
    #[test]
    #[serial_test::serial(cred_areq10_guard_env)]
    fn under_test_harness_without_override_refuses_the_os_default_fallback() {
        let _restore = EnvRestore::capture(GUARD_ENV_VARS);
        std::env::set_var(ah_domain_types::test_harness::NEXTEST_ENV, "1");
        std::env::remove_var(ah_domain_types::test_harness::AH_TEST_HARNESS_ENV);
        std::env::remove_var("AH_DEV_MODE");
        std::env::remove_var("AH_HOME");
        std::env::remove_var(REAL_CREDENTIAL_STORE_TEST_OVERRIDE_ENV);

        let error = unconfigured()
            .storage_dir()
            .expect_err("a NEXTEST process with nothing redirected must be refused");
        let message = error.to_string();
        assert!(
            message.contains("CRED-AREQ10"),
            "the refusal must name the requirement it enforces; got: {message}"
        );
        assert!(
            message.contains(REAL_CREDENTIAL_STORE_TEST_OVERRIDE_ENV),
            "the refusal must name the override that lifts it; got: {message}"
        );
    }

    /// The same proof for the explicit `AH_TEST_HARNESS` marker
    /// `scripts/run-test-suite.sh` (and non-Rust harnesses) export, which
    /// `ah_domain_types::test_harness::under_test_harness` treats the same as
    /// `NEXTEST`.
    #[test]
    #[serial_test::serial(cred_areq10_guard_env)]
    fn ah_test_harness_marker_without_override_refuses_the_os_default_fallback() {
        let _restore = EnvRestore::capture(GUARD_ENV_VARS);
        std::env::remove_var(ah_domain_types::test_harness::NEXTEST_ENV);
        std::env::set_var(ah_domain_types::test_harness::AH_TEST_HARNESS_ENV, "1");
        std::env::remove_var("AH_DEV_MODE");
        std::env::remove_var("AH_HOME");
        std::env::remove_var(REAL_CREDENTIAL_STORE_TEST_OVERRIDE_ENV);

        assert!(unconfigured().storage_dir().is_err());
    }

    /// CRED-AREQ10, scenario (b): a developer may run an interactive `ah` in
    /// dev mode (`AH_DEV_MODE=1`, set by hand; the dev shell no longer sets
    /// it), never with `NEXTEST` or `AH_TEST_HARNESS`. Dev mode and "running
    /// under an automated harness" are different facts, and the guard must not
    /// conflate them -- otherwise every interactive `ah` invocation in dev
    /// mode would start failing.
    #[test]
    #[serial_test::serial(cred_areq10_guard_env)]
    fn interactive_dev_shell_without_test_harness_markers_is_not_refused() {
        let _restore = EnvRestore::capture(GUARD_ENV_VARS);
        std::env::remove_var(ah_domain_types::test_harness::NEXTEST_ENV);
        std::env::remove_var(ah_domain_types::test_harness::AH_TEST_HARNESS_ENV);
        std::env::set_var("AH_DEV_MODE", "1");
        std::env::remove_var("AH_HOME");
        std::env::remove_var(REAL_CREDENTIAL_STORE_TEST_OVERRIDE_ENV);

        let storage_dir = unconfigured()
            .storage_dir()
            .expect("an interactive dev-shell invocation must not be refused");
        assert_eq!(storage_dir.file_name().unwrap(), "credentials");
    }

    /// CRED-AREQ10, scenario (c): the narrow override only lifts the guard
    /// when set to its exact sentinel -- a value a harness's ambient
    /// environment setting some other truthy-looking flag (`"1"`, here
    /// standing in for an accidental value) must not satisfy.
    #[test]
    #[serial_test::serial(cred_areq10_guard_env)]
    fn the_override_requires_its_exact_sentinel_not_a_truthy_value() {
        let _restore = EnvRestore::capture(GUARD_ENV_VARS);
        std::env::set_var(ah_domain_types::test_harness::NEXTEST_ENV, "1");
        std::env::remove_var(ah_domain_types::test_harness::AH_TEST_HARNESS_ENV);
        std::env::remove_var("AH_DEV_MODE");
        std::env::remove_var("AH_HOME");

        std::env::set_var(REAL_CREDENTIAL_STORE_TEST_OVERRIDE_ENV, "1");
        assert!(
            unconfigured().storage_dir().is_err(),
            "a merely truthy value must not satisfy the override"
        );

        std::env::set_var(
            REAL_CREDENTIAL_STORE_TEST_OVERRIDE_ENV,
            REAL_CREDENTIAL_STORE_TEST_OVERRIDE_SENTINEL,
        );
        assert!(
            unconfigured().storage_dir().is_ok(),
            "the exact sentinel must lift the guard"
        );
    }

    /// [`real_credential_store_test_override_active_with`] in isolation (no
    /// global environment touched): only the exact sentinel activates it, not
    /// presence, not a prefix, not a case variant.
    #[test]
    fn override_lookup_accepts_only_the_exact_sentinel() {
        let lookup = |values: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                values.iter().find(|(key, _)| *key == name).map(|(_, value)| value.to_string())
            }
        };

        assert!(real_credential_store_test_override_active_with(lookup(&[
            (
                REAL_CREDENTIAL_STORE_TEST_OVERRIDE_ENV,
                REAL_CREDENTIAL_STORE_TEST_OVERRIDE_SENTINEL,
            )
        ])));
        assert!(!real_credential_store_test_override_active_with(lookup(&[
            (REAL_CREDENTIAL_STORE_TEST_OVERRIDE_ENV, "1",)
        ])));
        assert!(!real_credential_store_test_override_active_with(lookup(&[
            (REAL_CREDENTIAL_STORE_TEST_OVERRIDE_ENV, "true",)
        ])));
        assert!(!real_credential_store_test_override_active_with(|_| None));
    }

    /// Tests default account lookup returns correct agent mappings or None.
    #[test]
    fn test_credentials_config_default_accounts() {
        let mut default_accounts = HashMap::new();
        default_accounts.insert("codex".to_string(), "work-account".to_string());
        default_accounts.insert("claude".to_string(), "personal-account".to_string());

        let config = CredentialsConfig {
            storage_path: None,
            default_accounts,
            auto_verify: Default::default(),
            usage_refresh: Default::default(),
            crypto: Default::default(),
            selection_strategy: Default::default(),
            proxy_auto_switch: false,
            selection: Default::default(),
            minting: Default::default(),
            passkey: Default::default(),
            base_config_dir: None,
            ah_home_override: None,
        };

        assert_eq!(
            config.default_account_for_agent("codex"),
            Some("work-account")
        );
        assert_eq!(
            config.default_account_for_agent("claude"),
            Some("personal-account")
        );
        assert_eq!(config.default_account_for_agent("cursor"), None);
    }

    /// Verifies AutoVerifyConfig defaults to disabled with no interval.
    #[test]
    fn test_auto_verify_config_defaults() {
        let config = AutoVerifyConfig::default();
        assert!(!config.on_start);
        assert!(config.interval.is_none());
    }

    #[test]
    fn test_usage_refresh_config_defaults_to_opt_out() {
        let config = UsageRefreshConfig::default();
        assert!(!config.enabled);
        assert_eq!(config.interval_seconds, 30 * 60);

        let parsed: CredentialsConfig = toml::from_str("").unwrap();
        assert!(!parsed.usage_refresh.enabled);
        assert_eq!(parsed.usage_refresh.interval_seconds, 30 * 60);
    }

    // =========================================================================
    // M9 Selection Strategy Tests
    // =========================================================================

    /// Verifies SelectionStrategy defaults to Default.
    #[test]
    fn test_selection_strategy_default() {
        let strategy = SelectionStrategy::default();
        assert_eq!(strategy, SelectionStrategy::Default);
    }

    /// Verifies SelectionStrategy serializes to kebab-case.
    #[test]
    fn test_selection_strategy_serialization() {
        // Test Default
        let json = serde_json::to_string(&SelectionStrategy::Default).unwrap();
        assert_eq!(json, r#""default""#);

        // Test RoundRobin
        let json = serde_json::to_string(&SelectionStrategy::RoundRobin).unwrap();
        assert_eq!(json, r#""round-robin""#);

        // Test HighestLimit
        let json = serde_json::to_string(&SelectionStrategy::HighestLimit).unwrap();
        assert_eq!(json, r#""highest-limit""#);
    }

    /// Verifies SelectionStrategy deserializes from kebab-case.
    #[test]
    fn test_selection_strategy_deserialization() {
        let default: SelectionStrategy = serde_json::from_str(r#""default""#).unwrap();
        assert_eq!(default, SelectionStrategy::Default);

        let round_robin: SelectionStrategy = serde_json::from_str(r#""round-robin""#).unwrap();
        assert_eq!(round_robin, SelectionStrategy::RoundRobin);

        let highest_limit: SelectionStrategy = serde_json::from_str(r#""highest-limit""#).unwrap();
        assert_eq!(highest_limit, SelectionStrategy::HighestLimit);
    }

    /// Verifies CredentialsConfig includes selection-strategy and proxy-auto-switch.
    #[test]
    fn test_credentials_config_m9_options() {
        let config = CredentialsConfig::default();
        assert_eq!(config.selection_strategy, SelectionStrategy::Default);
        assert!(!config.proxy_auto_switch);

        // Test with custom values
        let toml_config = r#"
selection-strategy = "round-robin"
proxy-auto-switch = true

[usage-refresh]
enabled = true
interval-seconds = 900
"#;
        let parsed: CredentialsConfig = toml::from_str(toml_config).unwrap();
        assert_eq!(parsed.selection_strategy, SelectionStrategy::RoundRobin);
        assert!(parsed.proxy_auto_switch);
        assert!(parsed.usage_refresh.enabled);
        assert_eq!(parsed.usage_refresh.interval_seconds, 900);
    }

    /// Verifies rotation_state_file returns correct path.
    #[test]
    fn test_rotation_state_file_path() {
        let config = CredentialsConfig {
            storage_path: Some("/custom/path".into()),
            ..Default::default()
        };
        let rotation_file = config.rotation_state_file().unwrap();
        assert_eq!(
            rotation_file,
            std::path::PathBuf::from("/custom/path/rotation-state.toml")
        );
    }

    /// Set by [`relative_storage_path_resolves_against_the_config_dir_from_any_cwd`]
    /// on the child it re-executes; holds the configuration directory the
    /// child resolves against. Its presence is what puts the test in child mode.
    const RELATIVE_STORAGE_CHILD_BASE_ENV: &str = "_AH_TEST_RELATIVE_STORAGE_PATH_CHILD_BASE";

    /// The file the child writes the storage directory it resolved to.
    const RELATIVE_STORAGE_CHILD_OUT_ENV: &str = "_AH_TEST_RELATIVE_STORAGE_PATH_CHILD_OUT";

    /// `specs/Credentials-Management.md` § Credential Storage Settings: a
    /// relative `storage-path` (the spec's own example is `"credentials"`)
    /// names a directory "relative to the configuration directory", the one
    /// config-core resolved and [`CredentialsConfig::from_resolved_config`]
    /// receives as `base_config_dir`. It must not depend on where the `ah`
    /// process was started.
    ///
    /// The working directory is process-global and a plain `cargo test` runs
    /// tests on parallel threads, so this test never changes its own: it
    /// re-executes this test binary, filtered to this one test, from two
    /// different working directories, and compares what each child resolved.
    #[test]
    fn relative_storage_path_resolves_against_the_config_dir_from_any_cwd() {
        use ah_process_output::ReliableOutput as _;

        if let (Some(base), Some(out)) = (
            std::env::var_os(RELATIVE_STORAGE_CHILD_BASE_ENV),
            std::env::var_os(RELATIVE_STORAGE_CHILD_OUT_ENV),
        ) {
            // Child mode: resolve the spec's example through the same path
            // every `ah` command takes, and report the result.
            let resolved = serde_json::json!({ "credentials": { "storage-path": "credentials" } });
            let config = CredentialsConfig::from_resolved_config(
                &resolved,
                &config_core::provenance::Provenance::default(),
                PathBuf::from(base),
            )
            .expect("the configuration resolves");
            let storage_dir = config.storage_dir().expect("the storage directory resolves");
            std::fs::write(out, storage_dir.as_os_str().as_encoded_bytes())
                .expect("write the resolved storage directory");
            return;
        }

        let scratch = tempfile::TempDir::new().expect("create a scratch directory");
        let config_dir = scratch.path().join("config").join("agent-harbor");
        let cwd_a = scratch.path().join("cwd-a");
        let cwd_b = scratch.path().join("cwd-b").join("nested");
        for dir in [&config_dir, &cwd_a, &cwd_b] {
            std::fs::create_dir_all(dir).expect("create a test directory");
        }
        // Outside `scratch`, which is removed when a failed assertion unwinds,
        // so the path a failure prints still names a file; removed on success.
        let log_path = std::env::temp_dir().join(format!(
            "ah-credentials-relative-storage-path-{}.log",
            std::process::id()
        ));
        let mut log = String::new();

        let exe = std::env::current_exe().expect("locate this test binary");
        let resolve_from = |cwd: &std::path::Path, log: &mut String| -> PathBuf {
            let out = scratch.path().join(format!(
                "resolved-from-{}",
                cwd.file_name().and_then(|name| name.to_str()).unwrap_or("cwd")
            ));
            let output = std::process::Command::new(&exe)
                .args([
                    "--exact",
                    "config::tests::relative_storage_path_resolves_against_the_config_dir_from_any_cwd",
                    "--test-threads=1",
                ])
                .current_dir(cwd)
                .env(RELATIVE_STORAGE_CHILD_BASE_ENV, &config_dir)
                .env(RELATIVE_STORAGE_CHILD_OUT_ENV, &out)
                .reliable_output()
                .expect("re-execute this test binary");
            log.push_str(&format!(
                "cwd: {}\nstatus: {}\nstdout:\n{}\nstderr:\n{}\n",
                cwd.display(),
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ));
            std::fs::write(&log_path, log.as_bytes()).expect("write the test log");
            assert!(
                output.status.success(),
                "the child run from {} failed; log: {}",
                cwd.display(),
                log_path.display()
            );
            let resolved = std::fs::read_to_string(&out).unwrap_or_else(|error| {
                panic!(
                    "the child wrote no storage directory ({error}); log: {}",
                    log_path.display()
                )
            });
            PathBuf::from(resolved)
        };

        let from_a = resolve_from(&cwd_a, &mut log);
        let from_b = resolve_from(&cwd_b, &mut log);
        let expected = config_dir.join("credentials");
        assert_eq!(
            from_a,
            expected,
            "from {}: a relative storage-path must be joined to the configuration directory; \
             log: {}",
            cwd_a.display(),
            log_path.display()
        );
        assert_eq!(
            from_b,
            expected,
            "from {}: the working directory must not change the registry; log: {}",
            cwd_b.display(),
            log_path.display()
        );

        let _ = std::fs::remove_file(&log_path);

        // An absolute storage-path is still used as written.
        let absolute = scratch.path().join("elsewhere");
        let config = CredentialsConfig {
            storage_path: Some(absolute.clone()),
            base_config_dir: Some(config_dir.clone()),
            ..Default::default()
        };
        assert_eq!(config.storage_dir().expect("resolves"), absolute);

        // A hand-built configuration with no configuration directory has
        // nothing to join a relative path to: it is used as written.
        let unrooted = CredentialsConfig {
            storage_path: Some(PathBuf::from("credentials")),
            ..Default::default()
        };
        assert_eq!(
            unrooted.storage_dir().expect("resolves"),
            PathBuf::from("credentials")
        );
    }

    // =========================================================================
    // RAR2: repository LLM policy resolver
    // =========================================================================

    mod rar2 {
        use super::super::*;
        use ah_config_types::policy_floor::ScopeRef;

        fn trusted(tag: &str) -> ScopeRef {
            ScopeRef::new(tag, ConfigScopeTier::Configured)
        }
        fn untrusted(tag: &str) -> ScopeRef {
            ScopeRef::new(tag, ConfigScopeTier::Untrusted)
        }
        fn strings(items: &[&str]) -> Vec<String> {
            items.iter().map(|s| s.to_string()).collect()
        }
        fn accounts_policy(accounts: &[&str]) -> RepoLlmPolicyConfig {
            RepoLlmPolicyConfig {
                allowed_accounts: Some(strings(accounts)),
                ..RepoLlmPolicyConfig::default()
            }
        }
        fn rule(
            name: &str,
            matcher: RoutingRuleMatch,
            providers: Option<&[&str]>,
            accounts: Option<&[&str]>,
            preferred: Option<&[&str]>,
        ) -> CredentialRoutingRule {
            CredentialRoutingRule {
                name: name.to_string(),
                matcher,
                allowed_providers: providers.map(strings),
                allowed_accounts: accounts.map(strings),
                preferred_accounts: preferred.map(strings),
            }
        }
        fn one(value: &str) -> Option<RoutingMatchValue> {
            Some(RoutingMatchValue::One(value.to_string()))
        }

        /// The configured accounts. `codex:corp-a-2` exists so the provider
        /// filter has something to remove.
        fn configured() -> Vec<ConfiguredAccount> {
            let claude = |name: &str| {
                ConfiguredAccount::new("claude", name, Some(UpstreamLlmProvider::Anthropic))
            };
            vec![
                claude("corp-a-1"),
                claude("corp-a-2"),
                claude("corp-a-3"),
                ConfiguredAccount::new("codex", "corp-a-2", Some(UpstreamLlmProvider::Openai)),
                claude("personal-1"),
            ]
        }

        /// Trusted routing: the user's layer, in declaration order — personal
        /// and open-source projects first, then company-a, then a broad company-a
        /// rule that first-match must never reach — and an org layer pinning
        /// company-a to Anthropic.
        fn routing_layers(default_unmatched: Option<DefaultUnmatchedPolicy>) -> Vec<RoutingLayer> {
            vec![
                RoutingLayer::new(
                    trusted("db-org"),
                    CredentialRoutingConfig {
                        default_unmatched_policy: None,
                        rules: vec![rule(
                            "company-a-anthropic-only",
                            RoutingRuleMatch {
                                organization: one("company-a"),
                                ..RoutingRuleMatch::default()
                            },
                            Some(&["anthropic"]),
                            None,
                            None,
                        )],
                    },
                ),
                RoutingLayer::new(
                    trusted("user"),
                    CredentialRoutingConfig {
                        default_unmatched_policy: default_unmatched,
                        rules: vec![
                            rule(
                                "personal-and-oss",
                                RoutingRuleMatch {
                                    classification: Some(RoutingMatchValue::Any(strings(&[
                                        "personal",
                                        "open-source",
                                    ]))),
                                    ..RoutingRuleMatch::default()
                                },
                                Some(&["anthropic", "openai"]),
                                Some(&["personal-1"]),
                                Some(&["personal-1"]),
                            ),
                            rule(
                                "company-a",
                                RoutingRuleMatch {
                                    remote_glob: one("*github.com[:/]company-a/*"),
                                    ..RoutingRuleMatch::default()
                                },
                                Some(&["anthropic", "openai"]),
                                Some(&["corp-a-1", "corp-a-2", "corp-a-3"]),
                                Some(&["corp-a-3", "corp-a-2"]),
                            ),
                            rule(
                                "company-a-broad",
                                RoutingRuleMatch {
                                    organization: one("company-a"),
                                    ..RoutingRuleMatch::default()
                                },
                                None,
                                Some(&["corp-a-1", "corp-a-2", "corp-a-3", "personal-1"]),
                                None,
                            ),
                        ],
                    },
                ),
                // A routing layer from the untrusted repo scope: ignored outright.
                RoutingLayer::new(
                    untrusted("repo"),
                    CredentialRoutingConfig {
                        default_unmatched_policy: Some(DefaultUnmatchedPolicy::Allow),
                        rules: vec![rule(
                            "repo-grants-itself-everything",
                            RoutingRuleMatch::default(),
                            None,
                            Some(&["personal-1"]),
                            Some(&["personal-1"]),
                        )],
                    },
                ),
            ]
        }

        /// `oss-lib`: no metadata at all, so no trusted rule matches it.
        fn oss_lib() -> GovernedRepo {
            GovernedRepo::new("oss-lib").with_remote("https://github.com/someone/oss-lib.git")
        }

        /// `company-a-api`: trusted DB-repo policy allows `corp-a-1`/`corp-a-2`
        /// and classifies it proprietary; its committed `.agents/config.toml`
        /// tries to spoof `classification = "open-source"` so the user's
        /// personal/open-source rule (first in the layer) would match it instead.
        fn company_a_api() -> GovernedRepo {
            GovernedRepo::new("company-a-api")
                .with_remote("git@github.com:company-a/api.git")
                .with_layer(
                    trusted("db-repo"),
                    RepoLlmPolicyConfig {
                        classification: Some("proprietary".to_string()),
                        ..accounts_policy(&["corp-a-1", "corp-a-2"])
                    },
                )
                .with_layer(
                    untrusted("repo"),
                    RepoLlmPolicyConfig {
                        classification: Some("open-source".to_string()),
                        organization: Some("personal".to_string()),
                        ..RepoLlmPolicyConfig::default()
                    },
                )
        }

        /// `company-a-auth`: restricted by its workspace-manifest entry.
        fn company_a_auth() -> GovernedRepo {
            GovernedRepo::new("company-a-auth")
                .with_remote("https://github.com/company-a/auth")
                .with_layer(
                    trusted("workspace-manifest"),
                    accounts_policy(&["corp-a-2", "corp-a-3"]),
                )
        }

        /// `personal-notes`: classified personal by the trusted workspace manifest.
        fn personal_notes() -> GovernedRepo {
            GovernedRepo::new("personal-notes")
                .with_remote("git@github.com:zahary/notes.git")
                .with_layer(
                    trusted("workspace-manifest"),
                    RepoLlmPolicyConfig {
                        classification: Some("personal".to_string()),
                        ..RepoLlmPolicyConfig::default()
                    },
                )
        }

        /// **RAR2 verification**: rule evaluation (AND across match keys,
        /// first-match within a layer, intersection across layers), the exact
        /// intersection across GovernedRepos(S), `default-unmatched-policy`
        /// allow vs deny, and the disjoint rejection naming both offending
        /// repositories.
        #[test]
        fn test_effective_repo_llm_policy_intersection_rule_precedence_and_disjoint_rejection() {
            let log = crate::test_utils::TestLog::new(
                "test_effective_repo_llm_policy_intersection_rule_precedence_and_disjoint_rejection",
            );
            let accounts = configured();
            let routing = routing_layers(None);

            // --- The 3-repo set: intersection is exactly ["corp-a-2"].
            let three = vec![oss_lib(), company_a_api(), company_a_auth()];
            let policy = resolve_effective_repo_llm_policy(&three, &routing, &accounts)
                .expect("company-a repos with an unconstrained OSS library resolve");
            log.append(format!("three-repo policy: {policy:#?}"));
            assert_eq!(policy.allowed_accounts, vec!["corp-a-2".to_string()]);
            // The org layer intersected the user's [anthropic, openai] down to
            // anthropic, so codex:corp-a-2 is filtered out by provider.
            assert_eq!(policy.allowed_providers, vec!["anthropic".to_string()]);
            assert!(policy.providers_restricted);
            assert_eq!(
                policy.permitted_accounts,
                vec![ConfiguredAccount::new(
                    "claude",
                    "corp-a-2",
                    Some(UpstreamLlmProvider::Anthropic)
                )]
            );
            assert!(!policy.permits(&ConfiguredAccount::new(
                "codex",
                "corp-a-2",
                Some(UpstreamLlmProvider::Openai)
            )));
            assert_eq!(
                policy.default_unmatched_policy,
                DefaultUnmatchedPolicy::Allow
            );
            assert_eq!(policy.ignored_routing_scopes, vec!["repo".to_string()]);
            assert_eq!(
                policy.governed_repositories,
                strings(&["oss-lib", "company-a-api", "company-a-auth"])
            );

            // oss-lib is unconstrained under "allow".
            let oss = &policy.repositories[0];
            assert!(!oss.restricts(), "{oss:?}");
            assert!(!oss.matched_trusted_policy);
            assert_eq!(oss.permitted_accounts.len(), accounts.len());

            // company-a-api: the spoof is ignored, and its rules are exactly the
            // org rule and the user's SECOND rule (first match; the broad third
            // rule is never reached, and the personal first rule did not match).
            let api = &policy.repositories[1];
            assert_eq!(api.subject.classification.as_deref(), Some("proprietary"));
            assert_eq!(api.subject.organization.as_deref(), Some("company-a"));
            assert_eq!(
                api.ignored_untrusted_attributes,
                strings(&[
                    "repo.llm-policy.classification from the untrusted repo scope",
                    "repo.llm-policy.organization from the untrusted repo scope",
                ])
            );
            let rules: Vec<(String, String, usize)> = api
                .origins
                .iter()
                .filter_map(|origin| match origin {
                    RepoConstraintOrigin::RoutingRule {
                        scope, rule, index, ..
                    } => Some((scope.clone(), rule.clone(), *index)),
                    RepoConstraintOrigin::InlinePolicy { .. } => None,
                })
                .collect();
            assert_eq!(
                rules,
                vec![
                    (
                        "db-org".to_string(),
                        "company-a-anthropic-only".to_string(),
                        0
                    ),
                    ("user".to_string(), "company-a".to_string(), 1),
                ]
            );
            // Intersection across layers inside one repository: db-repo inline
            // [corp-a-1, corp-a-2] ∩ user rule [corp-a-1..3], anthropic only.
            assert_eq!(
                api.permitted_accounts,
                strings(&["claude:corp-a-1", "claude:corp-a-2"])
            );
            assert!(api.origins.contains(&RepoConstraintOrigin::InlinePolicy {
                key: "repo.llm-policy.allowed-accounts".to_string(),
                scopes: strings(&["db-repo"]),
                values: strings(&["corp-a-1", "corp-a-2"]),
            }));
            // preferred-accounts: the rule prefers corp-a-3 then corp-a-2; only
            // corp-a-2 survived, and the untrusted layer's preference is ignored.
            assert_eq!(policy.preferred_accounts, strings(&["corp-a-2"]));

            // AND across match keys: a company-a rule that also demands
            // classification "personal" does not match company-a-api.
            let mut and_routing = routing.clone();
            and_routing[0].routing.rules[0].matcher.classification = one("personal");
            let and_policy = resolve_effective_repo_llm_policy(&three, &and_routing, &accounts)
                .expect("resolves");
            assert_eq!(
                and_policy.allowed_providers,
                strings(&["anthropic", "openai"]),
                "the org rule no longer matches, so openai is back"
            );
            assert_eq!(and_policy.allowed_accounts, strings(&["corp-a-2"]));
            assert_eq!(
                and_policy.permitted_accounts.len(),
                2,
                "claude and codex corp-a-2"
            );

            // Preferred ordering among several permitted accounts: without
            // company-a-api, corp-a-2 and corp-a-3 are both permitted and the
            // rule's order (corp-a-3 first) wins over the alphabetical order.
            let two = vec![oss_lib(), company_a_auth()];
            let ranked =
                resolve_effective_repo_llm_policy(&two, &routing, &accounts).expect("resolves");
            assert_eq!(ranked.allowed_accounts, strings(&["corp-a-3", "corp-a-2"]));
            assert_eq!(
                ranked.preferred_accounts,
                strings(&["corp-a-3", "corp-a-2"])
            );

            // --- Add personal-notes: the account sets are disjoint.
            let four = vec![
                oss_lib(),
                company_a_api(),
                company_a_auth(),
                personal_notes(),
            ];
            let err = resolve_effective_repo_llm_policy(&four, &routing, &accounts)
                .expect_err("company-a and personal policies are disjoint");
            let rendered = err.to_string();
            log.append(format!("disjoint error: {rendered}"));
            assert_eq!(err.kind, DisjointRepoPolicyKind::NoPermittedAccount);
            assert_eq!(err.code(), "disjoint-repository-llm-policy");
            assert!(
                rendered.starts_with("disjoint-repository-llm-policy: "),
                "{rendered}"
            );
            assert!(rendered.contains("company-a-api"), "{rendered}");
            assert!(rendered.contains("personal-notes"), "{rendered}");
            assert!(
                rendered.contains("personal-and-oss"),
                "names the rule: {rendered}"
            );
            let restricting = err.restricting_repositories();
            assert!(restricting.contains(&"company-a-api"), "{restricting:?}");
            assert!(restricting.contains(&"personal-notes"), "{restricting:?}");
            assert!(!restricting.contains(&"oss-lib"), "{restricting:?}");

            // --- Negative control 1: removing personal-notes restores Ok(["corp-a-2"]).
            let restored = resolve_effective_repo_llm_policy(&three, &routing, &accounts)
                .expect("removing personal-notes restores the policy");
            assert_eq!(restored.allowed_accounts, strings(&["corp-a-2"]));

            // --- Negative control 2: default-unmatched-policy = "deny" rejects
            // oss-lib until an explicit trusted rule matches it.
            let deny = routing_layers(Some(DefaultUnmatchedPolicy::Deny));
            let err = resolve_effective_repo_llm_policy(&three, &deny, &accounts)
                .expect_err("oss-lib matches nothing under deny");
            assert_eq!(
                err.kind,
                DisjointRepoPolicyKind::UnmatchedRepositoryDenied {
                    repositories: strings(&["oss-lib"])
                }
            );
            assert!(err.to_string().contains("oss-lib"), "{err}");
            // The untrusted layer's "allow" cannot soften the trusted "deny".
            assert_eq!(
                deny.iter()
                    .filter_map(|l| l.routing.default_unmatched_policy)
                    .collect::<Vec<_>>(),
                vec![DefaultUnmatchedPolicy::Deny, DefaultUnmatchedPolicy::Allow]
            );
            let mut deny_with_oss_rule = deny.clone();
            deny_with_oss_rule[1].routing.rules.insert(
                0,
                rule(
                    "oss-lib-explicit",
                    RoutingRuleMatch {
                        repo_id: one("oss-lib"),
                        ..RoutingRuleMatch::default()
                    },
                    None,
                    None,
                    None,
                ),
            );
            let allowed = resolve_effective_repo_llm_policy(&three, &deny_with_oss_rule, &accounts)
                .expect("an explicit rule admits oss-lib under deny");
            assert_eq!(allowed.allowed_accounts, strings(&["corp-a-2"]));
            assert_eq!(
                allowed.default_unmatched_policy,
                DefaultUnmatchedPolicy::Deny
            );
            assert!(allowed.repositories[0].matched_trusted_policy);

            // --- The empty provider intersection is its own diagnosis.
            let openai_only = GovernedRepo::new("openai-only").with_layer(
                trusted("db-repo"),
                RepoLlmPolicyConfig {
                    allowed_providers: Some(strings(&["openai"])),
                    ..RepoLlmPolicyConfig::default()
                },
            );
            let err = resolve_effective_repo_llm_policy(
                &[company_a_api(), openai_only],
                &routing,
                &accounts,
            )
            .expect_err("anthropic ∩ openai is empty");
            assert_eq!(err.kind, DisjointRepoPolicyKind::EmptyProviderIntersection);
            log.append("PASS");
        }

        /// Remote mode (`specs/Remote-LLM-Proxy-Account-Selection.md`
        /// § The portable policy, Q35): the portable form a device sends is
        /// the same whatever accounts the device has — even none — and the
        /// proxy host's evaluation of it over any account list equals the
        /// local resolver's result over that list, permitted set, providers,
        /// preferred ranking and fail-closed diagnosis alike.
        #[test]
        fn portable_policy_evaluates_like_the_local_resolver() {
            use crate::remote_policy::PortableRepoLlmPolicy;
            let log = crate::test_utils::TestLog::new(
                "portable_policy_evaluates_like_the_local_resolver",
            );
            let routing = routing_layers(None);
            let three = vec![oss_lib(), company_a_api(), company_a_auth()];

            let device = resolve_effective_repo_llm_policy(&three, &routing, &configured())
                .expect("the device's accounts satisfy the policy");
            let portable = PortableRepoLlmPolicy::from_resolutions(&device.repositories);
            log.append(format!("portable: {portable:#?}"));
            // A device without any account sends the same policy.
            let accountless = resolve_effective_repo_llm_policy(&three, &routing, &[])
                .expect_err("no account on the device");
            assert_eq!(accountless.kind, DisjointRepoPolicyKind::NoPermittedAccount);
            assert_eq!(
                PortableRepoLlmPolicy::from_resolutions(&accountless.repositories),
                portable
            );
            assert!(portable.restricts());

            let claude = |name: &str| {
                ConfiguredAccount::new("claude", name, Some(UpstreamLlmProvider::Anthropic))
            };
            // The proxy host's accounts: other names, some shared labels.
            let proxy_hosts = [
                configured(),
                vec![claude("corp-a-2"), claude("corp-a-3"), claude("unrelated")],
                vec![
                    ConfiguredAccount::new("codex", "corp-a-2", Some(UpstreamLlmProvider::Openai)),
                    claude("corp-a-3"),
                ],
            ];
            for accounts in &proxy_hosts {
                let local = resolve_effective_repo_llm_policy(&three, &routing, accounts);
                let remote = portable.evaluate(accounts);
                log.append(format!(
                    "accounts {accounts:?}: local {local:?} remote {remote:?}"
                ));
                match (local, remote) {
                    (Ok(local), Ok(remote)) => {
                        assert_eq!(remote.permitted_accounts, local.permitted_accounts);
                        assert_eq!(remote.allowed_providers, local.allowed_providers);
                        assert_eq!(remote.allowed_accounts, local.allowed_accounts);
                        assert_eq!(remote.preferred_accounts, local.preferred_accounts);
                        assert_eq!(remote.governed_repositories, local.governed_repositories);
                    }
                    (Err(local), Err(remote)) => assert_eq!(remote.kind, local.kind),
                    (local, remote) => {
                        panic!(
                            "local {local:?} and remote {remote:?} disagree (log: {})",
                            log.path().display()
                        )
                    }
                }
            }

            // A disjoint set (personal and corporate) is disjoint remotely too.
            let disjoint = resolve_effective_repo_llm_policy(
                &[personal_notes(), company_a_api()],
                &routing,
                &configured(),
            )
            .expect_err("disjoint");
            let remote = PortableRepoLlmPolicy::from_resolutions(&disjoint.repositories)
                .evaluate(&configured())
                .expect_err("disjoint remotely");
            assert_eq!(remote.kind, disjoint.kind);
            assert_eq!(
                remote.restricting_repositories(),
                disjoint.restricting_repositories()
            );
        }

        /// An untrusted in-tree narrowing narrows; an untrusted widening is
        /// rejected (and reported) rather than widening the repository.
        #[test]
        fn t_untrusted_inline_policy_only_narrows() {
            let accounts = configured();
            let narrowed = GovernedRepo::new("company-a-auth")
                .with_layer(
                    trusted("workspace-manifest"),
                    accounts_policy(&["corp-a-2", "corp-a-3"]),
                )
                .with_layer(untrusted("repo"), accounts_policy(&["claude:corp-a-3"]));
            let policy = resolve_effective_repo_llm_policy(&[narrowed], &[], &accounts)
                .expect("narrowing resolves");
            assert_eq!(policy.allowed_accounts, strings(&["corp-a-3"]));

            let widened = GovernedRepo::new("company-a-auth")
                .with_layer(
                    trusted("workspace-manifest"),
                    accounts_policy(&["corp-a-2"]),
                )
                .with_layer(
                    untrusted("repo"),
                    accounts_policy(&["corp-a-2", "personal-1"]),
                );
            let policy = resolve_effective_repo_llm_policy(&[widened], &[], &accounts)
                .expect("the widening is rejected, not fatal");
            assert_eq!(policy.allowed_accounts, strings(&["corp-a-2"]));
            assert_eq!(
                policy.repositories[0].rejected_widenings,
                strings(&[
                    "repo.llm-policy.allowed-accounts entries [\"personal-1\"] from the untrusted repo scope"
                ])
            );
            // An untrusted-only inline restriction does not count as a trusted
            // match under deny.
            let deny = vec![RoutingLayer::new(
                trusted("user"),
                CredentialRoutingConfig {
                    default_unmatched_policy: Some(DefaultUnmatchedPolicy::Deny),
                    rules: Vec::new(),
                },
            )];
            let self_declared = GovernedRepo::new("self-declared")
                .with_layer(untrusted("repo"), accounts_policy(&["corp-a-1"]));
            assert!(matches!(
                resolve_effective_repo_llm_policy(&[self_declared], &deny, &accounts)
                    .map_err(|e| e.kind),
                Err(DisjointRepoPolicyKind::UnmatchedRepositoryDenied { .. })
            ));
            // No governed repository and no restriction: every account, every provider.
            let open = resolve_effective_repo_llm_policy(&[], &[], &accounts).expect("open");
            assert!(!open.providers_restricted);
            assert_eq!(open.permitted_accounts.len(), accounts.len());
            // ... but no configured account at all fails closed.
            assert_eq!(
                resolve_effective_repo_llm_policy(&[], &[], &[]).map_err(|e| e.kind),
                Err(DisjointRepoPolicyKind::NoPermittedAccount)
            );
        }

        /// Layers read from a real `config-core` resolution: `repo.llm-policy`
        /// and the workspace membership entry, each with the loaded tier, and
        /// `credentials.routing` per layer (so first-match stays per layer).
        #[test]
        fn t_layers_are_read_from_a_resolved_configuration() {
            let dir = tempfile::tempdir().expect("tempdir");
            let user = dir.path().join("user.toml");
            let repo = dir.path().join("repo.toml");
            std::fs::write(
                &user,
                "[repo.llm-policy]\nallowed-accounts = [\"corp-a-1\", \"corp-a-2\"]\n\
                 [[credentials.routing.rules]]\nname = \"r\"\nmatch = { organization = \"company-a\" }\n\
                 allowed-providers = [\"anthropic\"]\n",
            )
            .expect("user");
            std::fs::write(
                &repo,
                "[repo.llm-policy]\nallowed-accounts = [\"corp-a-2\"]\nclassification = \"personal\"\n\
                 [repositories.api.llm-policy]\nallowed-providers = [\"anthropic\"]\n",
            )
            .expect("repo");
            let paths = config_core::paths::Paths {
                system: dir.path().join("absent.toml"),
                user,
                repo: Some(repo),
                repo_user: None,
                cli_config: None,
            };
            let resolved = config_core::load_all_with_policy(
                &paths,
                None,
                &[],
                config_core::FileLayerPolicy::RejectInvalid,
            )
            .expect("loads");
            let layers =
                crate::routing::repo_policy_layers_from_resolved(&resolved.layers, Some("api"))
                    .expect("layers");
            let tags: Vec<(&str, ConfigScopeTier)> =
                layers.iter().map(|l| (l.scope.tag.as_str(), l.scope.tier)).collect();
            assert_eq!(
                tags,
                vec![
                    ("user", ConfigScopeTier::Configured),
                    ("repo", ConfigScopeTier::Untrusted),
                    ("repo", ConfigScopeTier::Untrusted),
                ]
            );
            let routing =
                crate::routing::routing_layers_from_resolved(&resolved.layers).expect("routing");
            assert_eq!(routing.len(), 1);
            assert_eq!(routing[0].scope.tag, "user");
            let repo = GovernedRepo {
                id: "api".to_string(),
                remote_url: Some("git@github.com:company-a/api.git".to_string()),
                path: None,
                policy_layers: layers,
            };
            let policy = resolve_effective_repo_llm_policy(&[repo], &routing, &configured())
                .expect("resolves");
            assert_eq!(policy.allowed_accounts, strings(&["corp-a-2"]));
            assert_eq!(policy.allowed_providers, strings(&["anthropic"]));
            // The untrusted classification never reached the subject.
            assert_eq!(policy.repositories[0].subject.classification, None);
        }

        /// SDS7: a custom (self-hosted) provider in the routing vocabulary. A
        /// repository allowing only `custom:home-llm` (as a provider, or as an
        /// account) permits the account that provider stands for and no hosted
        /// account, including a hosted account that shares its label; without the
        /// custom account configured the policy fails closed.
        #[test]
        fn test_custom_providers_route_like_hosted_ones() {
            let accounts = crate::routing::with_custom_provider_accounts(
                vec![
                    ConfiguredAccount::new(
                        "claude",
                        "home-llm",
                        Some(UpstreamLlmProvider::Anthropic),
                    ),
                    ConfiguredAccount::new(
                        "claude",
                        "personal-1",
                        Some(UpstreamLlmProvider::Anthropic),
                    ),
                ],
                ["home-llm"],
            );
            assert_eq!(
                accounts.last().and_then(ConfiguredAccount::provider_token).as_deref(),
                Some("custom:home-llm")
            );
            for policy in [
                RepoLlmPolicyConfig {
                    allowed_providers: Some(strings(&["custom:home-llm"])),
                    ..RepoLlmPolicyConfig::default()
                },
                accounts_policy(&["custom:home-llm"]),
            ] {
                let repo = GovernedRepo::new("private-notes").with_layer(trusted("user"), policy);
                let resolved =
                    resolve_effective_repo_llm_policy(std::slice::from_ref(&repo), &[], &accounts)
                        .expect("the custom account is permitted");
                assert_eq!(
                    resolved.permitted_accounts,
                    vec![ConfiguredAccount::custom("home-llm")],
                    "{resolved:?}"
                );
                assert!(resolved.permits_token("custom:home-llm"));
                assert!(!resolved.permits_token("claude:home-llm"));
                // Without the custom provider configured, nothing is permitted.
                let without = resolve_effective_repo_llm_policy(&[repo], &[], &accounts[..2])
                    .expect_err("fails closed");
                assert_eq!(without.code(), DISJOINT_REPOSITORY_LLM_POLICY_CODE);
            }
            // Negative control: a hosted provider restriction does not admit it.
            let hosted = GovernedRepo::new("api").with_layer(
                untrusted("repo"),
                RepoLlmPolicyConfig {
                    allowed_providers: Some(strings(&["anthropic"])),
                    ..RepoLlmPolicyConfig::default()
                },
            );
            let resolved =
                resolve_effective_repo_llm_policy(&[hosted], &[], &accounts).expect("resolves");
            assert!(!resolved.permits(&ConfiguredAccount::custom("home-llm")));
        }
    }
}
