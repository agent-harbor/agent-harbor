// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **`--with <connector>` selection** (`specs/Department-SaaS-Connectors.md`
//! §"CLI (`--with <connector>` and `ah proposals`)").
//!
//! `--with` names Extensions to add to a launch's effective set. For an
//! ordinary Extension that is the whole story: the final enablement-resolution
//! step still refuses a `depends_on` Extension that is not effective
//! (`specs/Extensions.md` §"Slots"). A Department SaaS Connector or Department
//! Preset is different: `--with finance-suite` is the instruction to enable the
//! department's whole stack, so the selection **expands** the named
//! `saas-connector` / `department-preset` Extension into its transitive
//! `depends_on` set before the set resolver runs.
//!
//! One definition serves every consumer — `ah claude|codex|… --with`, `ah agent
//! start --with`, `ah task create --with`, the REST server's `extras.with`, and
//! `ah workspace init --with` — so the semantic is the same on every surface.
//!
//! The expansion is:
//!
//! - **deterministic**: the requested references first, in the order given,
//!   then the dependencies in discovery order (depth first, each manifest's
//!   `depends_on` in declaration order), so the same request always yields the
//!   same list;
//! - **deduplicated by Extension name**: an Extension reached by several paths,
//!   or both requested and depended on, appears once, and an explicitly
//!   requested reference (`stripe-finance@1.2.0`) wins over the bare
//!   dependency name;
//! - **cycle-safe**: a name already visited is not expanded again, so a
//!   `depends_on` cycle terminates (the final step then reports whatever
//!   conflicts remain);
//! - **fail-closed**: a requested or depended-on name that no store resolves is
//!   an error listing the Extensions that do, never a silent skip.

use std::collections::BTreeSet;

use crate::schema::{
    DEPARTMENT_PRESET_CATEGORY, ExtensionManifest, SAAS_CONNECTOR_CATEGORY, load_extension,
};
use crate::store::{ExtensionStore, link_note, ref_name};

/// Why a `--with` selection could not be expanded.
#[derive(thiserror::Error, Debug, PartialEq, Eq)]
pub enum WithSelectionError {
    /// A `--with` entry with no Extension name.
    #[error("--with expects an Extension name")]
    EmptyName,

    /// More `--with` entries than [`MAX_WITH_SELECTIONS`]. The cap bounds the
    /// work a request (notably a REST `extras.with`) can demand of the resolver.
    #[error("--with was given {count} Extensions; at most {max} may be requested at once")]
    TooMany {
        /// How many entries were requested.
        count: usize,
        /// The cap ([`MAX_WITH_SELECTIONS`]).
        max: usize,
    },

    /// A requested Extension that no store resolves.
    #[error("--with {name}: no Extension of that name is installed or built in ({known})")]
    Unknown {
        /// The name as requested.
        name: String,
        /// The rendered list of known Extensions (`known: a, b` or `none are
        /// installed or built in`).
        known: String,
    },

    /// A `depends_on` Extension of a requested connector or preset that no
    /// store resolves.
    #[error(
        "--with {requested}: '{dependent}' depends on '{dependency}', which is not installed \
         or built in ({known})"
    )]
    MissingDependency {
        /// The Extension the user asked for.
        requested: String,
        /// The Extension whose `depends_on` names the missing one.
        dependent: String,
        /// The missing dependency.
        dependency: String,
        /// The rendered list of known Extensions.
        known: String,
    },

    /// An Extension whose manifest is present but cannot be loaded.
    #[error("--with {name}: Extension '{name}' is unresolvable: {reason}")]
    Unresolvable {
        /// The Extension name.
        name: String,
        /// Why the manifest failed to load.
        reason: String,
    },
}

/// The most `--with` entries one launch or task request may carry. Generous for
/// real use (three presets and a handful of connectors) and small enough that
/// an untrusted REST body cannot make the expansion do unbounded work.
pub const MAX_WITH_SELECTIONS: usize = 64;

/// Render the Extensions a store knows for an error message: the names, sorted,
/// or a statement that there are none.
pub fn describe_known_extensions(names: &[String]) -> String {
    if names.is_empty() {
        "no Extensions are installed or built in".to_string()
    } else {
        format!("known Extensions: {}", names.join(", "))
    }
}

/// Whether `manifest` is a connector or a preset: a `--with` of one expands
/// its `depends_on`.
fn expands_dependencies(manifest: &ExtensionManifest) -> bool {
    manifest.has_category(SAAS_CONNECTOR_CATEGORY)
        || manifest.has_category(DEPARTMENT_PRESET_CATEGORY)
}

/// Expand the `--with` references `requested` (bare `name[@version]`, any
/// inline option suffix already removed) into the references to put in the
/// effective set, as the module documentation describes.
///
/// `manifest_of` returns the manifest of an Extension by name: `Ok(None)` for
/// a name no store holds, `Err(reason)` for a present but unloadable one.
/// `known_names` lists the Extensions the stores hold, for the unknown-name
/// diagnostics.
///
/// Only a requested `saas-connector` or `department-preset` Extension is
/// expanded; every Extension in its closure is then expanded in turn
/// (**transitive**), whatever its own category. Any other requested Extension
/// is passed through unexpanded, so its missing `depends_on` still reaches the
/// final enablement-resolution step as the configuration error it is.
///
/// # Errors
///
/// [`WithSelectionError`] for an empty entry, an unknown Extension, a missing
/// dependency or an unloadable manifest. Nothing is partially applied.
pub fn expand_connector_selection<M, K>(
    requested: &[String],
    mut manifest_of: M,
    known_names: K,
) -> Result<Vec<String>, WithSelectionError>
where
    M: FnMut(&str) -> Result<Option<ExtensionManifest>, String>,
    K: Fn() -> Vec<String>,
{
    if requested.len() > MAX_WITH_SELECTIONS {
        return Err(WithSelectionError::TooMany {
            count: requested.len(),
            max: MAX_WITH_SELECTIONS,
        });
    }
    let mut out: Vec<String> = Vec::new();
    // Every Extension name already in `out`, so a dependency named by a
    // requested reference is not appended a second time.
    let mut present: BTreeSet<String> = BTreeSet::new();
    let mut roots: Vec<(String, String)> = Vec::new();
    for reference in requested {
        let reference = reference.trim();
        if reference.is_empty() {
            return Err(WithSelectionError::EmptyName);
        }
        let Some(name) = ref_name(reference) else {
            return Err(WithSelectionError::Unknown {
                name: reference.to_string(),
                known: describe_known_extensions(&known_names()),
            });
        };
        // The same reference twice is one request; two different pins of one
        // name are both kept, and reported by the set resolver.
        if !out.iter().any(|existing| existing == reference) {
            out.push(reference.to_string());
            present.insert(name.clone());
            roots.push((reference.to_string(), name));
        }
    }

    // Depth-first over each root's dependencies. `visited` makes the walk
    // cycle-safe and visits a shared dependency once.
    let mut visited: BTreeSet<String> = BTreeSet::new();
    for (reference, name) in &roots {
        let Some(manifest) = lookup(name, &mut manifest_of)? else {
            return Err(WithSelectionError::Unknown {
                name: reference.clone(),
                known: describe_known_extensions(&known_names()),
            });
        };
        if !expands_dependencies(&manifest) {
            continue;
        }
        let mut stack: Vec<(String, Vec<String>)> =
            vec![(name.clone(), manifest.depends_on.clone())];
        visited.insert(name.clone());
        // Each frame is an Extension and its not yet walked dependencies; the
        // front of `pending` is the next in declaration order.
        while let Some((dependent, pending)) = stack.last_mut() {
            if pending.is_empty() {
                stack.pop();
                continue;
            }
            let dependency = pending.remove(0);
            let dependent = dependent.clone();
            if present.insert(dependency.clone()) {
                out.push(dependency.clone());
            }
            if !visited.insert(dependency.clone()) {
                continue;
            }
            let Some(dependency_manifest) = lookup(&dependency, &mut manifest_of)? else {
                return Err(WithSelectionError::MissingDependency {
                    requested: reference.clone(),
                    dependent,
                    dependency,
                    known: describe_known_extensions(&known_names()),
                });
            };
            stack.push((dependency, dependency_manifest.depends_on.clone()));
        }
    }
    Ok(out)
}

/// One manifest lookup, with an unloadable manifest as a typed error.
fn lookup<M>(
    name: &str,
    manifest_of: &mut M,
) -> Result<Option<ExtensionManifest>, WithSelectionError>
where
    M: FnMut(&str) -> Result<Option<ExtensionManifest>, String>,
{
    manifest_of(name).map_err(|reason| WithSelectionError::Unresolvable {
        name: name.to_string(),
        reason,
    })
}

/// [`expand_connector_selection`] over an [`ExtensionStore`]: manifests are
/// loaded and validated from the directory the store resolves each name to
/// ([`load_extension`]), and the known names are the store's own listing. A name
/// that is a link in the store is said to be one ([`link_note`]).
///
/// # Errors
///
/// See [`expand_connector_selection`].
pub fn expand_connector_selection_in<S>(
    requested: &[String],
    store: &S,
) -> Result<Vec<String>, WithSelectionError>
where
    S: ExtensionStore + ?Sized,
{
    expand_connector_selection(
        requested,
        |name| match store.extension_dir(name) {
            None => Ok(None),
            Some(dir) => load_extension(&dir)
                .map(|extra| Some(extra.manifest))
                .map_err(|error| error.to_string()),
        },
        || store.extension_names(),
    )
    .map_err(|mut error| {
        if let WithSelectionError::Unknown {
            name: wanted,
            known,
        }
        | WithSelectionError::MissingDependency {
            dependency: wanted,
            known,
            ..
        } = &mut error
        {
            known.push_str(&link_note(store, [wanted.as_str()]));
        }
        error
    })
}

#[cfg(test)]
mod tests {
    //! Expansion tests over **real on-disk installed-Extension fixtures** in
    //! tempdirs, read through the real [`DirExtensionStore`] and
    //! [`load_extension`]: nothing here is mocked. The eleven connectors and three
    //! presets are not shipped yet (milestones M4-M6 package them), so the
    //! fixtures are small manifests of the same shape.
    use super::*;
    use crate::store::DirExtensionStore;

    /// Write `<root>/<name>/extension.toml` for a connector.
    fn write_connector(root: &std::path::Path, name: &str, depends_on: &[&str]) {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let depends =
            depends_on.iter().map(|dep| format!("\"{dep}\"")).collect::<Vec<_>>().join(", ");
        // The tool takes the connector segment (no `-`), since a tool
        // capability's segments are lowercase letters, digits and `_`.
        let tool_prefix = crate::capability_set::connector_segment(name);
        std::fs::write(
            dir.join("extension.toml"),
            format!(
                "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"{name} fixture\"\n\
                 categories = [\"saas-connector\"]\ndepends_on = [{depends}]\n\n\
                 [connector_policy]\ndepartment = \"finance\"\n\
                 allowed_egress_hosts = [\"api.{name}.example.com\"]\n\
                 read_only_tools = [{{ tool = \"{tool_prefix}.things.list\", capability = \"ledger.read\" }}]\n"
            ),
        )
        .unwrap();
    }

    /// Write `<root>/<name>/extension.toml` for a preset.
    fn write_preset(root: &std::path::Path, name: &str, depends_on: &[&str]) {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let depends =
            depends_on.iter().map(|dep| format!("\"{dep}\"")).collect::<Vec<_>>().join(", ");
        std::fs::write(
            dir.join("extension.toml"),
            format!(
                "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"{name} fixture\"\n\
                 categories = [\"department-preset\"]\ndepends_on = [{depends}]\n"
            ),
        )
        .unwrap();
    }

    /// Write a plain (neither connector nor preset) Extension.
    fn write_plain(root: &std::path::Path, name: &str, depends_on: &[&str]) {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let depends =
            depends_on.iter().map(|dep| format!("\"{dep}\"")).collect::<Vec<_>>().join(", ");
        std::fs::write(
            dir.join("extension.toml"),
            format!(
                "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"{name} fixture\"\n\
                 depends_on = [{depends}]\n"
            ),
        )
        .unwrap();
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn a_preset_expands_to_its_transitive_dependencies_in_a_stable_order() {
        let root = tempfile::tempdir().unwrap();
        write_connector(root.path(), "stripe-finance", &["accounting-operations"]);
        write_connector(
            root.path(),
            "quickbooks-accounting",
            &["accounting-operations"],
        );
        write_plain(
            root.path(),
            "accounting-operations",
            &["spec-driven-development"],
        );
        write_plain(root.path(), "spec-driven-development", &[]);
        write_preset(
            root.path(),
            "finance-suite",
            &[
                "stripe-finance",
                "quickbooks-accounting",
                "accounting-operations",
            ],
        );
        let store = DirExtensionStore::new(vec![root.path().to_path_buf()]);

        let expanded = expand_connector_selection_in(&strings(&["finance-suite"]), &store).unwrap();
        // The request first, then dependencies depth first in declaration
        // order; the shared dependency appears once.
        assert_eq!(
            expanded,
            strings(&[
                "finance-suite",
                "stripe-finance",
                "accounting-operations",
                "spec-driven-development",
                "quickbooks-accounting"
            ])
        );
        // Deterministic: the same request, the same list.
        assert_eq!(
            expanded,
            expand_connector_selection_in(&strings(&["finance-suite"]), &store).unwrap()
        );
    }

    #[test]
    fn a_connector_expands_its_dependencies_and_a_plain_extension_does_not() {
        let root = tempfile::tempdir().unwrap();
        write_connector(root.path(), "stripe-finance", &["accounting-operations"]);
        write_plain(root.path(), "accounting-operations", &[]);
        write_plain(root.path(), "needs-helper", &["accounting-operations"]);
        let store = DirExtensionStore::new(vec![root.path().to_path_buf()]);

        assert_eq!(
            expand_connector_selection_in(&strings(&["stripe-finance"]), &store).unwrap(),
            strings(&["stripe-finance", "accounting-operations"])
        );
        // An ordinary Extension keeps the long-standing rule: `--with` does not
        // pull in its `depends_on`; the final step refuses the missing one.
        assert_eq!(
            expand_connector_selection_in(&strings(&["needs-helper"]), &store).unwrap(),
            strings(&["needs-helper"])
        );
    }

    #[test]
    fn requests_are_deduplicated_and_an_explicit_pin_wins_over_a_dependency() {
        let root = tempfile::tempdir().unwrap();
        write_connector(root.path(), "stripe-finance", &[]);
        write_connector(root.path(), "quickbooks-accounting", &[]);
        write_preset(
            root.path(),
            "finance-suite",
            &["stripe-finance", "quickbooks-accounting"],
        );
        let store = DirExtensionStore::new(vec![root.path().to_path_buf()]);

        let expanded = expand_connector_selection_in(
            &strings(&["finance-suite", "stripe-finance@1.0.0", "finance-suite"]),
            &store,
        )
        .unwrap();
        assert_eq!(
            expanded,
            strings(&[
                "finance-suite",
                "stripe-finance@1.0.0",
                "quickbooks-accounting"
            ])
        );
        // Two presets sharing a member list it once.
        write_preset(root.path(), "treasury-suite", &["stripe-finance"]);
        let both =
            expand_connector_selection_in(&strings(&["finance-suite", "treasury-suite"]), &store)
                .unwrap();
        assert_eq!(
            both.iter().filter(|name| *name == "stripe-finance").count(),
            1
        );
    }

    #[test]
    fn a_dependency_cycle_terminates() {
        let root = tempfile::tempdir().unwrap();
        write_connector(root.path(), "a-connector", &["b-connector"]);
        write_connector(root.path(), "b-connector", &["c-connector"]);
        write_connector(root.path(), "c-connector", &["a-connector"]);
        let store = DirExtensionStore::new(vec![root.path().to_path_buf()]);
        assert_eq!(
            expand_connector_selection_in(&strings(&["a-connector"]), &store).unwrap(),
            strings(&["a-connector", "b-connector", "c-connector"])
        );
    }

    #[test]
    fn unknown_names_fail_closed_and_list_the_known_extensions() {
        let root = tempfile::tempdir().unwrap();
        write_connector(root.path(), "stripe-finance", &["no-such-practice"]);
        write_preset(root.path(), "finance-suite", &["stripe-finance"]);
        let store = DirExtensionStore::new(vec![root.path().to_path_buf()]);

        let error =
            expand_connector_selection_in(&strings(&["stripe-finnance"]), &store).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("--with stripe-finnance"), "{message}");
        assert!(
            message.contains("known Extensions: finance-suite, stripe-finance"),
            "{message}"
        );

        // A name that is not a typo but a version of nothing.
        assert!(matches!(
            expand_connector_selection_in(&strings(&["stripe-finnance@1.0.0"]), &store),
            Err(WithSelectionError::Unknown { .. })
        ));

        // A connector whose dependency is missing names both.
        let error =
            expand_connector_selection_in(&strings(&["finance-suite"]), &store).unwrap_err();
        assert_eq!(
            error,
            WithSelectionError::MissingDependency {
                requested: "finance-suite".into(),
                dependent: "stripe-finance".into(),
                dependency: "no-such-practice".into(),
                known: "known Extensions: finance-suite, stripe-finance".into(),
            }
        );
        assert!(error.to_string().contains("'stripe-finance' depends on 'no-such-practice'"));

        // An empty store says so rather than printing an empty list.
        let empty = DirExtensionStore::new(vec![root.path().join("nowhere")]);
        let message =
            expand_connector_selection_in(&strings(&["x"]), &empty).unwrap_err().to_string();
        assert!(
            message.contains("no Extensions are installed or built in"),
            "{message}"
        );

        // The request size is capped before any store lookup.
        let flood: Vec<String> = (0..=MAX_WITH_SELECTIONS).map(|n| format!("ext-{n}")).collect();
        assert_eq!(
            expand_connector_selection_in(&flood, &store),
            Err(WithSelectionError::TooMany {
                count: MAX_WITH_SELECTIONS + 1,
                max: MAX_WITH_SELECTIONS
            })
        );

        // An empty entry is not a name.
        assert_eq!(
            expand_connector_selection_in(&strings(&["  "]), &store),
            Err(WithSelectionError::EmptyName)
        );
    }

    #[test]
    fn an_unloadable_manifest_is_reported_not_skipped() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("broken-connector");
        std::fs::create_dir_all(&dir).unwrap();
        // Overlapping tiers: the manifest parses but does not validate.
        std::fs::write(
            dir.join("extension.toml"),
            "name = \"broken-connector\"\nversion = \"1.0.0\"\ndescription = \"d\"\n\
             categories = [\"saas-connector\"]\n[connector_policy]\ndepartment = \"finance\"\n\
             allowed_egress_hosts = [\"api.example.com\"]\n\
             read_only_tools = [{ tool = \"x.a.list\", capability = \"ledger.read\" }]\nforbidden_tools = [\"x.a.list\"]\n",
        )
        .unwrap();
        let store = DirExtensionStore::new(vec![root.path().to_path_buf()]);
        let error =
            expand_connector_selection_in(&strings(&["broken-connector"]), &store).unwrap_err();
        assert!(
            matches!(error, WithSelectionError::Unresolvable { .. }),
            "{error:?}"
        );
        assert!(error.to_string().contains("disjoint"), "{error}");
    }
}
