// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for the `[extensions]` section, and the manifest
//! filename rule every Extension loader shares.
//!
//! An Extension bundles skill files, MCP servers, plugins, and the credentials
//! those pieces require (see `crates/ah-extensions` and `specs/Extensions.md`).
//! The `[extensions] default` key declares the default Extension set for a scope, as a
//! list of `name[@version]` references — mirroring `[bundles.<name>]` and
//! resolved like `manager.auto-answer` (`specs/Configuration.md`).
//!
//! The section is read only as `[extensions]`. The pre-rebrand `[extras]`
//! spelling is **not** an alias for it: the Extensions campaign is a clean break
//! for this section (`milestones/2026-09-25-Extensions.milestones.org`,
//! "backwards compatibility for [extras] is explicitly not required"). Every key
//! under `[extras]` — the section keys and the per-Extension
//! `extras.<name>.*` keys alike — is a retired key that makes its layer fail to
//! load, naming the `extensions.*` replacement (`config-core`'s loader).
//!
//! # The section shares its namespace with the per-Extension keys
//!
//! Since Enabled-Practices EP1 the per-Extension keys live directly under the
//! same table: `extensions.<name>.enabled`, `extensions.<name>.options.<key>`,
//! … So the section's own keys ([`RESERVED_EXTENSION_NAMES`]: `default` and
//! `trust`) are names no Extension may take — an Extension named `default`
//! would put its enablement at `extensions.default.enabled`, where the
//! `default` array lives. The manifest validator refuses such a name at
//! install time, and [`reserved_name_faults`] reports a layer that writes
//! per-Extension keys under a reserved name.
//!
//! ```toml
//! # .agents/config.toml (repo scope) — applies to every workspace including
//! # this repo, since Repo scope IS the workspace-inheritance mechanism.
//! [extensions]
//! default = ["figma-wireframing", "spec-review"]
//! ```
//!
//! Extension grants are **security-critical**: because Extensions carry code execution,
//! network egress, and secret access, `extensions.default` participates in the
//! **monotonic policy floor** (`specs/Configuration.md`
//! §"Security-critical keys and the monotonic policy floor"). This crate only
//! carries the raw declaration; the privilege classification and floor clamp run
//! at resolution time in `ah-cli` (which depends on `ah-extensions`), because
//! `ah-config-types` deliberately does **not** depend on `ah-extensions`. The
//! references are therefore stored verbatim as `name[@version]` strings and
//! parsed via `ah_extensions::ExtensionRef` downstream.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The keys the `[extensions]` section itself owns, which therefore cannot be
/// Extension names (`specs/Extensions.md` §"Reserved names").
///
/// Every field of [`ExtensionsConfig`] is listed here (by its TOML spelling);
/// `test_reserved_names_cover_every_section_field` fails when a field is added
/// to the section without reserving its name.
pub const RESERVED_EXTENSION_NAMES: &[&str] = &["default", "trust"];

/// Whether `name` is one of the [`RESERVED_EXTENSION_NAMES`].
///
/// Exact, case-sensitive match: Extension names are lowercase registry
/// components, and the configuration keys they become are case-sensitive.
pub fn is_reserved_extension_name(name: &str) -> bool {
    RESERVED_EXTENSION_NAMES.contains(&name)
}

/// The keys the reserved `[extensions.trust]` table may hold
/// ([`ExtensionsTrustConfig`]'s fields, by their TOML spelling).
const TRUST_KEYS: &[&str] = &["unsigned", "require-signature"];

/// Faults for a configuration layer document (`json`, the layer as JSON) that
/// uses a reserved section key as an Extension's per-Extension key namespace:
/// a table at `extensions.default` (whose value is the default-set array), or
/// a key under `extensions.trust` that is not one of the trust policy's keys
/// (`extensions.trust.enabled`, `extensions.trust.options`, …).
///
/// Each fault is `(dotted key, problem)` and never quotes a value, so the
/// loader can report it through its value-free layer diagnostics.
pub fn reserved_name_faults(json: &serde_json::Value) -> Vec<(String, String)> {
    let Some(section) = json.get("extensions").and_then(|value| value.as_object()) else {
        return Vec::new();
    };
    let mut faults = Vec::new();
    if section.get("default").is_some_and(|value| value.is_object()) {
        faults.push((
            "extensions.default".to_string(),
            "`default` is the [extensions] default-set list and a reserved name; no Extension \
             may be named `default`"
                .to_string(),
        ));
    }
    if let Some(trust) = section.get("trust").and_then(|value| value.as_object()) {
        for key in trust.keys().filter(|key| !TRUST_KEYS.contains(&key.as_str())) {
            faults.push((
                format!("extensions.trust.{key}"),
                "`trust` is the [extensions.trust] install policy and a reserved name; no \
                 Extension may be named `trust`"
                    .to_string(),
            ));
        }
    }
    faults
}

/// The retired name of a configured Extension set, and its replacement.
///
/// Three kinds of configuration entry named an Extension set `extras` before
/// the Extensions rebrand (`milestones/2026-09-25-Extensions.milestones.org`,
/// M3 and M5): a `[[review_agents]]` entry and a `[roles.<role>]` table (the
/// role's own base set), and an `[execution-profiles.<name>]` profile (the
/// per-task overrides it launches with). The old key is still read, so a
/// user's existing file keeps its Extensions, and `ah config` warns of it,
/// naming the file and the key; only `extensions` is written and documented.
/// Dropping the old key is
/// `issues/2026-11-28-drop-the-retired-extras-key-of-a-role-after-one-release.org`.
pub const RETIRED_EXTENSIONS_KEY: (&str, &str) = ("extras", "extensions");

/// An entry that still uses the retired key ([`RETIRED_EXTENSIONS_KEY`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetiredExtrasKey {
    /// The dotted path of the retired key (`review_agents.0.extras`,
    /// `roles.reviewer.extras`, `execution-profiles.web.extras`).
    pub key: String,
    /// The dotted path it is renamed to.
    pub replacement: String,
    /// Whether the entry sets the replacement as well, which is a fault: the
    /// two cannot be merged without guessing which one the user meant.
    pub conflicts: bool,
}

/// The dotted path of every entry that may carry the retired key in a
/// configuration layer document, in document order: each `[[review_agents]]`
/// entry, each `[roles.<role>]` table and each `[execution-profiles.<name>]`
/// profile.
fn extension_set_entries(json: &serde_json::Value) -> Vec<(String, Vec<String>)> {
    let mut entries = Vec::new();
    if let Some(reviewers) = json.get("review_agents").and_then(|value| value.as_array()) {
        for index in 0..reviewers.len() {
            entries.push((
                format!("review_agents.{index}"),
                vec!["review_agents".to_string(), index.to_string()],
            ));
        }
    }
    for table in ["roles", "execution-profiles"] {
        if let Some(map) = json.get(table).and_then(|value| value.as_object()) {
            for name in map.keys() {
                entries.push((
                    format!("{table}.{name}"),
                    vec![table.to_string(), name.clone()],
                ));
            }
        }
    }
    entries
}

/// The entry at `path` (object keys and array indices) in `json`.
fn entry<'a>(json: &'a serde_json::Value, path: &[String]) -> Option<&'a serde_json::Value> {
    path.iter().try_fold(json, |value, step| match value {
        serde_json::Value::Array(items) => step.parse::<usize>().ok().and_then(|i| items.get(i)),
        serde_json::Value::Object(map) => map.get(step),
        _ => None,
    })
}

/// [`entry`], mutably.
fn entry_mut<'a>(
    json: &'a mut serde_json::Value,
    path: &[String],
) -> Option<&'a mut serde_json::Value> {
    path.iter().try_fold(json, |value, step| match value {
        serde_json::Value::Array(items) => {
            step.parse::<usize>().ok().and_then(|i| items.get_mut(i))
        }
        serde_json::Value::Object(map) => map.get_mut(step),
        _ => None,
    })
}

/// Every entry in a configuration layer document (`json`) that uses the
/// retired `extras` key (see [`RETIRED_EXTENSIONS_KEY`] for which entries).
pub fn retired_extras_keys(json: &serde_json::Value) -> Vec<RetiredExtrasKey> {
    let (retired, replacement) = RETIRED_EXTENSIONS_KEY;
    let mut found = Vec::new();
    for (prefix, path) in extension_set_entries(json) {
        let Some(entry) = entry(json, &path).and_then(|entry| entry.as_object()) else {
            continue;
        };
        if entry.contains_key(retired) {
            found.push(RetiredExtrasKey {
                key: format!("{prefix}.{retired}"),
                replacement: format!("{prefix}.{replacement}"),
                conflicts: entry.contains_key(replacement),
            });
        }
    }
    found
}

/// Rename the retired `extras` key of every entry in `json` to `extensions`,
/// in place, and return the faults: an entry that sets both keys is left as
/// it is and reported, naming the key.
pub fn rename_retired_extras_keys(json: &mut serde_json::Value) -> Vec<(String, String)> {
    let (retired, replacement) = RETIRED_EXTENSIONS_KEY;
    let mut faults = Vec::new();
    for (prefix, path) in extension_set_entries(json) {
        let Some(entry) = entry_mut(json, &path).and_then(|entry| entry.as_object_mut()) else {
            continue;
        };
        if !entry.contains_key(retired) {
            continue;
        }
        if entry.contains_key(replacement) {
            faults.push((
                format!("{prefix}.{retired}"),
                format!(
                    "retired key, set together with {prefix}.{replacement}; keep only \
                     {replacement}"
                ),
            ));
            continue;
        }
        if let Some(value) = entry.remove(retired) {
            entry.insert(replacement.to_string(), value);
        }
    }
    faults
}

/// Canonical filename for an Extension manifest (`specs/Extensions.md`
/// §"The Extension Model").
pub const EXTENSION_MANIFEST_FILENAME: &str = "extension.toml";

/// Pre-rebrand filename for an Extension manifest. It is still **read**, so
/// source trees, store entries and Marketplace artifacts created before the
/// rename keep loading, but a directory may not carry both names (see
/// [`select_manifest_filename`]). Extensions M7 renames the shipped ah-lib
/// built-ins.
pub const LEGACY_EXTRA_MANIFEST_FILENAME: &str = "extra.toml";

/// Every filename an Extension manifest may have, canonical first.
pub const MANIFEST_FILENAMES: [&str; 2] =
    [EXTENSION_MANIFEST_FILENAME, LEGACY_EXTRA_MANIFEST_FILENAME];

/// A directory holds both `extension.toml` and the legacy `extra.toml`.
///
/// Refused rather than resolved by a precedence rule: the two files would
/// describe the same Extension twice, and silently loading one of them leaves
/// the other looking authoritative to whoever edits it. The Extension payload
/// loader never lets iteration order choose a winner between overlapping
/// declarations, and the manifest is held to the same rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AmbiguousManifest;

impl std::fmt::Display for AmbiguousManifest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "ambiguous Extension manifest: both {EXTENSION_MANIFEST_FILENAME} and the legacy \
             {LEGACY_EXTRA_MANIFEST_FILENAME} are present; keep only \
             {EXTENSION_MANIFEST_FILENAME}"
        )
    }
}

impl std::error::Error for AmbiguousManifest {}

/// Choose the manifest filename from which of the two candidates exist.
///
/// This is the single statement of the rule. It does no I/O, so each loader
/// probes presence its own way: the payload loader through a held, no-follow
/// directory handle, [`discover_manifest_in`] by path.
///
/// - only `extension.toml` → `extension.toml`;
/// - only `extra.toml` → `extra.toml` (legacy read);
/// - both → [`AmbiguousManifest`];
/// - neither → `None`.
pub fn select_manifest_filename(
    canonical_present: bool,
    legacy_present: bool,
) -> Result<Option<&'static str>, AmbiguousManifest> {
    match (canonical_present, legacy_present) {
        (true, true) => Err(AmbiguousManifest),
        (true, false) => Ok(Some(EXTENSION_MANIFEST_FILENAME)),
        (false, true) => Ok(Some(LEGACY_EXTRA_MANIFEST_FILENAME)),
        (false, false) => Ok(None),
    }
}

/// Discovers the Extension manifest file within `dir` under
/// [`select_manifest_filename`].
///
/// A candidate counts as present when a directory entry of that name exists in
/// any form (a symlink or a directory included), so a stray entry cannot make
/// the other file look like the only manifest. Whoever reads the chosen file
/// still has to reject anything that is not a regular file.
pub fn discover_manifest_in(dir: &Path) -> Result<Option<PathBuf>, AmbiguousManifest> {
    let present = |name: &str| dir.join(name).symlink_metadata().is_ok();
    Ok(select_manifest_filename(
        present(EXTENSION_MANIFEST_FILENAME),
        present(LEGACY_EXTRA_MANIFEST_FILENAME),
    )?
    .map(|name| dir.join(name)))
}

/// Configuration for the `[extensions]` section.
///
/// The single knob today is `default` — the default Extension set for the scope.
/// It is precedence-participating with **no default here**: `None` means no
/// layer set it, and the effective set is composed after the layers merge (and,
/// for the security dimension, under the monotonic policy floor).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct ExtensionsConfig {
    /// The default Extension set for this scope, as `name[@version]` references.
    ///
    /// TOML: `[extensions] default = ["figma-wireframing", "spec-review@1.2.0"]`.
    ///
    /// Because configuration arrays are replaced wholesale on merge
    /// (`config-core`), a higher-precedence scope's list replaces a lower one's
    /// rather than concatenating. A lower-trust scope may thereby *narrow*
    /// (remove) freely, but the monotonic policy floor clamps any *privileged*
    /// Extension it tries to add that the user/org floor does not permit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Vec<String>>,

    /// The install-time trust policy for signature verification (`[extensions.trust]`).
    ///
    /// Governs how `ah extensions install|add` treats an **unsigned / untrusted**
    /// source (a local `--from` directory, or a Marketplace artifact lacking a
    /// valid trust-anchored signature). See [`ExtensionsTrustConfig`]. The raw
    /// declaration is carried here; `ah-extensions` classifies it into a runtime
    /// `TrustPolicy` (this crate deliberately does not depend on `ah-extensions`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust: Option<ExtensionsTrustConfig>,
}

impl ExtensionsConfig {
    /// The declared default Extension references, or an empty slice when unset.
    pub fn default_refs(&self) -> &[String] {
        self.default.as_deref().unwrap_or(&[])
    }

    /// The declared trust policy for this scope, if any layer set it.
    pub fn trust(&self) -> Option<&ExtensionsTrustConfig> {
        self.trust.as_ref()
    }
}

/// The install-time trust policy (`[extensions.trust]`).
///
/// Because third-party Extensions run code, request credentials, and reach the
/// network, installing an unsigned/untrusted one is a security decision. This
/// section declares how the installer treats such a source
/// (`specs/Extensions.md` §"Extensions Marketplace").
///
/// ```toml
/// [extensions.trust]
/// unsigned = "warn"          # "refuse" | "warn" | "allow"
/// require-signature = false  # when true, every install must be trust-anchored
/// ```
///
/// A signed Extension fetched from a Marketplace registry is verified against the
/// registry's `publishers.toml` trust anchor regardless of this policy — the
/// policy only relaxes/tightens what happens for an **unsigned** source.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub struct ExtensionsTrustConfig {
    /// How to treat an unsigned/untrusted source: refuse (error), warn (install
    /// with a surfaced warning), or allow (install silently). Unset ⇒ the
    /// engine default (`warn`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsigned: Option<UnsignedTrustPolicy>,

    /// Require every install to carry a trust-anchored signature. When `true`,
    /// an unsigned source is refused regardless of the `unsigned` disposition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_signature: Option<bool>,
}

/// Disposition for an unsigned/untrusted Extension source under `[extensions.trust]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnsignedTrustPolicy {
    /// Refuse to install an unsigned/untrusted Extension (fail closed).
    Refuse,
    /// Install, but surface an honest warning that the source is unsigned.
    Warn,
    /// Install an unsigned/untrusted Extension silently (opt-in relaxation).
    Allow,
}

impl UnsignedTrustPolicy {
    /// The config token (`refuse` | `warn` | `allow`), so downstream crates can
    /// classify without depending on this type.
    pub fn as_token(self) -> &'static str {
        match self {
            UnsignedTrustPolicy::Refuse => "refuse",
            UnsignedTrustPolicy::Warn => "warn",
            UnsignedTrustPolicy::Allow => "allow",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extensions_config_deserialization() {
        let toml = r#"
default = ["figma-wireframing", "spec-review@1.2.0"]
"#;
        let config: ExtensionsConfig = toml::from_str(toml).unwrap();
        assert_eq!(
            config.default,
            Some(vec![
                "figma-wireframing".to_string(),
                "spec-review@1.2.0".to_string()
            ])
        );
        assert_eq!(config.default_refs().len(), 2);
    }

    #[test]
    fn test_extensions_config_defaults() {
        let config = ExtensionsConfig::default();
        assert!(config.default.is_none());
        assert!(config.default_refs().is_empty());
    }

    #[test]
    fn test_extensions_trust_deserialization() {
        let toml = r#"
default = ["figma-wireframing"]

[trust]
unsigned = "refuse"
require-signature = true
"#;
        let config: ExtensionsConfig = toml::from_str(toml).unwrap();
        let trust = config.trust().expect("trust section present");
        assert_eq!(trust.unsigned, Some(UnsignedTrustPolicy::Refuse));
        assert_eq!(trust.require_signature, Some(true));
    }

    /// Every key the section serializes is reserved, so adding a field to
    /// [`ExtensionsConfig`] or [`ExtensionsTrustConfig`] without reserving it
    /// fails here rather than letting an Extension take that name.
    #[test]
    fn test_reserved_names_cover_every_section_field() {
        let full = ExtensionsConfig {
            default: Some(vec!["a".to_string()]),
            trust: Some(ExtensionsTrustConfig {
                unsigned: Some(UnsignedTrustPolicy::Refuse),
                require_signature: Some(true),
            }),
        };
        let section = serde_json::to_value(&full).unwrap();
        let mut section_keys: Vec<&str> =
            section.as_object().unwrap().keys().map(String::as_str).collect();
        section_keys.sort_unstable();
        let mut reserved = RESERVED_EXTENSION_NAMES.to_vec();
        reserved.sort_unstable();
        assert_eq!(section_keys, reserved);
        let mut trust_keys: Vec<&str> =
            section["trust"].as_object().unwrap().keys().map(String::as_str).collect();
        trust_keys.sort_unstable();
        let mut expected = TRUST_KEYS.to_vec();
        expected.sort_unstable();
        assert_eq!(trust_keys, expected);
        assert!(is_reserved_extension_name("default"));
        assert!(is_reserved_extension_name("trust"));
        assert!(!is_reserved_extension_name("Default"));
        assert!(!is_reserved_extension_name("defaults"));
    }

    #[test]
    fn test_reserved_name_faults_flag_per_extension_keys_under_reserved_names() {
        let ok = serde_json::json!({ "extensions": {
            "default": ["a"],
            "trust": { "unsigned": "warn", "require-signature": false },
            "figma": { "enabled": true }
        }});
        assert!(reserved_name_faults(&ok).is_empty());
        let bad = serde_json::json!({ "extensions": {
            "default": { "enabled": true },
            "trust": { "unsigned": "warn", "enabled": true, "options": { "k": "v" } }
        }});
        let faults: Vec<String> = reserved_name_faults(&bad).into_iter().map(|f| f.0).collect();
        assert_eq!(
            faults,
            vec![
                "extensions.default".to_string(),
                "extensions.trust.enabled".to_string(),
                "extensions.trust.options".to_string()
            ]
        );
        assert!(reserved_name_faults(&serde_json::json!({})).is_empty());
    }

    /// A role's retired `extras` key is found in `[[review_agents]]` entries
    /// and `[roles.<role>]` tables, renamed in place to `extensions` with its
    /// value, and an entry setting both keys is left alone and reported.
    #[test]
    fn test_retired_extras_keys_are_found_and_renamed() {
        let mut json = serde_json::json!({
            "review_agents": [
                { "name": "migrations", "extras": ["schema-lint"], "with": ["spec-review"] },
                { "name": "current", "extensions": ["kept"] },
                { "name": "both", "extras": ["a"], "extensions": ["b"] }
            ],
            "roles": { "reviewer": { "extras": ["r"], "without": ["x"] }, "planning": { "with": ["p"] } },
            "execution-profiles": { "web": { "extras": { "with": ["figma"] }, "model": "opus" } },
            "extensions": { "extras": { "enabled": true } }
        });

        let found = retired_extras_keys(&json);
        assert_eq!(
            found,
            vec![
                RetiredExtrasKey {
                    key: "review_agents.0.extras".to_string(),
                    replacement: "review_agents.0.extensions".to_string(),
                    conflicts: false,
                },
                RetiredExtrasKey {
                    key: "review_agents.2.extras".to_string(),
                    replacement: "review_agents.2.extensions".to_string(),
                    conflicts: true,
                },
                RetiredExtrasKey {
                    key: "roles.reviewer.extras".to_string(),
                    replacement: "roles.reviewer.extensions".to_string(),
                    conflicts: false,
                },
                RetiredExtrasKey {
                    key: "execution-profiles.web.extras".to_string(),
                    replacement: "execution-profiles.web.extensions".to_string(),
                    conflicts: false,
                },
            ],
            "an Extension named `extras` under [extensions] is not a role key"
        );

        let faults = rename_retired_extras_keys(&mut json);
        assert_eq!(
            faults.iter().map(|fault| fault.0.as_str()).collect::<Vec<_>>(),
            vec!["review_agents.2.extras"]
        );
        assert_eq!(
            json["review_agents"][0],
            serde_json::json!({ "name": "migrations", "extensions": ["schema-lint"], "with": ["spec-review"] })
        );
        assert_eq!(
            json["review_agents"][1],
            serde_json::json!({ "name": "current", "extensions": ["kept"] })
        );
        assert_eq!(
            json["review_agents"][2],
            serde_json::json!({ "name": "both", "extras": ["a"], "extensions": ["b"] }),
            "an entry with both keys is not merged"
        );
        assert_eq!(
            json["roles"]["reviewer"],
            serde_json::json!({ "extensions": ["r"], "without": ["x"] })
        );
        assert_eq!(
            json["execution-profiles"]["web"],
            serde_json::json!({ "extensions": { "with": ["figma"] }, "model": "opus" })
        );
        assert_eq!(
            json["extensions"],
            serde_json::json!({ "extras": { "enabled": true } })
        );
        assert_eq!(
            retired_extras_keys(&json).len(),
            1,
            "only the conflicting entry is left"
        );
    }

    #[test]
    fn test_extensions_trust_absent_by_default() {
        let config = ExtensionsConfig::default();
        assert!(config.trust().is_none());
    }

    /// `[extensions]` is the section; `[extras]` is not an alias for it.
    ///
    /// The field that owns the section in `ah-cli` (`Config.extensions`)
    /// carries no `#[serde(alias = "extras")]`, so a legacy `[extras] default`
    /// leaves the section absent. Mirrored here on a minimal outer struct of
    /// the same shape; the real `ah-cli` struct and the layered merge are
    /// covered by `tests/extensions_config_precedence.rs` and `ah-cli`'s tests.
    #[test]
    fn test_extensions_section_has_no_extras_alias() {
        #[derive(serde::Deserialize)]
        struct Outer {
            extensions: Option<ExtensionsConfig>,
        }

        let canonical: Outer =
            toml::from_str("[extensions]\ndefault = [\"figma-wireframing\"]\n").unwrap();
        assert_eq!(
            canonical.extensions.and_then(|e| e.default),
            Some(vec!["figma-wireframing".to_string()])
        );

        let legacy: Outer =
            toml::from_str("[extras]\ndefault = [\"figma-wireframing\"]\n").unwrap();
        assert!(
            legacy.extensions.is_none(),
            "[extras] must not configure the [extensions] section"
        );
    }

    #[test]
    fn test_select_manifest_filename_covers_every_combination() {
        assert_eq!(select_manifest_filename(false, false), Ok(None));
        assert_eq!(
            select_manifest_filename(true, false),
            Ok(Some(EXTENSION_MANIFEST_FILENAME))
        );
        assert_eq!(
            select_manifest_filename(false, true),
            Ok(Some(LEGACY_EXTRA_MANIFEST_FILENAME))
        );
        assert_eq!(select_manifest_filename(true, true), Err(AmbiguousManifest));
        let message = AmbiguousManifest.to_string();
        assert!(
            message.contains("extension.toml") && message.contains("extra.toml"),
            "the refusal must name both files: {message}"
        );
        assert_eq!(MANIFEST_FILENAMES[0], EXTENSION_MANIFEST_FILENAME);
    }

    #[test]
    fn test_manifest_discovery_on_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path();

        // Neither exists.
        assert_eq!(discover_manifest_in(path), Ok(None));

        // Only the legacy extra.toml exists: it is read.
        let extra_path = path.join(LEGACY_EXTRA_MANIFEST_FILENAME);
        std::fs::write(&extra_path, "name = 'test'").unwrap();
        assert_eq!(discover_manifest_in(path), Ok(Some(extra_path.clone())));

        // Both exist: refused, never resolved by precedence.
        let ext_path = path.join(EXTENSION_MANIFEST_FILENAME);
        std::fs::write(&ext_path, "name = 'test'").unwrap();
        assert_eq!(discover_manifest_in(path), Err(AmbiguousManifest));

        // Only extension.toml exists.
        std::fs::remove_file(&extra_path).unwrap();
        assert_eq!(discover_manifest_in(path), Ok(Some(ext_path)));

        // A legacy entry that is not a regular file still counts as present,
        // so it cannot hide behind the canonical manifest.
        std::fs::create_dir(&extra_path).unwrap();
        assert_eq!(discover_manifest_in(path), Err(AmbiguousManifest));
    }
}
