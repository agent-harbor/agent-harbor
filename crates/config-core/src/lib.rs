// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Generic configuration engine with schema validation, merging, and provenance tracking.
//!
//! This crate provides the core functionality for loading, validating, merging, and
//! extracting configuration from various sources (files, environment variables, CLI flags).
//! All operations work on serde_json::Value for field-agnostic processing.

pub mod account_policy_store;
pub mod applied_floor;
pub mod cli_value;
pub mod enforcement;
pub mod env;
pub mod extract;
pub mod loader;
pub mod merge;
pub mod otel_floor;
pub mod paths;
mod protected_tables;
pub mod provenance;
pub mod schema;
// Shared with `build.rs` via `#[path = "src/schema_gate.rs"]`: the build script
// generates `specs/config.schema.expected.json` and this module decides whether
// the checked-in copy still matches. It lives in `src/` so it can be unit-tested
// (a build script cannot be).
pub mod schema_gate;
pub mod shield_refusal;
pub mod workspace_file;
pub mod writer;

pub use provenance::{Scope, Scope::*};
pub use schema::SchemaRoot;

use ah_config_types::policy_floor::ConfigScopeTier;
use anyhow::Result;
use serde_json::Value as J;

/// Final resolved configuration with provenance information
#[derive(Debug)]
pub struct Resolved {
    /// Final merged JSON configuration
    pub json: J,
    /// Provenance tracking for all configuration values
    pub provenance: provenance::Provenance,
    /// Cross-layer conflicts recorded during resolution (currently: a
    /// database-repo layer value shadowing a differing in-tree repo value).
    /// This is the data path consumed by the UI and `ah config <key> --explain`
    /// to surface an out-of-tree override that is masking a committed value.
    pub conflicts: Vec<ConflictRecord>,
    /// Layers that were present but could not contribute, under
    /// [`FileLayerPolicy::IgnoreInvalid`].
    ///
    /// **TPWI M17 residual 3.** This used to be nothing at all: the lenient branch
    /// of [`load_file_layer`] was
    /// `path.exists().then(|| read_layer_from_file(..).ok()).flatten()`, so a layer
    /// that failed validation contributed **nothing and said nothing**. That is
    /// fail-safe for a hostile repository and it defeats a security invariant in the
    /// other direction: a layer carrying a security-critical relaxation *alongside
    /// one unrelated typo* is dropped wholesale, so the refusal that layer was
    /// supposed to trigger never fires and the operator sees no diagnostic either.
    ///
    /// The errors are **carried**, not printed and not fatal, because the two
    /// consumers want different things: `ah config --explain-security` reports them
    /// so the audit surface is honest, and the third-party launch gate **refuses**
    /// when any of them is present — under a grant the floor cannot certify a
    /// configuration it never saw.
    pub layer_errors: Vec<LayerLoadError>,
    /// Every layer that contributed, lowest precedence first, **after**
    /// foundation-upward pin masking: what each layer actually supplied.
    ///
    /// The merged [`Resolved::json`] cannot answer "which layer defined this
    /// table" or "which file set this key", and a consumer that merges a keyed
    /// table field by field with per-field provenance — the sandbox profile
    /// catalog — needs both. See [`Resolved::sandbox_effective_config`].
    pub layers: Vec<ResolvedLayer>,
    /// The `[telemetry.otel]` export settings an untrusted layer set and this
    /// resolution kept out of [`Resolved::json`] ([`otel_floor`]; OpenTelemetry
    /// M6). Each names the key and the layer, never the value. Empty when no
    /// untrusted layer tried to choose where telemetry is exported.
    pub otel_floor: Vec<otel_floor::FlooredValue>,
}

/// One layer of a [`Resolved`] configuration, as it was merged.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedLayer {
    /// Its precedence position.
    pub scope: Scope,
    /// The trust tier of the layer as loaded (see [`provenance::Provenance::layer_tiers`]).
    pub tier: ConfigScopeTier,
    /// The owning database fragment, for an injected database layer.
    pub fragment: Option<String>,
    /// The file it was read from, for a file layer.
    pub origin: Option<std::path::PathBuf>,
    /// The layer's document after keys pinned by a lower layer were masked out.
    pub json: J,
}

impl Resolved {
    /// The layers as the sandbox profile catalog consumes them
    /// (`ah_config_types::sandbox_profiles`): each tagged with its scope, the
    /// tier it was loaded at, and its file or database fragment.
    pub fn sandbox_effective_config(&self) -> ah_config_types::sandbox_profiles::EffectiveConfig {
        ah_config_types::sandbox_profiles::EffectiveConfig::new(self.layer_views())
            .with_binding(self.binding_sources())
    }

    /// What in this configuration binds every launch under it: an
    /// administrator's layers, a file or database layer that could not be used
    /// as a whole (nobody knows what it holds), and the pins in force that an
    /// administrator, the user or an enrolled workspace file set. A pin of an
    /// untrusted layer is left out: it cannot be on a sandbox setting
    /// ([`layer_pins`]).
    fn binding_sources(&self) -> Vec<ah_config_types::sandbox_profiles::BindingSource> {
        use ah_config_types::sandbox_profiles::BindingSource;

        let administrators = self
            .layer_views()
            .into_iter()
            .zip(&self.layers)
            .filter(|(_, layer)| administrative(layer.scope))
            .map(|(view, _)| BindingSource::Administrator {
                keys: set_keys(&view.document),
                scope: view.scope.tag,
                origin: view.origin,
            });
        // A value of another kind is taken out of a database layer. The layer
        // is still an administrator's word on that key.
        let ignored = self
            .layer_errors
            .iter()
            .filter(|error| {
                error.kind == LayerLoadErrorKind::ValueIgnored && administrative(error.scope)
            })
            .map(|error| BindingSource::Administrator {
                scope: error.scope.policy_tag().to_string(),
                origin: Some(error.path.display().to_string()),
                keys: error
                    .faults
                    .iter()
                    .filter_map(|fault| match fault {
                        LayerFault::Key { key, .. } => Some(key.clone()),
                        LayerFault::Syntax { .. } => None,
                    })
                    .collect(),
            });
        let unreadable = self
            .layer_errors
            .iter()
            .filter(|error| match error.kind {
                LayerLoadErrorKind::Unreadable | LayerLoadErrorKind::Invalid => {
                    read_from_a_source(error.scope)
                }
                // The layer was read; all of it but that value applies.
                LayerLoadErrorKind::ValueIgnored => false,
            })
            .map(|error| BindingSource::Unreadable {
                scope: error.scope.policy_tag().to_string(),
                origin: error.path.display().to_string(),
            });
        // From the layers, not `provenance.pinned_by`: that names only the
        // lowest layer that pins a key, which may be an untrusted one below
        // the user's.
        let pins: std::collections::BTreeSet<String> = self
            .layers
            .iter()
            .filter(|layer| layer.tier != ConfigScopeTier::Untrusted)
            .flat_map(|layer| enforcement_from_layer(&layer.json).keys)
            .filter(|key| self.provenance.enforced.contains(key))
            .collect();
        let pins = pins.into_iter().map(|key| BindingSource::Pin { key });
        administrators.chain(ignored).chain(unreadable).chain(pins).collect()
    }

    /// Every layer, lowest precedence first, as the consumers that merge a
    /// section across layers read it: tagged with its scope, the tier it was
    /// loaded at, and its file or database fragment.
    pub fn layer_views(&self) -> Vec<ah_config_types::sandbox_profiles::ConfigLayerView> {
        self.layers
            .iter()
            .map(|layer| ah_config_types::sandbox_profiles::ConfigLayerView {
                scope: ah_config_types::policy_floor::ScopeRef::new(
                    layer.scope.policy_tag(),
                    layer.tier,
                ),
                origin: match (&layer.origin, &layer.fragment) {
                    (Some(path), _) => Some(path.display().to_string()),
                    // The built-in defaults layer is labelled, never a
                    // database fragment.
                    (None, Some(label)) if layer.scope == Scope::BuiltIn => Some(label.clone()),
                    (None, Some(fragment)) => Some(format!("database fragment {fragment}")),
                    (None, None) => None,
                },
                document: layer.json.clone(),
            })
            .collect()
    }

    /// The task's `[agent-config]` (Shared Agent Configuration), resolved
    /// over every layer of this resolution under `session` and the consent
    /// answers `consent` gives
    /// (`ah_config_types::agent_config::resolve_agent_config`). The section is
    /// never read from [`Resolved::json`], whose generic deep merge does not
    /// implement its rules.
    pub fn agent_config(
        &self,
        session: ah_config_types::policy_floor::SessionPolicy,
        consent: &dyn ah_config_types::agent_config::ConsentLookup,
    ) -> ah_config_types::agent_config::AgentConfigResolution {
        ah_config_types::agent_config::resolve_agent_config(&self.layer_views(), session, consent)
    }
}

/// What `document` sets: a dotted key for each entry of a top-level table, and
/// the key itself for anything else (an empty table included).
fn set_keys(document: &J) -> Vec<String> {
    let mut keys = Vec::new();
    for (key, value) in document.as_object().into_iter().flatten() {
        match value.as_object().filter(|table| !table.is_empty()) {
            Some(table) => keys.extend(table.keys().map(|entry| format!("{key}.{entry}"))),
            None => keys.push(key.clone()),
        }
    }
    keys
}

/// Whether an administrator, not the user or a repository, writes the layer at
/// `scope`. Without a wildcard, so that a new scope is decided here.
const fn administrative(scope: Scope) -> bool {
    match scope {
        Scope::System
        | Scope::Managed
        | Scope::DbOrg
        | Scope::DbTeam
        | Scope::DbWorkspace
        | Scope::DbRepo => true,
        Scope::BuiltIn
        | Scope::WorkspaceFile
        | Scope::User
        | Scope::Repo
        | Scope::RepoUser
        | Scope::Env
        | Scope::CliConfig
        | Scope::Flags => false,
    }
}

/// Whether the layer at `scope` comes from a file or a database, which can be
/// there and not be readable. Without a wildcard, like [`administrative`].
const fn read_from_a_source(scope: Scope) -> bool {
    match scope {
        Scope::System
        | Scope::Managed
        | Scope::DbOrg
        | Scope::DbTeam
        | Scope::WorkspaceFile
        | Scope::User
        | Scope::DbWorkspace
        | Scope::Repo
        | Scope::DbRepo
        | Scope::RepoUser
        | Scope::CliConfig => true,
        Scope::BuiltIn | Scope::Env | Scope::Flags => false,
    }
}

/// A configuration layer that was present and could not be used.
///
/// Carries the scope, the path, and the **location** of each fault — a key or a
/// line — and **never a value from the file**: a TOML or schema error quotes the
/// offending value in its own `Display`, and the offending value in a
/// configuration file is as likely as not a secret.
///
/// The locations are not decoration. "Your configuration file did not load" with
/// no position is a diagnostic an operator answers by bisecting the file by
/// hand, which is close enough to no diagnostic that the first version of this
/// type carried none at all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerLoadError {
    /// The precedence position the layer would have occupied.
    pub scope: Scope,
    /// Where it is.
    pub path: std::path::PathBuf,
    /// Which of the two failures it was.
    pub kind: LayerLoadErrorKind,
    /// Where in the file the fault is, named without quoting any value.
    /// Empty for [`LayerLoadErrorKind::Unreadable`], which has no position
    /// inside a file it never opened.
    pub faults: Vec<LayerFault>,
}

/// Where a configuration layer's fault is, named **without any value from the
/// file**.
///
/// Two arms because they are two different edits: a TOML syntax error has a
/// position and no key (the parser never got as far as one), and a schema
/// failure has a key and no useful position (the document has been through
/// TOML→JSON by then and the span is gone).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayerFault {
    /// The TOML would not parse, at a 1-based line and column.
    ///
    /// `problem` is `toml::de::Error::message()` — the parser's own expectation
    /// (`expected `.`, `=``) and not its `Display`, which renders the offending
    /// source line underneath a caret.
    Syntax {
        /// 1-based line.
        line: usize,
        /// 1-based column.
        column: usize,
        /// What the parser expected.
        problem: String,
    },
    /// A key the schema rejected, as a dotted path (`default-agents.0.model`),
    /// with a schema-sourced reason.
    Key {
        /// The dotted key path.
        key: String,
        /// Why, described from the schema and never from the instance.
        problem: String,
    },
}

impl std::fmt::Display for LayerFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Syntax {
                line,
                column,
                problem,
            } => write!(f, "line {line}, column {column}: {problem}"),
            Self::Key { key, problem } => write!(f, "{key}: {problem}"),
        }
    }
}

impl LayerFault {
    /// Upper bound on the faults quoted in one message. A file that disagrees
    /// with the schema in fifty places is answered by the first few plus a
    /// count, not by a wall of text in front of the command the operator ran.
    pub const MAX_REPORTED: usize = 5;

    /// Render up to [`Self::MAX_REPORTED`] faults as one `; `-separated clause,
    /// with a count of whatever is left over.
    pub fn join(faults: &[Self]) -> String {
        let shown = faults
            .iter()
            .take(Self::MAX_REPORTED)
            .map(Self::to_string)
            .collect::<Vec<_>>()
            .join("; ");
        match faults.len().checked_sub(Self::MAX_REPORTED) {
            Some(rest) if rest > 0 => format!("{shown} (and {rest} more)"),
            _ => shown,
        }
    }

    /// The 1-based line/column of a `toml` parse error.
    ///
    /// `toml::de::Error::span()` is a byte range into the source, so the
    /// line/column are counted here rather than taken from the error's
    /// `Display`, which embeds the offending source line.
    pub fn from_toml_error(source: &str, error: &toml::de::Error) -> Self {
        let offset = error.span().map(|span| span.start).unwrap_or(0).min(source.len());
        let before = &source[..offset];
        let line = before.matches('\n').count() + 1;
        let column = before.rsplit('\n').next().map(|last| last.chars().count()).unwrap_or(0) + 1;
        Self::Syntax {
            line,
            column,
            problem: error.message().to_string(),
        }
    }
}

/// Which way a layer failed.
///
/// An arm for each operator action: an unreadable layer is a permission or filesystem
/// problem, and an invalid one, whole or in one table, is an editing problem.
/// Collapsing them into one message is what made the `EACCES` case indistinguishable
/// from an absent file in the first place.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LayerLoadErrorKind {
    /// The path could not even be inspected — `EACCES`, `ELOOP`, an IO error.
    ///
    /// This arm exists because the lenient branch used `Path::exists()`, which
    /// returns **false** on any IO error including `EACCES`. So a
    /// security-critical layer that exists but is unreadable was indistinguishable
    /// from one that is absent — the same silence as the invalid case, through a
    /// different door, in a two-line neighbourhood where the strict path below had
    /// already made the distinction with `try_exists`.
    Unreadable,
    /// The file was readable and its contents are not a valid configuration layer.
    Invalid,
    /// A protected key, or a table that holds one, has a value of another kind.
    /// That value is ignored, and the rest of the layer applies.
    ValueIgnored,
}

impl LayerLoadErrorKind {
    /// Every kind.
    pub const ALL: &'static [Self] = &[Self::Unreadable, Self::Invalid, Self::ValueIgnored];

    /// The stable, greppable identifier.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Unreadable => "configuration_layer_unreadable",
            Self::Invalid => "configuration_layer_invalid",
            Self::ValueIgnored => "configuration_value_ignored",
        }
    }
}

impl LayerLoadError {
    /// The stable, greppable identifier.
    pub const fn id(&self) -> &'static str {
        self.kind.id()
    }
}

impl std::fmt::Display for LayerLoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let what = match self.kind {
            LayerLoadErrorKind::Unreadable => {
                "could not be inspected, so it contributed nothing to the resolved configuration"
            }
            LayerLoadErrorKind::Invalid => {
                "is not a valid configuration layer, so it contributed nothing to the resolved \
                 configuration"
            }
            LayerLoadErrorKind::ValueIgnored => {
                "has a value of another kind at or above a protected key, so that value is \
                 ignored and the rest of the layer applies"
            }
        };
        write!(
            f,
            "{}: the {:?}-scope configuration layer at {} {what}",
            self.id(),
            self.scope,
            self.path.display()
        )?;
        if !self.faults.is_empty() {
            write!(f, " — {}", LayerFault::join(&self.faults))?;
        }
        Ok(())
    }
}

impl std::error::Error for LayerLoadError {}

/// Write one `warning:` block to standard error for every layer that was
/// present and did not load, **once per process per (path, kind)**.
///
/// # Why this is printed from inside the loader, and to `stderr`
///
/// The whole-layer drop under [`FileLayerPolicy::IgnoreInvalid`] was already
/// *recorded* — see [`Resolved::layer_errors`] — and two consumers read the
/// record: `ah config --explain-security` reports it, and the third-party launch
/// gate refuses on it. Neither is the path an ordinary invocation takes, so a
/// user with one typo in `config.toml` was told nothing by anything they would
/// normally run. The measured behaviour was that `ah config get editor`
/// answered `Configuration key 'editor' not found` for a file whose first line
/// set `editor`, at every log level.
///
/// It is **`stderr` and not `tracing`** because `ah` resolves its configuration
/// *before* it initializes logging — the log level itself is a configuration key
/// (`main.rs` calls `config::load_config` and only then
/// `init_with_default_level`), so a `tracing::warn!` here has no subscriber and
/// is discarded. That ordering is why `AH_LOG_LEVEL=debug` could never have
/// surfaced this.
///
/// It is **called here, at the end of resolution**, rather than at each
/// consumer: there are eight production call sites of this engine across
/// `ah-cli`, `ah-tui` and `ah-access-pointd`, and a diagnostic each of them has
/// to remember is a diagnostic the ninth will not have.
///
/// The dedupe is per `(path, kind)` because a single command resolves
/// configuration more than once (`ah agent start`'s policy-floor gate loads it
/// again with a repository root), and the same broken file reported three times
/// reads like three broken files.
pub fn warn_about_unloaded_layers(errors: &[LayerLoadError]) {
    use std::io::Write as _;

    static REPORTED: std::sync::Mutex<
        Option<std::collections::BTreeSet<(std::path::PathBuf, LayerLoadErrorKind)>>,
    > = std::sync::Mutex::new(None);

    let fresh: Vec<&LayerLoadError> = {
        // A poisoned lock must not take the diagnostic down with it: the point
        // of this function is to be audible, and a lost dedupe is a repeated
        // warning rather than a silent one.
        let mut guard = match REPORTED.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let seen = guard.get_or_insert_with(Default::default);
        errors
            .iter()
            .filter(|error| seen.insert((error.path.clone(), error.kind)))
            .collect()
    };

    let mut stderr = std::io::stderr().lock();
    for error in fresh {
        // Ignored deliberately: a closed stderr must not fail configuration
        // loading, and there is nowhere left to report the failure to report.
        let _ = writeln!(stderr, "warning: {error}");
        if error.kind == LayerLoadErrorKind::ValueIgnored {
            continue;
        }
        let _ = writeln!(
            stderr,
            "warning: every setting in that file is being ignored, including any that \
             restricts what a session may do. Run `ah config --explain-security` to see \
             each layer's load outcome."
        );
    }
}

/// A recorded configuration conflict surfaced as a **warning** during
/// resolution (Configuration.md §"Conflict warnings (database repo vs in-tree
/// repo)").
///
/// The database repo layer ([`Scope::DbRepo`]) sits directly above the in-tree
/// repo scope ([`Scope::Repo`]); when both set the same dotted key to a
/// *different* value, the database value wins the ordinary merge (higher
/// precedence) but the disagreement is not silent — it is recorded here so an
/// operator can see that an out-of-tree override is shadowing a committed value.
#[derive(Clone, Debug, PartialEq)]
pub struct ConflictRecord {
    /// The dotted key path both layers set to different values.
    pub key: String,
    /// The winning value from the higher-precedence database layer.
    pub db_value: J,
    /// The shadowed value committed in the in-tree repo scope.
    pub in_tree_value: J,
    /// The scope that won (currently always [`Scope::DbRepo`]).
    pub winning_scope: Scope,
    /// The scope that was shadowed (currently always [`Scope::Repo`]).
    pub shadowed_scope: Scope,
    /// The owning database fragment name for the winning value, when known, so
    /// the warning can name the subsystem that introduced the override.
    pub fragment: Option<String>,
    /// Whether the winning key was pinned (non-overridable) by some layer, and
    /// by which scope — reported so `--explain` can show the pin outcome.
    pub pinned_by: Option<Scope>,
}

/// A pre-built configuration layer injected by a caller.
///
/// The engine stays **source-agnostic**: callers assemble a layer's JSON
/// document (for a database layer, the namespace-disjoint union of its named
/// fragments) outside config-core and hand it in tagged with the [`Scope`] it
/// occupies. This is how the database org/team, workspace, and repo layers reach
/// the merge without config-core taking on any database/IO dependency.
#[derive(Clone, Debug)]
pub struct InjectedLayer {
    /// The precedence position this layer occupies.
    pub scope: Scope,
    /// The already-assembled JSON document for this layer (may carry an
    /// `enforced` array of dotted keys to declare its non-overridable pins).
    pub json: J,
    /// Optional owning fragment name, threaded into provenance for
    /// database-sourced values so `ah config --explain` can report it.
    pub fragment: Option<String>,
}

impl InjectedLayer {
    /// Convenience constructor for a layer with no fragment label.
    pub fn new(scope: Scope, json: J) -> Self {
        Self {
            scope,
            json,
            fragment: None,
        }
    }

    /// Convenience constructor for a database layer carrying a fragment label.
    pub fn with_fragment(scope: Scope, json: J, fragment: impl Into<String>) -> Self {
        Self {
            scope,
            json,
            fragment: Some(fragment.into()),
        }
    }

    /// Constructor for a database fragment layer that also declares its
    /// non-overridable pins. The pins are embedded into the layer's JSON as the
    /// top-level `enforced` array — the same shape the file/System scopes use —
    /// so the universal foundation-upward masking in [`load_all_with_injected`]
    /// applies to database fragments with no special-casing. Existing `enforced`
    /// entries already in `json` are preserved and de-duplicated with `enforced`.
    ///
    /// This is a pure, IO-free helper so a caller (e.g. the database fragments
    /// store in `ah-local-db`) can turn one named fragment's `(document, pins)`
    /// into a mergeable layer without config-core taking on any database
    /// dependency.
    pub fn with_fragment_and_pins(
        scope: Scope,
        mut json: J,
        fragment: impl Into<String>,
        enforced: impl IntoIterator<Item = String>,
    ) -> Self {
        let mut pins: Vec<J> = Vec::new();
        let mut seen: std::collections::BTreeSet<String> = Default::default();
        // Preserve any pins already present on the document.
        if let Some(existing) = json.get("enforced").and_then(|v| v.as_array()) {
            for v in existing {
                if let Some(s) = v.as_str() {
                    if seen.insert(s.to_string()) {
                        pins.push(J::String(s.to_string()));
                    }
                }
            }
        }
        for key in enforced {
            if seen.insert(key.clone()) {
                pins.push(J::String(key));
            }
        }
        if !pins.is_empty() {
            if let Some(obj) = json.as_object_mut() {
                obj.insert("enforced".to_string(), J::Array(pins));
            }
        }
        Self {
            scope,
            json,
            fragment: Some(fragment.into()),
        }
    }
}

/// Load and merge all configuration layers according to precedence rules.
///
/// Precedence order (low → high):
/// system < user < repo < repo-user < env < cli-config < flags.
///
/// This is the file/env/CLI-only entry point, preserved for existing callers.
/// To also inject database layers, use [`load_all_with_injected`].
pub fn load_all(paths: &paths::Paths, cli_layer: Option<&J>) -> Result<Resolved> {
    load_all_with_injected(paths, cli_layer, &[])
}

/// Load and merge all configuration layers, including caller-injected layers.
///
/// `injected` layers are merged at their tagged [`Scope`] positions, exactly as
/// the CLI/env layers are, so a caller can add the database org/team, workspace,
/// and repo layers (or any other scope) without config-core knowing their
/// source. Full precedence lattice (low → high):
///
/// system < db-org/team < workspace-file < user < db-workspace < repo < db-repo <
/// repo-user < env < cli-config < flags.
///
/// **Generalized pins.** Any layer (file *or* injected) may declare an
/// `enforced` array of dotted keys. Masking is applied **foundation-upward**:
/// layers are processed lowest-precedence first, and once a key is pinned by a
/// layer it is masked out of every higher-precedence layer, so it cannot be
/// reintroduced. When two layers pin the same key, the more-foundational
/// (lower-precedence) pin wins. An untrusted layer (`repo`, `repo-user`) may
/// pin only the non-security-critical keys it sets; the rest of its declared
/// pins are recorded in `Provenance::refused_pins` (see `layer_pins`).
pub fn load_all_with_injected(
    paths: &paths::Paths,
    cli_layer: Option<&J>,
    injected: &[InjectedLayer],
) -> Result<Resolved> {
    load_all_with_policy(paths, cli_layer, injected, FileLayerPolicy::IgnoreInvalid)
}

/// How callers handle unreadable or invalid file-backed configuration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileLayerPolicy {
    /// Preserve the historical best-effort CLI loading behavior.
    IgnoreInvalid,
    /// Reject invalid or unreadable layers, and a missing explicitly selected
    /// CLI config. Missing optional system/user/repository layers remain valid.
    /// Diagnostics name the layer/path, never its potentially secret contents.
    RejectInvalid,
}

/// Load one file-backed layer under `policy`, recording a
/// [`LayerLoadError`] into `errors` rather than discarding one.
///
/// # What changed here, and why it is two fixes and not one
///
/// TPWI **M17 residual 3** and a second defect found in the same two lines. The
/// lenient branch used to be one expression:
///
/// ```ignore
/// Ok(path.exists().then(|| loader::read_layer_from_file(path, scope).ok()).flatten())
/// ```
///
/// - `.ok().flatten()` **discards the error**, so an invalid layer contributed
///   nothing and said nothing. That is the residual.
/// - `path.exists()` returns **false on any IO error**, including `EACCES`, so an
///   existing-but-unreadable layer was indistinguishable from an absent one. The
///   strict branch below already used `try_exists().map_err(..)`, which means the
///   distinction was understood two lines away and not carried over.
///
/// Both are the same failure — a security-critical layer silently resolving as
/// though the file were not there — so both are closed the same way: the outcome is
/// **recorded**, and the caller decides. The lenient policy still does not *fail*,
/// because its whole purpose is that an ordinary `ah` invocation keeps working when
/// some layer is broken; what it no longer does is stay quiet about it.
fn load_file_layer(
    path: &std::path::Path,
    scope: Scope,
    policy: FileLayerPolicy,
    errors: &mut Vec<LayerLoadError>,
) -> Result<Option<loader::Layer>> {
    // An **explicitly named** layer is refused rather than warned about, at
    // either policy. `--config <path>` is this invocation's own statement that
    // this file is wanted: nothing else is lost by refusing it, dropping the flag
    // restores the CLI immediately, and a per-invocation layer that silently
    // resolves to nothing is indistinguishable from the flag not being passed.
    // The bricking argument that makes a *discovered* layer a warning — `/etc`'s
    // file is not writable by the user whose CLI it would break, a repository's
    // is untrusted input, and `ah config` loads configuration itself — does not
    // apply to a path the caller just typed.
    let explicitly_named = scope == Scope::CliConfig;
    // With no home directory there is no user file: its path is one no account
    // can create, and inspecting it fails with "not a directory", not "not
    // found", so it is answered here as absent, at either policy.
    if !explicitly_named && paths::is_no_home_user_config(path) {
        return Ok(None);
    }
    if policy == FileLayerPolicy::IgnoreInvalid && !explicitly_named {
        match path.try_exists() {
            Ok(false) => return Ok(None),
            Ok(true) => {}
            Err(_) => {
                errors.push(LayerLoadError {
                    scope,
                    path: path.to_path_buf(),
                    kind: LayerLoadErrorKind::Unreadable,
                    faults: Vec::new(),
                });
                return Ok(None);
            }
        }
        // The faults name the failing key or the failing line and nothing else:
        // a TOML or schema error can quote the offending *value*, and quoting a
        // configuration value into a diagnostic is how a secret reaches a log.
        return match loader::read_layer(path, scope) {
            Ok(layer) => Ok(Some(layer)),
            Err(failure) => {
                let (kind, faults) = match failure {
                    loader::LayerReadFailure::Unreadable(_) => {
                        (LayerLoadErrorKind::Unreadable, Vec::new())
                    }
                    loader::LayerReadFailure::Invalid(faults) => {
                        (LayerLoadErrorKind::Invalid, faults)
                    }
                };
                errors.push(LayerLoadError {
                    scope,
                    path: path.to_path_buf(),
                    kind,
                    faults,
                });
                Ok(None)
            }
        };
    }
    let present = path.try_exists().map_err(|_| {
        anyhow::anyhow!(
            "cannot inspect {scope:?} configuration layer at {}",
            path.display()
        )
    })?;
    if !present {
        anyhow::ensure!(
            scope != Scope::CliConfig,
            "missing explicit {scope:?} configuration layer at {}",
            path.display()
        );
        return Ok(None);
    }
    // TOML/schema errors can quote the source value. Do not attach that error
    // chain to this pre-allocation validation diagnostic — but do name the
    // failing key or line, which is the half an operator can act on and the
    // half that carries no value from the file.
    loader::read_layer(path, scope).map(Some).map_err(|failure| {
        let detail = match failure {
            loader::LayerReadFailure::Unreadable(_) => String::new(),
            loader::LayerReadFailure::Invalid(faults) if faults.is_empty() => String::new(),
            loader::LayerReadFailure::Invalid(faults) => {
                format!(" — {}", LayerFault::join(&faults))
            }
        };
        anyhow::anyhow!(
            "unreadable or invalid {scope:?} configuration layer at {}{detail}",
            path.display()
        )
    })
}

/// Load the same layers and precedence as [`load_all_with_injected`], with an
/// explicit file-error policy. Resource preparation uses strict loading so an
/// invalid later scope cannot silently select a default service after an earlier
/// service has already been allocated. No alternative merger or discovery rules.
pub fn load_all_with_policy(
    paths: &paths::Paths,
    cli_layer: Option<&J>,
    injected: &[InjectedLayer],
    policy: FileLayerPolicy,
) -> Result<Resolved> {
    load_all_with_workspace_file(paths, cli_layer, injected, None, policy)
}

/// Turn the selected source's workspace file into a layer under `policy`,
/// recording a [`LayerLoadError`] rather than discarding one.
///
/// The same two policies as [`load_file_layer`], applied to bytes the caller
/// already read: the workspace file is a *discovered* layer (nobody named it on
/// this command line), so under [`FileLayerPolicy::IgnoreInvalid`] a broken one
/// is reported and skipped — refusing would let one committed typo deny the CLI to
/// everyone who checks the workspace out.
fn load_workspace_file_layer(
    layer: &workspace_file::WorkspaceFileLayer,
    policy: FileLayerPolicy,
    errors: &mut Vec<LayerLoadError>,
) -> Result<Option<loader::Layer>> {
    match loader::parse_layer(&layer.contents, Scope::WorkspaceFile) {
        Ok(parsed) => Ok(Some(parsed)),
        Err(faults) if policy == FileLayerPolicy::IgnoreInvalid => {
            errors.push(LayerLoadError {
                scope: Scope::WorkspaceFile,
                path: std::path::PathBuf::from(&layer.origin),
                kind: LayerLoadErrorKind::Invalid,
                faults,
            });
            Ok(None)
        }
        Err(faults) => {
            let detail = if faults.is_empty() {
                String::new()
            } else {
                format!(" — {}", LayerFault::join(&faults))
            };
            anyhow::bail!(
                "invalid WorkspaceFile configuration layer at {}{detail}",
                layer.origin
            )
        }
    }
}

/// [`load_all_with_policy`] plus the **workspace-file** layer of the workspace's
/// selected configuration source.
///
/// At most one workspace file is merged — the selected source's
/// (`specs/Workspace-Repositories.md`: "Select exactly one source; no implicit
/// discovery of every sibling's workspace file") — at [`Scope::WorkspaceFile`],
/// below User and above DB team. Its trust tier is the layer's own
/// ([`workspace_file::WorkspaceFileLayer::trust_tier`]) and is recorded in
/// [`provenance::Provenance::layer_tiers`], so the policy floor judges this
/// revision rather than the scope.
pub fn load_all_with_workspace_file(
    paths: &paths::Paths,
    cli_layer: Option<&J>,
    injected: &[InjectedLayer],
    workspace_file: Option<&workspace_file::WorkspaceFileLayer>,
    policy: FileLayerPolicy,
) -> Result<Resolved> {
    use Scope::*;

    let mut prov = provenance::Provenance::default();
    let mut json = serde_json::json!({});

    // Load file layers, keeping them alive for the merge process. Under
    // `IgnoreInvalid` a layer that is present and unusable lands in `layer_errors`
    // instead of vanishing — see `load_file_layer`.
    let mut layer_errors: Vec<LayerLoadError> = Vec::new();
    // Under a test run the machine's real system file is not a layer
    // (`paths::host_layers_withheld`): it can declare the host's production
    // server, which no test may reach.
    let system_layer = if paths::host_layers_withheld(&paths.system) {
        None
    } else {
        load_file_layer(&paths.system, System, policy, &mut layer_errors)?
    };
    // The account's managed file (Configuration.md §"The managed layer"):
    // resolved from the system path and the environment, not carried in
    // `Paths`, so every caller that builds its own `Paths` loads it the same way.
    let managed_path = paths::managed_config_path(&paths.system);
    let managed_layer = managed_path
        .as_ref()
        .map(|p| load_file_layer(p, Managed, policy, &mut layer_errors))
        .transpose()?
        .flatten();
    let user_layer = load_file_layer(&paths.user, User, policy, &mut layer_errors)?;
    let workspace_layer = workspace_file
        .map(|layer| load_workspace_file_layer(layer, policy, &mut layer_errors))
        .transpose()?
        .flatten();
    let workspace_tier = workspace_file
        .map(workspace_file::WorkspaceFileLayer::trust_tier)
        .unwrap_or_else(|| WorkspaceFile.trust_tier());
    let repo_layer = paths
        .repo
        .as_ref()
        .map(|p| load_file_layer(p, Repo, policy, &mut layer_errors))
        .transpose()?
        .flatten();
    let repo_user_layer = paths
        .repo_user
        .as_ref()
        .map(|p| load_file_layer(p, RepoUser, policy, &mut layer_errors))
        .transpose()?
        .flatten();
    let env_layer = env::env_overlay()?;
    let cli_config_layer = paths
        .cli_config
        .as_ref()
        .map(|p| load_file_layer(p, CliConfig, policy, &mut layer_errors))
        .transpose()?
        .flatten();

    // Assemble every layer as (json, scope, fragment). File/env/CLI layers carry
    // no fragment; injected layers may. We then order them by scope (precedence)
    // so masking can be applied foundation-upward regardless of insertion order.
    //
    // Each layer also carries its trust tier. Every layer but the workspace file
    // takes its scope's; the workspace file takes the one its revision earned.
    //
    // And each carries where it came from — the file it was read from, when it
    // was — so a diagnostic about one of its keys can name the file
    // ([`ResolvedLayer::origin`]).
    type LayerEntry<'a> = (
        &'a J,
        Scope,
        Option<&'a str>,
        ConfigScopeTier,
        Option<std::path::PathBuf>,
    );
    let mut layers: Vec<LayerEntry<'_>> = Vec::new();
    fn push<'a>(
        json: &'a J,
        scope: Scope,
        fragment: Option<&'a str>,
        origin: Option<&std::path::Path>,
    ) -> LayerEntry<'a> {
        (
            json,
            scope,
            fragment,
            scope.trust_tier(),
            origin.map(std::path::Path::to_path_buf),
        )
    }
    if let Some(l) = system_layer.as_ref() {
        layers.push(push(&l.json, System, None, Some(&paths.system)));
    }
    if let Some(l) = managed_layer.as_ref() {
        layers.push(push(&l.json, Managed, None, managed_path.as_deref()));
    }
    if let Some(l) = workspace_layer.as_ref() {
        let origin = workspace_file.map(|w| std::path::PathBuf::from(&w.origin));
        layers.push((&l.json, WorkspaceFile, None, workspace_tier, origin));
    }
    if let Some(l) = user_layer.as_ref() {
        layers.push(push(&l.json, User, None, Some(&paths.user)));
    }
    if let Some(l) = repo_layer.as_ref() {
        layers.push(push(&l.json, Repo, None, paths.repo.as_deref()));
    }
    if let Some(l) = repo_user_layer.as_ref() {
        layers.push(push(&l.json, RepoUser, None, paths.repo_user.as_deref()));
    }
    layers.push(push(&env_layer, Env, None, None));
    if let Some(l) = cli_config_layer.as_ref() {
        layers.push(push(&l.json, CliConfig, None, paths.cli_config.as_deref()));
    }
    if let Some(l) = cli_layer {
        layers.push(push(l, Flags, None, None));
    }
    for inj in injected {
        layers.push(push(&inj.json, inj.scope, inj.fragment.as_deref(), None));
    }

    // Stable sort by scope: `Ord` == precedence, so this yields foundation-first
    // order while preserving insertion order among same-scope layers.
    layers.sort_by_key(|(_, scope, _, _, _)| *scope);

    // A protected key and the tables above it hold the kind of value they are
    // read as: what does not follow that is taken out here, before conflicts,
    // pins and the merge see it.
    let mut usable = Vec::with_capacity(layers.len());
    for (layer, scope, fragment, tier, origin) in layers {
        let layer = protected_tables::usable_layer(
            layer,
            scope,
            tier,
            origin.as_deref(),
            fragment,
            policy,
            &mut layer_errors,
        )?;
        if let Some(layer) = layer {
            usable.push((layer, scope, fragment, tier, origin));
        }
    }
    let layers = usable;

    // Conflict detection (Configuration.md §"Conflict warnings"): capture the
    // leaf values of the in-tree repo scope and, per database-repo fragment, the
    // leaves it sets. After the merge, any key both set to a *different* value is
    // recorded as a shadowing conflict. Captured from the raw (pre-mask) layers
    // so a pinned key is still reported (with its pin outcome).
    // A key whose scope these layers may not set is refused from both, so
    // neither value merges and there is no conflict to report.
    // A repository layer that is not merged has none, either.
    let repo_leaves: std::collections::BTreeMap<String, J> = repo_layer
        .as_ref()
        .filter(|_| !layer_errors.iter().any(|error| error.scope == Repo))
        .map(|l| {
            let mut out = std::collections::BTreeMap::new();
            collect_leaves(&split_admitted(&l.json, Repo).0, "", &mut out);
            out
        })
        .unwrap_or_default();
    // (db-repo leaf value, owning fragment) keyed by dotted path.
    let mut db_repo_leaves: std::collections::BTreeMap<String, (J, Option<String>)> =
        Default::default();
    for inj in injected {
        if inj.scope == DbRepo {
            let mut leaves = std::collections::BTreeMap::new();
            collect_leaves(&split_admitted(&inj.json, DbRepo).0, "", &mut leaves);
            for (k, v) in leaves {
                db_repo_leaves.entry(k).or_insert((v, inj.fragment.clone()));
            }
        }
    }

    // Foundation-upward masking: `pinned` maps a dotted key to the *first*
    // (lowest-precedence) scope that pinned it. A key present in `pinned` is
    // masked out of every layer processed after the pin was recorded.
    let mut pinned: std::collections::BTreeMap<String, Scope> = Default::default();

    let mut resolved_layers: Vec<ResolvedLayer> = Vec::with_capacity(layers.len());
    for (layer, scope, fragment, tier, origin) in layers {
        // Two layers at one scope (an injected layer beside a loaded one) record
        // the weaker tier: the scope's history no longer says which of them a value
        // came from, and guessing the stronger one would trust the other.
        prov.layer_tiers
            .entry(scope)
            .and_modify(|recorded| *recorded = (*recorded).min(tier))
            .or_insert(tier);

        // 0. Scope admission (`specs/Configuration.md` § "Enforcement at
        //    load", step 1): a key this layer may not set is
        //    removed from its document and recorded, before pins and the
        //    floor see it.
        let admitted = admit_layer(&layer, scope, tier, origin.as_deref(), &mut prov);
        let layer = &admitted;

        // 1. Mask keys already pinned by more-foundational layers. Before
        //    removing each pinned key, capture every *differing* value this
        //    higher layer set at or beneath it: that override is being dropped
        //    by the foundational pin, and `--explain`/`--explain-security`
        //    surface it (requested vs effective). A value that merely agrees
        //    with the pinned value is not recorded (it is not a would-be
        //    override). A pin on a table does not mask the daemon-wide keys in
        //    it that its own layer may not set (step 2 of the same section).
        let mut masked_layer = layer.clone();
        let mut dropped = std::collections::BTreeMap::new();
        for (key, pin_scope) in &pinned {
            drop_value_above_pin(&mut masked_layer, key, &mut dropped);
            mask_pin(
                layer,
                key,
                *pin_scope,
                &json,
                &mut masked_layer,
                &mut dropped,
            );
        }
        for (key, value) in dropped {
            prov.dropped.entry(key).or_default().push((scope, value));
        }

        // 2. Merge and record provenance for what survived.
        merge::merge_two_json(&mut json, masked_layer.clone());
        record_layer_provenance(&masked_layer, scope, fragment, &mut prov, "");
        resolved_layers.push(ResolvedLayer {
            scope,
            tier,
            fragment: fragment.map(str::to_string),
            origin,
            json: masked_layer.clone(),
        });

        // 3. Register this layer's own pins — for an untrusted layer, only
        //    those it may declare (see `layer_pins`). The lowest pinner wins,
        //    so only insert keys not already pinned by a foundation layer.
        for key in layer_pins(layer, scope, tier, &mut prov.refused_pins) {
            prov.enforced.insert(key.clone());
            pinned.entry(key.clone()).or_insert(scope);
            prov.pinned_by.entry(key).or_insert(scope);
        }
    }

    // Emit a conflict record for every key the database-repo layer and the
    // in-tree repo scope both set to differing values. The database value wins
    // (it merged last of the two), so we report the shadowed in-tree value.
    let mut conflicts: Vec<ConflictRecord> = Vec::new();
    for (key, (db_value, fragment)) in &db_repo_leaves {
        // Skip the synthetic `enforced` pin array — it is not a config value.
        if key == "enforced" {
            continue;
        }
        if let Some(in_tree_value) = repo_leaves.get(key) {
            if in_tree_value != db_value {
                conflicts.push(ConflictRecord {
                    key: key.clone(),
                    db_value: db_value.clone(),
                    in_tree_value: in_tree_value.clone(),
                    winning_scope: DbRepo,
                    shadowed_scope: Repo,
                    fragment: fragment.clone(),
                    pinned_by: prov.pinned_by.get(key).copied(),
                });
            }
        }
    }

    // Decided policy for a layer that will not parse: **resolve the layers that
    // did, and say so out loud.** The alternative — refusing the command — was
    // weighed and rejected for the discovered scopes, because `/etc`'s layer is
    // not writable by the user whose CLI it would brick, a repository's
    // `.agents/config.toml` is untrusted input (so one committed typo would be a
    // denial of service against every developer who checks it out), and the
    // command needed to repair the file is `ah config`, which loads
    // configuration itself. What is not negotiable is the silence: a user who is
    // not told has a configuration they believe in and do not have.
    //
    // The explicitly selected `--config` layer is the one case where refusing is
    // right, and `load_file_layer` refuses it at either policy — there the caller
    // named this file for this invocation, nothing else is lost by refusing, and
    // dropping the flag restores the CLI immediately.
    warn_about_unloaded_layers(&layer_errors);
    warn_about_scope_refusals(&prov.scope_refusals);

    // The `[telemetry.otel]` export settings are honoured only from trusted
    // layers, whoever reads the merged document (`otel_floor`).
    let otel_floor = otel_floor::apply(&mut json, &resolved_layers, &mut prov);
    otel_floor::warn_about_floored_values(&otel_floor);

    Ok(Resolved {
        json,
        provenance: prov,
        conflicts,
        layer_errors,
        layers: resolved_layers,
        otel_floor,
    })
}

/// `layer` (occupying `scope`, loaded at `tier`) with every value removed
/// whose key's scope does not admit the layer, each recorded in
/// [`provenance::Provenance::scope_refusals`]
/// (`ah_config_types::key_scopes`; `specs/Configuration.md` § "Enforcement
/// at load", step 1). A table left empty by a removal is removed too.
fn admit_layer(
    layer: &J,
    scope: Scope,
    tier: ConfigScopeTier,
    origin: Option<&std::path::Path>,
    prov: &mut provenance::Provenance,
) -> J {
    let (admitted, refused) = split_admitted(layer, scope);
    for (key, value, entry) in refused {
        prov.scope_refusals.push(provenance::ScopeRefusal {
            key,
            scope,
            tier,
            key_scope: entry.scope,
            value,
            origin: origin.map(std::path::Path::to_path_buf),
            not_from_workspace_or_repository: entry.not_from_workspace_or_repository,
        });
    }
    admitted
}

/// `layer` without the values a layer at `scope` may not set, and those values
/// by dotted key.
///
/// The keys are judged by the names of the tables they are in, not by the
/// dotted key: `[execution-profiles."a.b".sudo]` is a profile's `sudo`. An
/// empty table is a value of a key that no workspace or repository layer may
/// set, because an execution profile's field replaces another layer's.
fn split_admitted(
    layer: &J,
    scope: Scope,
) -> (
    J,
    Vec<(
        String,
        J,
        &'static ah_config_types::key_scopes::KeyScopeEntry,
    )>,
) {
    use ah_config_types::key_scopes::{LayerClass, entry_at};
    let class = scope.layer_class();
    let mut admitted = layer.clone();
    let mut refused = Vec::new();
    if class == LayerClass::Host {
        return (admitted, refused);
    }
    for (path, value) in leaf_paths(layer, &[]) {
        let entry = entry_at(&path);
        if entry.admits(class) || (value.is_object() && !entry.not_from_workspace_or_repository) {
            continue;
        }
        remove_path_and_prune(&mut admitted, &path);
        refused.push((path.join("."), value.clone(), entry));
    }
    refused.sort_by(|a, b| a.0.cmp(&b.0));
    (admitted, refused)
}

/// Every value in `v` that is not a table, and every empty table, with the
/// names that lead to it, after `prefix`.
fn leaf_paths<'a>(v: &'a J, prefix: &[&'a str]) -> Vec<(Vec<&'a str>, &'a J)> {
    match v {
        J::Object(table) if !table.is_empty() => table
            .iter()
            .flat_map(|(name, value)| leaf_paths(value, &[prefix, &[name.as_str()]].concat()))
            .collect(),
        _ => vec![(prefix.to_vec(), v)],
    }
}

/// Remove the value at `path`, then every table on its path the removal
/// left empty.
fn remove_path_and_prune(v: &mut J, path: &[&str]) {
    fn rec(v: &mut J, parts: &[&str]) {
        let J::Object(map) = v else {
            return;
        };
        match parts {
            [] => {}
            [last] => {
                map.remove(*last);
            }
            [first, rest @ ..] => {
                if let Some(next) = map.get_mut(*first) {
                    rec(next, rest);
                    if next.as_object().is_some_and(serde_json::Map::is_empty) {
                        map.remove(*first);
                    }
                }
            }
        }
    }
    rec(v, path);
}

/// Mask the pin on `pin`, bound by the layer at `pin_scope`, out of
/// `masked_layer` (a copy of `layer`), recording in `dropped` every value
/// `layer` set beneath it that differs from the merged `json`.
///
/// A key the pinning layer may not set is not masked: a
/// database layer's pin on `[credentials]` binds the task keys in it and
/// leaves the user's `[credentials.account-limits]` alone
/// (`specs/Configuration.md` § "Enforcement at load", step 2). A pin on such
/// a key itself is never registered ([`layer_pins`]).
fn mask_pin(
    layer: &J,
    pin: &str,
    pin_scope: Scope,
    json: &J,
    masked_layer: &mut J,
    dropped: &mut std::collections::BTreeMap<String, J>,
) {
    let class = pin_scope.layer_class();
    if ah_config_types::key_scopes::refused_entries_within(pin, class).next().is_none() {
        dropped_leaves(layer, pin, json, dropped);
        enforcement::remove_dotted(masked_layer, pin);
        return;
    }
    let Some(masked) = value_at(layer, pin) else {
        return;
    };
    let names: Vec<&str> = pin.split('.').collect();
    for (path, value) in leaf_paths(masked, &names) {
        if !ah_config_types::key_scopes::entry_at(&path).admits(class) {
            continue;
        }
        let merged = path.iter().try_fold(json, |table, name| table.get(name));
        if !value.is_object() && merged != Some(value) {
            dropped.insert(path.join("."), value.clone());
        }
        remove_path_and_prune(masked_layer, &path);
    }
}

/// The tables above the pinned path `pin` stay tables: take a value of another
/// kind there out of `masked_layer` and record it in `dropped` under its own
/// path. A `null` changes nothing in the merge and stays.
fn drop_value_above_pin(
    masked_layer: &mut J,
    pin: &str,
    dropped: &mut std::collections::BTreeMap<String, J>,
) {
    for (end, _) in pin.match_indices('.') {
        let parent = &pin[..end];
        match value_at(masked_layer, parent) {
            Some(J::Object(_)) => {}
            None | Some(J::Null) => return,
            Some(value) => {
                dropped.insert(parent.to_string(), value.clone());
                enforcement::remove_dotted(masked_layer, parent);
                return;
            }
        }
    }
}

/// Report each scope refusal once per process per (layer, key), naming the
/// key and the layer and never the value (`specs/Configuration.md` §
/// "Enforcement at load": a refused value does not stop the load).
///
/// Standard error for the reason [`warn_about_unloaded_layers`] gives:
/// configuration is resolved before logging exists.
pub fn warn_about_scope_refusals(refusals: &[provenance::ScopeRefusal]) {
    use std::io::Write as _;
    static REPORTED: std::sync::Mutex<Option<std::collections::BTreeSet<(String, String)>>> =
        std::sync::Mutex::new(None);
    for refusal in refusals {
        let fresh = {
            let mut guard = match REPORTED.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard
                .get_or_insert_with(Default::default)
                .insert((refusal.scope.policy_tag().to_string(), refusal.key.clone()))
        };
        if !fresh {
            continue;
        }
        // A closed stderr must not fail configuration loading.
        let _ = writeln!(std::io::stderr().lock(), "{}", refusal.warning());
    }
}

/// Fetch the **leaf** value at a dotted path, if it is set and is not an object
/// (arrays and scalars count as leaves; a nested object does not). Used to
/// detect a would-be override a foundational pin dropped.
fn leaf_at(v: &J, dotted: &str) -> Option<J> {
    let mut cur = v;
    for part in dotted.split('.') {
        cur = cur.get(part)?;
    }
    if cur.is_object() {
        None
    } else {
        Some(cur.clone())
    }
}

/// Collect all scalar/array **leaf** values of a JSON document into a flat map
/// keyed by dotted path. Objects recurse; arrays and scalars are leaves (arrays
/// merge wholesale, so they are compared as a unit). Used by conflict detection
/// to compare what two layers each set for the same key.
fn collect_leaves(v: &J, prefix: &str, out: &mut std::collections::BTreeMap<String, J>) {
    match v {
        J::Object(obj) => {
            for (k, val) in obj {
                let pfx = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                collect_leaves(val, &pfx, out);
            }
        }
        _ => {
            out.insert(prefix.to_string(), v.clone());
        }
    }
}

/// Record provenance for all values in a layer
fn record_layer_provenance(
    layer: &J,
    scope: Scope,
    fragment: Option<&str>,
    prov: &mut provenance::Provenance,
    prefix: &str,
) {
    use serde_json::Value::*;
    match layer {
        Object(obj) => {
            for (k, v) in obj {
                let pfx = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{}.{}", prefix, k)
                };
                record_layer_provenance(v, scope, fragment, prov, &pfx);
            }
        }
        // The merge keeps the value below a `null` ([`merge::merge_two_json`]),
        // and that value keeps its origin.
        Null => {}
        _ => {
            // Record scalar/array values (arrays merge wholesale).
            prov.winner.insert(prefix.to_string(), scope);
            prov.changes.entry(prefix.to_string()).or_default().push((scope, layer.clone()));
            // Track (or clear) the owning database fragment for this key so a
            // later file layer that overrides a DB value drops the fragment.
            match fragment {
                Some(name) => {
                    prov.fragment.insert(prefix.to_string(), name.to_string());
                }
                None => {
                    prov.fragment.remove(prefix);
                }
            }
        }
    }
}

/// Extract enforcement rules from system layer
fn enforcement_from_layer(system_json: &J) -> enforcement::Enforcement {
    let mut set = std::collections::BTreeSet::new();
    if let Some(arr) = system_json.get("enforced").and_then(|v| v.as_array()) {
        for v in arr {
            if let Some(s) = v.as_str() {
                set.insert(s.to_string());
            }
        }
    }
    enforcement::Enforcement { keys: set }
}

/// Collect into `out` every value `layer` sets at or beneath the pinned path
/// `pin` that differs from the merged value `merged` already holds there: the
/// overrides the pin is about to mask out of this layer. A pin on a table drops
/// every leaf under it, and each is keyed by its own dotted path, so a leaf two
/// pins cover (a table and a key in it) is collected once.
fn dropped_leaves(
    layer: &J,
    pin: &str,
    merged: &J,
    out: &mut std::collections::BTreeMap<String, J>,
) {
    let Some(masked) = value_at(layer, pin) else {
        return;
    };
    let mut leaves = std::collections::BTreeMap::new();
    collect_leaves(masked, pin, &mut leaves);
    for (key, value) in leaves {
        if leaf_at(merged, &key).as_ref() != Some(&value) {
            out.insert(key, value);
        }
    }
}

/// The value at a dotted path (a leaf or a table), if set.
fn value_at<'a>(v: &'a J, dotted: &str) -> Option<&'a J> {
    dotted.split('.').try_fold(v, |cur, part| cur.get(part))
}

/// The pins `layer`, occupying `scope` at trust `tier`, binds the layers above
/// it with. `tier` is the tier the loader recorded for this layer, not the
/// scope's base tier: a workspace file is untrusted unless its revision earned
/// the configured tier (`Provenance::layer_tiers`).
///
/// A configured or invoking-user layer's declared `enforced` paths are applied
/// as written, including a path the layer leaves unset (a pin at the default —
/// `specs/Configuration.md` recommends exactly that for `agent-session-user`
/// at the system or user scope).
///
/// An **untrusted** layer (`repo`, `repo-user`, a workspace file at an
/// unenrolled revision) may pin only what it sets (`specs/Configuration.md`
/// §"Non-overridable pins (generalized)": a layer pins "any key it sets"). Each
/// declared path is narrowed to the leaves the layer itself sets at or beneath
/// it, so a repository can neither pin a key it leaves unset nor, by pinning a
/// table, mask the table's other keys out of the database repository layer, the
/// environment, `--config` and flags — vetoing their values without stating
/// any of its own. A narrowed leaf that is, or
/// lies within, a security-critical key, or any setting of `[sandbox]` or of a
/// sandbox profile, is not pinned either: the monotonic floor and the sandbox
/// resolver decide those from every scope's request, and a pin would hide a
/// stricter request from a higher layer before they saw it.
///
/// **Any** layer, whatever its tier, may not pin a key whose declaration does
/// not admit it (`ah_config_types::key_scopes`): a workspace or database
/// layer's pin on `repository-fetcher.exclude` is refused
/// ([`provenance::PinRefusal::OutOfScope`]), so it cannot mask the user's own
/// value (`specs/Configuration.md` § "Enforcement at load", step 2).
/// Everything not applied is recorded in `refused`.
fn layer_pins(
    layer: &J,
    scope: Scope,
    tier: ConfigScopeTier,
    refused: &mut Vec<provenance::RefusedPin>,
) -> std::collections::BTreeSet<String> {
    use provenance::{PinRefusal, RefusedPin, path_covers};

    let mut refuse = |key: &str, reason| {
        let refusal = RefusedPin {
            key: key.to_owned(),
            scope,
            reason,
        };
        if !refused.contains(&refusal) {
            refused.push(refusal);
        }
    };
    // Any layer, at any tier: a pin on a key the layer may not
    // set is refused whole, and a pin on a table containing such keys binds
    // the rest of the table (`mask_pin` leaves them alone) and is recorded as
    // refused for them.
    let class = scope.layer_class();
    let mut declared = enforcement_from_layer(layer).keys;
    declared.retain(|pin| {
        if !ah_config_types::key_scopes::admits(pin, class) {
            refuse(pin, PinRefusal::OutOfScope);
            return false;
        }
        for entry in ah_config_types::key_scopes::refused_entries_within(pin, class) {
            refuse(entry.prefix, PinRefusal::OutOfScope);
        }
        true
    });
    match tier {
        ConfigScopeTier::Configured | ConfigScopeTier::InvokingUser => return declared,
        ConfigScopeTier::Untrusted => {}
    }
    let mut set = std::collections::BTreeMap::new();
    collect_leaves(layer, "", &mut set);
    // The top-level `enforced` array is the pin list itself, not a value.
    set.remove("enforced");

    let mut pins = std::collections::BTreeSet::new();
    for pin in declared {
        let mut covers_any = false;
        for leaf in set.keys().filter(|leaf| path_covers(&pin, leaf)) {
            covers_any = true;
            if touches_security_critical_key(leaf) {
                refuse(leaf, PinRefusal::SecurityCritical);
            } else if is_sandbox_setting(leaf) {
                refuse(leaf, PinRefusal::SandboxSetting);
            } else {
                pins.insert(leaf.clone());
            }
        }
        if !covers_any {
            refuse(&pin, PinRefusal::SetsNothing);
        }
    }
    pins
}

/// Whether the dotted `key` is a security-critical key, a table containing
/// one, or a path inside one.
pub fn touches_security_critical_key(key: &str) -> bool {
    use ah_config_types::policy_floor::SecurityCriticalKey;
    SecurityCriticalKey::ALL.iter().any(|critical| {
        provenance::path_covers(key, critical.dotted())
            || provenance::path_covers(critical.dotted(), key)
    })
    // A templated `agent-config` key (`agent-config.mcp-servers.*.command`)
    // never matches a concrete leaf literally, so the leaf is classified.
    || ah_config_types::policy_floor::agent_config_key(key).is_some()
}

/// Whether the dotted `key` is a setting of `[sandbox]`, or lies in the sandbox
/// profile table in either of its forms: the profile resolver compares those across
/// layers (`specs/Sandboxing/Sandbox-Profile-Catalog.md` § Resolution).
fn is_sandbox_setting(key: &str) -> bool {
    use ah_config_types::sandbox_profiles::{
        LEGACY_PROFILES_KEY, PROFILES_KEY, SANDBOX_SECTION_KEY, sandbox_section_keys,
    };
    let mut parts = key.split('.');
    match parts.next() {
        Some(PROFILES_KEY | LEGACY_PROFILES_KEY) => true,
        Some(SANDBOX_SECTION_KEY) => {
            parts.next().is_none_or(|setting| sandbox_section_keys().contains(setting))
        }
        _ => false,
    }
}

#[cfg(test)]
mod test_env;

#[cfg(test)]
mod m18_layer_error_tests {
    //! TPWI **M18**, discharging M17 residual 3 and the third defect found in the same
    //! two lines.
    //!
    //! These live in `config-core` and not only in the CLI because the defect is *here*:
    //! an invalid or unreadable layer resolving as though the file were absent is a
    //! property of [`super::load_file_layer`], and every test that reached it through
    //! `ah agent start` would also pass against a version that reported the error and
    //! then dropped it on the floor one frame up.

    use super::*;

    /// A `Paths` whose four optional layers all live in one temporary directory.
    fn paths_in(root: &std::path::Path) -> paths::Paths {
        paths::Paths {
            system: root.join("system.toml"),
            user: root.join("user.toml"),
            repo: Some(root.join("repo").join(".agents").join("config.toml")),
            repo_user: Some(root.join("repo").join(".agents").join("config.user.toml")),
            cli_config: None,
        }
    }

    /// An **absent** layer is not an error. The positive control for every assertion
    /// below: without it, "an error was recorded" is satisfied by a loader that records
    /// one for every path it is handed.
    #[test]
    #[serial_test::parallel(env)]
    fn an_absent_layer_records_no_error() {
        let root = tempfile::tempdir().expect("tempdir");
        let resolved =
            load_all_with_injected(&paths_in(root.path()), None, &[]).expect("absent layers load");
        assert!(
            resolved.layer_errors.is_empty(),
            "absent layers must record nothing: {:?}",
            resolved.layer_errors
        );
    }

    /// A **valid** layer is not an error either, and it contributes.
    #[test]
    #[serial_test::parallel(env)]
    fn a_valid_layer_records_no_error_and_contributes() {
        let root = tempfile::tempdir().expect("tempdir");
        let paths = paths_in(root.path());
        let repo = paths.repo.clone().expect("repo path");
        std::fs::create_dir_all(repo.parent().expect("parent")).expect("mkdir");
        std::fs::write(&repo, "ui = \"tui\"\n").expect("write");
        let resolved = load_all_with_injected(&paths, None, &[]).expect("valid layer loads");
        assert!(
            resolved.layer_errors.is_empty(),
            "{:?}",
            resolved.layer_errors
        );
        assert_eq!(
            resolved.json.get("ui").and_then(|v| v.as_str()),
            Some("tui")
        );
    }

    /// **M17 residual 3.** An invalid layer used to contribute nothing and say nothing,
    /// so a security-critical key sitting next to one unrelated typo was dropped
    /// wholesale.
    ///
    /// Asserted on the **whole-file** outcome, as the ledger requires: the key that
    /// *would* have been valid is absent from the merged document AND the drop is
    /// reported. A fixture asserting only the first cannot tell "dropped it silently"
    /// from "dropped it and said so", which is the entire residual.
    #[test]
    #[serial_test::parallel(env)]
    fn an_invalid_layer_is_recorded_rather_than_dropped_silently() {
        let root = tempfile::tempdir().expect("tempdir");
        let paths = paths_in(root.path());
        let repo = paths.repo.clone().expect("repo path");
        std::fs::create_dir_all(repo.parent().expect("parent")).expect("mkdir");
        // One valid key plus one unrelated schema error. `ui` is a closed two-variant
        // enum, so `"emacs"` fails validation; `[sandbox] debug` is valid and is the key
        // whose disappearance is the residual's payload.
        std::fs::write(&repo, "ui = \"emacs\"\n\n[sandbox]\ndebug = true\n").expect("write");
        let resolved = load_all_with_injected(&paths, None, &[]).expect("lenient load succeeds");
        assert_eq!(
            resolved.layer_errors.len(),
            1,
            "exactly one layer failed: {:?}",
            resolved.layer_errors
        );
        let error = &resolved.layer_errors[0];
        assert_eq!(error.kind, LayerLoadErrorKind::Invalid);
        assert_eq!(error.id(), "configuration_layer_invalid");
        assert_eq!(error.scope, Scope::Repo);
        assert_eq!(error.path, repo);
        // The whole layer really did not contribute — which is why the *report* is the
        // fix rather than a partial merge.
        assert!(
            resolved.json.get("sandbox").is_none(),
            "the valid half of an invalid layer must not be merged, or the engine has \
             two different notions of what a layer is"
        );
        // And the diagnostic never quotes the file's contents.
        let rendered = error.to_string();
        assert!(!rendered.contains("emacs"), "{rendered}");
        assert!(rendered.contains("config.toml"), "{rendered}");
    }

    /// **The third defect**, found while grounding M18 and not in the ledger: the lenient
    /// branch used `Path::exists()`, which returns `false` on any IO error including
    /// `EACCES`, while the strict branch two lines below used `try_exists().map_err(..)`.
    ///
    /// So an existing-but-**unreadable** security-critical layer was indistinguishable
    /// from an absent one. The distinction is now made, and it is a *different* kind from
    /// the invalid case because it is a different operator action.
    ///
    /// The fixture makes the *directory* non-searchable: a mode-000 file still stats
    /// fine, so `try_exists` would answer `Ok(true)` and the failure would land in the
    /// `Invalid` arm instead of testing this door at all.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn an_unreadable_layer_is_a_different_kind_from_an_invalid_one() {
        use std::os::unix::fs::PermissionsExt;

        // root ignores directory permissions, so the fixture cannot be built. Reported
        // rather than passed: a test that cannot construct its input has tested nothing.
        if std::fs::metadata("/proc/self").is_ok()
            && std::fs::read_to_string("/proc/self/status")
                .map(|s| s.lines().any(|l| l.starts_with("Uid:\t0\t")))
                .unwrap_or(false)
        {
            // A skip notice belongs on the console; this is the documented test exception.
            #[allow(clippy::disallowed_methods)]
            {
                eprintln!("SKIP: running as root, which bypasses the directory mode");
            }
            return;
        }

        let root = tempfile::tempdir().expect("tempdir");
        let paths = paths_in(root.path());
        let repo = paths.repo.clone().expect("repo path");
        let agents = repo.parent().expect("parent").to_path_buf();
        std::fs::create_dir_all(&agents).expect("mkdir");
        std::fs::write(&repo, "ui = \"tui\"\n").expect("write");

        // Arm the restore BEFORE the discard: a mode-000 directory makes the `TempDir`
        // drop fail, and a guard has to exist before the thing it guards.
        struct ModeGuard(std::path::PathBuf);
        impl Drop for ModeGuard {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
            }
        }
        let _guard = ModeGuard(agents.clone());
        std::fs::set_permissions(&agents, std::fs::Permissions::from_mode(0o000))
            .expect("chmod 000");

        // The precondition that makes this fixture distinguish the two readers.
        if repo.try_exists().is_ok() {
            #[allow(clippy::disallowed_methods)]
            {
                eprintln!("SKIP: the directory mode did not make the layer unstattable");
            }
            return;
        }
        assert!(
            !repo.exists(),
            "`Path::exists()` must answer false here — that is the defect"
        );

        let resolved = load_all_with_injected(&paths, None, &[]).expect("lenient load succeeds");
        let kinds: Vec<LayerLoadErrorKind> = resolved.layer_errors.iter().map(|e| e.kind).collect();
        assert!(
            kinds.contains(&LayerLoadErrorKind::Unreadable),
            "an unstattable layer must record Unreadable, not vanish: {:?}",
            resolved.layer_errors
        );
        assert!(
            !kinds.contains(&LayerLoadErrorKind::Invalid),
            "an unstattable layer is not an invalid one: {:?}",
            resolved.layer_errors
        );

        // The positive control, one variable changed: restore the mode and the same layer
        // loads with no error at all.
        std::fs::set_permissions(&agents, std::fs::Permissions::from_mode(0o755)).expect("restore");
        let resolved = load_all_with_injected(&paths, None, &[]).expect("load");
        assert!(
            resolved.layer_errors.is_empty(),
            "{:?}",
            resolved.layer_errors
        );
        assert_eq!(
            resolved.json.get("ui").and_then(|v| v.as_str()),
            Some("tui")
        );
    }

    /// The kinds are distinct, have unique snake_case ids, and the set is closed.
    #[test]
    #[serial_test::parallel(env)]
    fn the_layer_error_kinds_are_closed_and_unique() {
        assert_eq!(LayerLoadErrorKind::ALL.len(), 3);
        let mut ids: Vec<&str> = LayerLoadErrorKind::ALL.iter().map(|k| k.id()).collect();
        let before = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), before);
        for id in ids {
            assert!(
                id.chars().all(|c| c.is_ascii_lowercase() || c == '_'),
                "{id}"
            );
        }
    }

    /// Strict loading is unchanged: it still **fails** rather than recording.
    ///
    /// Stated because the fix touched the shared function, and a change that quietly
    /// converted `RejectInvalid` into "record and continue" would turn resource
    /// preparation's fail-closed behaviour into fail-open.
    #[test]
    #[serial_test::parallel(env)]
    fn strict_loading_still_fails_on_an_invalid_layer() {
        let root = tempfile::tempdir().expect("tempdir");
        let paths = paths_in(root.path());
        let repo = paths.repo.clone().expect("repo path");
        std::fs::create_dir_all(repo.parent().expect("parent")).expect("mkdir");
        std::fs::write(&repo, "ui = \"emacs\"\n").expect("write");
        assert!(
            load_all_with_policy(&paths, None, &[], FileLayerPolicy::RejectInvalid).is_err(),
            "RejectInvalid must still refuse, not record"
        );
    }

    /// With no home directory there is no user file, and that is not an error
    /// at either policy. Its path answers "not a directory" rather than "not
    /// found", so without the check a strict load fails and a lenient one
    /// records the user layer as unreadable.
    #[test]
    #[serial_test::serial(env)]
    fn without_a_home_the_user_layer_is_absent_at_either_policy() {
        let _env = crate::test_env::EnvSnapshot::take();
        for name in [
            "HOME",
            "USERPROFILE",
            "XDG_CONFIG_HOME",
            "APPDATA",
            "AH_HOME",
            "AH_USER_CONFIG_LOCATION",
        ] {
            std::env::remove_var(name);
        }
        let root = tempfile::tempdir().expect("tempdir");
        let mut paths = paths_in(root.path());
        paths.user = paths::resolve_user_config_path(&paths.system);
        assert!(
            paths::is_no_home_user_config(&paths.user),
            "{}",
            paths.user.display()
        );
        let strict = load_all_with_policy(&paths, None, &[], FileLayerPolicy::RejectInvalid);
        assert!(
            strict.is_ok(),
            "without a home a strict load succeeds: {:?}",
            strict.err()
        );
        let lenient = load_all_with_injected(&paths, None, &[]).expect("a lenient load");
        assert!(
            lenient.layer_errors.is_empty(),
            "without a home a lenient load records no layer error: {:?}",
            lenient.layer_errors
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Verifies that [`FileLayerPolicy::RejectInvalid`] refuses every malformed or
    /// unreadable file-backed layer, that its diagnostics name only the scope and
    /// the path (never the file's — potentially secret — contents), that a missing
    /// *explicitly selected* CLI config is an error while missing optional layers
    /// are not, and that the legacy `IgnoreInvalid` behavior and CLI precedence are
    /// unchanged.
    #[test]
    #[serial_test::parallel(env)]
    fn test_strict_file_policy_rejects_invalid_layers_without_exposing_values() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut paths = paths::Paths {
            system: root.path().join("system.toml"),
            user: root.path().join("user.toml"),
            repo: Some(root.path().join("repo.toml")),
            repo_user: Some(root.path().join("repo-user.toml")),
            cli_config: None,
        };
        let flags = serde_json::json!({"ui": "tui"});
        let strict = |paths: &paths::Paths| {
            load_all_with_policy(paths, Some(&flags), &[], FileLayerPolicy::RejectInvalid)
        };
        assert_eq!(strict(&paths)?.json, load_all(&paths, Some(&flags))?.json);
        for (path, scope) in [
            (paths.system.clone(), Scope::System),
            (paths.user.clone(), Scope::User),
            (paths.repo.clone().unwrap(), Scope::Repo),
            (paths.repo_user.clone().unwrap(), Scope::RepoUser),
            (root.path().join("explicit.toml"), Scope::CliConfig),
        ] {
            if scope == Scope::CliConfig {
                paths.cli_config = Some(path.clone());
            }
            for invalid in [
                "secret-value = [malformed-private-token",
                "ui = 'private-invalid-token'",
            ] {
                std::fs::write(&path, invalid)?;
                let error = strict(&paths).expect_err("strict policy accepted invalid layer");
                let diagnostic = format!("{error:#}");
                assert!(
                    diagnostic.contains(&format!("{scope:?}"))
                        && diagnostic.contains(&path.display().to_string())
                );
                assert!(
                    !diagnostic.contains("private-token")
                        && !diagnostic.contains("private-invalid-token")
                );
                if scope == Scope::CliConfig {
                    // **Deliberate contract change** (`specs/Configuration.md`
                    // §"A layer that does not load"): an *explicitly named*
                    // layer is now refused under the lenient policy too. This
                    // row used to assert that `load_all` resolved `ui = "tui"`
                    // regardless — i.e. that `--config <path>` could silently
                    // resolve to nothing, which is indistinguishable from the
                    // flag never having been passed. The discovered scopes keep
                    // the lenient behaviour below, because refusing those
                    // bricks a CLI over a file the user may not own.
                    let lenient = load_all(&paths, Some(&flags))
                        .expect_err("an invalid --config layer must be refused, not skipped");
                    let lenient = format!("{lenient:#}");
                    assert!(
                        lenient.contains(&path.display().to_string()),
                        "the refusal must name the file: {lenient}"
                    );
                    assert!(
                        !lenient.contains("private-token")
                            && !lenient.contains("private-invalid-token"),
                        "a value from the file reached the refusal: {lenient}"
                    );
                } else {
                    assert_eq!(
                        load_all(&paths, Some(&flags))?.json["ui"],
                        "tui",
                        "legacy ignore policy changed"
                    );
                }
            }
            std::fs::remove_file(&path)?;
            std::fs::create_dir(&path)?;
            assert!(strict(&paths).is_err(), "unreadable file layer was ignored");
            std::fs::remove_dir(&path)?;
            if scope == Scope::CliConfig {
                assert!(strict(&paths).unwrap_err().to_string().contains("missing explicit"));
            } else {
                strict(&paths)?;
            }
            std::fs::write(&path, "ui = 'webui'")?;
            let selected = strict(&paths)?;
            assert_eq!(
                selected.json["ui"], "tui",
                "strict policy changed CLI precedence"
            );
            assert_eq!(selected.json, load_all(&paths, Some(&flags))?.json);
            std::fs::remove_file(&path)?;
        }
        Ok(())
    }

    /// Verifies that TOML configuration files are correctly parsed into JSON,
    /// including nested tables and their key-value pairs.
    #[test]
    #[serial_test::parallel(env)]
    fn test_toml_parsing() {
        let toml = r#"
            ui = "tui"
            [repo]
            task-runner = "just"
        "#;

        let json = loader::parse_toml_to_json(toml).unwrap();
        assert_eq!(json["ui"], "tui");
        assert_eq!(json["repo"]["task-runner"], "just");
    }

    /// Verifies that valid configuration values pass schema validation.
    #[test]
    #[serial_test::parallel(env)]
    fn test_schema_validation() {
        let valid_toml = r#"
            ui = "tui"
            [repo]
            supported-agents = "all"
            [repo.init]
            task-runner = "just"
        "#;

        let json = loader::parse_toml_to_json(valid_toml).unwrap();
        assert!(loader::validate_against_schema(&json).is_ok());
    }

    /// Verifies that invalid configuration values (e.g., unrecognized enum variants) fail schema validation.
    #[test]
    #[serial_test::parallel(env)]
    fn test_invalid_schema_validation() {
        let invalid_toml = r#"
            ui = "invalid-ui-value"
        "#;

        let json = loader::parse_toml_to_json(invalid_toml).unwrap();
        assert!(loader::validate_against_schema(&json).is_err());
    }

    /// `validate_against_schema` names each failing key and never quotes the
    /// value: `jsonschema`'s own message, which it used to return, embedded
    /// the instance (`{"storage":"ghp_…"} is not valid under any of the
    /// schemas…`), and a configuration value may be a secret.
    #[test]
    #[serial_test::parallel(env)]
    fn schema_validation_errors_name_the_key_and_never_quote_the_value() {
        const SECRET: &str = "ghp_SECRETTOKEN123";
        let json = serde_json::json!({
            "ui": SECRET,
            "credentials": { "storage": SECRET },
            "plugin-host": { "memory-max-bytes": 68_719_476_737_u64 },
        });
        let error = format!("{:#}", loader::validate_against_schema(&json).unwrap_err());
        assert!(
            !error.contains(SECRET),
            "the error quotes the value: {error}"
        );
        assert!(
            !error.contains("68719476737"),
            "the error quotes the value: {error}"
        );
        for key in ["ui", "credentials", "plugin-host.memory-max-bytes"] {
            assert!(error.contains(key), "{key} is not named: {error}");
        }
    }

    /// Verifies that nested objects are merged recursively, preserving existing keys
    /// while adding new ones from the overlay layer.
    #[test]
    #[serial_test::parallel(env)]
    fn test_merge_deep_objects() {
        let mut base = serde_json::json!({"a": {"b": 1}});
        let layer = serde_json::json!({"a": {"c": 2}});

        merge::merge_two_json(&mut base, layer);
        assert_eq!(base["a"]["b"], 1);
        assert_eq!(base["a"]["c"], 2);
    }

    /// Verifies that arrays are replaced entirely during merge rather than being combined.
    #[test]
    #[serial_test::parallel(env)]
    fn test_merge_arrays_replace() {
        let mut base = serde_json::json!({"arr": [1, 2]});
        let layer = serde_json::json!({"arr": [3, 4]});

        merge::merge_two_json(&mut base, layer);
        assert_eq!(base["arr"], serde_json::json!([3, 4]));
    }

    /// Verifies that dotted key paths (e.g., "repo.task-runner") are correctly expanded
    /// into nested JSON objects.
    #[test]
    #[serial_test::parallel(env)]
    fn test_insert_dotted() {
        let mut root = serde_json::json!({});
        merge::insert_dotted(&mut root, "repo.task-runner", serde_json::json!("just"));
        assert_eq!(root["repo"]["task-runner"], "just");
    }

    /// Verifies that enforced keys from the system layer are removed from user-provided
    /// configuration layers, preventing users from overriding system-enforced settings.
    #[test]
    #[serial_test::parallel(env)]
    fn test_enforcement_masking() {
        let mut layer = serde_json::json!({"remote-server": "user-value", "ui": "tui"});
        let enforcement = enforcement::Enforcement {
            keys: ["remote-server".to_string()].into(),
        };

        enforcement::mask_layer(&mut layer, &enforcement);
        assert!(!layer.as_object().unwrap().contains_key("remote-server"));
        assert_eq!(layer["ui"], "tui");
    }

    /// Verifies that provenance tracking correctly records which configuration scope
    /// (e.g., User, Repo) provided the winning value for each key.
    #[test]
    #[serial_test::parallel(env)]
    fn test_provenance_tracking() {
        let before = serde_json::json!({"key": "old"});
        let after = serde_json::json!({"key": "new"});

        let mut prov = provenance::Provenance::default();
        provenance::record_diff(&before, &after, Scope::User, &mut prov, "");

        assert_eq!(prov.winner["key"], Scope::User);
        assert_eq!(
            prov.changes["key"][0],
            (Scope::User, serde_json::json!("new"))
        );
    }

    /// Verifies that configuration file paths are correctly discovered for system, user,
    /// repo, and repo-user scopes based on a given repository root.
    #[test]
    #[serial_test::parallel(env)]
    fn test_paths_discovery() {
        let temp_dir = TempDir::new().unwrap();
        let repo_root = temp_dir.path().join("repo");
        std::fs::create_dir(&repo_root).unwrap();

        let paths = paths::discover_paths(Some(&repo_root));

        assert!(paths.system.to_string_lossy().contains("agent-harbor"));
        assert_eq!(paths.user.file_name().unwrap(), "config.toml");
        if let Ok(ah_home) = std::env::var("AH_HOME") {
            assert_eq!(
                paths.user,
                std::path::Path::new(&ah_home).join("config.toml")
            );
        } else {
            assert_eq!(
                paths.user.parent().unwrap().file_name().unwrap(),
                "agent-harbor"
            );
        }
        assert!(paths.repo.unwrap().starts_with(&repo_root));
        assert!(paths.repo_user.unwrap().starts_with(&repo_root));
    }

    /// Verifies that environment variables with the AH_ prefix are correctly parsed
    /// and converted into a configuration overlay with non-empty keys.
    #[test]
    #[serial_test::serial(env)]
    fn test_env_overlay() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Test that env overlay handles AH_ prefix correctly
        let original_socket = std::env::var_os("AH_FS_SNAPSHOTS_DAEMON_SOCKET");
        std::env::remove_var("AH_FS_SNAPSHOTS_DAEMON_SOCKET");
        let overlay = env::env_overlay().unwrap();
        // Should only contain flattened AH_* entries; allow running under env noise
        let map = overlay.as_object().unwrap();
        for (k, _v) in map {
            assert!(
                !k.is_empty(),
                "Environment overlay keys should be non-empty (got '{}')",
                k
            );
        }
        if let Some(value) = original_socket {
            std::env::set_var("AH_FS_SNAPSHOTS_DAEMON_SOCKET", value);
        }
    }

    /// `AH_MONITORING` is the launcher's word to its agent and no value of the
    /// `[monitoring]` table.
    #[test]
    #[serial_test::serial(env)]
    fn the_monitoring_variable_is_no_configuration_key() {
        let _env = crate::test_env::EnvSnapshot::take();
        std::env::set_var("AH_MONITORING", "1");
        std::env::set_var("AH_EDITOR", "the-control");
        let overlay = env::env_overlay().unwrap();
        assert_eq!(overlay["editor"], "the-control");
        assert_eq!(overlay.get("monitoring"), None);
    }

    /// Verifies that CLI flag key-value pairs are correctly converted into a nested
    /// JSON configuration overlay with proper dotted-path expansion.
    #[test]
    #[serial_test::parallel(env)]
    fn test_flags_overlay() {
        let flags = vec![("repo.task-runner", "just"), ("ui", "tui")];
        let overlay = env::flags_overlay(&flags);

        assert_eq!(overlay["repo"]["task-runner"], "just");
        assert_eq!(overlay["ui"], "tui");
    }

    /// Verifies that typed configuration structs can be correctly extracted from
    /// merged JSON configuration using both root-level and path-based extraction.
    #[test]
    #[serial_test::parallel(env)]
    fn test_typed_extraction() {
        let json = serde_json::json!({
            "ui": "tui",
            "tui-font-style": "nerdfont",
            "repo": {
                "supported-agents": "all",
                "init": {
                    "task-runner": "just"
                }
            }
        });

        // UI fields are now flattened at root level
        let ui_root: ah_config_types::ui::UiRoot = extract::get(&json).unwrap();
        assert_eq!(ui_root.ui, Some(ah_config_types::ui::Ui::Tui));
        assert_eq!(ui_root.tui_font_style, Some("nerdfont".to_string()));

        let repo_config: ah_config_types::repo::RepoConfig =
            extract::get_at(&json, "repo").unwrap();
        assert_eq!(
            repo_config.supported_agents,
            Some(ah_config_types::repo::SupportedAgents::All)
        );
        assert_eq!(repo_config.init.task_runner, Some("just".to_string()));
    }

    // -- flatten_general_section tests -----------------------------------------

    /// Keys inside `[general]` are hoisted to the root level so the config
    /// system can see them (it expects flat root-level keys).
    #[test]
    #[serial_test::parallel(env)]
    fn test_flatten_general_section_hoists_keys() {
        let mut json = serde_json::json!({
            "general": {
                "multiplexer": "zellij",
                "agents": ["codex"]
            }
        });

        loader::flatten_general_section(&mut json);

        assert_eq!(json["multiplexer"], "zellij");
        assert_eq!(json["agents"], serde_json::json!(["codex"]));
        // `general` key itself must be removed.
        assert!(
            json.get("general").is_none(),
            "general section should be removed"
        );
    }

    /// Root-level keys take precedence when the same key also exists
    /// under `[general]`.
    #[test]
    #[serial_test::parallel(env)]
    fn test_flatten_general_section_root_takes_precedence() {
        let mut json = serde_json::json!({
            "multiplexer": "tmux",
            "general": {
                "multiplexer": "zellij",
                "editor": "vim"
            }
        });

        loader::flatten_general_section(&mut json);

        // Root-level "tmux" must win over [general] "zellij".
        assert_eq!(json["multiplexer"], "tmux");
        // "editor" only existed in [general] → hoisted.
        assert_eq!(json["editor"], "vim");
        assert!(json.get("general").is_none());
    }

    /// No-op when `[general]` is absent.
    #[test]
    #[serial_test::parallel(env)]
    fn test_flatten_general_section_noop_without_general() {
        let mut json = serde_json::json!({
            "multiplexer": "tmux",
            "ui": "tui"
        });

        let before = json.clone();
        loader::flatten_general_section(&mut json);
        assert_eq!(
            json, before,
            "should not modify JSON when [general] is absent"
        );
    }

    /// If `general` is not a table (e.g. a string), it is left in place so
    /// the schema validator can report the problem.
    #[test]
    #[serial_test::parallel(env)]
    fn test_flatten_general_section_non_table_preserved() {
        let mut json = serde_json::json!({
            "general": "not-a-table"
        });

        loader::flatten_general_section(&mut json);

        // Non-table value should be put back for schema validation to reject.
        assert_eq!(json["general"], "not-a-table");
    }

    // -- legacy `[default-agents]` table ---------------------------------------

    /// FSA2w: the user files the TUI Settings dialog wrote before the fix
    /// (`[default-agents] agents = [...]`, and an empty `[default-agents]`
    /// after clearing the selection) load as a layer again, with the
    /// selection read as the top-level array, instead of the schema rejecting
    /// the key and so dropping every setting in the file.
    #[test]
    #[serial_test::parallel(env)]
    fn test_legacy_default_agents_table_loads_as_the_array() {
        let legacy = r#"
            ui = "tui"

            [default-agents]
            agents = [{ agent = { software = "claude", version = "latest" }, model = "sonnet", count = 2 }]
        "#;
        let layer = loader::parse_layer(legacy, Scope::User)
            .unwrap_or_else(|faults| panic!("the legacy table must load: {faults:?}"));
        assert_eq!(
            layer.json["ui"], "tui",
            "the rest of the file still applies"
        );
        assert_eq!(
            layer.json["default-agents"],
            serde_json::json!([{
                "agent": { "software": "claude", "version": "latest" },
                "model": "sonnet",
                "count": 2
            }]),
            "the table's `agents` array is the selection"
        );

        let cleared = "ui = \"tui\"\n\n[default-agents]\n";
        let layer = loader::parse_layer(cleared, Scope::User)
            .unwrap_or_else(|faults| panic!("an empty legacy table must load: {faults:?}"));
        assert_eq!(layer.json["ui"], "tui");
        assert!(
            layer.json.get("default-agents").is_none(),
            "an empty table is no selection"
        );
    }

    /// A role's retired `extras` key (`[[review_agents]]`, `[roles.<role>]`)
    /// loads as `extensions`, so an existing file keeps its reviewers'
    /// Extensions (`ah config` warns of it); an entry that sets both keys is
    /// a fault of the layer, naming the retired key.
    #[test]
    #[serial_test::parallel(env)]
    fn test_retired_role_extras_key_loads_as_extensions() {
        let legacy = r#"
            [[review_agents]]
            name = "migrations"
            extras = ["schema-lint"]
            without = ["legacy-linter"]

            [roles.reviewer]
            extras = ["spec-review"]
        "#;
        let layer = loader::parse_layer(legacy, Scope::Repo)
            .unwrap_or_else(|faults| panic!("the retired key must load: {faults:?}"));
        assert_eq!(
            layer.json["review_agents"][0],
            serde_json::json!({
                "name": "migrations",
                "extensions": ["schema-lint"],
                "without": ["legacy-linter"]
            })
        );
        assert_eq!(
            layer.json["roles"]["reviewer"],
            serde_json::json!({ "extensions": ["spec-review"] })
        );

        let both = "[[review_agents]]\nname = \"r\"\nextras = [\"a\"]\nextensions = [\"b\"]\n";
        let faults =
            loader::parse_layer(both, Scope::Repo).expect_err("both keys on one entry are a fault");
        assert_eq!(
            faults
                .iter()
                .map(ToString::to_string)
                .filter(|fault| fault.starts_with("review_agents.0.extras: "))
                .count(),
            1,
            "{faults:?}"
        );
    }

    /// The legacy read changes nothing else: the array form is kept as is,
    /// and a `default-agents` table the dialog never wrote (another key, or
    /// `agents` that is not an array) is still left for the schema to reject.
    #[test]
    #[serial_test::parallel(env)]
    fn test_legacy_default_agents_unwrap_touches_nothing_else() {
        let mut array = serde_json::json!({ "default-agents": [{ "software": "codex" }] });
        let before = array.clone();
        loader::unwrap_legacy_default_agents_table(&mut array);
        assert_eq!(array, before, "the array form is the schema's own");

        for other in [
            serde_json::json!({ "default-agents": { "agents": [], "extra": 1 } }),
            serde_json::json!({ "default-agents": { "agents": "codex" } }),
            serde_json::json!({ "default-agents": { "software": "codex" } }),
        ] {
            let mut json = other.clone();
            loader::unwrap_legacy_default_agents_table(&mut json);
            assert_eq!(json, other, "not a shape the dialog wrote");
            assert!(
                loader::validate_against_schema(&json).is_err(),
                "the schema still rejects {other}"
            );
        }
    }

    /// Integration: a TOML config written by the onboarding wizard (with
    /// `[general]`) is loaded and its keys become root-level after flattening.
    #[test]
    #[serial_test::parallel(env)]
    fn test_flatten_general_section_with_real_toml() {
        let toml = r#"
            ui = "tui"

            [general]
            multiplexer = "zellij"
            agents = ["codex", "claude-code"]
        "#;

        let mut json = loader::parse_toml_to_json(toml).unwrap();
        loader::flatten_general_section(&mut json);

        assert_eq!(json["ui"], "tui");
        assert_eq!(json["multiplexer"], "zellij");
        assert_eq!(json["agents"], serde_json::json!(["codex", "claude-code"]));
        assert!(json.get("general").is_none());
    }

    /// Integration: a config with `[general].multiplexer` is correctly loaded
    /// through the full `load_all` pipeline.
    #[test]
    #[serial_test::parallel(env)]
    fn test_load_all_with_general_section() {
        let temp_dir = TempDir::new().unwrap();

        // User config written by `ah onboard` style.
        let user_config_path = temp_dir.path().join("user_config.toml");
        std::fs::write(
            &user_config_path,
            r#"
ui = "tui"

[general]
multiplexer = "zellij"
"#,
        )
        .unwrap();

        let paths = paths::Paths {
            system: temp_dir.path().join("system_config.toml"),
            user: user_config_path,
            repo: None,
            repo_user: None,
            cli_config: None,
        };

        let resolved = load_all(&paths, None).unwrap();

        assert_eq!(resolved.json["ui"], "tui");
        assert_eq!(
            resolved.json["multiplexer"], "zellij",
            "[general].multiplexer should be hoisted to root"
        );
        assert!(
            resolved.json.get("general").is_none(),
            "general section should have been flattened away"
        );
    }

    /// Save/restore an environment variable around a block so a test that must
    /// set a process-global like `XDG_CONFIG_HOME` leaves it as it found it.
    struct EnvVarGuard {
        key: &'static str,
        previous: Option<String>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, value: &std::path::Path) -> Self {
            let previous = std::env::var(key).ok();
            std::env::set_var(key, value);
            Self { key, previous }
        }

        fn remove(key: &'static str) -> Self {
            let previous = std::env::var(key).ok();
            std::env::remove_var(key);
            Self { key, previous }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    /// Self-Hosted-Fleet **M8**: a system file with `user-config-location =
    /// "xdg"` makes the loader READ, and writers WRITE,
    /// `$XDG_CONFIG_HOME/agent-harbor/config.toml`.
    ///
    /// Exercises the whole chain end to end: path resolution reads the key out
    /// of the system file, the compare-and-swap writer lands the user value at
    /// the resolved XDG path, and `load_all` then reads it back from there with
    /// `User` provenance.
    #[test]
    #[serial_test::serial(env)]
    fn test_user_config_location_xdg_from_system_layer() {
        let _env = crate::test_env::EnvSnapshot::take();
        let temp_dir = TempDir::new().unwrap();

        // The two overrides that outrank the system key must be absent, or the
        // system `user-config-location` would never be consulted.
        let _ah_home = EnvVarGuard::remove("AH_HOME");
        let _env_loc = EnvVarGuard::remove("AH_USER_CONFIG_LOCATION");

        // A system file that declares the user layer lives at the XDG location.
        let system_path = temp_dir.path().join("etc").join("config.toml");
        std::fs::create_dir_all(system_path.parent().unwrap()).unwrap();
        std::fs::write(&system_path, "user-config-location = \"xdg\"\n").unwrap();

        // Point XDG_CONFIG_HOME at a fresh directory so the resolved user file
        // is deterministic and isolated from the developer's real config.
        let xdg_home = temp_dir.path().join("xdg");
        let _xdg = EnvVarGuard::set("XDG_CONFIG_HOME", &xdg_home);

        // Resolution reads the key from the system file and lands on
        // $XDG_CONFIG_HOME/agent-harbor/config.toml.
        let (resolved, reason) = paths::resolve_user_config_path_with_reason(&system_path);
        let expected = xdg_home.join("agent-harbor").join("config.toml");
        assert_eq!(
            resolved, expected,
            "user layer must resolve to the XDG path"
        );
        assert_eq!(
            reason,
            paths::UserConfigLocationReason::SystemKey("xdg".to_string())
        );

        // A user-scope writer targets the resolved file through the CAS commit
        // path (M9), creating the agent-harbor directory under XDG as it goes.
        // The guard: the file about to be written is this test's, re-resolved
        // now.
        assert!(
            resolved.starts_with(temp_dir.path())
                && paths::resolve_user_config_path(&system_path) == resolved,
            "the user config resolves outside the test's directory just before the write"
        );
        writer::write_config_key_cas(
            &resolved,
            "ui",
            toml::Value::String("tui".into()),
            &writer::CasOptions::default(),
        )
        .expect("cas write to the resolved XDG user path");
        assert!(
            expected.exists(),
            "the writer must create the XDG user file"
        );

        // The loader reads the user layer from the resolved XDG path.
        let loaded_paths = paths::Paths {
            system: system_path.clone(),
            user: resolved.clone(),
            repo: None,
            repo_user: None,
            cli_config: None,
        };
        let resolved_cfg = load_all(&loaded_paths, None).unwrap();
        assert_eq!(resolved_cfg.json["ui"], "tui");
        assert_eq!(
            resolved_cfg.provenance.winner.get("ui"),
            Some(&Scope::User),
            "the value must be read from the XDG user layer"
        );

        // And `discover_paths` itself (the production entry point) resolves the
        // user path through the same key when pointed at this system file via
        // the real platform system path is not available in a test, so assert
        // on the resolver, which `discover_paths` delegates to.
        assert_eq!(paths::resolve_user_config_path(&system_path), expected);
    }

    /// Verifies the complete configuration loading pipeline: merging multiple layers
    /// (user, repo) with correct precedence and tracking provenance for each value.
    #[test]
    #[serial_test::parallel(env)]
    fn test_load_all_integration() {
        let temp_dir = TempDir::new().unwrap();
        let repo_root = temp_dir.path().join("repo");
        std::fs::create_dir(&repo_root).unwrap();

        // Create a temporary user config file
        let user_config_path = temp_dir.path().join("user_config.toml");
        std::fs::write(
            &user_config_path,
            r#"
            ui = "tui"
            [repo]
            supported-agents = "all"
        "#,
        )
        .unwrap();

        // Create a repo config file
        let repo_config_path = repo_root.join(".agents").join("config.toml");
        std::fs::create_dir_all(repo_config_path.parent().unwrap()).unwrap();
        std::fs::write(
            &repo_config_path,
            r#"
            [repo.init]
            task-runner = "just"
        "#,
        )
        .unwrap();

        // Create paths manually for testing
        let paths = paths::Paths {
            system: temp_dir.path().join("system_config.toml"), // doesn't exist
            user: user_config_path,
            repo: Some(repo_config_path),
            repo_user: None,
            cli_config: None,
        };

        let resolved = load_all(&paths, None).unwrap();

        // Check that values were merged correctly
        assert_eq!(resolved.json["ui"], "tui"); // UI field is now flattened to root
        assert_eq!(resolved.json["repo"]["supported-agents"], "all");
        assert_eq!(resolved.json["repo"]["init"]["task-runner"], "just");

        // Check provenance
        assert_eq!(resolved.provenance.winner.get("ui"), Some(&Scope::User));
        assert_eq!(
            resolved.provenance.winner.get("repo.supported-agents"),
            Some(&Scope::User)
        );
        assert_eq!(
            resolved.provenance.winner.get("repo.init.task-runner"),
            Some(&Scope::Repo)
        );
    }

    /// Verifies that the experimental Plugin Framework gate is off unless a
    /// config layer explicitly opts in, and that opting in flows through the
    /// full load pipeline and typed extraction.
    #[test]
    #[serial_test::parallel(env)]
    fn test_experimental_plugins_flag_pipeline() {
        // 1. Absent ⇒ the typed section is None and the gate reads disabled.
        let empty = serde_json::json!({});
        let section: Option<ah_config_types::experimental::ExperimentalConfig> =
            extract::get_at(&empty, "experimental").ok();
        assert!(section.is_none(), "no experimental section when unset");
        // The empty-config schema validates (the new section is optional).
        assert!(loader::validate_against_schema(&empty).is_ok());

        // 2. Explicit opt-in flows through the full load_all pipeline.
        let temp_dir = TempDir::new().unwrap();
        let user_config_path = temp_dir.path().join("user_config.toml");
        std::fs::write(
            &user_config_path,
            r#"
[experimental]
plugins = true
"#,
        )
        .unwrap();

        let paths = paths::Paths {
            system: temp_dir.path().join("system_config.toml"),
            user: user_config_path,
            repo: None,
            repo_user: None,
            cli_config: None,
        };

        let resolved = load_all(&paths, None).unwrap();
        assert_eq!(resolved.json["experimental"]["plugins"], true);
        // Extract just the experimental subsection (the full root can carry
        // deprecated env-only keys from the ambient shell, which is unrelated).
        let section: ah_config_types::experimental::ExperimentalConfig =
            extract::get_at(&resolved.json, "experimental").unwrap();
        assert!(
            section.plugins_enabled(),
            "experimental.plugins should be enabled after opt-in"
        );

        // 3. The opt-in config validates against the generated schema too.
        let optin = serde_json::json!({ "experimental": { "plugins": true } });
        assert!(loader::validate_against_schema(&optin).is_ok());
    }

    /// Verifies that [[llm-provider]] preset blocks are correctly parsed and validated.
    #[test]
    #[serial_test::parallel(env)]
    fn test_llm_provider_presets_parsing() {
        let toml_config = r#"
            [[llm-provider]]
            name = "openrouter"
            base-url = "https://openrouter.ai/api/v1"
            api-key-file = "~/.config/agent-harbor/keys/openrouter.key"
            api-style = "openai"

            [[llm-provider]]
            name = "local-ollama"
            base-url = "http://localhost:11434/v1"

            [[llm-provider]]
            name = "custom-anthropic"
            base-url = "https://api.anthropic.com"
            api-key-env = "ANTHROPIC_API_KEY"
            api-style = "anthropic"
            model = "claude-3-opus"
        "#;

        let json = loader::parse_toml_to_json(toml_config).unwrap();
        assert!(loader::validate_against_schema(&json).is_ok());

        // Verify the array of llm-provider presets is correctly parsed
        let presets = json["llm-provider"].as_array().unwrap();
        assert_eq!(presets.len(), 3);

        // Check first preset
        assert_eq!(presets[0]["name"], "openrouter");
        assert_eq!(presets[0]["base-url"], "https://openrouter.ai/api/v1");
        assert_eq!(
            presets[0]["api-key-file"],
            "~/.config/agent-harbor/keys/openrouter.key"
        );
        assert_eq!(presets[0]["api-style"], "openai");

        // Check second preset (minimal config)
        assert_eq!(presets[1]["name"], "local-ollama");
        assert_eq!(presets[1]["base-url"], "http://localhost:11434/v1");

        // Check third preset
        assert_eq!(presets[2]["name"], "custom-anthropic");
        assert_eq!(presets[2]["api-key-env"], "ANTHROPIC_API_KEY");
        assert_eq!(presets[2]["api-style"], "anthropic");
        assert_eq!(presets[2]["model"], "claude-3-opus");
    }

    /// CFG3: injected org/team, workspace, and repo database layers merge at
    /// their CFG1 precedence positions end to end through
    /// [`load_all_with_injected`].
    ///
    /// Layer lattice (low → high):
    /// `System < DbOrg < DbTeam < User < DbWorkspace < Repo < DbRepo < RepoUser`.
    /// Each injected layer sets a distinct key plus a shared `contested` key, so
    /// the highest-precedence setter of `contested` (DbRepo here) must win, while
    /// each layer's exclusive key survives.
    #[test]
    #[serial_test::parallel(env)]
    fn test_injected_db_layers_merge_at_correct_scopes() {
        let temp_dir = TempDir::new().unwrap();

        // In-tree user + repo file layers.
        let user_config_path = temp_dir.path().join("user.toml");
        std::fs::write(
            &user_config_path,
            "user-only = \"from-user\"\ncontested = \"user\"\n",
        )
        .unwrap();
        let repo_config_path = temp_dir.path().join("repo.toml");
        std::fs::write(
            &repo_config_path,
            "repo-only = \"from-repo\"\ncontested = \"repo\"\n",
        )
        .unwrap();

        let paths = paths::Paths {
            system: temp_dir.path().join("system.toml"), // absent
            user: user_config_path,
            repo: Some(repo_config_path),
            repo_user: None,
            cli_config: None,
        };

        let injected = vec![
            InjectedLayer::with_fragment(
                DbOrg,
                serde_json::json!({ "org-only": "from-org", "contested": "db-org" }),
                "org",
            ),
            InjectedLayer::with_fragment(
                DbWorkspace,
                serde_json::json!({ "ws-only": "from-ws", "contested": "db-ws" }),
                "workspace",
            ),
            InjectedLayer::with_fragment(
                DbRepo,
                serde_json::json!({ "dbrepo-only": "from-dbrepo", "contested": "db-repo" }),
                "repo",
            ),
        ];

        let resolved = load_all_with_injected(&paths, None, &injected).unwrap();

        // Every layer's exclusive key survives.
        assert_eq!(resolved.json["org-only"], "from-org");
        assert_eq!(resolved.json["user-only"], "from-user");
        assert_eq!(resolved.json["ws-only"], "from-ws");
        assert_eq!(resolved.json["repo-only"], "from-repo");
        assert_eq!(resolved.json["dbrepo-only"], "from-dbrepo");

        // DbRepo is the highest-precedence setter of `contested`, so it wins.
        assert_eq!(resolved.json["contested"], "db-repo");
        assert_eq!(resolved.provenance.winner["contested"], DbRepo);

        // Provenance names the owning fragment for a database-sourced key.
        assert_eq!(resolved.provenance.winner["org-only"], DbOrg);
        assert_eq!(resolved.provenance.fragment["org-only"], "org");
        assert_eq!(resolved.provenance.winner["ws-only"], DbWorkspace);
        assert_eq!(resolved.provenance.fragment["dbrepo-only"], "repo");
    }

    /// CFG3: when the database repo layer and the in-tree repo scope set the
    /// same key to *different* values, the database value wins the merge and the
    /// disagreement is recorded as a conflict warning.
    #[test]
    #[serial_test::parallel(env)]
    fn test_db_repo_vs_in_tree_conflict_is_reported() {
        let temp_dir = TempDir::new().unwrap();
        let repo_config_path = temp_dir.path().join("repo.toml");
        std::fs::write(
            &repo_config_path,
            "ui = \"tui\"\n[repo]\ntask-runner = \"make\"\n",
        )
        .unwrap();

        let paths = paths::Paths {
            system: temp_dir.path().join("system.toml"),
            user: temp_dir.path().join("user.toml"),
            repo: Some(repo_config_path),
            repo_user: None,
            cli_config: None,
        };

        // DB repo layer overrides `repo.task-runner` to a different value and
        // also sets a key the in-tree repo does not (no conflict for that one).
        let injected = vec![InjectedLayer::with_fragment(
            DbRepo,
            serde_json::json!({ "repo": { "task-runner": "just", "extra": "db" } }),
            "repo",
        )];

        let resolved = load_all_with_injected(&paths, None, &injected).unwrap();

        // Database value wins the merge (higher precedence).
        assert_eq!(resolved.json["repo"]["task-runner"], "just");
        assert_eq!(resolved.provenance.winner["repo.task-runner"], DbRepo);

        // Exactly one conflict is reported for the contested key.
        assert_eq!(resolved.conflicts.len(), 1, "one conflict expected");
        let c = &resolved.conflicts[0];
        assert_eq!(c.key, "repo.task-runner");
        assert_eq!(c.db_value, "just");
        assert_eq!(c.in_tree_value, "make");
        assert_eq!(c.winning_scope, DbRepo);
        assert_eq!(c.shadowed_scope, Repo);
        assert_eq!(c.fragment.as_deref(), Some("repo"));
        assert_eq!(c.pinned_by, None);
    }

    /// A DB-repo value that *agrees* with the in-tree repo value is not a
    /// conflict; and a pinned DB-repo override reports its pin outcome.
    #[test]
    #[serial_test::parallel(env)]
    fn test_db_repo_conflict_pin_outcome_and_no_false_positive() {
        let temp_dir = TempDir::new().unwrap();
        let repo_config_path = temp_dir.path().join("repo.toml");
        std::fs::write(
            &repo_config_path,
            "[repo]\ntask-runner = \"make\"\nagreed = \"same\"\n",
        )
        .unwrap();
        let paths = paths::Paths {
            system: temp_dir.path().join("system.toml"),
            user: temp_dir.path().join("user.toml"),
            repo: Some(repo_config_path),
            repo_user: None,
            cli_config: None,
        };

        // Pin `repo.task-runner` from the DB repo layer; `repo.agreed` matches.
        let injected = vec![InjectedLayer::with_fragment_and_pins(
            DbRepo,
            serde_json::json!({ "repo": { "task-runner": "just", "agreed": "same" } }),
            "repo",
            ["repo.task-runner".to_string()],
        )];
        let resolved = load_all_with_injected(&paths, None, &injected).unwrap();

        // Only the differing key conflicts; the agreeing key does not.
        assert_eq!(resolved.conflicts.len(), 1);
        let c = &resolved.conflicts[0];
        assert_eq!(c.key, "repo.task-runner");
        assert_eq!(c.pinned_by, Some(DbRepo));
        assert!(resolved.provenance.enforced.contains("repo.task-runner"));
    }

    /// Verifies that LLM provider presets can be extracted into typed structs.
    #[test]
    #[serial_test::parallel(env)]
    fn test_llm_provider_typed_extraction() {
        let json = serde_json::json!({
            "llm-provider": [
                {
                    "name": "test-preset",
                    "base-url": "https://api.example.com/v1",
                    "api-key-file": "~/.config/keys/test.key",
                    "api-style": "openai"
                },
                {
                    "name": "local",
                    "base-url": "http://localhost:8000/v1"
                }
            ]
        });

        let schema_root: schema::SchemaRoot = extract::get(&json).unwrap();
        assert_eq!(schema_root.llm_provider.len(), 2);

        let preset1 = &schema_root.llm_provider[0];
        assert_eq!(preset1.name, "test-preset");
        assert_eq!(preset1.base_url, "https://api.example.com/v1");
        assert_eq!(
            preset1.api_key_file,
            Some(std::path::PathBuf::from("~/.config/keys/test.key"))
        );
        assert_eq!(preset1.api_style, "openai");

        let preset2 = &schema_root.llm_provider[1];
        assert_eq!(preset2.name, "local");
        assert_eq!(preset2.base_url, "http://localhost:8000/v1");
        assert!(preset2.api_key_file.is_none());
        assert_eq!(preset2.api_style, "openai"); // default value
    }
}

/// The managed layer (`specs/Configuration.md` §"The managed layer"): where it
/// is found, where it sits in the precedence chain, and that its origin is
/// recorded.
#[cfg(test)]
mod managed_layer_tests {
    use super::*;

    fn paths_under(root: &std::path::Path) -> paths::Paths {
        paths::Paths {
            system: root.join("etc").join("config.toml"),
            user: root.join("user.toml"),
            repo: None,
            repo_user: None,
            cli_config: None,
        }
    }

    fn write(path: &std::path::Path, body: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("create parent");
        std::fs::write(path, body).expect("write layer");
    }

    fn origin_of(resolved: &Resolved, scope: Scope) -> Option<std::path::PathBuf> {
        resolved
            .layers
            .iter()
            .find(|layer| layer.scope == scope)
            .and_then(|l| l.origin.clone())
    }

    /// The per-account file beside the system file is loaded above System and
    /// below User, its origin is recorded, and a table it shares with the user
    /// file merges key by key (a deployment tool can add `enroll = true` to a
    /// catalog entry the user wrote, or the reverse).
    #[test]
    #[serial_test::serial(env)]
    fn test_managed_layer_sits_between_system_and_user() -> Result<()> {
        let _env = crate::test_env::EnvSnapshot::take();
        std::env::remove_var(paths::MANAGED_CONFIG_ENV);
        let root = tempfile::tempdir()?;
        let paths = paths_under(root.path());
        let Some((managed, source)) = paths::managed_config_path_with_source(&paths.system) else {
            // No resolvable account name on this host: the default path is
            // undefined, which is what the function reports.
            return Ok(());
        };
        assert_eq!(source, paths::ManagedConfigSource::PerAccountDefault);
        assert!(
            managed.starts_with(root.path().join("etc").join(paths::MANAGED_CONFIG_DIR)),
            "the per-account file must sit beside the system file: {}",
            managed.display()
        );

        write(&paths.system, "editor = \"system\"\n");
        assert_eq!(load_all(&paths, None)?.json["editor"], "system");

        write(
            &managed,
            "editor = \"managed\"\n[servers.hub]\nenroll = true\n",
        );
        let resolved = load_all(&paths, None)?;
        assert_eq!(resolved.json["editor"], "managed");
        assert_eq!(
            resolved.provenance.winner.get("editor"),
            Some(&Scope::Managed)
        );
        assert_eq!(origin_of(&resolved, Scope::Managed), Some(managed.clone()));

        write(
            &paths.user,
            "editor = \"user\"\n[servers.hub]\nurl = \"https://hub.example\"\n",
        );
        let resolved = load_all(&paths, None)?;
        assert_eq!(
            resolved.json["editor"], "user",
            "the user file overrides it"
        );
        assert_eq!(resolved.provenance.winner.get("editor"), Some(&Scope::User));
        assert_eq!(resolved.json["servers"]["hub"]["enroll"], true);
        assert_eq!(
            resolved.json["servers"]["hub"]["url"],
            "https://hub.example"
        );
        Ok(())
    }

    /// `AH_MANAGED_CONFIG` names the file instead of the per-account default;
    /// a relative value loads no managed layer at all; an absent file is no
    /// layer and no error.
    #[test]
    #[serial_test::serial(env)]
    fn test_managed_layer_env_var_replaces_the_default() -> Result<()> {
        let _env = crate::test_env::EnvSnapshot::take();
        let root = tempfile::tempdir()?;
        let paths = paths_under(root.path());
        write(&paths.system, "editor = \"system\"\n");
        // The per-account default this test shows being replaced, so the
        // variable is unset first: scripts/run-test-suite.sh exports it (to
        // a file of the run that must stay absent), and resolving the
        // default with it set would write the run's file instead.
        std::env::remove_var(paths::MANAGED_CONFIG_ENV);
        if let Some(default) = paths::managed_config_path(&paths.system) {
            assert!(
                default.starts_with(root.path()),
                "the per-account default must follow the temporary system file: {}",
                default.display()
            );
            write(&default, "editor = \"per-account\"\n");
        }

        let named = root.path().join("hm").join("managed.toml");
        std::env::set_var(paths::MANAGED_CONFIG_ENV, &named);
        let resolved = load_all(&paths, None)?;
        assert_eq!(
            resolved.json["editor"], "system",
            "an absent named file is no layer"
        );
        assert!(
            resolved.layer_errors.is_empty(),
            "{:?}",
            resolved.layer_errors
        );

        write(&named, "editor = \"named\"\n");
        let resolved = load_all(&paths, None)?;
        assert_eq!(resolved.json["editor"], "named");
        assert_eq!(origin_of(&resolved, Scope::Managed), Some(named.clone()));
        assert_eq!(
            paths::managed_config_path_with_source(&paths.system).map(|(_, source)| source),
            Some(paths::ManagedConfigSource::EnvVar)
        );

        std::env::set_var(paths::MANAGED_CONFIG_ENV, "relative/managed.toml");
        assert_eq!(paths::managed_config_path(&paths.system), None);
        assert_eq!(load_all(&paths, None)?.json["editor"], "system");
        Ok(())
    }

    /// `source` as `kind scope-or-key`.
    fn describe(source: &ah_config_types::sandbox_profiles::BindingSource) -> String {
        use ah_config_types::sandbox_profiles::BindingSource;
        match source {
            BindingSource::Administrator { scope, .. } => format!("administrator {scope}"),
            BindingSource::Unreadable { scope, .. } => format!("unreadable {scope}"),
            BindingSource::Pin { key } => format!("pin {key}"),
        }
    }

    /// What binds the launches under `resolved`.
    fn binding_of(resolved: &Resolved) -> Vec<String> {
        resolved.sandbox_effective_config().binding().iter().map(describe).collect()
    }

    /// A sandbox setting without a pin.
    const SETTING: &str = "[sandbox]\ndebug = false\n";
    /// A pin on that setting, and nothing else.
    const PIN: &str = "enforced = [\"sandbox.debug\"]\n";
    /// What does not parse.
    const BROKEN: &str = "editor = [unterminated";
    /// No source counts.
    const NOTHING: [&str; 0] = [];

    /// What counts against a handed-over sandbox spec when the layer at `scope`
    /// holds `text` and no other layer holds anything. A workspace file is at
    /// its enrolled revision.
    fn counting_with(scope: Scope, text: &str) -> Result<Vec<String>> {
        use crate::workspace_file::{
            EnrolledSource, LoadedRevision, SourceLocator, SourceRevision, WORKSPACE_FILE_PATH,
            WorkspaceFileLayer,
        };

        let _env = crate::test_env::EnvSnapshot::take();
        let root = tempfile::tempdir()?;
        let mut paths = paths_under(root.path());
        let managed = root.path().join("managed.toml");
        let repo = root.path().join("repo.toml");
        let repo_user = root.path().join("repo-user.toml");
        paths.repo = Some(repo.clone());
        paths.repo_user = Some(repo_user.clone());
        std::env::set_var(paths::MANAGED_CONFIG_ENV, &managed);
        let mut injected = Vec::new();
        let mut workspace = None;
        match scope {
            Scope::System => write(&paths.system, text),
            Scope::Managed => write(&managed, text),
            Scope::User => write(&paths.user, text),
            Scope::Repo => write(&repo, text),
            Scope::RepoUser => write(&repo_user, text),
            Scope::DbOrg | Scope::DbTeam | Scope::DbWorkspace | Scope::DbRepo => {
                injected.push(InjectedLayer::new(scope, toml::from_str(text)?));
            }
            Scope::WorkspaceFile => {
                let locator = SourceLocator {
                    repository: ".".to_string(),
                    path: WORKSPACE_FILE_PATH.to_string(),
                };
                let revision = SourceRevision::parse(&"1".repeat(40)).expect("a commit id");
                workspace = Some(WorkspaceFileLayer {
                    locator: locator.clone(),
                    origin: WORKSPACE_FILE_PATH.to_string(),
                    contents: text.to_string(),
                    loaded_revision: LoadedRevision::Commit(revision.clone()),
                    enrolled: Some(EnrolledSource { locator, revision }),
                });
            }
            Scope::BuiltIn | Scope::Env | Scope::CliConfig | Scope::Flags => {
                anyhow::bail!("no test sets the {scope:?} layer here")
            }
        }
        let resolved = load_all_with_workspace_file(
            &paths,
            None,
            &injected,
            workspace.as_ref(),
            FileLayerPolicy::IgnoreInvalid,
        )?;
        let config = resolved.sandbox_effective_config();
        Ok(config.binding().iter().filter(|source| source.counts()).map(describe).collect())
    }

    /// The system file counts for what it sets.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_sandbox_setting_in_the_system_file_counts() -> Result<()> {
        assert_eq!(
            counting_with(Scope::System, SETTING)?,
            ["administrator system"],
            "the system file that sets a sandbox key counts"
        );
        Ok(())
    }

    /// The managed file counts for what it sets.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_sandbox_setting_in_the_managed_file_counts() -> Result<()> {
        assert_eq!(
            counting_with(Scope::Managed, SETTING)?,
            ["administrator managed"],
            "the managed file that sets a sandbox key counts"
        );
        Ok(())
    }

    /// An organization's database layer counts for what it sets.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_sandbox_setting_in_the_organization_layer_counts() -> Result<()> {
        assert_eq!(
            counting_with(Scope::DbOrg, SETTING)?,
            ["administrator db-org"],
            "an organization's database layer that sets a sandbox key counts"
        );
        Ok(())
    }

    /// A team's database layer counts for what it sets.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_sandbox_setting_in_the_team_layer_counts() -> Result<()> {
        assert_eq!(
            counting_with(Scope::DbTeam, SETTING)?,
            ["administrator db-team"],
            "a team's database layer that sets a sandbox key counts"
        );
        Ok(())
    }

    /// A workspace's database layer counts for what it sets.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_sandbox_setting_in_the_workspace_layer_counts() -> Result<()> {
        assert_eq!(
            counting_with(Scope::DbWorkspace, SETTING)?,
            ["administrator db-workspace"],
            "a workspace's database layer that sets a sandbox key counts"
        );
        Ok(())
    }

    /// A repository's database layer counts for what it sets.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_sandbox_setting_in_the_repository_layer_counts() -> Result<()> {
        assert_eq!(
            counting_with(Scope::DbRepo, SETTING)?,
            ["administrator db-repo"],
            "a repository's database layer that sets a sandbox key counts"
        );
        Ok(())
    }

    /// The user's file does not count for a setting without a pin.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_sandbox_setting_in_the_user_file_does_not_count() -> Result<()> {
        assert_eq!(
            counting_with(Scope::User, SETTING)?,
            NOTHING,
            "the user's file that sets a sandbox key without a pin does not count"
        );
        Ok(())
    }

    /// An enrolled workspace file does not count for a setting without a pin.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_sandbox_setting_in_the_workspace_file_does_not_count() -> Result<()> {
        assert_eq!(
            counting_with(Scope::WorkspaceFile, SETTING)?,
            NOTHING,
            "an enrolled workspace file that sets a sandbox key without a pin does not count"
        );
        Ok(())
    }

    /// A repository's file does not count for a setting without a pin.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_sandbox_setting_in_the_repository_file_does_not_count() -> Result<()> {
        assert_eq!(
            counting_with(Scope::Repo, SETTING)?,
            NOTHING,
            "a repository's file that sets a sandbox key without a pin does not count"
        );
        Ok(())
    }

    /// A repository's file for one user does not count for a setting without a pin.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_sandbox_setting_in_the_repository_user_file_does_not_count() -> Result<()> {
        assert_eq!(
            counting_with(Scope::RepoUser, SETTING)?,
            NOTHING,
            "a repository's file for one user that sets a sandbox key without a pin does not count"
        );
        Ok(())
    }

    /// A pin in the system file counts, also on a key the layer leaves unset.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_pin_in_the_system_file_counts() -> Result<()> {
        assert_eq!(
            counting_with(Scope::System, PIN)?,
            ["pin sandbox.debug"],
            "a pin in the system file counts"
        );
        Ok(())
    }

    /// A pin in the managed file counts, also on a key the layer leaves unset.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_pin_in_the_managed_file_counts() -> Result<()> {
        assert_eq!(
            counting_with(Scope::Managed, PIN)?,
            ["pin sandbox.debug"],
            "a pin in the managed file counts"
        );
        Ok(())
    }

    /// A pin in an organization's database layer counts, also on a key the layer leaves unset.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_pin_in_the_organization_layer_counts() -> Result<()> {
        assert_eq!(
            counting_with(Scope::DbOrg, PIN)?,
            ["pin sandbox.debug"],
            "a pin in an organization's database layer counts"
        );
        Ok(())
    }

    /// A pin in a team's database layer counts, also on a key the layer leaves unset.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_pin_in_the_team_layer_counts() -> Result<()> {
        assert_eq!(
            counting_with(Scope::DbTeam, PIN)?,
            ["pin sandbox.debug"],
            "a pin in a team's database layer counts"
        );
        Ok(())
    }

    /// A pin in a workspace's database layer counts, also on a key the layer leaves unset.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_pin_in_the_workspace_layer_counts() -> Result<()> {
        assert_eq!(
            counting_with(Scope::DbWorkspace, PIN)?,
            ["pin sandbox.debug"],
            "a pin in a workspace's database layer counts"
        );
        Ok(())
    }

    /// A pin in a repository's database layer counts, also on a key the layer leaves unset.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_pin_in_the_repository_layer_counts() -> Result<()> {
        assert_eq!(
            counting_with(Scope::DbRepo, PIN)?,
            ["pin sandbox.debug"],
            "a pin in a repository's database layer counts"
        );
        Ok(())
    }

    /// A pin in the user's file counts, also on a key the layer leaves unset.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_pin_in_the_user_file_counts() -> Result<()> {
        assert_eq!(
            counting_with(Scope::User, PIN)?,
            ["pin sandbox.debug"],
            "a pin in the user's file counts"
        );
        Ok(())
    }

    /// A pin in an enrolled workspace file counts, also on a key the layer leaves unset.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_pin_in_the_workspace_file_counts() -> Result<()> {
        assert_eq!(
            counting_with(Scope::WorkspaceFile, PIN)?,
            ["pin sandbox.debug"],
            "a pin in an enrolled workspace file counts"
        );
        Ok(())
    }

    /// The system file counts when it does not parse.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_broken_system_file_counts() -> Result<()> {
        assert_eq!(
            counting_with(Scope::System, BROKEN)?,
            ["unreadable system"],
            "the system file counts when it does not parse"
        );
        Ok(())
    }

    /// The managed file counts when it does not parse.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_broken_managed_file_counts() -> Result<()> {
        assert_eq!(
            counting_with(Scope::Managed, BROKEN)?,
            ["unreadable managed"],
            "the managed file counts when it does not parse"
        );
        Ok(())
    }

    /// The user's file counts when it does not parse.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_broken_user_file_counts() -> Result<()> {
        assert_eq!(
            counting_with(Scope::User, BROKEN)?,
            ["unreadable user"],
            "the user's file counts when it does not parse"
        );
        Ok(())
    }

    /// A repository's file counts when it does not parse.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_broken_repository_file_counts() -> Result<()> {
        assert_eq!(
            counting_with(Scope::Repo, BROKEN)?,
            ["unreadable repo"],
            "a repository's file counts when it does not parse"
        );
        Ok(())
    }

    /// A file that parses counts too when the schema rejects a key in it: the
    /// whole file is left out.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_file_with_an_unknown_key_counts() -> Result<()> {
        assert_eq!(
            counting_with(Scope::Repo, "[sandbox]\nno-such-key = 1\n")?,
            ["unreadable repo"],
            "a file with an unknown key counts"
        );
        Ok(())
    }

    /// A repository's file for one user counts when it does not parse.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_broken_repository_user_file_counts() -> Result<()> {
        assert_eq!(
            counting_with(Scope::RepoUser, BROKEN)?,
            ["unreadable repo-user"],
            "a repository's file for one user counts when it does not parse"
        );
        Ok(())
    }

    /// A database layer whose `sandbox` is no table counts for that key, though
    /// the value is ignored. One with another ignored value does not count.
    #[test]
    #[serial_test::serial(env)]
    fn test_an_ignored_sandbox_value_in_a_database_layer_counts() -> Result<()> {
        assert_eq!(
            counting_with(Scope::DbOrg, "sandbox = 3\n")?,
            ["administrator db-org"],
            "a sandbox value of another kind counts"
        );
        assert_eq!(
            counting_with(Scope::DbOrg, "network = 3\n")?,
            NOTHING,
            "another ignored value does not count"
        );
        Ok(())
    }

    /// A database layer that is no table counts: nobody knows what it was to
    /// hold.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_broken_database_layer_counts() -> Result<()> {
        let _env = crate::test_env::EnvSnapshot::take();
        let root = tempfile::tempdir()?;
        let paths = paths_under(root.path());
        std::env::set_var(paths::MANAGED_CONFIG_ENV, root.path().join("absent.toml"));
        let broken = InjectedLayer::new(Scope::DbOrg, serde_json::json!("no table"));
        assert_eq!(
            binding_of(&load_all_with_injected(&paths, None, &[broken])?),
            ["unreadable db-org"],
            "a database layer that is no table counts"
        );
        Ok(())
    }

    /// A file that is there and cannot be read counts like one that does not
    /// parse. A folder in its place cannot be read on any system.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_file_that_cannot_be_read_counts() -> Result<()> {
        let _env = crate::test_env::EnvSnapshot::take();
        let root = tempfile::tempdir()?;
        let paths = paths_under(root.path());
        std::env::set_var(paths::MANAGED_CONFIG_ENV, root.path().join("absent.toml"));
        std::fs::create_dir_all(&paths.user)?;
        assert_eq!(
            binding_of(&load_all(&paths, None)?),
            ["unreadable user"],
            "a file that cannot be read counts"
        );
        Ok(())
    }

    /// A repository's own pin binds nobody. The user's pin of the same key
    /// does, also with an untrusted layer that pins it too.
    #[test]
    #[serial_test::serial(env)]
    fn test_only_a_trusted_layers_pin_binds() -> Result<()> {
        let _env = crate::test_env::EnvSnapshot::take();
        let root = tempfile::tempdir()?;
        let mut paths = paths_under(root.path());
        let repo = root.path().join("repo.toml");
        paths.repo = Some(repo.clone());
        std::env::set_var(paths::MANAGED_CONFIG_ENV, root.path().join("absent.toml"));
        let pinned = "enforced = [\"editor\"]\neditor = \"vi\"\n";

        write(&repo, pinned);
        let resolved = load_all(&paths, None)?;
        assert!(
            resolved.provenance.enforced.contains("editor"),
            "the repository's pin is in force for the layers above it"
        );
        assert_eq!(
            binding_of(&resolved),
            Vec::<String>::new(),
            "a repository's own pin does not bind"
        );

        write(&paths.user, pinned);
        assert_eq!(binding_of(&load_all(&paths, None)?), ["pin editor"]);
        Ok(())
    }

    /// A stray `AH_SANDBOX=1` is dropped with a warning and is no file that
    /// could hold a pin, so it binds nothing.
    #[test]
    #[serial_test::serial(env)]
    fn test_a_stray_environment_value_does_not_bind() -> Result<()> {
        let _env = crate::test_env::EnvSnapshot::take();
        let root = tempfile::tempdir()?;
        let paths = paths_under(root.path());
        std::env::set_var(paths::MANAGED_CONFIG_ENV, root.path().join("absent.toml"));
        std::env::set_var("AH_SANDBOX", "1");
        let resolved = load_all(&paths, None)?;
        assert!(
            resolved.layer_errors.iter().any(|error| error.scope == Scope::Env),
            "the value is reported: {:?}",
            resolved.layer_errors
        );
        assert_eq!(
            binding_of(&resolved),
            Vec::<String>::new(),
            "a stray environment value does not bind"
        );
        Ok(())
    }

    /// An administrator's layer is listed with what it sets.
    #[test]
    #[serial_test::serial(env)]
    fn test_an_administrators_layer_is_listed_with_its_keys() -> Result<()> {
        use ah_config_types::sandbox_profiles::BindingSource;

        let _env = crate::test_env::EnvSnapshot::take();
        let root = tempfile::tempdir()?;
        let paths = paths_under(root.path());
        std::env::set_var(paths::MANAGED_CONFIG_ENV, root.path().join("absent.toml"));
        write(
            &paths.system,
            "editor = \"system\"\n[sandbox]\ndebug = false\n[sandbox.limits]\npids-max = 5\n\
             [sandbox-profiles]\n",
        );
        let config = load_all(&paths, None)?.sandbox_effective_config();
        let [BindingSource::Administrator { keys, .. }] = config.binding() else {
            panic!("the system file alone binds: {:?}", config.binding());
        };
        let mut keys = keys.clone();
        keys.sort();
        assert_eq!(
            keys,
            [
                "editor",
                "sandbox-profiles",
                "sandbox.debug",
                "sandbox.limits"
            ],
            "the keys of the system file"
        );
        Ok(())
    }

    /// A layer that does not parse is reported against the managed scope and
    /// its file, like any discovered layer, and never quotes its values.
    #[test]
    #[serial_test::serial(env)]
    fn test_an_invalid_managed_layer_is_reported_not_loaded() -> Result<()> {
        let _env = crate::test_env::EnvSnapshot::take();
        let root = tempfile::tempdir()?;
        let paths = paths_under(root.path());
        let named = root.path().join("managed.toml");
        std::env::set_var(paths::MANAGED_CONFIG_ENV, &named);
        write(&named, "editor = [unterminated-secret-value");
        let resolved = load_all(&paths, None)?;
        let error = resolved
            .layer_errors
            .iter()
            .find(|error| error.scope == Scope::Managed)
            .expect("the managed layer's failure is recorded");
        assert_eq!(error.path, named);
        assert!(!format!("{error}").contains("unterminated-secret-value"));
        Ok(())
    }
}
