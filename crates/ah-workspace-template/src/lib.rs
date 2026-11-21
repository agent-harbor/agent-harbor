// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Workspace Template planning and materialization
//! (`specs/Workspace-Templates.md` §"CLI Surface and Materialization
//! Semantics").
//!
//! `ah workspace init --template` is split in two so the same code serves the
//! CLI, `--dry-run`, `ah repo init --template` and any library caller:
//!
//! 1. [`plan_workspace_template`] resolves the template, validates every
//!    `--set`/`--with` input, and computes a [`WorkspaceTemplatePlan`]: the
//!    `.ah-workspace` action, the configuration keys the template manages and
//!    how each differs from the current `.agents/workspace.toml`, the
//!    directories and starter READMEs to create or keep, and the setup hints
//!    for what could not be resolved. It reads the disk and writes nothing.
//! 2. [`apply_plan`] performs the plan idempotently: it merges the managed keys
//!    into the workspace file through the format-preserving compare-and-swap
//!    writer, creates missing directories, writes a starter `README.md` only
//!    where none exists (`create_new`, so a file that appears in the race
//!    window is never overwritten), and writes `.ah-workspace` only when the
//!    workspace has none.
//!
//! # What the template writes
//!
//! Applying a template adds no configuration store of its own; it writes
//! standard keys at the workspace-file scope:
//!
//! | Key                                                   | From                                                  |
//! | ----------------------------------------------------- | ----------------------------------------------------- |
//! | `extensions.<template>.enabled`, `.options.<key>`     | the template and its resolved `[[options]]`           |
//! | `extensions.<practice>.enabled`, `.options.<key>`     | `enabled_practices`/`practice_options`, **only** for a practice whose Extension resolves |
//! | `extensions.<connector>.enabled`                      | `--with`, only for a connector whose Extension resolves |
//! | `[[org.roles]]`, `org.escalation`, `org.spend`        | `roles` (merged by `id`), `escalation`, `monthly_spend_usd` |
//! | `schedules.<id>`, `triggers.<id>`                     | `schedules`, `triggers`                               |
//! | `question_automation.mode`                            | the `question_automation_mode` option of a zero-human template |
//! | `workspace_template.*`                                | the applied template, its practices and requested connectors |
//!
//! A practice or connector whose Extension is not installed is **not** enabled
//! (a launch refuses a missing Extension, so enabling it would break every
//! launch in the workspace). It is reported as a setup hint and recorded in
//! `workspace_template.enabled_practices` / `.connectors`, so re-running the
//! command once the Extension exists enables it.

mod confined;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ah_core::workspace::{self, WorkspaceConfig};
use ah_extensions::builtin::{CategorizedExtension, ExtensionSource, InstalledWithBuiltins};
use ah_extensions::schema::{
    AutonomyMode, ExtraManifest, ExtraOption, OptionType, OptionValue, WORKSPACE_TEMPLATE_CATEGORY,
    WorkspaceTemplateSpec,
};
use anyhow::{Context as _, Result, bail};
use cap_std::fs::Dir;
use config_core::provenance::{Provenance, Scope};
use config_core::workspace_file::WORKSPACE_FILE_PATH;
use serde::Serialize;

pub use confined::Anchor;

/// The Extension category of a practice (`specs/Enabled-Practices.md`).
const PRACTICE_CATEGORY: &str = "practice";

/// The only `question_automation.mode` a zero-human template supports
/// (`specs/Workspace-Templates.md` §"Shipped Manifests and Their Option
/// Contract").
const DEFAULT_QUESTION_AUTOMATION_MODE: &str = "oracle-consensus";

/// The option a zero-human template declares for the question-automation mode.
const QUESTION_AUTOMATION_OPTION: &str = "question_automation_mode";

// ---------------------------------------------------------------------------
// Credential probing
// ---------------------------------------------------------------------------

/// Whether a vault holds a named service credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", content = "detail", rename_all = "snake_case")]
pub enum CredentialPresence {
    /// A sealed service credential with this name exists.
    Present,
    /// The vault was read and holds no credential with this name.
    Missing,
    /// The vault could not be consulted (none on this device, unreadable); the
    /// reason is shown with the hint.
    Unknown(String),
}

/// Answers whether a connector's vault credential is already sealed, so
/// `--with` can report only the credentials still to add.
pub trait CredentialProbe {
    /// Whether the service credential `name` is in the vault: sealed under
    /// `service` when the manifest declares one (operator decision H; every
    /// connector credential does), under any service otherwise.
    fn presence(&self, name: &str, service: Option<&str>) -> CredentialPresence;
}

/// The probe over the local vault. It lists sealed object ids, which are opaque
/// metadata, so it never needs the vault unlocked.
pub struct VaultCredentialProbe {
    credentials_dir: Option<PathBuf>,
}

impl VaultCredentialProbe {
    /// A probe over the vault in `credentials_dir`; `None` (the directory could
    /// not be resolved) reports every credential as unknown.
    pub fn new(credentials_dir: Option<PathBuf>) -> Self {
        Self { credentials_dir }
    }
}

impl CredentialProbe for VaultCredentialProbe {
    fn presence(&self, name: &str, service: Option<&str>) -> CredentialPresence {
        let Some(dir) = &self.credentials_dir else {
            return CredentialPresence::Unknown("the credentials directory is not resolved".into());
        };
        let vault = ah_vault::Vault::open(dir);
        if !vault.is_initialized() {
            return CredentialPresence::Unknown(
                "no vault on this device (run `ah login` first)".into(),
            );
        }
        // A service credential's object id is `svc_<name>_<service>`. A
        // declared service names exactly one id; without one the service was
        // chosen when the credential was sealed, so any service counts.
        let sealed = |ids: &[String]| match service {
            Some(service) => ids.contains(&ah_vault::svc_object_id(name, service)),
            None => {
                let prefix = ah_vault::svc_object_id(name, "");
                ids.iter().any(|id| id.starts_with(&prefix))
            }
        };
        match vault.service_credential_ids() {
            Ok(ids) if sealed(&ids) => CredentialPresence::Present,
            Ok(_) => CredentialPresence::Missing,
            Err(error) => CredentialPresence::Unknown(format!("the vault is unreadable: {error}")),
        }
    }
}

// ---------------------------------------------------------------------------
// Template listing and lookup
// ---------------------------------------------------------------------------

/// One template as `ah workspace templates list` reports it.
#[derive(Debug, Clone, Serialize)]
pub struct TemplateSummary {
    /// The Extension name.
    pub name: String,
    /// Display title.
    pub title: Option<String>,
    /// Extension version.
    pub version: String,
    /// `department-owner` or `zero-human`.
    pub autonomy_mode: &'static str,
    /// Practices the template enables.
    pub enabled_practices: Vec<String>,
    /// Connectors suggested for `--with`.
    pub recommended_connectors: Vec<String>,
    /// One-line description.
    pub description: String,
    /// `built-in` or `installed`.
    pub source: &'static str,
}

/// The templates found and the Extensions whose manifests could not be read.
#[derive(Debug, Clone, Default)]
pub struct TemplateListing {
    /// The usable templates, sorted by name.
    pub templates: Vec<TemplateSummary>,
    /// One line per unreadable Extension (reported, never dropped).
    pub problems: Vec<String>,
}

fn summarize(entry: &CategorizedExtension) -> Option<TemplateSummary> {
    let spec = entry.manifest.workspace_template.as_ref()?;
    Some(TemplateSummary {
        name: entry.name.clone(),
        title: entry.manifest.title.clone(),
        version: entry.manifest.version.clone(),
        autonomy_mode: spec.autonomy_mode.token(),
        enabled_practices: spec.enabled_practices.clone(),
        recommended_connectors: spec.recommended_connectors.clone(),
        description: entry.manifest.description.clone(),
        source: match entry.source {
            ExtensionSource::Installed(_) => "installed",
            ExtensionSource::Builtin(_) => "built-in",
        },
    })
}

/// Every installed and built-in workspace template
/// (`LayeredExtensionStore::list_by_category`).
pub fn list_templates(store: &InstalledWithBuiltins) -> TemplateListing {
    let listing = store.layered().list_by_category(WORKSPACE_TEMPLATE_CATEGORY);
    TemplateListing {
        templates: listing.entries.iter().filter_map(summarize).collect(),
        problems: listing.problems,
    }
}

/// The template named `name`, or an error naming the templates that exist.
pub fn find_template(store: &InstalledWithBuiltins, name: &str) -> Result<CategorizedExtension> {
    let listing = store.layered().list_by_category(WORKSPACE_TEMPLATE_CATEGORY);
    if let Some(entry) = listing.entries.into_iter().find(|entry| entry.name == name) {
        return Ok(entry);
    }
    // A problem line for this very name explains why it is not listed.
    if let Some(problem) = listing.problems.iter().find(|line| line.contains(name)) {
        bail!("workspace template '{name}' cannot be used: {problem}");
    }
    let available = list_templates(store)
        .templates
        .iter()
        .map(|template| template.name.clone())
        .collect::<Vec<_>>();
    if let Ok(Some(_)) = store.layered().manifest(name) {
        bail!(
            "'{name}' is an Extension but not a workspace template (it does not carry the \
             '{WORKSPACE_TEMPLATE_CATEGORY}' category); templates: {}",
            available.join(", ")
        );
    }
    bail!(
        "unknown workspace template '{name}'; available templates: {} (see `ah workspace \
         templates list`)",
        if available.is_empty() {
            "(none)".to_string()
        } else {
            available.join(", ")
        }
    )
}

// ---------------------------------------------------------------------------
// Plan types
// ---------------------------------------------------------------------------

/// What the caller asked `ah workspace init --template` for.
#[derive(Debug, Clone, Default)]
pub struct TemplateRequest {
    /// The template Extension name.
    pub template: String,
    /// Raw `--set KEY=VALUE` overrides.
    pub overrides: Vec<String>,
    /// `--with` connector Extension names.
    pub connectors: Vec<String>,
    /// `--name`: the name given to a newly created `.ah-workspace`.
    pub name: Option<String>,
}

/// What happens to `.ah-workspace`.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum MarkerPlan {
    /// The workspace has none; one is written (without an identity: enrolling
    /// is `ah workspace enroll`).
    Create {
        /// The name written to it.
        name: Option<String>,
    },
    /// The workspace has one; it is left byte for byte as it is, so an
    /// enrolled `ws_<ULID>` identity survives.
    Keep {
        /// The identity it carries, if enrolled.
        id: Option<String>,
        /// The name it carries.
        name: Option<String>,
    },
}

/// How a managed key differs from the workspace file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    /// The key is not set yet.
    Add,
    /// The key is set to a different value.
    Update,
    /// The key already has the planned value.
    Unchanged,
}

/// One configuration key (or `[[org.roles]]` entry) the template manages.
#[derive(Debug, Clone, Serialize)]
pub struct KeyChange {
    /// The dotted key (`org.roles[founder_owner]` for a role entry).
    pub key: String,
    /// Whether it is added, updated or already current.
    pub change: ChangeKind,
    /// The value now in the file, for an update.
    pub old: Option<serde_json::Value>,
    /// The planned value.
    pub new: serde_json::Value,
}

/// The `.agents/workspace.toml` part of the plan.
#[derive(Debug, Clone, Serialize)]
pub struct ConfigurationPlan {
    /// The workspace file.
    pub path: PathBuf,
    /// Whether the file exists now.
    pub exists: bool,
    /// Every managed key and how it differs from the file.
    pub changes: Vec<KeyChange>,
}

/// Whether a directory exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectoryState {
    /// Already a directory.
    Exists,
    /// Created by the apply.
    Create,
}

/// What happens to a directory's starter `README.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadmeAction {
    /// Written.
    Create,
    /// A `README.md` exists; it is never overwritten.
    Keep,
    /// The template declares no starter text.
    None,
}

/// One `[[workspace_template.directories]]` entry in the plan.
#[derive(Debug, Clone, Serialize)]
pub struct DirectoryPlan {
    /// Workspace-relative, `/`-separated path.
    pub path: String,
    /// Whether the directory exists.
    pub directory: DirectoryState,
    /// What happens to its `README.md`.
    pub readme: ReadmeAction,
    #[serde(skip)]
    readme_text: Option<String>,
}

/// A connector requested with `--with`.
#[derive(Debug, Clone, Serialize)]
pub struct ConnectorPlan {
    /// The connector Extension name.
    pub name: String,
    /// `true` when its Extension resolves and is enabled; `false` when it is
    /// only recorded until it is installed.
    pub enabled: bool,
    /// The vault credentials it declares and whether each is sealed.
    pub credentials: Vec<ConnectorCredential>,
}

/// A vault credential a connector declares.
#[derive(Debug, Clone, Serialize)]
pub struct ConnectorCredential {
    /// The credential name.
    pub name: String,
    /// The vault service the manifest says it is sealed under (operator
    /// decision H); `None` when the Extension declares none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    /// The credential kind token (`api_key`, `bearer_token`, ...).
    pub kind: String,
    /// Whether the vault holds it.
    #[serde(flatten)]
    pub presence: CredentialPresence,
}

/// A fully computed template application. Built by
/// [`plan_workspace_template`], carried out by [`apply_plan`], printed by
/// [`render_plan`].
#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceTemplatePlan {
    /// The workspace root the template is applied to.
    pub root: PathBuf,
    /// Whether the root exists now.
    pub root_exists: bool,
    /// The template.
    pub template: TemplateSummary,
    /// The template's options after `--set` overrides and defaults, typed.
    pub options: BTreeMap<String, serde_json::Value>,
    /// The `.ah-workspace` action.
    pub marker: MarkerPlan,
    /// The workspace-file merge.
    pub configuration: ConfigurationPlan,
    /// Roles contributed to `[org.roles]`, with resolved spend caps.
    pub roles: Vec<ah_extensions::schema::TemplateRoleSpec>,
    /// `[org.escalation]`.
    pub escalation: BTreeMap<String, Vec<String>>,
    /// Recurring heartbeats, with resolved cron expressions.
    pub schedules: Vec<ah_extensions::schema::TemplateScheduleSpec>,
    /// Event-driven bindings.
    pub triggers: Vec<ah_extensions::schema::TemplateTriggerSpec>,
    /// Directories and starter READMEs.
    pub directories: Vec<DirectoryPlan>,
    /// Requested connectors.
    pub connectors: Vec<ConnectorPlan>,
    /// Actionable next steps for everything that could not be resolved. Never a
    /// failure.
    pub hints: Vec<String>,
    #[serde(skip)]
    assignments: Vec<Assignment>,
}

/// One edit of the workspace file.
#[derive(Debug, Clone)]
enum Assignment {
    /// Set the key at `segments` (kept as segments because an escalation
    /// category such as `spend.approve` contains a dot).
    Leaf {
        segments: Vec<String>,
        value: toml::Value,
    },
    /// Upsert array-of-tables `entries` into the array at `segments`, matching
    /// by their `id` field: the user's other entries are untouched.
    ById {
        segments: Vec<String>,
        entries: Vec<toml::Table>,
    },
}

// ---------------------------------------------------------------------------
// `--set` parsing and validation
// ---------------------------------------------------------------------------

/// Split raw `--set KEY=VALUE` arguments. A malformed pair or a key given twice
/// is an error: the values are not echoed, as a value may be a secret.
pub fn parse_overrides(raw: &[String]) -> Result<Vec<(String, String)>> {
    let mut parsed: Vec<(String, String)> = Vec::new();
    for item in raw {
        let Some((key, value)) = item.split_once('=') else {
            bail!("--set expects KEY=VALUE; an argument without '=' was given");
        };
        let key = key.trim();
        if key.is_empty() {
            bail!("--set expects KEY=VALUE; an argument with an empty key was given");
        }
        if parsed.iter().any(|(existing, _)| existing == key) {
            bail!("--set key '{key}' is given more than once");
        }
        parsed.push((key.to_string(), value.to_string()));
    }
    Ok(parsed)
}

/// The overrides split into the template's own options and nested
/// `<practice>.<option>` values.
struct SplitOverrides {
    options: BTreeMap<String, String>,
    practice: BTreeMap<String, String>,
}

/// A practice named by `enabled_practices` and what it resolved to.
struct PracticeResolution {
    name: String,
    manifest: Option<ExtraManifest>,
    /// Why it did not resolve, for the hint.
    problem: Option<String>,
    /// Whether no Extension of that name exists at all, as opposed to one that
    /// exists but cannot serve as the practice.
    absent: bool,
}

fn resolve_practices(
    store: &InstalledWithBuiltins,
    spec: &WorkspaceTemplateSpec,
) -> Vec<PracticeResolution> {
    spec.enabled_practices
        .iter()
        .map(|name| match store.layered().manifest(name) {
            Ok(Some(manifest)) if manifest.has_category(PRACTICE_CATEGORY) => PracticeResolution {
                name: name.clone(),
                manifest: Some(manifest),
                problem: None,
                absent: false,
            },
            Ok(Some(_)) => PracticeResolution {
                name: name.clone(),
                manifest: None,
                problem: Some(format!(
                    "'{name}' is an Extension but does not carry the '{PRACTICE_CATEGORY}' \
                     category"
                )),
                absent: false,
            },
            Ok(None) => PracticeResolution {
                name: name.clone(),
                manifest: None,
                problem: Some(format!(
                    "no Extension named '{name}' is installed or built in"
                )),
                absent: true,
            },
            Err(error) => PracticeResolution {
                name: name.clone(),
                manifest: None,
                problem: Some(format!("{error:#}")),
                absent: false,
            },
        })
        .collect()
}

/// The required options of a practice that have no default and no value from
/// the template (its `practice_options`, `--set <practice>.<option>` included)
/// or from the workspace file being merged into, in declaration order.
fn missing_required_options(
    manifest: &ExtraManifest,
    practice_options: &BTreeMap<String, OptionValue>,
    workspace_file: &toml::Table,
) -> Vec<String> {
    let stored = workspace_file
        .get("extensions")
        .and_then(|extensions| extensions.get(&manifest.name))
        .and_then(|entry| entry.get("options"))
        .and_then(toml::Value::as_table);
    manifest
        .options
        .iter()
        .filter(|option| option.required && option.default.is_none())
        .filter(|option| {
            !practice_options.contains_key(&format!("{}.{}", manifest.name, option.key))
                && !stored.is_some_and(|table| table.contains_key(&option.key))
        })
        .map(|option| option.key.clone())
        .collect()
}

/// Classify each override as a template option or a `<practice>.<option>`
/// value, failing closed on anything else.
fn split_overrides(
    manifest: &ExtraManifest,
    spec: &WorkspaceTemplateSpec,
    practices: &[PracticeResolution],
    overrides: &[(String, String)],
) -> Result<SplitOverrides> {
    let mut split = SplitOverrides {
        options: BTreeMap::new(),
        practice: BTreeMap::new(),
    };
    for (key, value) in overrides {
        if manifest.option(key).is_some() {
            split.options.insert(key.clone(), value.clone());
            continue;
        }
        let unknown = || {
            let declared: Vec<&str> = manifest.options.iter().map(|o| o.key.as_str()).collect();
            anyhow::anyhow!(
                "unknown --set key '{key}' for template '{}'; its options are: {}{}",
                manifest.name,
                if declared.is_empty() {
                    "(none)".to_string()
                } else {
                    declared.join(", ")
                },
                if spec.practice_options.is_empty() {
                    String::new()
                } else {
                    format!(
                        "; practice options: {}",
                        spec.practice_options.keys().cloned().collect::<Vec<_>>().join(", ")
                    )
                }
            )
        };
        let Some((practice, option)) = key.split_once('.') else {
            return Err(unknown());
        };
        let Some(resolution) = practices.iter().find(|p| p.name == practice) else {
            return Err(unknown());
        };
        match &resolution.manifest {
            // The practice is installed: its own option schema decides.
            Some(practice_manifest) => {
                practice_manifest
                    .validate_option_value(option, value)
                    .map_err(|error| anyhow::anyhow!("--set {key}: {error}"))?;
            }
            // Not installed: the schema is unknown, so only an option the
            // template itself sets can be overridden.
            None if spec.practice_options.contains_key(key) => {}
            None => return Err(unknown()),
        }
        split.practice.insert(key.clone(), value.clone());
    }
    Ok(split)
}

/// A string `text` as the typed value of option `declared`.
fn typed_value(declared: &ExtraOption, text: &str) -> Result<toml::Value> {
    Ok(match declared.option_type {
        OptionType::Int => toml::Value::Integer(
            text.trim()
                .parse::<i64>()
                .with_context(|| format!("option '{}' is not an integer", declared.key))?,
        ),
        OptionType::Bool => toml::Value::Boolean(
            text.trim()
                .parse::<bool>()
                .with_context(|| format!("option '{}' is not true/false", declared.key))?,
        ),
        OptionType::String | OptionType::Enum | OptionType::SecretRef | OptionType::Duration => {
            toml::Value::String(text.to_string())
        }
    })
}

fn option_value_text(value: &OptionValue) -> String {
    value.as_interpolation_string()
}

fn credential_kind_token(kind: ah_extensions::schema::CredentialKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_else(|| format!("{kind:?}"))
}

// ---------------------------------------------------------------------------
// Planning
// ---------------------------------------------------------------------------

/// Everything planning reads besides the request.
pub struct PlanContext<'a> {
    /// The installed and built-in Extensions.
    pub store: &'a InstalledWithBuiltins,
    /// Answers whether a connector credential is sealed.
    pub credentials: &'a dyn CredentialProbe,
    /// The resolved configuration's pins: a key an admin enforces below the
    /// workspace-file scope is refused, as `ah config set` refuses it.
    pub pins: &'a Provenance,
}

fn string_value(text: impl Into<String>) -> toml::Value {
    toml::Value::String(text.into())
}

fn leaf(assignments: &mut Vec<Assignment>, segments: &[&str], value: toml::Value) {
    assignments.push(Assignment::Leaf {
        segments: segments.iter().map(|s| s.to_string()).collect(),
        value,
    });
}

fn string_array(items: &[String]) -> toml::Value {
    toml::Value::Array(items.iter().map(|i| string_value(i.clone())).collect())
}

/// The `[[org.roles]]` entry of a template role. `title` becomes the
/// description (`OrgRole` has no title or department field).
fn org_role_entry(role: &ah_extensions::schema::TemplateRoleSpec) -> toml::Table {
    let mut entry = toml::Table::new();
    entry.insert("id".into(), string_value(role.id.clone()));
    if let Some(title) = &role.title {
        entry.insert("description".into(), string_value(title.clone()));
    }
    if !role.grants.is_empty() {
        entry.insert("grants".into(), string_array(&role.grants));
    }
    entry
}

/// Plan the application of a template to `root`. Reads the disk (the current
/// `.ah-workspace`, workspace file and directories) and writes nothing.
pub fn plan_workspace_template(
    context: &PlanContext<'_>,
    root: &Path,
    request: &TemplateRequest,
) -> Result<WorkspaceTemplatePlan> {
    let template = find_template(context.store, &request.template)?;
    let manifest = &template.manifest;
    let summary = summarize(&template)
        .with_context(|| format!("'{}' declares no [workspace_template]", template.name))?;
    let declared_spec = manifest
        .workspace_template
        .as_ref()
        .with_context(|| format!("'{}' declares no [workspace_template]", template.name))?;

    // Option resolution: the M1 resolver validates each override against the
    // option schema and interpolates the three `${options.*}` fields.
    let practices = resolve_practices(context.store, declared_spec);
    let overrides = parse_overrides(&request.overrides)?;
    let split = split_overrides(manifest, declared_spec, &practices, &overrides)?;
    let mut resolved = manifest
        .resolve_workspace_template(&split.options)
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    for (key, value) in &split.practice {
        resolved.practice_options.insert(key.clone(), OptionValue::Str(value.clone()));
    }
    let option_texts = manifest
        .resolve_options(&split.options)
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let mut typed_options: BTreeMap<String, toml::Value> = BTreeMap::new();
    for (key, text) in &option_texts {
        let declared = manifest.option(key).context("a resolved option is declared")?;
        typed_options.insert(key.clone(), typed_value(declared, text)?);
    }

    // Read the current state of the workspace.
    let root = std::path::absolute(root)
        .with_context(|| format!("cannot resolve the workspace path {}", root.display()))?;
    // The root is opened once; every probe and read below goes through this
    // handle ("Write confinement"), so a symlink swapped in after a check cannot
    // make the plan look at, or echo, a file from outside the workspace. A root
    // that does not exist plans as an empty workspace.
    let handle = confined::open_root(&root)?;
    let root_exists = handle.is_some();
    if let Some(handle) = &handle {
        check_managed_paths(handle)?;
    }
    #[cfg(test)]
    confined::test_hooks::fire(confined::test_hooks::Point::PlanRead);
    let config_path = root.join(WORKSPACE_FILE_PATH);
    let base_text = match &handle {
        Some(handle) => confined::read_to_string(handle, WORKSPACE_FILE_PATH)?,
        None => None,
    }
    .unwrap_or_default();
    let base_table: toml::Table = if base_text.trim().is_empty() {
        toml::Table::new()
    } else {
        base_text
            .parse()
            .with_context(|| format!("cannot parse {}: invalid TOML", config_path.display()))?
    };

    let mut hints: Vec<String> = Vec::new();
    let mut assignments: Vec<Assignment> = Vec::new();
    let template_name = template.name.as_str();

    // The template itself, and its options (the zero-human option contract's
    // values live here for the governance milestone to read).
    leaf(
        &mut assignments,
        &["extensions", template_name, "enabled"],
        toml::Value::Boolean(true),
    );
    for (key, value) in &typed_options {
        leaf(
            &mut assignments,
            &["extensions", template_name, "options", key],
            value.clone(),
        );
    }
    leaf(
        &mut assignments,
        &["workspace_template", "name"],
        string_value(template_name),
    );
    leaf(
        &mut assignments,
        &["workspace_template", "autonomy_mode"],
        string_value(resolved.autonomy_mode.token()),
    );

    // Practices: enabled only where the Extension resolves.
    if !resolved.enabled_practices.is_empty() {
        leaf(
            &mut assignments,
            &["workspace_template", "enabled_practices"],
            string_array(&resolved.enabled_practices),
        );
    }
    let mut absent_practices: Vec<&str> = Vec::new();
    for practice in &practices {
        match &practice.manifest {
            Some(practice_manifest) => {
                let missing = missing_required_options(
                    practice_manifest,
                    &resolved.practice_options,
                    &base_table,
                );
                if missing.is_empty() {
                    leaf(
                        &mut assignments,
                        &["extensions", &practice.name, "enabled"],
                        toml::Value::Boolean(true),
                    );
                } else {
                    // Enabled without a value for a required option, the
                    // practice would refuse every launch whose prompt it
                    // contributes to (an unresolved option fails prompt
                    // assembly), exactly as an absent Extension would.
                    let name = &practice.name;
                    hints.push(format!(
                        "practice '{name}' needs a value for its required option(s) {}, which \
                         neither the template nor the workspace file sets: it is recorded in \
                         workspace_template.enabled_practices but not enabled; re-run with {} to \
                         enable it",
                        missing.join(", "),
                        missing
                            .iter()
                            .map(|key| format!("--set {name}.{key}=<value>"))
                            .collect::<Vec<_>>()
                            .join(" ")
                    ));
                }
            }
            // Absent Extensions are reported together below; any other reason
            // (wrong category, unreadable manifest) is specific to the practice.
            None if practice.absent => absent_practices.push(practice.name.as_str()),
            None => hints.push(format!(
                "practice '{}' cannot be enabled ({}): it is recorded in \
                 workspace_template.enabled_practices but not enabled",
                practice.name,
                practice.problem.as_deref().unwrap_or("unresolved")
            )),
        }
    }
    if !absent_practices.is_empty() {
        hints.push(format!(
            "practices not available (no Extension of that name is installed or built in): {}. \
             They are recorded in workspace_template.enabled_practices but not enabled; install \
             them, then re-run `ah workspace init --template {template_name}` to enable them",
            absent_practices.join(", ")
        ));
    }
    for (key, value) in &resolved.practice_options {
        let Some((practice_name, option)) = key.split_once('.') else {
            continue;
        };
        let Some(practice) = practices.iter().find(|p| p.name == practice_name) else {
            continue;
        };
        let text = option_value_text(value);
        match practice.manifest.as_ref().and_then(|m| m.option(option).map(|o| (m, o))) {
            Some((practice_manifest, declared)) => {
                practice_manifest
                    .validate_option_value(option, &text)
                    .map_err(|error| anyhow::anyhow!("practice option {key}: {error}"))?;
                leaf(
                    &mut assignments,
                    &["extensions", practice_name, "options", option],
                    typed_value(declared, &text)?,
                );
            }
            None if practice.manifest.is_some() => hints.push(format!(
                "practice '{practice_name}' declares no option '{option}', so the template's \
                 {key} is not applied"
            )),
            // The practice itself is unresolved and already hinted.
            None => {}
        }
    }

    // Organizational blocks.
    if !resolved.roles.is_empty() {
        assignments.push(Assignment::ById {
            segments: vec!["org".into(), "roles".into()],
            entries: resolved.roles.iter().map(org_role_entry).collect(),
        });
    }
    for role in &resolved.roles {
        match &role.monthly_spend_usd {
            Some(OptionValue::Int(cap)) => leaf(
                &mut assignments,
                &["org", "spend", &role.id, "monthly-usd"],
                toml::Value::Integer(*cap),
            ),
            Some(OptionValue::Str(text)) => leaf(
                &mut assignments,
                &["org", "spend", &role.id, "monthly-usd"],
                string_value(text.clone()),
            ),
            Some(OptionValue::Bool(_)) | None => {}
        }
    }
    for (category, chain) in &resolved.escalation {
        leaf(
            &mut assignments,
            &["org", "escalation", category],
            string_array(chain),
        );
    }

    // Heartbeats and bindings.
    for schedule in &resolved.schedules {
        let id = schedule.id.as_str();
        let mut put = |key: &str, value: toml::Value| {
            leaf(&mut assignments, &["schedules", id, key], value);
        };
        put("enabled", toml::Value::Boolean(true));
        if let Some(title) = &schedule.title {
            put("title", string_value(title.clone()));
        }
        if let Some(department) = &schedule.department {
            put("department", string_value(department.clone()));
        }
        put("cron", string_value(schedule.cron.clone()));
        put("target", string_value(schedule.target.clone()));
        if let Some(owner) = &schedule.owner_role {
            put("owner-role", string_value(owner.clone()));
        }
        put("prompt", string_value(schedule.prompt.clone()));
    }
    for trigger in &resolved.triggers {
        let id = trigger.id.as_str();
        let mut put = |key: &str, value: toml::Value| {
            leaf(&mut assignments, &["triggers", id, key], value);
        };
        put("enabled", toml::Value::Boolean(true));
        put("source", string_value(trigger.source.clone()));
        for (key, value) in [
            ("title", &trigger.title),
            ("mode", &trigger.mode),
            ("workflow", &trigger.workflow),
            ("target", &trigger.target),
            ("owner-role", &trigger.owner_role),
            ("prompt", &trigger.prompt),
        ] {
            if let Some(value) = value {
                put(key, string_value(value.clone()));
            }
        }
    }

    // Zero-human option contract: the question-automation mode becomes its own
    // key; the review-vendor count reached the cross-vendor-review practice
    // above and, with the spend ceilings, is kept as a template option.
    if resolved.autonomy_mode == AutonomyMode::ZeroHuman {
        let mode = option_texts
            .get(QUESTION_AUTOMATION_OPTION)
            .map(String::as_str)
            .unwrap_or(DEFAULT_QUESTION_AUTOMATION_MODE);
        leaf(
            &mut assignments,
            &["question_automation", "mode"],
            string_value(mode),
        );
    }

    // Connectors.
    let connectors = plan_connectors(context, declared_spec, &request.connectors, &mut hints)?;
    for connector in &connectors {
        if connector.enabled {
            leaf(
                &mut assignments,
                &["extensions", &connector.name, "enabled"],
                toml::Value::Boolean(true),
            );
        }
    }
    if !connectors.is_empty() {
        // Additive across runs: asking for another connector later keeps the
        // ones requested before.
        let mut requested: BTreeSet<String> = base_table
            .get("workspace_template")
            .and_then(|t| t.get("connectors"))
            .and_then(toml::Value::as_array)
            .map(|items| items.iter().filter_map(|i| i.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        requested.extend(connectors.iter().map(|c| c.name.clone()));
        leaf(
            &mut assignments,
            &["workspace_template", "connectors"],
            string_array(&requested.into_iter().collect::<Vec<_>>()),
        );
    }

    // Pins, then the merged document must be a valid layer.
    for assignment in &assignments {
        let key = match assignment {
            Assignment::Leaf { segments, .. } | Assignment::ById { segments, .. } => {
                segments.join(".")
            }
        };
        context
            .pins
            .refuse_pinned_write("apply a workspace template to", &key, Scope::WorkspaceFile)
            .map_err(|refusal| {
                anyhow::anyhow!(
                    "{refusal}. The admin-enforced values are in effect; nothing was written."
                )
            })?;
    }
    render_workspace_file(&base_text, &config_path, &assignments)?;
    let changes = diff_assignments(&base_table, &assignments);

    // Directories and starter READMEs.
    let directories = plan_directories(handle.as_ref(), &resolved)?;

    // `.ah-workspace`.
    let marker = match &handle {
        Some(handle) => plan_marker_in(handle, request.name.as_deref())?,
        None => MarkerPlan::Create {
            name: request.name.clone(),
        },
    };

    Ok(WorkspaceTemplatePlan {
        root,
        root_exists,
        template: summary,
        options: typed_options
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    serde_json::to_value(v).unwrap_or(serde_json::Value::Null),
                )
            })
            .collect(),
        marker,
        configuration: ConfigurationPlan {
            path: config_path,
            exists: !base_text.is_empty(),
            changes,
        },
        roles: resolved.roles.clone(),
        escalation: resolved.escalation.clone(),
        schedules: resolved.schedules.clone(),
        triggers: resolved.triggers.clone(),
        directories,
        connectors,
        hints,
        assignments,
    })
}

/// The `--with` names to plan: the requested ones in order, followed by the
/// transitive `depends_on` Extensions of every requested SaaS connector or
/// department preset that resolves (`--with finance-suite` plans the preset's
/// whole stack), by the same expansion every other `--with` surface applies
/// ([`ah_extensions::with_selection::expand_connector_selection`]).
///
/// A requested name that does not resolve is left in place untouched: whether
/// it is a recommended-but-not-yet-installed connector or a typo is
/// [`plan_connectors`]'s decision. A dependency that does not resolve is an
/// error naming the preset that needs it.
fn with_dependencies_expanded(
    context: &PlanContext<'_>,
    requested: &[String],
) -> Result<Vec<String>> {
    let layered = context.store.layered();
    let mut resolvable: Vec<String> = Vec::new();
    for name in requested {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let resolves = layered
            .manifest(name)
            .map_err(|error| anyhow::anyhow!("--with {name}: {error:#}"))?
            .is_some();
        if resolves {
            resolvable.push(name.to_string());
        }
    }
    let expanded = ah_extensions::with_selection::expand_connector_selection(
        &resolvable,
        |name| layered.manifest(name).map_err(|error| format!("{error:#}")),
        || ah_extensions::store::ExtensionStore::extension_names(&layered),
    )?;
    let mut names: Vec<String> = requested.to_vec();
    for name in expanded {
        if !names.iter().any(|existing| existing.trim() == name) {
            names.push(name);
        }
    }
    Ok(names)
}

/// The `ah credentials add` command that seals `credential`, for a setup
/// hint. The service is the one the manifest declares (operator decision H),
/// which is what the launch and the broker look the credential up under; it
/// is never the Extension's name, which no vault entry is keyed by. A
/// credential that declares none (only outside `saas-connector`s) gets the
/// placeholder `<service>`. An OAuth credential signs in, which takes the
/// operator's registered `--client-id`
/// (`specs/Department-SaaS-Connectors.md` § "Vault Sealing & OAuth2 Flows").
fn credential_add_command(credential: &ah_extensions::schema::Credential) -> String {
    let service = credential.service.as_deref().unwrap_or("<service>");
    let kind = credential_kind_token(credential.kind);
    let client_id = if credential.kind == ah_extensions::schema::CredentialKind::OauthSubscription {
        " --client-id <ID>"
    } else {
        ""
    };
    format!(
        "ah credentials add --service {service} --credential {} --kind {kind}{client_id}",
        credential.name
    )
}

/// Resolve the `--with` connectors: an Extension that resolves is enabled and
/// its vault credentials are checked; one that does not is accepted only when
/// the template recommends it (those are not all shipped yet) and is then only
/// recorded. Anything else is a typo and fails closed.
fn plan_connectors(
    context: &PlanContext<'_>,
    spec: &WorkspaceTemplateSpec,
    requested: &[String],
    hints: &mut Vec<String>,
) -> Result<Vec<ConnectorPlan>> {
    let requested = with_dependencies_expanded(context, requested)?;
    let mut plans: Vec<ConnectorPlan> = Vec::new();
    for name in &requested {
        let name = name.trim();
        if name.is_empty() {
            bail!("--with expects a connector Extension name");
        }
        if plans.iter().any(|plan| plan.name == name) {
            continue;
        }
        let manifest = context
            .store
            .layered()
            .manifest(name)
            .map_err(|error| anyhow::anyhow!("--with {name}: {error:#}"))?;
        match manifest {
            Some(manifest) if manifest.has_category(WORKSPACE_TEMPLATE_CATEGORY) => {
                bail!("--with {name}: a workspace template is not a connector");
            }
            Some(manifest) => {
                let mut credentials = Vec::new();
                for credential in &manifest.credentials {
                    let presence = context
                        .credentials
                        .presence(&credential.name, credential.service.as_deref());
                    let kind = credential_kind_token(credential.kind);
                    let command = credential_add_command(credential);
                    match &presence {
                        CredentialPresence::Present => {}
                        CredentialPresence::Missing => hints.push(format!(
                            "connector '{name}' needs credential '{}': {command}",
                            credential.name
                        )),
                        CredentialPresence::Unknown(reason) => hints.push(format!(
                            "connector '{name}' needs credential '{}' ({reason}); once a vault \
                             exists: {command}",
                            credential.name
                        )),
                    }
                    credentials.push(ConnectorCredential {
                        name: credential.name.clone(),
                        service: credential.service.clone(),
                        kind,
                        presence,
                    });
                }
                // The write-scoped credentials only the server's executor of
                // an approved call uses (`specs/Department-SaaS-Connectors.md`,
                // "The executor's write credential"): hinted so the operator
                // seals them too, never part of what a session needs.
                for credential in &manifest.executor_credentials {
                    let command = credential_add_command(credential);
                    match context
                        .credentials
                        .presence(&credential.name, credential.service.as_deref())
                    {
                        CredentialPresence::Present => {}
                        CredentialPresence::Missing => hints.push(format!(
                            "connector '{name}' runs approved calls with executor credential \
                             '{}': {command}",
                            credential.name
                        )),
                        CredentialPresence::Unknown(reason) => hints.push(format!(
                            "connector '{name}' runs approved calls with executor credential \
                             '{}' ({reason}); once a vault exists: {command}",
                            credential.name
                        )),
                    }
                }
                plans.push(ConnectorPlan {
                    name: name.to_string(),
                    enabled: true,
                    credentials,
                });
            }
            None if spec.recommended_connectors.iter().any(|c| c == name) => {
                hints.push(format!(
                    "connector '{name}' is not installed: it is recorded in \
                     workspace_template.connectors but not enabled; install it, then re-run \
                     `ah workspace init --template` with --with {name} to enable it and see its \
                     credential setup"
                ));
                plans.push(ConnectorPlan {
                    name: name.to_string(),
                    enabled: false,
                    credentials: Vec::new(),
                });
            }
            None => bail!(
                "--with {name}: no Extension of that name is installed or built in, and the \
                 template does not recommend it (recommended: {})",
                if spec.recommended_connectors.is_empty() {
                    "none".to_string()
                } else {
                    spec.recommended_connectors.join(", ")
                }
            ),
        }
    }
    Ok(plans)
}

/// Refuse `rel` when an existing component of it is a symlink leaving `root`,
/// or a non-directory where a directory is needed.
///
/// Every look is through the held `root` handle (`confined`), so it resolves
/// exactly as the write that follows will: a link leaving the workspace is
/// refused by the operating system at this look as well.
fn check_directory_path(root: &Dir, rel: &str) -> Result<()> {
    let mut current = String::new();
    for component in rel.split('/') {
        if !current.is_empty() {
            current.push('/');
        }
        current.push_str(component);
        let Some(metadata) = confined::symlink_metadata(root, &current)? else {
            break;
        };
        if metadata.file_type().is_symlink() {
            // The confined look refuses a link leaving the workspace; a link
            // that resolves to nothing dangles.
            let Some(target) = confined::metadata(root, &current)? else {
                bail!("{current} is a broken symlink");
            };
            if !target.is_dir() {
                bail!("{current} exists and is not a directory");
            }
        } else if !metadata.is_dir() {
            bail!("{current} exists and is not a directory");
        }
    }
    Ok(())
}

/// Refuse `rel` (a file the template manages) when it is a symlink that leaves
/// `root` or dangles. A symlink that stays inside the workspace is accepted,
/// exactly as [`check_directory_path`] accepts one for a directory; a symlink
/// to a directory where a file is needed is refused.
fn check_file_path(root: &Dir, rel: &str) -> Result<()> {
    let Some(metadata) = confined::symlink_metadata(root, rel)? else {
        return Ok(());
    };
    if metadata.file_type().is_symlink() {
        let Some(target) = confined::metadata(root, rel)? else {
            bail!("{rel} is a broken symlink");
        };
        if target.is_dir() {
            bail!("{rel} exists and is a directory, not a file");
        }
        Ok(())
    } else if metadata.is_dir() {
        bail!("{rel} exists and is a directory, not a file")
    } else {
        Ok(())
    }
}

/// Refuse the paths the template writes outside its own directories: the
/// `.agents` directory, `.agents/workspace.toml` and `.ah-workspace`. Pure
/// validation; it runs before anything is read through, or written to, them,
/// at plan time and again at apply time.
fn check_managed_paths(root: &Dir) -> Result<()> {
    check_directory_path(root, ".agents")?;
    check_file_path(root, WORKSPACE_FILE_PATH)?;
    check_file_path(root, workspace::WORKSPACE_MARKER)
}

/// Plan every template directory and starter README. `root` is `None` when the
/// workspace root does not exist yet, in which case nothing below it does.
fn plan_directories(
    root: Option<&Dir>,
    spec: &WorkspaceTemplateSpec,
) -> Result<Vec<DirectoryPlan>> {
    spec.directories
        .iter()
        .map(|directory| {
            let (exists, readme_exists) = match root {
                None => (false, false),
                Some(root) => {
                    check_directory_path(root, &directory.path)?;
                    #[cfg(test)]
                    confined::test_hooks::fire(confined::test_hooks::Point::DirectoryProbe);
                    let exists = confined::metadata(root, &directory.path)?
                        .is_some_and(|meta| meta.is_dir());
                    // A dangling README link counts as present (it is not ours
                    // to replace), as the path-based probe did.
                    let readme_exists = directory.readme.is_some()
                        && confined::symlink_metadata(
                            root,
                            &format!("{}/README.md", directory.path),
                        )?
                        .is_some();
                    (exists, readme_exists)
                }
            };
            let readme = match &directory.readme {
                None => ReadmeAction::None,
                Some(_) if readme_exists => ReadmeAction::Keep,
                Some(_) => ReadmeAction::Create,
            };
            Ok(DirectoryPlan {
                path: directory.path.clone(),
                directory: if exists {
                    DirectoryState::Exists
                } else {
                    DirectoryState::Create
                },
                readme,
                readme_text: directory.readme.clone(),
            })
        })
        .collect()
}

/// What happens to `.ah-workspace` at `root`: it is created when absent, and an
/// existing one (identity included) is kept untouched. The root is opened once
/// and the marker is read through that handle.
pub fn plan_marker(root: &Path, name: Option<&str>) -> Result<MarkerPlan> {
    match confined::open_root(root)? {
        Some(handle) => plan_marker_in(&handle, name),
        None => Ok(MarkerPlan::Create {
            name: name.map(str::to_string),
        }),
    }
}

/// [`plan_marker`] through an already-open workspace root handle.
///
/// The marker is read the way every other command reads it (a file, or a
/// directory holding `config.toml`; the same parser) and one that does not parse
/// is refused: leaving it alone is safe, but reporting an identity we could not
/// read would not be.
fn plan_marker_in(root: &Dir, name: Option<&str>) -> Result<MarkerPlan> {
    let marker = workspace::WORKSPACE_MARKER;
    if confined::symlink_metadata(root, marker)?.is_none() {
        return Ok(MarkerPlan::Create {
            name: name.map(str::to_string),
        });
    }
    #[cfg(test)]
    confined::test_hooks::fire(confined::test_hooks::Point::MarkerRead);
    // `metadata` follows a link that stays inside the workspace and refuses one
    // that leaves it, at the moment of use.
    let target = confined::metadata(root, marker)?
        .with_context(|| format!("{marker} is a broken symlink"))?;
    let (text, label) = if target.is_dir() {
        // A marker directory without `config.toml` declares a root and nothing
        // else.
        let inner = format!("{marker}/config.toml");
        (
            confined::read_to_string(root, &inner)?.unwrap_or_default(),
            inner,
        )
    } else {
        let text = confined::read_to_string(root, marker)?
            .with_context(|| format!("{marker} is not readable as a workspace marker"))?;
        (text, marker.to_string())
    };
    let config: WorkspaceConfig = workspace::parse_workspace_config(&text).map_err(|error| {
        anyhow::anyhow!("{marker} is invalid; fix it first: {label} is invalid: {error}")
    })?;
    Ok(MarkerPlan::Keep {
        id: config.id.as_ref().map(|id| id.to_string()),
        name: config.name.clone(),
    })
}

// ---------------------------------------------------------------------------
// Workspace-file merge
// ---------------------------------------------------------------------------

fn lookup<'a>(table: &'a toml::Table, segments: &[String]) -> Option<&'a toml::Value> {
    let (first, rest) = segments.split_first()?;
    let value = table.get(first)?;
    if rest.is_empty() {
        return Some(value);
    }
    lookup(value.as_table()?, rest)
}

fn display_key(segments: &[String]) -> String {
    segments
        .iter()
        .map(|segment| {
            if segment.contains('.') {
                format!("\"{segment}\"")
            } else {
                segment.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(".")
}

fn json(value: &toml::Value) -> serde_json::Value {
    serde_json::to_value(value).unwrap_or(serde_json::Value::Null)
}

fn diff_assignments(base: &toml::Table, assignments: &[Assignment]) -> Vec<KeyChange> {
    let mut changes = Vec::new();
    for assignment in assignments {
        match assignment {
            Assignment::Leaf { segments, value } => {
                let old = lookup(base, segments);
                let change = match old {
                    None => ChangeKind::Add,
                    Some(existing) if existing == value => ChangeKind::Unchanged,
                    Some(_) => ChangeKind::Update,
                };
                changes.push(KeyChange {
                    key: display_key(segments),
                    change,
                    old: match change {
                        ChangeKind::Update => old.map(json),
                        _ => None,
                    },
                    new: json(value),
                });
            }
            Assignment::ById { segments, entries } => {
                let existing = lookup(base, segments).and_then(toml::Value::as_array);
                for entry in entries {
                    let id = entry.get("id").and_then(toml::Value::as_str).unwrap_or_default();
                    let current = existing.and_then(|items| {
                        items
                            .iter()
                            .filter_map(toml::Value::as_table)
                            .find(|item| item.get("id").and_then(toml::Value::as_str) == Some(id))
                    });
                    let change = match current {
                        None => ChangeKind::Add,
                        Some(item) if entry.iter().all(|(k, v)| item.get(k) == Some(v)) => {
                            ChangeKind::Unchanged
                        }
                        Some(_) => ChangeKind::Update,
                    };
                    changes.push(KeyChange {
                        key: format!("{}[{id}]", display_key(segments)),
                        change,
                        old: match change {
                            ChangeKind::Update => {
                                current.map(|t| json(&toml::Value::Table(t.clone())))
                            }
                            _ => None,
                        },
                        new: json(&toml::Value::Table(entry.clone())),
                    });
                }
            }
        }
    }
    changes
}

/// A TOML item holding `value`, through the TOML text of a one-key table (the
/// writer's own conversion helpers are private to `config-core`).
fn edit_item(value: &toml::Value) -> Result<toml_edit::Item> {
    let mut wrapper = toml::Table::new();
    wrapper.insert("v".into(), value.clone());
    let text = toml::to_string(&wrapper)?;
    let mut document: toml_edit::Document = text.parse()?;
    document.remove("v").context("a rendered value is present")
}

/// The same text as [`edit_item`], for comparing a planned value with the
/// formatting-preserving document's current one.
fn rendered(item: &toml_edit::Item) -> String {
    item.to_string().trim().to_string()
}

/// Upsert `entries` into the array of tables at `segments`, matching by `id`.
fn upsert_by_id(
    document: &mut toml_edit::Document,
    segments: &[String],
    entries: &[toml::Table],
) -> Result<()> {
    let key = display_key(segments);
    let Some((last, parents)) = segments.split_last() else {
        bail!("an empty configuration key cannot be set");
    };
    let invalid = || anyhow::anyhow!("configuration key '{key}' is invalid: a table is expected");
    let mut current: &mut toml_edit::Item = document.as_item_mut();
    for part in parents {
        let table = current.as_table_like_mut().ok_or_else(invalid)?;
        if table.get(part).is_none() {
            let mut implicit = toml_edit::Table::new();
            implicit.set_implicit(true);
            table.insert(part, toml_edit::Item::Table(implicit));
        }
        current = table.get_mut(part).ok_or_else(invalid)?;
    }
    let table = current.as_table_like_mut().ok_or_else(invalid)?;
    if table.get(last).is_none() {
        table.insert(
            last,
            toml_edit::Item::ArrayOfTables(toml_edit::ArrayOfTables::new()),
        );
    }
    let item = table.get_mut(last).ok_or_else(invalid)?;
    let toml_edit::Item::ArrayOfTables(array) = item else {
        bail!(
            "{key} is not written as [[{key}]] tables, so the template's roles cannot be merged \
             into it; rewrite it as [[{key}]] tables and re-run"
        );
    };
    for entry in entries {
        let id = entry.get("id").and_then(toml::Value::as_str).unwrap_or_default();
        let existing = array
            .iter_mut()
            .find(|table| table.get("id").and_then(toml_edit::Item::as_str) == Some(id));
        match existing {
            Some(table) => {
                for (field, value) in entry {
                    let planned = edit_item(value)?;
                    // Leave a field that already reads right alone, so its
                    // comment and formatting survive.
                    if table.get(field).map(rendered) != Some(rendered(&planned)) {
                        table.insert(field, planned);
                    }
                }
            }
            None => {
                let mut table = toml_edit::Table::new();
                for (field, value) in entry {
                    table.insert(field, edit_item(value)?);
                }
                array.push(table);
            }
        }
    }
    Ok(())
}

/// Apply `assignments` to the workspace file text `base` and return the new
/// text, which must load as a workspace-file layer whose `[org]` blocks form a
/// valid organization. Format-preserving: comments, ordering and every key the
/// template does not manage survive.
fn render_workspace_file(base: &str, path: &Path, assignments: &[Assignment]) -> Result<String> {
    let mut document = config_core::writer::parse_config_document(base, path)?;
    for assignment in assignments {
        match assignment {
            Assignment::Leaf { segments, value } => {
                let segments: Vec<&str> = segments.iter().map(String::as_str).collect();
                config_core::writer::set_item_at(&mut document, &segments, value)?;
            }
            Assignment::ById { segments, entries } => {
                upsert_by_id(&mut document, segments, entries)?;
            }
        }
    }
    let text = document.to_string();
    if let Err(faults) = config_core::loader::parse_layer(&text, Scope::WorkspaceFile) {
        bail!(
            "the merged workspace file would not be a valid configuration layer, so nothing was \
             written — {}",
            config_core::LayerFault::join(&faults)
        );
    }
    // The roles, escalation and spend must still add up once merged with
    // whatever the file already declared (a person holding a role the
    // template does not know, an escalation naming a missing role).
    let merged: toml::Table = text.parse().context("the merged workspace file is not TOML")?;
    if let Some(org) = merged.get("org") {
        let org: ah_config_types::org::OrgConfig = org
            .clone()
            .try_into()
            .map_err(|error| anyhow::anyhow!("the merged [org] section is invalid: {error}"))?;
        ah_org_context::OrgContext::from_config(Some(&org))
            .map_err(|error| anyhow::anyhow!("the merged [org] section is invalid: {error}"))?;
    }
    Ok(text)
}

// ---------------------------------------------------------------------------
// Applying
// ---------------------------------------------------------------------------

/// What [`apply_plan`] did.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ApplyReport {
    /// Whether `.ah-workspace` was written.
    pub marker_written: bool,
    /// Whether `.agents/workspace.toml` changed.
    pub configuration_changed: bool,
    /// Directories created.
    pub directories_created: Vec<String>,
    /// Starter READMEs written.
    pub readmes_created: Vec<String>,
}

/// Carry out `plan`. Idempotent: running it again changes nothing, and nothing
/// that already exists is overwritten except the keys the template manages.
///
/// The workspace file is written first, so a refusal (a pin, an invalid merged
/// layer, a concurrent conflict) changes nothing; `.ah-workspace` is written
/// last.
///
/// Every access is descriptor-relative (`specs/Workspace-Templates.md` "Write
/// confinement"): the workspace root is opened once (`anchor` says whether a
/// missing root is created; the server's hosted-checkout apply passes
/// [`Anchor::MustExist`]) and each managed path is
/// resolved from that handle by [`confined`], which refuses a symlink leaving
/// the workspace at the moment it opens the path. The path checks that run first
/// are only there to refuse a whole plan before its first write and to give the
/// reviewed error text; they are not what keeps a write inside the workspace,
/// so a symlink swapped in after them cannot redirect it.
pub fn apply_plan(
    plan: &WorkspaceTemplatePlan,
    pins: &Provenance,
    anchor: Anchor,
) -> Result<ApplyReport> {
    let mut report = ApplyReport::default();
    // The anchor: the root is the only thing created by path (and only when the
    // caller allows it), then opened once; everything else is relative to the
    // handle.
    let root = confined::anchor_root(&plan.root, anchor)?;
    // Validate everything before the first write (planning may have been a
    // while ago: a `--dry-run` reviewed, then run).
    check_managed_paths(&root)?;
    for directory in &plan.directories {
        check_directory_path(&root, &directory.path)?;
    }

    #[cfg(test)]
    confined::test_hooks::fire(confined::test_hooks::Point::Writes);

    let patch = |base: &str| -> Result<String> {
        for assignment in &plan.assignments {
            let key = match assignment {
                Assignment::Leaf { segments, .. } | Assignment::ById { segments, .. } => {
                    segments.join(".")
                }
            };
            pins.refuse_pinned_write("apply a workspace template to", &key, Scope::WorkspaceFile)
                .map_err(|refusal| anyhow::anyhow!("{refusal}"))?;
        }
        render_workspace_file(base, &plan.configuration.path, &plan.assignments)
    };
    confined::ensure_dir(&root, ".agents")?;
    report.configuration_changed =
        confined::merge_file(&root, WORKSPACE_FILE_PATH, &patch)? == confined::Merged::Written;

    for directory in &plan.directories {
        let (dir, created) = confined::ensure_dir(&root, &directory.path)?;
        if created {
            report.directories_created.push(directory.path.clone());
        }
        if let Some(text) = &directory.readme_text {
            let mut body = text.clone();
            if !body.ends_with('\n') {
                body.push('\n');
            }
            // `create_new` fails if the file exists, so a README that appeared
            // since planning is kept as it is.
            if confined::create_new(&dir, "README.md", body.as_bytes())? {
                report.readmes_created.push(format!("{}/README.md", directory.path));
            }
        }
    }

    report.marker_written = write_marker_in(&root, &plan.marker)?;
    Ok(report)
}

/// Plan the application of a template to `root` and, unless `dry_run`, carry it
/// out: the one entry point of `ah workspace init --template [--dry-run]` and
/// of the server's `POST /api/v1/workspaces/{id}/template`, so the two cannot
/// drift apart.
///
/// The plan is fully validated before the first byte is written, so a refused
/// `--set`, an unknown template, a pinned key, a symlinked managed path or an
/// invalid merged organization leaves the disk as it was. `anchor` says whether
/// a missing workspace root may be created (the CLI) or must already exist (the
/// server). A dry run returns the
/// same plan the real run would act on and no report.
pub fn plan_and_apply(
    context: &PlanContext<'_>,
    root: &Path,
    request: &TemplateRequest,
    dry_run: bool,
    anchor: Anchor,
) -> Result<(WorkspaceTemplatePlan, Option<ApplyReport>)> {
    let plan = plan_workspace_template(context, root, request)?;
    let report = if dry_run {
        None
    } else {
        Some(apply_plan(&plan, context.pins, anchor)?)
    };
    Ok((plan, report))
}

/// The `ws_<ULID>` identity the workspace at `root` carries in `.ah-workspace`,
/// or `None` when it has no marker or an unenrolled one.
///
/// The marker is refused (not read) when it is a symlink that leaves the
/// workspace or dangles, by the rule the template apply itself uses for
/// `.ah-workspace`, so a link cannot make a checkout claim another workspace's
/// identity. A marker that does not parse is an error rather than "no identity".
pub fn read_marker_identity(root: &Path) -> Result<Option<String>> {
    let Some(handle) = confined::open_root(root)? else {
        return Ok(None);
    };
    check_file_path(&handle, workspace::WORKSPACE_MARKER)?;
    Ok(match plan_marker_in(&handle, None)? {
        MarkerPlan::Create { .. } => None,
        MarkerPlan::Keep { id, .. } => id,
    })
}

/// A [`CredentialProbe`] for a host with no vault of its own to consult (the
/// REST server): every credential is `Unknown`, so a connector's credential
/// hint is reported as "could not be verified" instead of "missing".
pub struct UnavailableCredentialProbe;

impl CredentialProbe for UnavailableCredentialProbe {
    fn presence(&self, _name: &str, _service: Option<&str>) -> CredentialPresence {
        CredentialPresence::Unknown(
            "this host does not read a device vault; run `ah credentials add` where the vault is"
                .into(),
        )
    }
}

/// Carry out a [`MarkerPlan`]: write `.ah-workspace` when the plan creates one
/// and the workspace still has none. Returns whether a file was written. A
/// marker that appeared since planning is not ours to replace, so an existing
/// one is never overwritten, whatever the plan said.
pub fn write_marker(root: &Path, plan: &MarkerPlan, anchor: Anchor) -> Result<bool> {
    if matches!(plan, MarkerPlan::Keep { .. }) {
        return Ok(false);
    }
    let handle = confined::anchor_root(root, anchor)?;
    write_marker_in(&handle, plan)
}

/// [`write_marker`] through an already-open workspace root handle. The marker
/// is created `O_EXCL`, which never follows a symlink at the final component,
/// so a link planted at `.ah-workspace` is "already exists", not a write
/// through it.
fn write_marker_in(root: &cap_std::fs::Dir, plan: &MarkerPlan) -> Result<bool> {
    let MarkerPlan::Create { name } = plan else {
        return Ok(false);
    };
    let config = WorkspaceConfig {
        name: name.clone(),
        ..WorkspaceConfig::default()
    };
    let text = workspace::render_workspace_config(&config)?;
    confined::create_new(root, workspace::WORKSPACE_MARKER, text.as_bytes())
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

fn short(value: &serde_json::Value) -> String {
    let text = value.to_string();
    if text.chars().count() > 96 {
        format!("{}…", text.chars().take(95).collect::<String>())
    } else {
        text
    }
}

/// The human-readable form of `plan`. `applied` selects the tense of the
/// header; it does not change what is listed.
pub fn render_plan(plan: &WorkspaceTemplatePlan, applied: bool) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Workspace template: {} {} ({})",
        plan.template.name, plan.template.version, plan.template.autonomy_mode
    );
    if let Some(title) = &plan.template.title {
        let _ = writeln!(out, "  {title}");
    }
    let _ = writeln!(out, "Workspace: {}", plan.root.display());
    let _ = writeln!(
        out,
        "{}",
        if applied {
            "Applied."
        } else {
            "Dry run: nothing was written."
        }
    );

    let _ = writeln!(out, "\n.ah-workspace:");
    match &plan.marker {
        MarkerPlan::Create { name } => {
            let _ = writeln!(
                out,
                "  create{}",
                name.as_deref().map(|n| format!(" (name: {n})")).unwrap_or_default()
            );
        }
        MarkerPlan::Keep { id, .. } => {
            let _ = writeln!(
                out,
                "  keep ({})",
                id.as_deref()
                    .map(|id| format!("identity {id}"))
                    .unwrap_or_else(|| { "no enrolled identity".to_string() })
            );
        }
    }

    let unchanged = plan
        .configuration
        .changes
        .iter()
        .filter(|c| c.change == ChangeKind::Unchanged)
        .count();
    let _ = writeln!(
        out,
        "\nConfiguration ({}):",
        plan.configuration.path.display()
    );
    for change in &plan.configuration.changes {
        match change.change {
            ChangeKind::Add => {
                let _ = writeln!(out, "  + {} = {}", change.key, short(&change.new));
            }
            ChangeKind::Update => {
                let _ = writeln!(
                    out,
                    "  ~ {} = {} (was {})",
                    change.key,
                    short(&change.new),
                    change.old.as_ref().map(short).unwrap_or_default()
                );
            }
            ChangeKind::Unchanged => {}
        }
    }
    if unchanged > 0 {
        let _ = writeln!(out, "  = {unchanged} key(s) already current");
    }

    if !plan.roles.is_empty() {
        let _ = writeln!(out, "\nRoles:");
        for role in &plan.roles {
            let spend = match &role.monthly_spend_usd {
                Some(value) => format!(", spend {}/month", value.as_interpolation_string()),
                None => String::new(),
            };
            let _ = writeln!(
                out,
                "  {} [{}] grants {}{spend}",
                role.id,
                role.department.as_deref().unwrap_or("-"),
                if role.grants.is_empty() {
                    "-".to_string()
                } else {
                    role.grants.join(", ")
                }
            );
        }
    }
    if !plan.escalation.is_empty() {
        let _ = writeln!(out, "\nEscalation:");
        for (category, chain) in &plan.escalation {
            let _ = writeln!(out, "  {category}: {}", chain.join(" -> "));
        }
    }
    if !plan.schedules.is_empty() || !plan.triggers.is_empty() {
        let _ = writeln!(out, "\nSchedules and triggers:");
        for schedule in &plan.schedules {
            let _ = writeln!(
                out,
                "  schedule {}: {} -> {}",
                schedule.id, schedule.cron, schedule.target
            );
        }
        for trigger in &plan.triggers {
            let _ = writeln!(
                out,
                "  trigger {}: {} -> {}",
                trigger.id,
                trigger.source,
                trigger.target.as_deref().unwrap_or("-")
            );
        }
    }

    let _ = writeln!(out, "\nDirectories:");
    for directory in &plan.directories {
        let dir = match directory.directory {
            DirectoryState::Create => "create",
            DirectoryState::Exists => "exists",
        };
        let readme = match directory.readme {
            ReadmeAction::Create => ", README.md: create",
            ReadmeAction::Keep => ", README.md: keep existing",
            ReadmeAction::None => "",
        };
        let _ = writeln!(out, "  {dir} {}/{readme}", directory.path);
    }

    if !plan.connectors.is_empty() {
        let _ = writeln!(out, "\nConnectors:");
        for connector in &plan.connectors {
            let _ = writeln!(
                out,
                "  {} ({})",
                connector.name,
                if connector.enabled {
                    "enabled"
                } else {
                    "recorded, not installed"
                }
            );
        }
    }
    if !plan.hints.is_empty() {
        let _ = writeln!(out, "\nSetup hints:");
        for hint in &plan.hints {
            let _ = writeln!(out, "  - {hint}");
        }
    }
    out
}

/// The `templates show` view of a manifest: the resolved defaults of every
/// section the template applies.
#[derive(Debug, Clone, Serialize)]
pub struct TemplateDetail {
    /// The summary shown by `templates list`.
    #[serde(flatten)]
    pub summary: TemplateSummary,
    /// The declared options.
    pub options: Vec<ExtraOption>,
    /// The `[workspace_template]` table with option defaults interpolated.
    pub workspace_template: WorkspaceTemplateSpec,
}

/// The detail of the template `name`.
pub fn template_detail(store: &InstalledWithBuiltins, name: &str) -> Result<TemplateDetail> {
    let template = find_template(store, name)?;
    let summary = summarize(&template)
        .with_context(|| format!("'{name}' declares no [workspace_template]"))?;
    let resolved = template
        .manifest
        .resolve_workspace_template(&BTreeMap::new())
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    Ok(TemplateDetail {
        summary,
        options: template.manifest.options.clone(),
        workspace_template: resolved,
    })
}

/// The human-readable `templates show` text.
pub fn render_template_detail(detail: &TemplateDetail) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let summary = &detail.summary;
    let _ = writeln!(
        out,
        "{} {} ({}, {})",
        summary.name, summary.version, summary.autonomy_mode, summary.source
    );
    if let Some(title) = &summary.title {
        let _ = writeln!(out, "{title}");
    }
    let _ = writeln!(out, "{}\n", summary.description);
    let _ = writeln!(out, "Options (--set KEY=VALUE):");
    if detail.options.is_empty() {
        let _ = writeln!(out, "  (none)");
    }
    for option in &detail.options {
        let _ = writeln!(
            out,
            "  {} ({}) default {}{} - {}",
            option.key,
            option.option_type.token(),
            option
                .default
                .as_ref()
                .map(|d| d.as_interpolation_string())
                .unwrap_or_else(|| "(none)".to_string()),
            if option.enum_values.is_empty() {
                String::new()
            } else {
                format!(" [{}]", option.enum_values.join("|"))
            },
            option.label.as_deref().unwrap_or("")
        );
    }
    let spec = &detail.workspace_template;
    let _ = writeln!(
        out,
        "\nEnabled practices: {}",
        spec.enabled_practices.join(", ")
    );
    if !spec.practice_options.is_empty() {
        let _ = writeln!(out, "Practice options:");
        for (key, value) in &spec.practice_options {
            let _ = writeln!(out, "  {key} = {}", value.as_interpolation_string());
        }
    }
    let _ = writeln!(out, "\nDirectories:");
    for directory in &spec.directories {
        let _ = writeln!(out, "  {}/", directory.path);
    }
    let _ = writeln!(out, "\nRoles:");
    for role in &spec.roles {
        let _ = writeln!(
            out,
            "  {} [{}] grants {}{}",
            role.id,
            role.department.as_deref().unwrap_or("-"),
            if role.grants.is_empty() {
                "-".to_string()
            } else {
                role.grants.join(", ")
            },
            role.monthly_spend_usd
                .as_ref()
                .map(|v| format!(", spend {}/month", v.as_interpolation_string()))
                .unwrap_or_default()
        );
    }
    let _ = writeln!(out, "\nEscalation:");
    for (category, chain) in &spec.escalation {
        let _ = writeln!(out, "  {category}: {}", chain.join(" -> "));
    }
    let _ = writeln!(out, "\nSchedules:");
    for schedule in &spec.schedules {
        let _ = writeln!(
            out,
            "  {}: {} -> {} (owner {})",
            schedule.id,
            schedule.cron,
            schedule.target,
            schedule.owner_role.as_deref().unwrap_or("-")
        );
    }
    if !spec.triggers.is_empty() {
        let _ = writeln!(out, "\nTriggers:");
        for trigger in &spec.triggers {
            let _ = writeln!(
                out,
                "  {}: {} -> {}",
                trigger.id,
                trigger.source,
                trigger.target.as_deref().unwrap_or("-")
            );
        }
    }
    let _ = writeln!(
        out,
        "\nRecommended connectors (--with): {}",
        if spec.recommended_connectors.is_empty() {
            "none".to_string()
        } else {
            spec.recommended_connectors.join(", ")
        }
    );
    out
}

#[cfg(test)]
mod tests {
    //! Unit tests of the shared entry points the REST server calls
    //! (`plan_and_apply`, `read_marker_identity`). The planner's own behaviour
    //! (merge, symlink refusals, overrides) is covered through the CLI in
    //! `crates/ah-cli/src/workspace_cmd.rs` and, for the server, in
    //! `crates/ah-rest-server/tests/workspace_template_apply.rs`; these run the
    //! real planner over a real temporary directory with the real built-in
    //! templates, with no mocks.
    //!
    //! The race tests at the end use one test-only injection seam
    //! (`confined::test_hooks`), justified because the window between a path
    //! check and a write cannot be hit reliably by timing: the hook plays the
    //! attacker (it swaps a managed path for a symlink to a directory outside
    //! the workspace) at the exact instants a check-then-write implementation
    //! is vulnerable, and the assertions are on the real filesystem (nothing
    //! was written outside the root). Everything else is the real code.

    use super::*;

    fn store() -> InstalledWithBuiltins {
        // No installed Extensions: only the embedded built-ins.
        InstalledWithBuiltins::with_default_ah_lib(Vec::new())
    }

    fn request(template: &str) -> TemplateRequest {
        TemplateRequest {
            template: template.to_string(),
            ..TemplateRequest::default()
        }
    }

    fn tree(root: &Path) -> Vec<String> {
        fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                out.push(path.strip_prefix(root).unwrap().display().to_string());
                if path.is_dir() {
                    walk(root, &path, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(root, root, &mut out);
        out.sort();
        out
    }

    #[test]
    fn a_dry_run_plans_the_same_as_the_real_run_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = store();
        let pins = Provenance::default();
        let context = PlanContext {
            store: &store,
            credentials: &UnavailableCredentialProbe,
            pins: &pins,
        };
        let (dry_plan, dry_report) = plan_and_apply(
            &context,
            dir.path(),
            &request("solo-full-company"),
            true,
            Anchor::CreateIfMissing,
        )
        .unwrap();
        assert!(dry_report.is_none());
        assert!(tree(dir.path()).is_empty(), "a dry run writes nothing");

        let (plan, report) = plan_and_apply(
            &context,
            dir.path(),
            &request("solo-full-company"),
            false,
            Anchor::CreateIfMissing,
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(&dry_plan).unwrap(),
            serde_json::to_value(&plan).unwrap()
        );
        assert!(report.unwrap().configuration_changed);

        // Re-running converges: nothing changes the second time.
        let (_, again) = plan_and_apply(
            &context,
            dir.path(),
            &request("solo-full-company"),
            false,
            Anchor::CreateIfMissing,
        )
        .unwrap();
        let again = again.unwrap();
        assert!(!again.configuration_changed && again.directories_created.is_empty());
    }

    #[test]
    fn the_marker_identity_is_read_and_a_missing_or_unenrolled_marker_has_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_marker_identity(dir.path()).unwrap(), None);
        write_marker(
            dir.path(),
            &MarkerPlan::Create { name: None },
            Anchor::MustExist,
        )
        .unwrap();
        assert_eq!(
            read_marker_identity(dir.path()).unwrap(),
            None,
            "unenrolled"
        );

        let uid = workspace::WorkspaceUid::generate();
        let config = WorkspaceConfig {
            id: Some(uid.clone()),
            ..WorkspaceConfig::default()
        };
        std::fs::remove_file(dir.path().join(workspace::WORKSPACE_MARKER)).unwrap();
        workspace::write_workspace_config(dir.path(), &config).unwrap();
        assert_eq!(
            read_marker_identity(dir.path()).unwrap().as_deref(),
            Some(uid.as_str())
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_marker_symlinked_out_of_the_workspace_is_refused_not_read() {
        let cell = tempfile::tempdir().unwrap();
        let root = cell.path().join("root");
        let elsewhere = cell.path().join("elsewhere");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        let config = WorkspaceConfig {
            id: Some(workspace::WorkspaceUid::generate()),
            ..WorkspaceConfig::default()
        };
        workspace::write_workspace_config(&elsewhere, &config).unwrap();
        std::os::unix::fs::symlink(
            elsewhere.join(workspace::WORKSPACE_MARKER),
            root.join(workspace::WORKSPACE_MARKER),
        )
        .unwrap();
        let error = read_marker_identity(&root).expect_err("refused");
        assert!(format!("{error:#}").contains("symlink"), "{error:#}");
    }

    /// A workspace root, an "outside" directory next to it holding one sentinel
    /// file, and a plan for `solo-full-company` made while everything is still
    /// clean.
    #[cfg(unix)]
    struct Race {
        _cell: tempfile::TempDir,
        root: PathBuf,
        outside: PathBuf,
        plan: WorkspaceTemplatePlan,
    }

    #[cfg(unix)]
    fn race_setup() -> Race {
        let cell = tempfile::tempdir().unwrap();
        let root = cell.path().join("root");
        let outside = cell.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("sentinel"), "untouched").unwrap();
        let store = store();
        let pins = Provenance::default();
        let context = PlanContext {
            store: &store,
            credentials: &UnavailableCredentialProbe,
            pins: &pins,
        };
        let plan = plan_workspace_template(&context, &root, &request("solo-full-company")).unwrap();
        assert!(
            !plan.directories.is_empty(),
            "the template creates directories"
        );
        Race {
            _cell: cell,
            root,
            outside,
            plan,
        }
    }

    #[cfg(unix)]
    fn assert_outside_untouched(race: &Race) {
        assert_eq!(
            tree(&race.outside),
            ["sentinel"],
            "nothing may be written outside the workspace"
        );
        assert_eq!(
            std::fs::read_to_string(race.outside.join("sentinel")).unwrap(),
            "untouched"
        );
    }

    /// `.agents` is swapped for a symlink to an outside directory after every
    /// check passed and before the first write: the write is refused, nothing
    /// lands outside, and the error names no host path.
    #[cfg(unix)]
    #[test]
    fn swapping_agents_for_a_symlink_after_the_checks_writes_nothing_outside() {
        let race = race_setup();
        let (root, outside) = (race.root.clone(), race.outside.clone());
        let error = confined::test_hooks::with_before_writes(
            move || std::os::unix::fs::symlink(&outside, root.join(".agents")).unwrap(),
            || apply_plan(&race.plan, &Provenance::default(), Anchor::MustExist),
        )
        .expect_err("the swapped link is refused");
        let text = format!("{error:#}");
        assert!(text.contains("leaves the workspace"), "{text}");
        assert!(
            !text.contains(race.root.to_str().unwrap()),
            "no host path: {text}"
        );
        assert_outside_untouched(&race);
    }

    /// The same swap for a template directory that already existed when the
    /// checks ran (so it is a directory when checked and a link when used).
    #[cfg(unix)]
    #[test]
    fn swapping_a_template_directory_for_a_symlink_after_the_checks_writes_nothing_outside() {
        let race = race_setup();
        let first = race.plan.directories[0].path.clone();
        std::fs::create_dir_all(race.root.join(&first)).unwrap();
        let (root, outside) = (race.root.clone(), race.outside.clone());
        let error = confined::test_hooks::with_before_writes(
            move || {
                let dir = root.join(&first);
                std::fs::remove_dir_all(&dir).unwrap();
                std::os::unix::fs::symlink(&outside, &dir).unwrap();
            },
            || apply_plan(&race.plan, &Provenance::default(), Anchor::MustExist),
        )
        .expect_err("the swapped link is refused");
        assert!(
            format!("{error:#}").contains("leaves the workspace"),
            "{error:#}"
        );
        assert_outside_untouched(&race);
    }

    /// A `.ah-workspace` link planted after the checks is "already exists" to
    /// the `O_EXCL` marker write, never a write through the link.
    #[cfg(unix)]
    #[test]
    fn a_marker_symlink_planted_after_the_checks_is_not_written_through() {
        let race = race_setup();
        let (root, outside) = (race.root.clone(), race.outside.clone());
        let report = confined::test_hooks::with_before_writes(
            move || {
                std::os::unix::fs::symlink(
                    outside.join("planted"),
                    root.join(workspace::WORKSPACE_MARKER),
                )
                .unwrap()
            },
            || apply_plan(&race.plan, &Provenance::default(), Anchor::MustExist),
        )
        .expect("the rest of the plan applies");
        assert!(!report.marker_written);
        assert_outside_untouched(&race);
    }

    /// `.agents` is swapped for a symlink after the apply already holds its
    /// directory handle (between staging the merged file and publishing it):
    /// the publish goes to the directory that was opened, not to what the name
    /// now points at.
    #[cfg(unix)]
    #[test]
    fn swapping_agents_while_the_file_is_staged_publishes_into_the_held_directory() {
        let race = race_setup();
        let (root, outside) = (race.root.clone(), race.outside.clone());
        let swap_root = root.clone();
        let report = confined::test_hooks::with_before_publish(
            move || {
                std::fs::rename(swap_root.join(".agents"), swap_root.join(".agents-moved"))
                    .unwrap();
                std::os::unix::fs::symlink(&outside, swap_root.join(".agents")).unwrap();
            },
            || apply_plan(&race.plan, &Provenance::default(), Anchor::MustExist),
        )
        .expect("applies into the directory it opened");
        assert!(report.configuration_changed);
        assert_outside_untouched(&race);
        assert!(
            root.join(".agents-moved/workspace.toml").is_file(),
            "the file landed in the directory that was open, now renamed"
        );
    }

    /// An edit made to the workspace file between the read and the publish is
    /// merged, not overwritten (the behaviour the path-based writer had).
    #[test]
    fn an_edit_made_while_the_file_is_staged_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let store = store();
        let pins = Provenance::default();
        let context = PlanContext {
            store: &store,
            credentials: &UnavailableCredentialProbe,
            pins: &pins,
        };
        let plan =
            plan_workspace_template(&context, dir.path(), &request("solo-full-company")).unwrap();
        let file = dir.path().join(".agents/workspace.toml");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "# mine\n").unwrap();
        let edited = file.clone();
        confined::test_hooks::with_before_publish(
            move || std::fs::write(&edited, "# mine\n# edited in an editor\n").unwrap(),
            || apply_plan(&plan, &pins, Anchor::MustExist),
        )
        .unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("# edited in an editor"), "{text}");
        assert!(text.contains("solo-full-company"), "{text}");
        assert!(
            tree(dir.path()).iter().all(|entry| !entry.contains(".tmp-")),
            "no temporary file is left behind: {:?}",
            tree(dir.path())
        );
    }

    // ---- Handle-relative reads, probes and the anchor -------------------------
    //
    // The tests below play the same attacker (a `confined::test_hooks` hook that
    // swaps a path for a symlink out of the workspace) at the instant between a
    // plan-time check and the read or probe that follows it, and at the instant
    // between resolving the root and opening it. Each asserts the refusal and that
    // nothing was read from, or written to, the outside directory.

    /// A workspace file that is a real file when checked is swapped, with its
    /// `.agents` directory, for a link to an outside directory holding a file of
    /// the same name: the plan must refuse, not echo the outside file.
    #[cfg(unix)]
    #[test]
    fn swapping_agents_after_the_checks_cannot_make_a_plan_read_outside() {
        let race = race_setup();
        std::fs::create_dir_all(race.root.join(".agents")).unwrap();
        std::fs::write(race.root.join(".agents/workspace.toml"), "# inside\n").unwrap();
        std::fs::write(race.outside.join("workspace.toml"), "leaked = true\n").unwrap();
        let (root, outside) = (race.root.clone(), race.outside.clone());
        let store = store();
        let pins = Provenance::default();
        let context = PlanContext {
            store: &store,
            credentials: &UnavailableCredentialProbe,
            pins: &pins,
        };
        let error = confined::test_hooks::with_hook(
            confined::test_hooks::Point::PlanRead,
            move || {
                std::fs::remove_dir_all(root.join(".agents")).unwrap();
                std::os::unix::fs::symlink(&outside, root.join(".agents")).unwrap();
            },
            || plan_workspace_template(&context, &race.root, &request("solo-full-company")),
        )
        .expect_err("the swapped link is refused");
        let text = format!("{error:#}");
        assert!(text.contains("leaves the workspace"), "{text}");
        assert!(!text.contains("leaked"), "{text}");
        assert!(!text.contains(race.root.to_str().unwrap()), "{text}");
    }

    /// A template directory that exists when checked is swapped for a link to an
    /// outside directory that holds a `README.md`: the probe must refuse rather
    /// than report the starter README as already present.
    #[cfg(unix)]
    #[test]
    fn swapping_a_template_directory_after_the_check_cannot_steer_the_probes() {
        let race = race_setup();
        let with_readme = race
            .plan
            .directories
            .iter()
            .find(|directory| directory.readme_text.is_some())
            .expect("the template has a directory with a README")
            .path
            .clone();
        std::fs::create_dir_all(race.root.join(&with_readme)).unwrap();
        std::fs::write(race.outside.join("README.md"), "outside").unwrap();
        let (root, outside) = (race.root.clone(), race.outside.clone());
        let store = store();
        let pins = Provenance::default();
        let context = PlanContext {
            store: &store,
            credentials: &UnavailableCredentialProbe,
            pins: &pins,
        };
        let swapped = with_readme.clone();
        let error = confined::test_hooks::with_hook(
            confined::test_hooks::Point::DirectoryProbe,
            move || {
                let dir = root.join(&swapped);
                std::fs::remove_dir_all(&dir).unwrap();
                std::os::unix::fs::symlink(&outside, &dir).unwrap();
            },
            || plan_workspace_template(&context, &race.root, &request("solo-full-company")),
        )
        .expect_err("the swapped link is refused");
        assert!(
            format!("{error:#}").contains("leaves the workspace"),
            "{error:#}"
        );
        assert_eq!(
            std::fs::read_to_string(race.outside.join("README.md")).unwrap(),
            "outside"
        );
    }

    /// `.ah-workspace` is a plain file when the identity read checks it and is
    /// swapped for a link to an outside marker that carries another identity: the
    /// read is refused, so a checkout cannot claim the outside identity.
    #[cfg(unix)]
    #[test]
    fn swapping_the_marker_after_the_check_cannot_make_the_identity_read_outside() {
        let race = race_setup();
        let own = workspace::WorkspaceUid::generate();
        workspace::write_workspace_config(
            &race.root,
            &WorkspaceConfig {
                id: Some(own),
                ..WorkspaceConfig::default()
            },
        )
        .unwrap();
        let foreign = workspace::WorkspaceUid::generate();
        workspace::write_workspace_config(
            &race.outside,
            &WorkspaceConfig {
                id: Some(foreign.clone()),
                ..WorkspaceConfig::default()
            },
        )
        .unwrap();
        let (root, outside) = (race.root.clone(), race.outside.clone());
        let result = confined::test_hooks::with_hook(
            confined::test_hooks::Point::MarkerRead,
            move || {
                std::fs::remove_file(root.join(workspace::WORKSPACE_MARKER)).unwrap();
                std::os::unix::fs::symlink(
                    outside.join(workspace::WORKSPACE_MARKER),
                    root.join(workspace::WORKSPACE_MARKER),
                )
                .unwrap();
            },
            || read_marker_identity(&race.root),
        );
        let error = result.expect_err("the swapped link is refused");
        let text = format!("{error:#}");
        assert!(text.contains("leaves the workspace"), "{text}");
        assert!(!text.contains(foreign.as_str()), "{text}");
    }

    /// The same swap for `plan_marker`, which a bare `ah workspace init` uses.
    #[cfg(unix)]
    #[test]
    fn swapping_the_marker_after_the_check_cannot_steer_plan_marker() {
        let race = race_setup();
        workspace::write_workspace_config(&race.root, &WorkspaceConfig::default()).unwrap();
        workspace::write_workspace_config(&race.outside, &WorkspaceConfig::default()).unwrap();
        let (root, outside) = (race.root.clone(), race.outside.clone());
        let error = confined::test_hooks::with_hook(
            confined::test_hooks::Point::MarkerRead,
            move || {
                std::fs::remove_file(root.join(workspace::WORKSPACE_MARKER)).unwrap();
                std::os::unix::fs::symlink(
                    outside.join(workspace::WORKSPACE_MARKER),
                    root.join(workspace::WORKSPACE_MARKER),
                )
                .unwrap();
            },
            || plan_marker(&race.root, None),
        )
        .expect_err("the swapped link is refused");
        assert!(
            format!("{error:#}").contains("leaves the workspace"),
            "{error:#}"
        );
    }

    /// The root is swapped for a symlink to an outside directory between being
    /// resolved and being opened: `O_NOFOLLOW` refuses it, and nothing is written
    /// through the link.
    #[cfg(unix)]
    #[test]
    fn swapping_the_root_between_resolving_and_opening_it_is_refused() {
        let race = race_setup();
        let (root, outside) = (race.root.clone(), race.outside.clone());
        let moved = race.root.with_file_name("root-moved");
        let error = confined::test_hooks::with_hook(
            confined::test_hooks::Point::AnchorOpen,
            move || {
                std::fs::rename(&root, &moved).unwrap();
                std::os::unix::fs::symlink(&outside, &root).unwrap();
            },
            || apply_plan(&race.plan, &Provenance::default(), Anchor::MustExist),
        )
        .expect_err("the swapped root is refused");
        let text = format!("{error:#}");
        // `O_DIRECTORY | O_NOFOLLOW` reports a symlink as "not a directory".
        assert!(text.contains("is not a directory"), "{text}");
        assert_outside_untouched(&race);
    }

    #[test]
    fn a_root_that_is_a_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("not-a-directory");
        std::fs::write(&file, "").unwrap();
        let store = store();
        let pins = Provenance::default();
        let context = PlanContext {
            store: &store,
            credentials: &UnavailableCredentialProbe,
            pins: &pins,
        };
        let error = plan_workspace_template(&context, &file, &request("solo-full-company"))
            .expect_err("a file is not a workspace");
        assert!(
            format!("{error:#}").contains("is not a directory"),
            "{error:#}"
        );
    }

    /// The hosted-checkout apply passes `MustExist`: a root that has vanished is
    /// refused and nothing is created. The CLI's `CreateIfMissing` creates it.
    #[test]
    fn only_the_cli_anchor_creates_a_missing_root() {
        let cell = tempfile::tempdir().unwrap();
        let root = cell.path().join("new").join("workspace");
        let store = store();
        let pins = Provenance::default();
        let context = PlanContext {
            store: &store,
            credentials: &UnavailableCredentialProbe,
            pins: &pins,
        };
        let plan = plan_workspace_template(&context, &root, &request("solo-full-company")).unwrap();
        assert!(!plan.root_exists);

        let error = apply_plan(&plan, &pins, Anchor::MustExist).expect_err("must exist");
        assert!(format!("{error:#}").contains("does not exist"), "{error:#}");
        assert!(!cell.path().join("new").exists(), "nothing was created");
        assert!(write_marker(&root, &plan.marker, Anchor::MustExist).is_err());
        assert!(!cell.path().join("new").exists(), "nothing was created");

        apply_plan(&plan, &pins, Anchor::CreateIfMissing).unwrap();
        assert!(root.join(".agents/workspace.toml").is_file());
        assert_eq!(
            read_marker_identity(&root).unwrap(),
            None,
            "the marker exists and is unenrolled"
        );
    }

    /// A root named through a symlink is resolved once and then opened: the CLI
    /// accepts the path the operator typed.
    #[cfg(unix)]
    #[test]
    fn a_root_named_through_a_symlink_is_resolved_then_opened() {
        let cell = tempfile::tempdir().unwrap();
        let real = cell.path().join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = cell.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        write_marker(&link, &MarkerPlan::Create { name: None }, Anchor::MustExist).unwrap();
        assert!(real.join(workspace::WORKSPACE_MARKER).is_file());
    }

    /// An absolute symlink that points back inside the workspace is refused at
    /// plan time, as it is at write time (the spec's consequence note).
    #[cfg(unix)]
    #[test]
    fn an_absolute_symlink_inside_the_workspace_is_refused_at_plan_time() {
        let race = race_setup();
        std::fs::create_dir_all(race.root.join("real-agents")).unwrap();
        std::os::unix::fs::symlink(race.root.join("real-agents"), race.root.join(".agents"))
            .unwrap();
        let store = store();
        let pins = Provenance::default();
        let context = PlanContext {
            store: &store,
            credentials: &UnavailableCredentialProbe,
            pins: &pins,
        };
        let error = plan_workspace_template(&context, &race.root, &request("solo-full-company"))
            .expect_err("refused");
        assert!(
            format!("{error:#}").contains("leaves the workspace"),
            "{error:#}"
        );
    }

    #[test]
    fn the_unavailable_probe_reports_unknown_never_missing() {
        assert!(matches!(
            UnavailableCredentialProbe.presence("any", None),
            CredentialPresence::Unknown(_)
        ));
    }

    /// Operator decision H: a declared service names the one vault entry
    /// `(name, service)` the probe looks for, and the setup hint prints that
    /// service (never the Extension's name), with `--client-id` for an OAuth
    /// sign-in. Against a real temporary vault.
    #[test]
    fn the_probe_and_the_hint_use_the_declared_vault_service() {
        let dir = tempfile::tempdir().unwrap();
        let mut vault = ah_vault::Vault::open(dir.path());
        vault.create("probe-test-passphrase").expect("create a vault");
        vault
            .seal_service_credential("stripe-restricted-key", "stripe", b"{}")
            .expect("seal");
        let probe = VaultCredentialProbe::new(Some(dir.path().to_path_buf()));
        assert_eq!(
            probe.presence("stripe-restricted-key", Some("stripe")),
            CredentialPresence::Present
        );
        assert_eq!(
            probe.presence("stripe-restricted-key", Some("stripe-finance")),
            CredentialPresence::Missing,
            "sealed under another service is not the declared credential"
        );
        assert_eq!(
            probe.presence("stripe-restricted-key", None),
            CredentialPresence::Present,
            "without a declared service any service counts"
        );

        let manifest: ah_extensions::schema::ExtraManifest = toml::from_str(
            "name = \"quickbooks-accounting\"\nversion = \"1.0.0\"\ndescription = \"q\"\n\n\
             [[credentials]]\nname = \"qbo-oauth\"\nservice = \"quickbooks\"\n\
             kind = \"oauth_subscription\"\ninject_as = { env = \"QBO\" }\n\n\
             [[credentials]]\nname = \"figma-pat\"\nkind = \"bearer_token\"\n\
             inject_as = { env = \"FIGMA\" }\n",
        )
        .expect("manifest");
        assert_eq!(
            credential_add_command(&manifest.credentials[0]),
            "ah credentials add --service quickbooks --credential qbo-oauth --kind \
             oauth_subscription --client-id <ID>"
        );
        assert_eq!(
            credential_add_command(&manifest.credentials[1]),
            "ah credentials add --service <service> --credential figma-pat --kind bearer_token"
        );
    }
}
