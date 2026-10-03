// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Outbound Secret Shielding — model and surface (milestone M0).
//!
//! This module implements the *model* for Outbound Secret Shielding without any
//! traffic mutation (that is M1/M2). It provides:
//!
//! - [`load_known_values`]: load the exact secret strings declared by a
//!   [`SecretShieldingConfig`] from files/globs, environment variables, and
//!   explicit values, honoring the per-source `min-length` floor.
//! - [`PlaceholderMap`]: a per-session bijective value↔placeholder map and the
//!   placeholder token format (`[AH_TKN_<rand>]`), neutral/opaque/unique/ASCII
//!   and **not** derived from the secret value.
//! - [`ResolvedSecrets`]: the resolved secret set plumbed to the proxy at session
//!   start (wiring only in M0; the request/response transform consumes it in
//!   M1/M2).
//!
//! See `specs/Outbound-Secret-Shielding.md`.
//!
//! # The open-time half of the source check (TPWI M20)
//!
//! `ah_config_types::policy_floor::PathSourceClass` decides what a declared
//! source *could* reach **from its text alone**, and its own doc comment states
//! why it stops there: *"a config-time `realpath` is a TOCTOU window, not a
//! check."* The other half is owed here, and
//! `specs/Configuration.md` §"Trust-tiered secret-shielding sources" says
//! exactly what it is: *"Each source path is canonicalized (`realpath`) and
//! re-checked to be non-symlink and inside the workspace **at open time**, not
//! just at config-load time, to close a TOCTOU/symlink-race where a repo swaps a
//! workspace-relative path for a symlink to `~/.ssh/id_rsa` between validation
//! and read. Reads enforce a per-file **size cap** so a hostile repo cannot force
//! the proxy to slurp an enormous file into memory."*
//!
//! [`check_secret_source_path`] is that check, written as a **per-path predicate**
//! so a test can hand it one deliberately-wrong input per arm, and
//! [`load_known_values_checked`] is the loader that calls it before every open.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use ah_config_types::policy_floor::{PathSourceClass, classify_path_source};
use ah_config_types::secret_shielding::{SecretShieldMode, SecretShieldingConfig, SecretSource};
use base64::Engine as _;

/// Default length/entropy floor applied to declared values when a source group
/// does not specify its own `min-length`.
pub const DEFAULT_MIN_LENGTH: usize = 8;

/// Per-file **size cap** for a declared secret source, in bytes.
///
/// `specs/Configuration.md` §"Trust-tiered secret-shielding sources" requires one
/// (*"Reads enforce a per-file size cap so a hostile repo cannot force the proxy
/// to slurp an enormous file into memory"*) without naming a number, so the
/// number is chosen here: 1 MiB is three orders of magnitude above the largest
/// plausible credential file (a 4096-bit PEM private key is ~3 KiB, a
/// `.env` with a hundred entries ~5 KiB) and small enough that a hostile repo
/// pointing the loader at a multi-gigabyte blob is refused rather than resident.
///
/// Checked with `stat` **before** the read, which is the only position at which a
/// cap is a cap: `read_to_string` followed by a length test has already allocated
/// the thing the cap exists to prevent.
pub const MAX_SECRET_SOURCE_FILE_BYTES: u64 = 1024 * 1024;

/// The declared source could not be interrogated at all (it vanished between the
/// glob expansion and the open, or its metadata is unreadable).
pub const SECRET_SOURCE_UNREADABLE: &str = "secret_source_unreadable";
/// The path is a **symlink**. This is the refusal the spec's named TOCTOU attack
/// lands on: *"a repo swaps a workspace-relative path for a symlink to
/// `~/.ssh/id_rsa` between validation and read."*
pub const SECRET_SOURCE_SYMLINK: &str = "secret_source_symlink";
/// The path exists and is not a symlink, but is not a regular file either (a
/// directory, a FIFO, a device).
pub const SECRET_SOURCE_NOT_A_REGULAR_FILE: &str = "secret_source_not_a_regular_file";
/// `realpath` failed, so no containment claim about this path can be made.
pub const SECRET_SOURCE_CANONICALIZATION_FAILED: &str = "secret_source_canonicalization_failed";
/// A source whose **declared shape** was workspace-relative canonicalizes to a
/// location outside the workspace root.
pub const SECRET_SOURCE_OUTSIDE_WORKSPACE: &str = "secret_source_outside_workspace";
/// The file is larger than [`MAX_SECRET_SOURCE_FILE_BYTES`].
pub const SECRET_SOURCE_OVER_SIZE_CAP: &str = "secret_source_over_size_cap";
/// **A disclosure, not a refusal.** No workspace root was supplied, so the
/// inside-the-workspace test could not be performed for a workspace-relative
/// source. See [`SecretSourceContext::workspace_root`] for why this proceeds.
pub const SECRET_SOURCE_WORKSPACE_ROOT_UNKNOWN: &str = "secret_source_workspace_root_unknown";

/// One refusal arm of [`check_secret_source_path`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenTimeRefusal {
    /// The stable, greppable refusal id (one of the `secret_source_*` constants).
    pub id: &'static str,
    /// Operator-facing detail. Never contains file *contents*.
    pub detail: String,
}

/// What [`check_secret_source_path`] learned about a path that passed every arm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedSecretFile {
    /// The canonicalized path, which is what the caller must open.
    pub canonical: PathBuf,
    /// The size `stat` reported, already known to be within the cap.
    pub size_bytes: u64,
    /// Whether the inside-the-workspace test was actually **performed and
    /// passed**, as opposed to not applicable or not decidable.
    ///
    /// Three inputs collapse to `true` here and the distinction matters, so it is
    /// not a bare "ok": a workspace-relative source checked against a known root,
    /// a home-anchored source the *user* consented to (containment does not apply
    /// — the point of the consent is that the source is outside), and a
    /// workspace-relative source with no root to check against. The third sets
    /// this to `false` and is reported as
    /// [`SECRET_SOURCE_WORKSPACE_ROOT_UNKNOWN`].
    pub containment_verified: bool,
}

/// What one declared source did at open time, refused or merely noteworthy.
///
/// Returned rather than logged, because *"a refused source must be reported, not
/// silently dropped"* — and a caller that can only read a log cannot assert
/// anything. [`LoadedSecretSources::refusals`] is the per-row predicate a test
/// uses; an `is_empty()` assertion over the whole vector would pass equally well
/// against a loader that checks nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretSourceReport {
    /// The stable, greppable id (one of the `secret_source_*` constants).
    pub id: &'static str,
    /// The source **as declared** (the `from-files` entry or the env var name).
    pub source: String,
    /// The concrete path the report is about, when the report is about a path.
    pub path: String,
    /// Whether the source was dropped. `false` means the source loaded and this
    /// report is a disclosure about *how much* was verified.
    pub refused: bool,
    /// Operator-facing detail. Never contains file contents.
    pub detail: String,
}

/// The host-side facts the loader needs that a [`SecretShieldingConfig`] does not
/// carry: where the workspace is, and which configuration scope introduced each
/// declared source.
#[derive(Debug, Clone, Default)]
pub struct SecretSourceContext {
    /// The task workspace root the containment test is made against.
    ///
    /// `None` means **no workspace root is known to this process**, which is the
    /// state the proxy is in today: the resolved source list reaches it as
    /// `AH_SHIELD_FROM`/`AH_SHIELD_ENV`, an encoding with no room for a root.
    ///
    /// # The fail-safe direction, chosen deliberately
    ///
    /// A `None` root makes the *containment* test undecidable, and the two
    /// available directions are "refuse every workspace-relative source" and
    /// "perform every other check and report the one that could not be made".
    /// This takes the second, for a reason specific to which attack each check
    /// covers rather than for convenience:
    ///
    /// - The attack the spec names — *"a repo swaps a workspace-relative path for
    ///   a symlink to `~/.ssh/id_rsa` between validation and read"* — is caught by
    ///   the **symlink** arm, which needs no root at all. Refusing on a missing
    ///   root buys nothing against it.
    /// - What the containment test adds over the symlink arm is coverage of
    ///   escapes a symlink check cannot see: a hard link, a bind mount, a
    ///   `..`-bearing path that the *text* check already refuses from an untrusted
    ///   scope. That residual is real and is why the `None` case is **reported**
    ///   as [`SECRET_SOURCE_WORKSPACE_ROOT_UNKNOWN`] rather than passed over.
    /// - Refusing would make the loader load **nothing** wherever the root is not
    ///   plumbed, which is every deployment today — turning a disclosed partial
    ///   check into a silent, total feature outage. A security check whose first
    ///   effect is to disable the feature it protects does not survive, and an
    ///   unreported gap is worse than a reported one.
    pub workspace_root: Option<PathBuf>,
    /// The configuration scope that introduced each declared source, keyed by the
    /// source text **as written** (a `from-files` entry, or a bare `from-env`
    /// name). Missing entries mean the caller did not know, which is reported on
    /// the loaded value as `introducing_scope: None` rather than guessed.
    ///
    /// This is the spec's *"Provenance audit field. Every loaded secret source
    /// carries a 'which scope introduced this source' audit field so an operator
    /// can see whether a source came from a trusted scope or an untrusted
    /// workspace."*
    pub introducing_scopes: HashMap<String, String>,
}

impl SecretSourceContext {
    /// A context with no workspace root and no scope attribution — the shape the
    /// legacy [`load_known_values`] entry point uses.
    pub fn unknown() -> Self {
        Self::default()
    }

    /// A context rooted at `workspace_root` with no scope attribution.
    pub fn rooted_at(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            workspace_root: Some(workspace_root.into()),
            introducing_scopes: HashMap::new(),
        }
    }

    /// Attribute one declared source text to the scope that introduced it.
    pub fn with_scope(mut self, source: impl Into<String>, scope: impl Into<String>) -> Self {
        self.introducing_scopes.insert(source.into(), scope.into());
        self
    }

    fn scope_of(&self, source: &str) -> Option<String> {
        self.introducing_scopes.get(source).cloned()
    }
}

/// Check one concrete path **at open time**, immediately before it is read.
///
/// `declared_shape` is the class the configuration engine assigned to the source
/// *text* ([`classify_path_source`]); it decides whether the containment test
/// applies, because a user-consented `~/.ssh/id_rsa` is *supposed* to be outside
/// the workspace and testing it for containment would refuse every consented
/// source.
///
/// # The arms, in order, and why the order is the whole point
///
/// 1. [`SECRET_SOURCE_UNREADABLE`] — `symlink_metadata` failed. First because
///    every later arm needs that metadata.
/// 2. [`SECRET_SOURCE_SYMLINK`] — `symlink_metadata` (which does **not** follow
///    links) says the path is one. This is the spec's named TOCTOU attack.
/// 3. [`SECRET_SOURCE_NOT_A_REGULAR_FILE`] — a directory, FIFO or device.
/// 4. [`SECRET_SOURCE_CANONICALIZATION_FAILED`] — `realpath` failed, so no
///    containment claim is available. Two call sites: the source path, and the
///    **workspace root** in arm 6. Only the second has a deterministic fixture (a
///    root that does not exist); the first is reachable only by a concurrent
///    unlink between arms 1 and 4, and is stated here rather than given a fixture
///    that would not exercise it.
/// 5. [`SECRET_SOURCE_SYMLINK`] / [`SECRET_SOURCE_NOT_A_REGULAR_FILE`] again, on
///    the **canonical** path, with [`SECRET_SOURCE_UNREADABLE`] if it cannot be
///    stat'd. Deliberately the same ids: the same defects observed at a second
///    moment, and a second set of ids would imply a second kind of mistake. These
///    are reachable only while a concurrent swap is in flight, so no
///    deterministic fixture reaches them — stated here rather than given fixtures
///    that do not exercise them.
/// 6. [`SECRET_SOURCE_OUTSIDE_WORKSPACE`] — the canonical path is not under the
///    canonical workspace root, for a source whose declared shape was
///    workspace-relative.
/// 7. [`SECRET_SOURCE_OVER_SIZE_CAP`] — `stat` size exceeds
///    [`MAX_SECRET_SOURCE_FILE_BYTES`]. **Before** the read, not after.
pub fn check_secret_source_path(
    path: &Path,
    declared_shape: PathSourceClass,
    workspace_root: Option<&Path>,
) -> Result<CheckedSecretFile, OpenTimeRefusal> {
    // 1. Metadata that does NOT follow symlinks.
    let lstat = std::fs::symlink_metadata(path).map_err(|error| OpenTimeRefusal {
        id: SECRET_SOURCE_UNREADABLE,
        detail: format!("{}: {error}", path.display()),
    })?;

    // 2. A symlink is refused outright, whatever it points at. Refusing the
    //    *shape* rather than inspecting the target is what makes this immune to
    //    the race: there is no window between "where does it point" and "open it"
    //    if the answer to the first question is never used.
    if lstat.file_type().is_symlink() {
        return Err(OpenTimeRefusal {
            id: SECRET_SOURCE_SYMLINK,
            detail: format!(
                "{} is a symlink; a declared secret source must be a regular file",
                path.display()
            ),
        });
    }

    // 3. Only a regular file carries secret material.
    if !lstat.file_type().is_file() {
        return Err(OpenTimeRefusal {
            id: SECRET_SOURCE_NOT_A_REGULAR_FILE,
            detail: format!("{} is not a regular file", path.display()),
        });
    }

    // 4. Canonicalize.
    let canonical = std::fs::canonicalize(path).map_err(|error| OpenTimeRefusal {
        id: SECRET_SOURCE_CANONICALIZATION_FAILED,
        detail: format!("{}: {error}", path.display()),
    })?;

    // 5. Re-check the canonical path is still not a symlink, and is still a
    //    regular file. See the doc comment: the symlink id is reused on purpose,
    //    and no deterministic fixture reaches this.
    //
    //    A failure to stat the canonical path is a REFUSAL, not a pass. Writing
    //    this as `.map(..).unwrap_or(false)` would read "could not check,
    //    therefore fine", which is the fail-open form of exactly this check.
    let canonical_lstat =
        std::fs::symlink_metadata(&canonical).map_err(|error| OpenTimeRefusal {
            id: SECRET_SOURCE_UNREADABLE,
            detail: format!("{}: {error}", canonical.display()),
        })?;
    if canonical_lstat.file_type().is_symlink() {
        return Err(OpenTimeRefusal {
            id: SECRET_SOURCE_SYMLINK,
            detail: format!(
                "{} canonicalized to {}, which is a symlink",
                path.display(),
                canonical.display()
            ),
        });
    }
    if !canonical_lstat.file_type().is_file() {
        return Err(OpenTimeRefusal {
            id: SECRET_SOURCE_NOT_A_REGULAR_FILE,
            detail: format!(
                "{} canonicalized to {}, which is not a regular file",
                path.display(),
                canonical.display()
            ),
        });
    }

    // 6. Containment, for workspace-relative sources only.
    let containment_verified = if declared_shape == PathSourceClass::WorkspaceRelative {
        match workspace_root {
            Some(root) => {
                // The root is canonicalized too: comparing a canonical path
                // against a root reached through a symlink would refuse every
                // source under e.g. macOS's `/tmp -> /private/tmp`.
                let canonical_root =
                    std::fs::canonicalize(root).map_err(|error| OpenTimeRefusal {
                        id: SECRET_SOURCE_CANONICALIZATION_FAILED,
                        detail: format!("workspace root {}: {error}", root.display()),
                    })?;
                if !canonical.starts_with(&canonical_root) {
                    return Err(OpenTimeRefusal {
                        id: SECRET_SOURCE_OUTSIDE_WORKSPACE,
                        detail: format!(
                            "{} canonicalized to {}, which is outside the workspace root {}",
                            path.display(),
                            canonical.display(),
                            canonical_root.display()
                        ),
                    });
                }
                true
            }
            None => false,
        }
    } else {
        // Not applicable: the declared shape already left the workspace, and the
        // consent gate is what permits it.
        true
    };

    // 7. The size cap, BEFORE any read — and measured on the CANONICAL path,
    //    which is the path the caller opens. Measuring the declared path instead
    //    would leave a window in which the two disagree.
    //
    //    Residual, stated rather than implied: this is still a path-based check,
    //    so a swap between this `stat` and the caller's `open` is not excluded by
    //    construction. Excluding it requires opening the file here and handing
    //    back the descriptor (`openat` + `fstat` on the same fd). That is the
    //    correct end state and is a change to this function's contract — it would
    //    return an open `File` — so it is named here rather than quietly assumed.
    let size_bytes = canonical_lstat.len();
    if size_bytes > MAX_SECRET_SOURCE_FILE_BYTES {
        return Err(OpenTimeRefusal {
            id: SECRET_SOURCE_OVER_SIZE_CAP,
            detail: format!(
                "{} is {size_bytes} bytes, over the {MAX_SECRET_SOURCE_FILE_BYTES}-byte per-file \
                 secret-source cap",
                path.display()
            ),
        });
    }

    Ok(CheckedSecretFile {
        canonical,
        size_bytes,
        containment_verified,
    })
}

/// Prefix of every shielding placeholder token.
const PLACEHOLDER_PREFIX: &str = "[AH_TKN_";
const PLACEHOLDER_SUFFIX: &str = "]";

/// Where a particular known secret value came from. Carried for observability —
/// it names the source, never reveals additional value material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretOrigin {
    /// Value side of a `KEY=VALUE` line in a dotenv-style file.
    DotenvFile { path: String, key: String },
    /// Whole-file key material.
    KeyFile { path: String },
    /// Named environment variable.
    Env { name: String },
    /// Explicit literal / secret-store reference declared in the manifest.
    Explicit,
}

/// A single resolved known secret value plus its origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownValue {
    /// The exact secret string to shield.
    pub value: String,
    /// Where the value was loaded from (for observability; never the value).
    pub origin: SecretOrigin,
    /// **The provenance audit field.** Which configuration scope introduced the
    /// source this value came from (`user`, `repo`, `system`, …), or `None` when
    /// the caller supplied no attribution.
    ///
    /// Required by `specs/Configuration.md` §"Trust-tiered secret-shielding
    /// sources": *"Every loaded secret source carries a 'which scope introduced
    /// this source' audit field so an operator can see whether a source came from
    /// a trusted scope or an untrusted workspace."* It is a field on the loaded
    /// value rather than a log line because a log line is not something an
    /// operator — or a test — can read back off the thing that was loaded.
    pub introducing_scope: Option<String>,
}

/// Heuristic: a dotenv-style file is one whose non-comment, non-blank lines look
/// like `KEY=VALUE`. Key-material files (PEM, id_rsa, ...) are taken whole.
fn looks_like_dotenv(contents: &str) -> bool {
    let mut saw_line = false;
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        saw_line = true;
        // A KEY=VALUE line: an `=` preceded by an identifier-ish key.
        match trimmed.split_once('=') {
            Some((key, _)) => {
                let key = key.trim().trim_start_matches("export ").trim();
                if key.is_empty()
                    || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
                {
                    return false;
                }
            }
            None => return false,
        }
    }
    saw_line
}

/// Strip matching surrounding quotes from a dotenv value.
fn unquote(value: &str) -> &str {
    let v = value.trim();
    if v.len() >= 2 {
        let bytes = v.as_bytes();
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return &v[1..v.len() - 1];
        }
    }
    v
}

/// Extract candidate secret values from a single file's contents, given its path.
fn values_from_file(path: &str, contents: &str, scope: Option<&str>) -> Vec<KnownValue> {
    let scope = || scope.map(str::to_string);
    if looks_like_dotenv(contents) {
        let mut out = Vec::new();
        for line in contents.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some((key, value)) = trimmed.split_once('=') {
                let key = key.trim().trim_start_matches("export ").trim();
                let value = unquote(value);
                if !value.is_empty() {
                    out.push(KnownValue {
                        value: value.to_string(),
                        origin: SecretOrigin::DotenvFile {
                            path: path.to_string(),
                            key: key.to_string(),
                        },
                        introducing_scope: scope(),
                    });
                }
            }
        }
        out
    } else {
        // Key-material file: shield the whole (trimmed) contents.
        let whole = contents.trim();
        if whole.is_empty() {
            Vec::new()
        } else {
            vec![KnownValue {
                value: whole.to_string(),
                origin: SecretOrigin::KeyFile {
                    path: path.to_string(),
                },
                introducing_scope: scope(),
            }]
        }
    }
}

/// Expand a path or glob (with `~` expansion) into concrete candidate paths.
///
/// # Why this no longer filters on `is_file()`
///
/// It used to, and that was a filesystem decision taken *here*, several
/// statements before the open — i.e. in the TOCTOU window the open-time check
/// exists to close — and taken with `Path::is_file`, which **follows symlinks**
/// and therefore said `true` for the very swap the check must refuse. Every
/// file-type decision now lives in [`check_secret_source_path`], immediately
/// before the read, in one place.
///
/// A non-existent literal path still yields nothing, because `glob` only returns
/// paths it found on disk — so *"declaring a source that is absent in a given
/// environment is not an error"* survives unchanged.
fn expand_paths(spec: &str) -> Vec<String> {
    let expanded = shellexpand::tilde(spec).to_string();
    // `glob` handles literal paths too (a path with no wildcards matches itself
    // when it exists).
    match glob::glob(&expanded) {
        Ok(paths) => {
            paths.filter_map(Result::ok).map(|p| p.to_string_lossy().into_owned()).collect()
        }
        Err(_) => Vec::new(),
    }
}

/// The result of a checked load: the values, plus what every source did.
#[derive(Debug, Clone, Default)]
pub struct LoadedSecretSources {
    /// The loaded values, each carrying its introducing scope.
    pub values: Vec<KnownValue>,
    /// One report per source that was refused or only partially verified.
    pub reports: Vec<SecretSourceReport>,
}

impl LoadedSecretSources {
    /// Only the reports that **dropped** a source.
    pub fn refusals(&self) -> impl Iterator<Item = &SecretSourceReport> {
        self.reports.iter().filter(|report| report.refused)
    }

    /// Whether any source with the given refusal id was dropped.
    ///
    /// A per-row predicate rather than an `is_empty()` over the vector: a test can
    /// hand this one deliberately-wrong id and see it answer `false`, which an
    /// emptiness assertion over a detector that detects nothing cannot
    /// distinguish.
    pub fn refused_with(&self, id: &str) -> bool {
        self.refusals().any(|report| report.id == id)
    }
}

/// Load the exact known secret strings declared by `config` from all sources.
///
/// Values shorter than the effective `min-length` floor are dropped. Duplicate
/// values are de-duplicated (first origin wins). Missing files/env vars are
/// skipped silently — declaring a source that is absent in a given environment
/// is not an error.
///
/// This is the compatibility entry point: it performs the same open-time checks
/// as [`load_known_values_checked`] with an **unknown** workspace root and no
/// scope attribution, and `tracing`-reports every refusal rather than returning
/// it. Prefer [`load_known_values_checked`] wherever the caller can act on the
/// reports.
pub fn load_known_values(config: &SecretShieldingConfig) -> Vec<KnownValue> {
    let loaded = load_known_values_checked(config, &SecretSourceContext::unknown());
    for report in &loaded.reports {
        if report.refused {
            tracing::warn!(
                target: "ah::shield::sources",
                refusal = report.id,
                source = %report.source,
                path = %report.path,
                "refused a declared secret source at open time: {}",
                report.detail
            );
        } else {
            tracing::debug!(
                target: "ah::shield::sources",
                disclosure = report.id,
                source = %report.source,
                path = %report.path,
                "{}",
                report.detail
            );
        }
    }
    loaded.values
}

/// Load the declared secret values, applying the open-time source checks and
/// returning both the values and a report per source that was refused or only
/// partially verified.
pub fn load_known_values_checked(
    config: &SecretShieldingConfig,
    context: &SecretSourceContext,
) -> LoadedSecretSources {
    let mut out: Vec<KnownValue> = Vec::new();
    let mut reports: Vec<SecretSourceReport> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

    let mut push = |kv: KnownValue, min_length: usize| {
        if kv.value.chars().count() < min_length {
            return;
        }
        if seen.insert(kv.value.clone()) {
            out.push(kv);
        }
    };

    for source in &config.secrets {
        let min_length = source.min_length.unwrap_or(DEFAULT_MIN_LENGTH);
        load_source(source, min_length, context, &mut push, &mut reports);
    }

    LoadedSecretSources {
        values: out,
        reports,
    }
}

fn load_source(
    source: &SecretSource,
    min_length: usize,
    context: &SecretSourceContext,
    push: &mut impl FnMut(KnownValue, usize),
    reports: &mut Vec<SecretSourceReport>,
) {
    // Files / globs.
    for spec in &source.from_files {
        let declared_shape = classify_path_source(spec);
        let scope = context.scope_of(spec);
        for path in expand_paths(spec) {
            let checked = match check_secret_source_path(
                Path::new(&path),
                declared_shape,
                context.workspace_root.as_deref(),
            ) {
                Ok(checked) => checked,
                Err(refusal) => {
                    reports.push(SecretSourceReport {
                        id: refusal.id,
                        source: spec.clone(),
                        path: path.clone(),
                        refused: true,
                        detail: refusal.detail,
                    });
                    continue;
                }
            };
            if !checked.containment_verified {
                reports.push(SecretSourceReport {
                    id: SECRET_SOURCE_WORKSPACE_ROOT_UNKNOWN,
                    source: spec.clone(),
                    path: path.clone(),
                    refused: false,
                    detail: format!(
                        "no workspace root was supplied, so the inside-the-workspace test was \
                         not performed for {path}; the symlink and size-cap checks were"
                    ),
                });
            }
            // Read the CANONICAL path, not the declared one: re-resolving the
            // declared path here would reopen the window the check just closed.
            match std::fs::read_to_string(&checked.canonical) {
                Ok(contents) => {
                    tracing::debug!(
                        target: "ah::shield::sources",
                        source = %spec,
                        path = %checked.canonical.display(),
                        scope = scope.as_deref().unwrap_or("(unattributed)"),
                        size_bytes = checked.size_bytes,
                        "loaded a declared secret source"
                    );
                    for kv in values_from_file(&path, &contents, scope.as_deref()) {
                        push(kv, min_length);
                    }
                }
                Err(error) => reports.push(SecretSourceReport {
                    id: SECRET_SOURCE_UNREADABLE,
                    source: spec.clone(),
                    path: path.clone(),
                    refused: true,
                    detail: format!("{}: {error}", checked.canonical.display()),
                }),
            }
        }
    }

    // Environment variables.
    for name in &source.from_env {
        // The scope map is keyed by the source text as written. `ah-cli` renders a
        // `from-env` entry as `$NAME` for the policy floor's classifier, so accept
        // either spelling rather than silently losing the attribution.
        let scope = context.scope_of(name).or_else(|| context.scope_of(&format!("${name}")));
        if let Ok(value) = std::env::var(name) {
            if !value.is_empty() {
                tracing::debug!(
                    target: "ah::shield::sources",
                    source = %name,
                    scope = scope.as_deref().unwrap_or("(unattributed)"),
                    "loaded a declared secret source from the environment"
                );
                push(
                    KnownValue {
                        value,
                        origin: SecretOrigin::Env { name: name.clone() },
                        introducing_scope: scope,
                    },
                    min_length,
                );
            }
        }
    }

    // Explicit literals / secret-store references. M0 resolves only literals;
    // secret-store reference resolution is layered in alongside the existing
    // credential stores in a later milestone.
    //
    // No open-time check applies: an inline literal is a secret committed into the
    // configuration file, not an instruction to read the host — which is also why
    // `ah-cli`'s source flattening does not hand these to the policy floor.
    for value in &source.values {
        if !value.is_empty() {
            push(
                KnownValue {
                    value: value.clone(),
                    origin: SecretOrigin::Explicit,
                    introducing_scope: context.scope_of(value),
                },
                min_length,
            );
        }
    }
}

/// Per-session bijective map between secret values and stable placeholder tokens.
///
/// The same secret value always maps to the same placeholder for the lifetime of
/// the session (stability preserves model behavior and Anthropic cache prefixes).
/// Tokens are neutral, opaque, unique, ASCII, and **not** derived from the secret
/// value.
#[derive(Debug, Default, Clone)]
pub struct PlaceholderMap {
    value_to_placeholder: HashMap<String, String>,
    placeholder_to_value: HashMap<String, String>,
}

impl PlaceholderMap {
    /// Create an empty map.
    pub fn new() -> Self {
        Self::default()
    }

    /// Mint a fresh, unique, opaque placeholder token not derived from any value.
    fn mint_token(&self) -> String {
        loop {
            // 12 hex chars of randomness: opaque and unique within a session.
            let rand = uuid::Uuid::new_v4().simple().to_string();
            let token = format!("{PLACEHOLDER_PREFIX}{}{PLACEHOLDER_SUFFIX}", &rand[..12]);
            if !self.placeholder_to_value.contains_key(&token) {
                return token;
            }
        }
    }

    /// Return the stable placeholder for `value`, minting one on first use.
    ///
    /// Calling this repeatedly with the same value returns the identical token.
    pub fn placeholder_for(&mut self, value: &str) -> String {
        if let Some(existing) = self.value_to_placeholder.get(value) {
            return existing.clone();
        }
        let token = self.mint_token();
        self.value_to_placeholder.insert(value.to_string(), token.clone());
        self.placeholder_to_value.insert(token.clone(), value.to_string());
        token
    }

    /// Look up the placeholder previously assigned to `value`, if any.
    pub fn get_placeholder(&self, value: &str) -> Option<&str> {
        self.value_to_placeholder.get(value).map(String::as_str)
    }

    /// Reverse a placeholder back to its real secret value (the rehydration
    /// direction consumed in M2).
    pub fn value_for(&self, placeholder: &str) -> Option<&str> {
        self.placeholder_to_value.get(placeholder).map(String::as_str)
    }

    /// Number of distinct shielded values.
    pub fn len(&self) -> usize {
        self.value_to_placeholder.len()
    }

    /// True when no values have been registered.
    pub fn is_empty(&self) -> bool {
        self.value_to_placeholder.is_empty()
    }
}

/// The resolved secret set for a session, plumbed to the proxy at session start.
///
/// In M0 this is wiring only: the proxy holds it but performs no request/response
/// mutation. M1/M2 consume [`Self::placeholders`] and [`Self::known_values`] to
/// tokenize and rehydrate traffic.
#[derive(Debug, Clone)]
pub struct ResolvedSecrets {
    mode: SecretShieldMode,
    patterns: bool,
    known_values: Vec<KnownValue>,
    placeholders: PlaceholderMap,
}

impl ResolvedSecrets {
    /// Resolve a [`SecretShieldingConfig`] into the per-session secret set: load
    /// known values from their sources and pre-assign each a stable placeholder.
    pub fn resolve(config: &SecretShieldingConfig) -> Self {
        Self::from_values(config, load_known_values(config))
    }

    /// As [`Self::resolve`], with the host-side [`SecretSourceContext`] the
    /// open-time checks need, returning the per-source reports alongside.
    pub fn resolve_checked(
        config: &SecretShieldingConfig,
        context: &SecretSourceContext,
    ) -> (Self, Vec<SecretSourceReport>) {
        let loaded = load_known_values_checked(config, context);
        (Self::from_values(config, loaded.values), loaded.reports)
    }

    fn from_values(config: &SecretShieldingConfig, known_values: Vec<KnownValue>) -> Self {
        let mode = config.effective_mode();
        let patterns = config.effective_patterns();
        let mut placeholders = PlaceholderMap::new();
        for kv in &known_values {
            placeholders.placeholder_for(&kv.value);
        }
        Self {
            mode,
            patterns,
            known_values,
            placeholders,
        }
    }

    /// Shielding mode for the session.
    pub fn mode(&self) -> SecretShieldMode {
        self.mode
    }

    /// Whether the pattern backstop is enabled.
    pub fn patterns_enabled(&self) -> bool {
        self.patterns
    }

    /// The loaded known secret values and their origins.
    pub fn known_values(&self) -> &[KnownValue] {
        &self.known_values
    }

    /// The per-session value↔placeholder map.
    pub fn placeholders(&self) -> &PlaceholderMap {
        &self.placeholders
    }

    /// Mutable access to the placeholder map (M3 pattern hits append here).
    pub fn placeholders_mut(&mut self) -> &mut PlaceholderMap {
        &mut self.placeholders
    }

    /// True when nothing would be shielded (mode off and no known values).
    pub fn is_noop(&self) -> bool {
        self.mode == SecretShieldMode::Off && self.known_values.is_empty()
    }
}

/// JSON-escape `value` the way `serde_json` would, returning the inner string
/// **without** the surrounding quotes. This is the exact byte sequence a secret
/// would have if it appeared inside a JSON string literal that contains escape
/// sequences (e.g. a PEM key with `\n` newlines, or a value with embedded
/// quotes). Returns `None` when the escaped form equals the raw value (no
/// escaping was needed), so we do not register a redundant variant.
fn json_escaped_variant(value: &str) -> Option<String> {
    let quoted = serde_json::to_string(value).ok()?;
    // Strip the surrounding quotes serde_json adds.
    let inner = &quoted[1..quoted.len() - 1];
    if inner == value {
        None
    } else {
        Some(inner.to_string())
    }
}

/// Percent-encode `value` (RFC 3986 `application/x-www-form-urlencoded`-style:
/// every byte that is not an unreserved character becomes `%XX`). Returns `None`
/// when the encoded form equals the raw value (the value was already URL-safe).
fn url_encoded_variant(value: &str) -> Option<String> {
    fn is_unreserved(b: u8) -> bool {
        b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~')
    }
    let mut out = String::with_capacity(value.len());
    for &b in value.as_bytes() {
        if is_unreserved(b) {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(char::from_digit((b >> 4) as u32, 16).unwrap().to_ascii_uppercase());
            out.push(char::from_digit((b & 0xf) as u32, 16).unwrap().to_ascii_uppercase());
        }
    }
    if out == value { None } else { Some(out) }
}

/// Return the distinct **encoded** representations of `value` that a model or
/// tool might emit in outbound traffic, each of which should tokenize to the
/// SAME placeholder so the secret round-trips regardless of encoding (M5):
///
/// - standard base64 and base64url (no padding) of the raw bytes,
/// - lowercase and uppercase hex of the raw bytes (common for keys/hashes),
/// - URL/percent-encoding,
/// - JSON-escaped form (relevant for PEM/newline/quote-bearing values),
/// - a single-line (whitespace-stripped) form for line-wrapped PEM-like
///   material, so a key whose stored form has hard line breaks is still matched
///   when re-emitted on one line.
///
/// The raw value itself is intentionally **not** included (the caller registers
/// it as the primary pattern); only variants that differ from the raw value are
/// returned, and duplicates are removed. Short values are skipped for the
/// base64/url variants because their encodings are too generic and would raise
/// false positives; the length floor mirrors the shielding `min-length` default.
pub fn encoded_variants(value: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |candidate: String| {
        if candidate != value && !candidate.is_empty() && !out.contains(&candidate) {
            out.push(candidate);
        }
    };

    // base64 / hex variants only for values long enough that their encoding is
    // not generic noise.
    if value.len() >= DEFAULT_MIN_LENGTH {
        let std_b64 = base64::engine::general_purpose::STANDARD.encode(value.as_bytes());
        push(std_b64);
        let url_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value.as_bytes());
        push(url_b64);

        // Lowercase and uppercase hex encodings of the raw bytes. Keys, hashes,
        // and binary key material are commonly re-emitted hex-encoded (a model
        // writing a checksum, a token in a hex column, etc.), so register both
        // cases mapping to the same placeholder. Gated on the same length floor
        // as base64 so short values do not spray over-generic hex patterns.
        let hex_lower = hex::encode(value.as_bytes());
        push(hex_lower);
        let hex_upper = hex::encode_upper(value.as_bytes());
        push(hex_upper);

        if let Some(url) = url_encoded_variant(value) {
            push(url);
        }
    }

    if let Some(json) = json_escaped_variant(value) {
        push(json);
    }

    // Line-wrapped / whitespace variant: if the value contains internal
    // whitespace (PEM blocks, multi-line keys), also register the form with all
    // ASCII whitespace removed, so a single-line re-emission still matches.
    let collapsed: String = value.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    if collapsed.len() >= DEFAULT_MIN_LENGTH {
        push(collapsed);
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_config_types::secret_shielding::SecretSource;
    use std::io::Write;

    fn write_file(dir: &std::path::Path, name: &str, contents: &str) -> String {
        let path = dir.join(name);
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(contents.as_bytes()).unwrap();
        path.to_string_lossy().into_owned()
    }

    /// Verifies that secret strings are loaded from dotenv-style files
    /// (value side of KEY=VALUE), whole-file key material, environment
    /// variables, and explicit values, and that the min-length floor drops
    /// trivially short declared values.
    #[test]
    fn test_known_value_loading_from_sources() {
        let dir = tempfile::tempdir().unwrap();

        // Dotenv-style file: value side of KEY=VALUE, quotes stripped, comments skipped.
        let env_path = write_file(
            dir.path(),
            ".env",
            "# comment\nexport DATABASE_URL=\"postgres://u:supersecretpw@h/db\"\nSHORT=ab\nAPI_KEY='long-enough-secret-value'\n",
        );

        // Key-material file: whole-file contents (not KEY=VALUE shaped).
        let pem_path = write_file(
            dir.path(),
            "id_rsa.pem",
            "-----BEGIN PRIVATE KEY-----\nMIIBVgIBADANBgkq\n-----END PRIVATE KEY-----\n",
        );

        // Unique env var name to avoid collisions across parallel tests.
        let env_var = format!("AH_SHIELD_TEST_{}", uuid::Uuid::new_v4().simple());
        std::env::set_var(&env_var, "env-provided-secret-1234");

        let config = SecretShieldingConfig {
            mode: Some(SecretShieldMode::On),
            patterns: None,
            secrets: vec![SecretSource {
                from_files: vec![
                    format!("{}/.env", dir.path().to_string_lossy()),
                    pem_path.clone(),
                ],
                from_env: vec![env_var.clone()],
                values: vec!["explicit-literal-secret".to_string(), "x".to_string()],
                min_length: Some(8),
            }],
        };

        let values = load_known_values(&config);
        let strings: Vec<&str> = values.iter().map(|v| v.value.as_str()).collect();

        // Dotenv values present.
        assert!(strings.contains(&"postgres://u:supersecretpw@h/db"));
        assert!(strings.contains(&"long-enough-secret-value"));
        // Short dotenv value SHORT=ab dropped by min-length.
        assert!(!strings.contains(&"ab"));

        // Whole PEM file contents shielded as one value.
        let pem_value = values
            .iter()
            .find(|v| matches!(&v.origin, SecretOrigin::KeyFile { path } if path == &pem_path))
            .expect("pem key-material value loaded");
        assert!(pem_value.value.contains("BEGIN PRIVATE KEY"));

        // Env var value present with Env origin.
        assert!(values.iter().any(|v| v.value == "env-provided-secret-1234"
            && matches!(&v.origin, SecretOrigin::Env { name } if name == &env_var)));

        // Explicit literal present; short explicit "x" dropped by min-length.
        assert!(strings.contains(&"explicit-literal-secret"));
        assert!(!strings.contains(&"x"));

        // Sanity: the .env path was actually read.
        assert!(std::path::Path::new(&env_path).exists());

        std::env::remove_var(&env_var);
    }

    /// Verifies that each distinct secret maps to a stable, unique placeholder for
    /// the session and that the mapping is reversible (bijective).
    #[test]
    fn test_placeholder_map_bijective_stable() {
        let mut map = PlaceholderMap::new();

        let secret_a = "postgres://user:pw@host/db";
        let secret_b = "sk-test-AAAA1111BBBB2222";

        let p_a1 = map.placeholder_for(secret_a);
        let p_b = map.placeholder_for(secret_b);
        let p_a2 = map.placeholder_for(secret_a);

        // Stability: same value always yields the same token.
        assert_eq!(p_a1, p_a2);
        // Uniqueness: distinct values get distinct tokens.
        assert_ne!(p_a1, p_b);
        assert_eq!(map.len(), 2);

        // Token format: neutral, opaque, ASCII, bracketed, with the AH_TKN_ prefix.
        for token in [&p_a1, &p_b] {
            assert!(token.starts_with("[AH_TKN_"), "token: {token}");
            assert!(token.ends_with(']'), "token: {token}");
            assert!(token.is_ascii(), "token must be ASCII: {token}");
            // Not derived from the secret value: no value substring leaks in.
            assert!(!token.contains("postgres"));
            assert!(!token.contains("sk-test"));
            // No sensitive-type label in the token.
            let lower = token.to_ascii_lowercase();
            assert!(!lower.contains("secret"));
            assert!(!lower.contains("key"));
            assert!(!lower.contains("password"));
        }

        // Bijection: forward then reverse recovers the original value.
        assert_eq!(map.value_for(&p_a1), Some(secret_a));
        assert_eq!(map.value_for(&p_b), Some(secret_b));
        assert_eq!(map.get_placeholder(secret_a), Some(p_a1.as_str()));
        assert_eq!(map.value_for("[AH_TKN_nonexistent]"), None);

        // ResolvedSecrets pre-assigns placeholders for all loaded values.
        let config = SecretShieldingConfig {
            mode: Some(SecretShieldMode::On),
            patterns: Some(true),
            secrets: vec![SecretSource {
                values: vec![secret_a.to_string(), secret_b.to_string()],
                min_length: Some(8),
                ..Default::default()
            }],
        };
        let resolved = ResolvedSecrets::resolve(&config);
        assert_eq!(resolved.mode(), SecretShieldMode::On);
        assert!(resolved.patterns_enabled());
        assert_eq!(resolved.placeholders().len(), 2);
        assert!(resolved.placeholders().get_placeholder(secret_a).is_some());
        assert!(!resolved.is_noop());
    }

    /// **One fixture per refusal arm of [`check_secret_source_path`], each
    /// constructed so that only that arm can fire.**
    ///
    /// Every row below passes the arms before it: the symlink row's path has
    /// readable `lstat` metadata, the directory row is not a symlink, the
    /// outside-the-workspace row is a plain regular file that canonicalizes
    /// cleanly, and the over-cap row is a regular file inside the root. Each is
    /// asserted by its own refusal **id**, so a refusal produced by an earlier arm
    /// fails the row rather than satisfying it.
    #[test]
    fn t_open_time_source_check_refuses_one_arm_per_fixture() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let inside = root.path().join("inside.env");
        std::fs::write(&inside, "API_KEY=inside-the-workspace-value\n").unwrap();
        let outside_secret = outside.path().join("id_rsa");
        std::fs::write(&outside_secret, "-----BEGIN PRIVATE KEY-----\n").unwrap();

        let rel = PathSourceClass::WorkspaceRelative;
        fn check(
            path: &Path,
            shape: PathSourceClass,
            root: Option<&Path>,
        ) -> Result<CheckedSecretFile, OpenTimeRefusal> {
            check_secret_source_path(path, shape, root)
        }

        // ARM 1 — the path is gone.
        let missing = root.path().join("absent.env");
        assert_eq!(
            check(&missing, rel, Some(root.path())).unwrap_err().id,
            SECRET_SOURCE_UNREADABLE
        );

        // ARM 2 — a symlink. Arm 1 passes: `lstat` on a symlink succeeds.
        #[cfg(unix)]
        {
            let link = root.path().join("linked.env");
            std::os::unix::fs::symlink(&outside_secret, &link).unwrap();
            assert_eq!(
                check(&link, rel, Some(root.path())).unwrap_err().id,
                SECRET_SOURCE_SYMLINK
            );
            // …and the arm is about the SHAPE, not the target: a symlink to a
            // file *inside* the workspace is refused too. One variable changed
            // from the row above, so the refusal cannot be the containment arm
            // wearing the symlink arm's id.
            let inner_link = root.path().join("inner_link.env");
            std::os::unix::fs::symlink(&inside, &inner_link).unwrap();
            assert_eq!(
                check(&inner_link, rel, Some(root.path())).unwrap_err().id,
                SECRET_SOURCE_SYMLINK
            );
        }

        // ARM 3 — a directory. Arms 1 and 2 pass.
        let dir = root.path().join("a_directory");
        std::fs::create_dir(&dir).unwrap();
        assert_eq!(
            check(&dir, rel, Some(root.path())).unwrap_err().id,
            SECRET_SOURCE_NOT_A_REGULAR_FILE
        );

        // ARM 4 — the WORKSPACE ROOT cannot be canonicalized. Arms 1-3 pass
        // (`inside` is a plain regular file); only the root is wrong.
        let absent_root = root.path().join("no-such-root");
        assert_eq!(
            check(&inside, rel, Some(&absent_root)).unwrap_err().id,
            SECRET_SOURCE_CANONICALIZATION_FAILED
        );

        // ARM 6 — outside the workspace. Arms 1-4 pass.
        assert_eq!(
            check(&outside_secret, rel, Some(root.path())).unwrap_err().id,
            SECRET_SOURCE_OUTSIDE_WORKSPACE
        );

        // ARM 7 — the size cap, AT the bound and exactly ONE past it, both
        // assembled from the constant so no comment can go stale.
        let at_cap = root.path().join("at_cap.env");
        std::fs::write(&at_cap, vec![b'a'; MAX_SECRET_SOURCE_FILE_BYTES as usize]).unwrap();
        let checked =
            check(&at_cap, rel, Some(root.path())).expect("a file exactly AT the cap is accepted");
        assert_eq!(checked.size_bytes, MAX_SECRET_SOURCE_FILE_BYTES);

        let one_past = root.path().join("one_past_cap.env");
        std::fs::write(
            &one_past,
            vec![b'a'; MAX_SECRET_SOURCE_FILE_BYTES as usize + 1],
        )
        .unwrap();
        assert_eq!(
            check(&one_past, rel, Some(root.path())).unwrap_err().id,
            SECRET_SOURCE_OVER_SIZE_CAP
        );

        // POSITIVE CONTROLS — the three ways a path legitimately passes, so
        // "it refused" above is not satisfied by a checker that refuses
        // everything.
        //
        // (a) workspace-relative, inside a known root: containment PERFORMED.
        let ok = check(&inside, rel, Some(root.path())).expect("accepted");
        assert!(ok.containment_verified);
        assert_eq!(ok.canonical, std::fs::canonicalize(&inside).unwrap());

        // (b) the SAME outside-the-workspace file that arm 6 refused, with one
        // variable changed — the declared shape is home-anchored, i.e. a source
        // the user consented to. Containment does not apply.
        let consented = check(
            &outside_secret,
            PathSourceClass::HomeAnchored,
            Some(root.path()),
        )
        .expect("a consented out-of-workspace shape is not a containment failure");
        assert!(consented.containment_verified);

        // (c) workspace-relative with NO root: accepted, and the containment test
        // is reported as NOT performed. This is the only row where the boolean is
        // false, which is what makes it a disclosure rather than decoration.
        let unverified = check(&inside, rel, None).expect("accepted with no root");
        assert!(!unverified.containment_verified);
    }

    /// **The named TOCTOU swap, actually performed.**
    ///
    /// `specs/Configuration.md` §"Trust-tiered secret-shielding sources":
    /// *"to close a TOCTOU/symlink-race where a repo swaps a workspace-relative
    /// path for a symlink to `~/.ssh/id_rsa` between validation and read."*
    ///
    /// So the fixture does the swap: the declared source is classified at config
    /// time while it is an ordinary in-workspace file (asserted — the config-time
    /// verdict has to be the permissive one, or the test proves nothing about the
    /// open-time check), then the file is replaced by a symlink to a key outside
    /// the workspace, and only then is the loader run.
    #[cfg(unix)]
    #[test]
    fn t_a_workspace_relative_source_swapped_for_a_symlink_is_refused_at_open_time() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let host_key = outside.path().join("id_rsa");
        std::fs::write(&host_key, "-----BEGIN PRIVATE KEY-----\nhostkeymaterial\n").unwrap();

        // The declared source, as a repo would write it.
        let declared = "secrets.env";
        let in_workspace = root.path().join(declared);
        std::fs::write(&in_workspace, "API_KEY=benign-workspace-value\n").unwrap();

        // CONFIG TIME: the text classifies as workspace-relative, i.e. permitted
        // from an untrusted scope. This is the half that is decidable from the
        // text, and it says yes.
        assert_eq!(
            classify_path_source(declared),
            PathSourceClass::WorkspaceRelative
        );
        assert!(PathSourceClass::WorkspaceRelative.permitted_from_untrusted_scope());

        let config = SecretShieldingConfig {
            mode: Some(SecretShieldMode::On),
            patterns: None,
            secrets: vec![SecretSource {
                from_files: vec![in_workspace.to_string_lossy().into_owned()],
                min_length: Some(8),
                ..Default::default()
            }],
        };
        let context = SecretSourceContext::rooted_at(root.path());

        // CONTROL, before the swap: the benign file loads. Without this the
        // refusal below could be a loader that loads nothing.
        let before = load_known_values_checked(&config, &context);
        assert!(
            before.values.iter().any(|v| v.value == "benign-workspace-value"),
            "the un-swapped source must load: {:?}",
            before.reports
        );
        assert_eq!(before.refusals().count(), 0, "{:?}", before.reports);

        // THE SWAP, after classification and before the open.
        std::fs::remove_file(&in_workspace).unwrap();
        std::os::unix::fs::symlink(&host_key, &in_workspace).unwrap();

        let after = load_known_values_checked(&config, &context);
        assert!(
            after.refused_with(SECRET_SOURCE_SYMLINK),
            "the swapped symlink must be refused by the symlink arm: {:?}",
            after.reports
        );
        // The host key never entered memory.
        assert!(
            !after.values.iter().any(|v| v.value.contains("hostkeymaterial")),
            "a refused source must contribute no values"
        );
        assert!(after.values.is_empty(), "{:?}", after.values);
        // The per-row predicate answers `false` for an id that did NOT fire, so
        // the assertion above is not satisfied by a reporter that says yes to
        // everything.
        assert!(!after.refused_with(SECRET_SOURCE_OVER_SIZE_CAP));
        assert!(!after.refused_with(SECRET_SOURCE_OUTSIDE_WORKSPACE));
    }

    /// The provenance audit field reaches the **loaded value**, for all three
    /// source kinds, and is `None` rather than fabricated when unattributed.
    #[test]
    fn t_loaded_values_carry_the_introducing_scope() {
        let dir = tempfile::tempdir().unwrap();
        let env_path = dir.path().join("attributed.env");
        std::fs::write(&env_path, "API_KEY=attributed-secret-value\n").unwrap();
        let env_spec = env_path.to_string_lossy().into_owned();

        // A unique env var name, so a parallel test cannot decide this answer.
        let env_var = format!("AH_SHIELD_SCOPE_TEST_{}", uuid::Uuid::new_v4().simple());
        std::env::set_var(&env_var, "env-provided-secret-9876");

        let config = SecretShieldingConfig {
            mode: Some(SecretShieldMode::On),
            patterns: None,
            secrets: vec![SecretSource {
                from_files: vec![env_spec.clone()],
                from_env: vec![env_var.clone()],
                values: vec!["explicit-attributed-secret".to_string()],
                min_length: Some(8),
            }],
        };

        let context = SecretSourceContext::rooted_at(dir.path())
            .with_scope(env_spec.clone(), "user")
            // The `from-env` attribution is keyed by the `$NAME` spelling the
            // policy floor classifies, which is what `ah-cli` records.
            .with_scope(format!("${env_var}"), "system");
        let loaded = load_known_values_checked(&config, &context);

        let file_value = loaded
            .values
            .iter()
            .find(|v| v.value == "attributed-secret-value")
            .expect("file source loaded");
        assert_eq!(file_value.introducing_scope.as_deref(), Some("user"));

        let env_value = loaded
            .values
            .iter()
            .find(|v| v.value == "env-provided-secret-9876")
            .expect("env source loaded");
        assert_eq!(env_value.introducing_scope.as_deref(), Some("system"));

        // NEGATIVE CONTROL on the same axis: a source the caller did not
        // attribute reports `None`, not the scope of its neighbour. Without this
        // row the field could be "whatever scope was seen last".
        let explicit = loaded
            .values
            .iter()
            .find(|v| v.value == "explicit-attributed-secret")
            .expect("explicit literal loaded");
        assert_eq!(explicit.introducing_scope, None);

        std::env::remove_var(&env_var);
    }
}
