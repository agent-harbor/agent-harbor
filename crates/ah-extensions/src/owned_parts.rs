// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Practice-owned server resources: the `[[schedules]]` part and the pure
//! **desired-set function** of owned-resource reconciliation
//! (`specs/Extensions.md` § "`[[schedules]]`" and § "Owned-resource
//! reconciliation"; `specs/Enabled-Practices.md` § "Practice-owned server
//! resources").
//!
//! An Extension that declares a part the server materializes owns one
//! resource per part per instantiation scope (workspace or repository, as
//! the part declares) in which it is effectively enabled. Reconciliation
//! computes the **desired set** from resolved configuration and compares it
//! with the owned rows by owner key `(tenant, extension, part kind, part id,
//! instantiation scope)`.
//!
//! This module holds the IO-free half:
//!
//! - [`SchedulePart`], the manifest's `[[schedules]]` entry, its
//!   install-time validation ([`validate_schedule_parts`]) and its
//!   materialization ([`materialize_schedule`]): `${options.*}`
//!   interpolation, the `when` guard, and `every` in the `duration` option
//!   syntax converted to whole seconds that are a whole number of minutes.
//! - [`PartKind`], one per part kind, and [`desired_set`], which is generic
//!   over them: a second kind (the persistent agents EP11 adds) is one more
//!   [`PartKind`] and changes nothing here. The server's appliers, which
//!   read and write the owned rows, live with the server.

use std::collections::{BTreeMap, BTreeSet};

use ah_domain_types::practice_owner::{InstantiationScope, PracticeOwnerKey, SCHEDULE_PART_KIND};
use ah_domain_types::scheduled_task::{ConcurrencyPolicy, OnRetire};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::schema::{ExtensionError, ExtensionManifest};

/// The `${options.` marker of an option reference.
const OPTION_MARKER: &str = "${options.";

// ---------------------------------------------------------------------------
// The `[[schedules]]` part
// ---------------------------------------------------------------------------

/// The instantiation scope a part declares.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartScope {
    /// One instance per repository of an enrolled workspace.
    Repository,
    /// One instance per enrolled workspace.
    Workspace,
}

impl PartScope {
    /// Whether `scope` is of this kind.
    pub fn matches(self, scope: &InstantiationScope) -> bool {
        matches!(
            (self, scope),
            (Self::Repository, InstantiationScope::Repository { .. })
                | (Self::Workspace, InstantiationScope::Workspace { .. })
        )
    }
}

/// A `[[schedules]]` part: a schedule template the server materializes as an
/// owned scheduled task (`specs/Extensions.md` § "`[[schedules]]`").
///
/// Exactly one of [`every`](Self::every) and [`cron`](Self::cron) gives the
/// recurrence, and exactly one of [`workflow`](Self::workflow) and
/// [`task`](Self::task) the target. `every`, `cron`, `concurrency_policy`,
/// `when` and every string of `task` accept `${options.<key>}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchedulePart {
    /// Stable ID, unique among the Extension's schedules: the owner key's
    /// part id.
    pub id: String,
    /// Where the schedule is instantiated.
    pub scope: PartScope,
    /// An optional guard over the options: the schedule exists only in scopes
    /// where it holds ([`WhenExpr`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    /// The interval, in the `duration` option syntax (`30m`, `2h`, `1d`, a
    /// bare number of seconds): a whole number of minutes, at least one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub every: Option<String>,
    /// A five-field cron expression (or `@alias`), evaluated in UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
    /// `Allow`, `Forbid` or `Replace`; absent means `Allow`, the scheduler's
    /// default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency_policy: Option<String>,
    /// What happens to an in-flight run when the schedule is retired.
    #[serde(default)]
    pub on_retire: OnRetire,
    /// An ah-lib workflow reference the schedule runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    /// A task template: a `POST /api/v1/tasks` payload (as a TOML table)
    /// whose fire creates a task in the scope's workspace and repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<Json>,
}

impl SchedulePart {
    /// The option keys the part's recurrence, concurrency policy and target
    /// interpolate, by managed field (`recurrence`, `concurrency_policy`,
    /// `target`); several keys of one field are joined with `, `. A refused
    /// edit of an owned schedule names them.
    pub fn controls(&self) -> BTreeMap<String, String> {
        let mut controls = BTreeMap::new();
        let mut put = |field: &str, keys: BTreeSet<String>| {
            if !keys.is_empty() {
                controls.insert(
                    field.to_string(),
                    keys.into_iter().collect::<Vec<_>>().join(", "),
                );
            }
        };
        let recurrence = self.every.as_deref().or(self.cron.as_deref()).unwrap_or("");
        put("recurrence", option_refs(recurrence));
        put(
            "concurrency_policy",
            option_refs(self.concurrency_policy.as_deref().unwrap_or("")),
        );
        let mut target = option_refs(self.workflow.as_deref().unwrap_or(""));
        if let Some(task) = &self.task {
            collect_json_refs(task, &mut target);
        }
        put("target", target);
        controls
    }
}

/// The option keys `${options.<key>}` references in `text` name, in order of
/// key. An unterminated reference contributes nothing (interpolation reports
/// it).
pub fn option_refs(text: &str) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    let mut rest = text;
    while let Some(pos) = rest.find(OPTION_MARKER) {
        let after = &rest[pos + OPTION_MARKER.len()..];
        let Some(end) = after.find('}') else { break };
        keys.insert(after[..end].to_string());
        rest = &after[end + 1..];
    }
    keys
}

fn collect_json_refs(value: &Json, keys: &mut BTreeSet<String>) {
    match value {
        Json::String(text) => keys.extend(option_refs(text)),
        Json::Array(items) => items.iter().for_each(|item| collect_json_refs(item, keys)),
        Json::Object(map) => map.values().for_each(|item| collect_json_refs(item, keys)),
        _ => {}
    }
}

/// Every string of `value` with its `${options.*}` references interpolated.
fn interpolate_json(value: &Json, options: &BTreeMap<String, String>) -> Result<Json, String> {
    Ok(match value {
        Json::String(text) => Json::String(
            crate::schema::interpolate_options(text, options).map_err(|e| e.to_string())?,
        ),
        Json::Array(items) => Json::Array(
            items
                .iter()
                .map(|item| interpolate_json(item, options))
                .collect::<Result<_, _>>()?,
        ),
        Json::Object(map) => Json::Object(
            map.iter()
                .map(|(key, item)| Ok((key.clone(), interpolate_json(item, options)?)))
                .collect::<Result<_, String>>()?,
        ),
        other => other.clone(),
    })
}

// ---------------------------------------------------------------------------
// The `when` guard
// ---------------------------------------------------------------------------

/// One side of a `when` comparison.
#[derive(Clone, Debug, PartialEq, Eq)]
enum WhenOperand {
    /// `${options.<key>}`: the option's resolved value.
    Option(String),
    /// A single-quoted literal (`'product'`); no escapes.
    Literal(String),
    /// `true` or `false`.
    Bool(bool),
}

/// A parsed `when` guard (`specs/Extensions.md` § "Planned Changes:
/// Practice Extension Points", the `when` of a `[[schedules]]` entry).
///
/// The grammar is the narrowest the specified example needs: a single
/// operand that is `true` or `false` after interpolation (an option, or a
/// boolean literal), or one comparison `<operand> == <operand>` or
/// `<operand> != <operand>`, where an operand is `${options.<key>}`, a
/// single-quoted literal or `true`/`false`. The expression is parsed before
/// interpolation, so an option value containing quotes or operators is
/// compared as a value, never re-parsed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WhenExpr {
    left: WhenOperand,
    comparison: Option<(bool, WhenOperand)>,
}

impl WhenExpr {
    /// Parse `text`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut rest = text.trim();
        let left = Self::operand(&mut rest)?;
        rest = rest.trim_start();
        if rest.is_empty() {
            return Ok(Self {
                left,
                comparison: None,
            });
        }
        let equal = if let Some(after) = rest.strip_prefix("==") {
            rest = after;
            true
        } else if let Some(after) = rest.strip_prefix("!=") {
            rest = after;
            false
        } else {
            return Err(format!(
                "`when` expects `==` or `!=` after the first operand in {text:?}"
            ));
        };
        rest = rest.trim_start();
        let right = Self::operand(&mut rest)?;
        if !rest.trim().is_empty() {
            return Err(format!(
                "`when` has text after its comparison in {text:?}: {:?}",
                rest.trim()
            ));
        }
        Ok(Self {
            left,
            comparison: Some((equal, right)),
        })
    }

    fn operand(rest: &mut &str) -> Result<WhenOperand, String> {
        let text = *rest;
        if let Some(after) = text.strip_prefix(OPTION_MARKER) {
            let end = after
                .find('}')
                .ok_or_else(|| format!("unterminated `${{options.…}}` in `when` {text:?}"))?;
            let key = &after[..end];
            if key.is_empty() {
                return Err("an empty option key in `when`".to_string());
            }
            *rest = &after[end + 1..];
            return Ok(WhenOperand::Option(key.to_string()));
        }
        if let Some(after) = text.strip_prefix('\'') {
            let end = after
                .find('\'')
                .ok_or_else(|| format!("unterminated quoted literal in `when` {text:?}"))?;
            *rest = &after[end + 1..];
            return Ok(WhenOperand::Literal(after[..end].to_string()));
        }
        for (word, value) in [("true", true), ("false", false)] {
            if let Some(after) = text.strip_prefix(word) {
                if after.chars().next().is_none_or(|c| !c.is_alphanumeric() && c != '_') {
                    *rest = after;
                    return Ok(WhenOperand::Bool(value));
                }
            }
        }
        Err(format!(
            "`when` operands are `${{options.<key>}}`, a single-quoted literal, `true` or \
             `false`; found {text:?}"
        ))
    }

    /// The option keys the expression reads.
    pub fn option_keys(&self) -> Vec<&str> {
        let mut keys = Vec::new();
        for operand in std::iter::once(&self.left).chain(self.comparison.iter().map(|(_, r)| r)) {
            if let WhenOperand::Option(key) = operand {
                keys.push(key.as_str());
            }
        }
        keys
    }

    /// Evaluate against the resolved option values. An option with no value
    /// is an error naming it; a lone operand that is not `true`/`false` is an
    /// error too.
    pub fn evaluate(&self, options: &BTreeMap<String, String>) -> Result<bool, String> {
        let value = |operand: &WhenOperand| -> Result<String, String> {
            match operand {
                WhenOperand::Option(key) => options
                    .get(key)
                    .cloned()
                    .ok_or_else(|| format!("`when` reads option '{key}', which has no value")),
                WhenOperand::Literal(text) => Ok(text.clone()),
                WhenOperand::Bool(value) => Ok(value.to_string()),
            }
        };
        let left = value(&self.left)?;
        match &self.comparison {
            Some((equal, right)) => Ok((left == value(right)?) == *equal),
            None => match left.as_str() {
                "true" => Ok(true),
                "false" => Ok(false),
                other => Err(format!(
                    "`when` must be true or false, and its value is {other:?}"
                )),
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Validation (install time) and materialization (reconciliation time)
// ---------------------------------------------------------------------------

/// Check every `[[schedules]]` part of `manifest`, as manifest validation
/// does for every part: unique non-empty ids, exactly one recurrence and one
/// target, a parseable `when`, a task template that is a table, references
/// only to declared options, and literal (non-interpolated) values that are
/// valid already (a literal `every` a whole number of minutes, a literal
/// concurrency policy one of the three).
pub fn validate_schedule_parts(manifest: &ExtensionManifest) -> Result<(), ExtensionError> {
    let invalid = |part: &str, why: String| {
        ExtensionError::Validation(format!(
            "extra '{}': schedule '{part}': {why}",
            manifest.name
        ))
    };
    let mut ids = BTreeSet::new();
    for part in &manifest.schedules {
        if part.id.trim().is_empty() {
            return Err(ExtensionError::Validation(format!(
                "extra '{}': a schedule has an empty id",
                manifest.name
            )));
        }
        if !ids.insert(part.id.as_str()) {
            return Err(invalid(
                &part.id,
                "the id is not unique among the schedules".into(),
            ));
        }
        match (&part.every, &part.cron) {
            (Some(_), Some(_)) => {
                return Err(invalid(&part.id, "declares both `every` and `cron`".into()));
            }
            (None, None) => {
                return Err(invalid(
                    &part.id,
                    "declares neither `every` nor `cron`".into(),
                ));
            }
            _ => {}
        }
        match (&part.workflow, &part.task) {
            (Some(_), Some(_)) => {
                return Err(invalid(
                    &part.id,
                    "declares both `workflow` and `task`".into(),
                ));
            }
            (None, None) => {
                return Err(invalid(
                    &part.id,
                    "declares neither `workflow` nor `task`".into(),
                ));
            }
            _ => {}
        }
        if part.task.as_ref().is_some_and(|task| !task.is_object()) {
            return Err(invalid(
                &part.id,
                "`task` must be a table (a task request)".into(),
            ));
        }
        let mut refs = part
            .controls()
            .values()
            .flat_map(|keys| keys.split(", ").map(str::to_string).collect::<Vec<_>>())
            .collect::<BTreeSet<_>>();
        if let Some(when) = &part.when {
            let expr = WhenExpr::parse(when).map_err(|why| invalid(&part.id, why))?;
            refs.extend(expr.option_keys().into_iter().map(str::to_string));
        }
        for key in &refs {
            if manifest.option(key).is_none() {
                return Err(invalid(
                    &part.id,
                    format!("references option '{key}', which the Extension does not declare"),
                ));
            }
        }
        if let Some(every) = part.every.as_deref().filter(|e| !e.contains(OPTION_MARKER)) {
            every_secs(every).map_err(|why| invalid(&part.id, format!("`every`: {why}")))?;
        }
        if let Some(policy) =
            part.concurrency_policy.as_deref().filter(|p| !p.contains(OPTION_MARKER))
        {
            concurrency_policy(policy).map_err(|why| invalid(&part.id, why))?;
        }
    }
    Ok(())
}

/// `every` in the `duration` option syntax as the scheduler's interval in
/// seconds: a whole number of minutes, at least one, because the scheduler
/// fires at one-minute precision.
pub fn every_secs(every: &str) -> Result<u64, String> {
    let duration = ah_config_types::duration::parse_config_duration(every)
        .map_err(|error| format!("'{every}' is not a duration: {error}"))?;
    let secs = duration.as_secs();
    if secs < 60 || secs % 60 != 0 {
        return Err(format!(
            "'{every}' is not a whole number of minutes, at least one (the scheduler fires at \
             one-minute precision)"
        ));
    }
    Ok(secs)
}

fn concurrency_policy(text: &str) -> Result<ConcurrencyPolicy, String> {
    ConcurrencyPolicy::from_db_str(text)
        .ok_or_else(|| format!("concurrency_policy '{text}' is not one of Allow, Forbid, Replace"))
}

/// A materialized schedule's recurrence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MaterializedRecurrence {
    /// The scheduler's interval trigger.
    Interval {
        /// The interval in seconds (a whole number of minutes).
        every_secs: u64,
    },
    /// A cron expression.
    Cron {
        /// The interpolated expression.
        expression: String,
    },
}

/// A materialized schedule's target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MaterializedTarget {
    /// The interpolated task template; the applier fills in the scope's
    /// workspace and repository.
    Task {
        /// The template, every string interpolated.
        template: Json,
    },
}

/// One `[[schedules]]` part materialized for one scope: what the applier
/// writes into the owned scheduled task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaterializedSchedule {
    /// The recurrence.
    pub recurrence: MaterializedRecurrence,
    /// The concurrency policy.
    pub concurrency_policy: ConcurrencyPolicy,
    /// The in-flight run's fate on retirement.
    pub on_retire: OnRetire,
    /// The target.
    pub target: MaterializedTarget,
    /// The option each managed field comes from ([`SchedulePart::controls`]).
    pub controls: BTreeMap<String, String>,
}

/// Why a part could not be materialized: the part and, when an option's
/// value is the cause, the option.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartError {
    /// The option whose value the part could not use, when one is the cause.
    pub option: Option<String>,
    /// What is wrong.
    pub message: String,
}

/// The outcome of materializing one part for one scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Materialized<T> {
    /// The part exists in the scope.
    Present(T),
    /// The part's `when` guard does not hold: it owns nothing there.
    Absent,
    /// The part fails reconciliation in the scope.
    Failed(PartError),
}

/// Materialize schedule `part` of `manifest` with the resolved `options`
/// ([`ExtensionManifest::resolve_options`]).
pub fn materialize_schedule(
    manifest: &ExtensionManifest,
    part: &SchedulePart,
    options: &BTreeMap<String, String>,
) -> Materialized<MaterializedSchedule> {
    let failed = |option: Option<String>, message: String| {
        Materialized::Failed(PartError {
            option,
            message: format!(
                "extension '{}' schedule '{}': {message}",
                manifest.name, part.id
            ),
        })
    };
    // The one option a field's value came from, when there is exactly one.
    let single_ref = |text: &str| {
        let refs = option_refs(text);
        (refs.len() == 1).then(|| refs.into_iter().next().unwrap_or_default())
    };
    let interpolate = |text: &str| crate::schema::interpolate_options(text, options);

    if let Some(when) = &part.when {
        let expr = match WhenExpr::parse(when) {
            Ok(expr) => expr,
            Err(why) => return failed(None, why),
        };
        match expr.evaluate(options) {
            Ok(true) => {}
            Ok(false) => return Materialized::Absent,
            Err(why) => {
                return failed(expr.option_keys().first().map(|k| k.to_string()), why);
            }
        }
    }

    let recurrence = match (&part.every, &part.cron) {
        (Some(every), None) => {
            let value = match interpolate(every) {
                Ok(value) => value,
                Err(error) => return failed(single_ref(every), error.to_string()),
            };
            match every_secs(&value) {
                Ok(every_secs) => MaterializedRecurrence::Interval { every_secs },
                Err(why) => {
                    let option = single_ref(every);
                    let source = option
                        .as_deref()
                        .map(|key| format!(" (option '{key}')"))
                        .unwrap_or_default();
                    return failed(option, format!("every{source}: {why}"));
                }
            }
        }
        (None, Some(cron)) => match interpolate(cron) {
            Ok(expression) => MaterializedRecurrence::Cron { expression },
            Err(error) => return failed(single_ref(cron), error.to_string()),
        },
        _ => return failed(None, "needs exactly one of `every` and `cron`".to_string()),
    };

    let concurrency_policy = match part.concurrency_policy.as_deref() {
        None => ConcurrencyPolicy::Allow,
        Some(text) => {
            let option = single_ref(text);
            let value = match interpolate(text) {
                Ok(value) => value,
                Err(error) => return failed(option, error.to_string()),
            };
            match concurrency_policy(&value) {
                Ok(policy) => policy,
                Err(why) => return failed(option, why),
            }
        }
    };

    let target = match (&part.workflow, &part.task) {
        // The `workflow` target and its server-side runner are EP5 part B2;
        // until then a workflow part fails visibly instead of materializing
        // something else.
        (Some(workflow), None) => {
            return failed(
                None,
                format!(
                    "the `workflow` target ({workflow}) is not supported yet: the scheduler has \
                     no workflow target or server-side workflow runner"
                ),
            );
        }
        (None, Some(task)) => match interpolate_json(task, options) {
            Ok(template) => MaterializedTarget::Task { template },
            Err(why) => {
                let mut refs = BTreeSet::new();
                collect_json_refs(task, &mut refs);
                let option = (refs.len() == 1).then(|| refs.into_iter().next().unwrap_or_default());
                return failed(option, why);
            }
        },
        _ => {
            return failed(
                None,
                "needs exactly one of `workflow` and `task`".to_string(),
            );
        }
    };

    Materialized::Present(MaterializedSchedule {
        recurrence,
        concurrency_policy,
        on_retire: part.on_retire,
        target,
        controls: part.controls(),
    })
}

// ---------------------------------------------------------------------------
// The desired-set function, generic over part kinds
// ---------------------------------------------------------------------------

/// An Extension effectively enabled in a scope, with what its parts are
/// materialized from.
#[derive(Clone, Debug)]
pub struct EffectiveExtension {
    /// The manifest.
    pub manifest: ExtensionManifest,
    /// Its resolved option values in the scope, or why they do not resolve
    /// (an unknown option key, a required option with no value): every part
    /// of the Extension fails in the scope then.
    pub options: Result<BTreeMap<String, String>, String>,
}

/// One instantiation scope and the Extensions effectively enabled in it.
#[derive(Clone, Debug)]
pub struct ScopeInput {
    /// The scope.
    pub scope: InstantiationScope,
    /// The effective Extensions, or why the scope's Extension set does not
    /// resolve (a configuration error, an unreadable repository file): its
    /// owned resources are then neither created, changed nor retired.
    pub extensions: Result<Vec<EffectiveExtension>, String>,
}

/// One part's desire in one scope, as a [`PartKind`] reports it.
#[derive(Clone, Debug, PartialEq)]
pub enum PartDesire {
    /// The part should exist, materialized as `spec` (the kind's own
    /// serialized form, which its applier reads back).
    Present {
        /// The part id.
        part_id: String,
        /// The materialized form.
        spec: Json,
    },
    /// The part cannot be materialized; its owned resource, if any, is kept
    /// as it is and carries the error.
    Failed {
        /// The part id.
        part_id: String,
        /// Why.
        error: PartError,
    },
}

/// One part kind of owned resource: which parts of an effective Extension it
/// wants in a scope. Pure; its server-side applier reads and writes the rows.
pub trait PartKind: Send + Sync {
    /// The kind, as stored in the owner key (`schedule`, `persistent_agent`).
    fn kind(&self) -> &str;

    /// The desires of `extension`'s parts of this kind in `scope`. A part the
    /// scope does not instantiate (another scope kind, a `when` that does not
    /// hold) contributes nothing.
    fn desire(&self, extension: &EffectiveExtension, scope: &InstantiationScope)
    -> Vec<PartDesire>;
}

/// A resource reconciliation wants to exist.
#[derive(Clone, Debug, PartialEq)]
pub struct DesiredResource {
    /// Its owner key.
    pub key: PracticeOwnerKey,
    /// The owning Extension's title, for "managed by practice <title>".
    pub extension_title: Option<String>,
    /// The kind's materialized form.
    pub spec: Json,
}

/// The desired set: what should exist, what failed, and the scopes whose
/// Extension set did not resolve.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DesiredSet {
    /// Resources that should exist, by owner key.
    pub resources: BTreeMap<PracticeOwnerKey, DesiredResource>,
    /// Parts that failed, by the owner key their resource has or would have.
    pub failures: BTreeMap<PracticeOwnerKey, PartError>,
    /// Scopes whose Extension set did not resolve, with why: nothing owned in
    /// them is touched.
    pub unresolved_scopes: BTreeMap<InstantiationScope, String>,
}

impl DesiredSet {
    /// Whether reconciliation may retire an owned resource with `key`: it is
    /// not desired, did not fail, and its scope resolved. (An owned resource
    /// whose scope is not among the inputs at all — a deleted workspace — is
    /// retirable.)
    pub fn retires(&self, key: &PracticeOwnerKey) -> bool {
        !self.resources.contains_key(key)
            && !self.failures.contains_key(key)
            && !self.unresolved_scopes.contains_key(&key.scope)
    }

    /// Whether the owner of `key` is still effective: desired, or failing
    /// only to materialize (its Extension is still enabled there).
    pub fn is_effective(&self, key: &PracticeOwnerKey) -> bool {
        self.resources.contains_key(key) || self.failures.contains_key(key)
    }
}

/// The desired set of `scopes` for the part `kinds`: the pure half of
/// reconciliation. Two kinds that share a part id in one Extension and scope
/// produce two keys, because the part kind is part of the key.
pub fn desired_set(scopes: &[ScopeInput], kinds: &[&dyn PartKind]) -> DesiredSet {
    let mut set = DesiredSet::default();
    for input in scopes {
        let extensions = match &input.extensions {
            Ok(extensions) => extensions,
            Err(why) => {
                set.unresolved_scopes.insert(input.scope.clone(), why.clone());
                continue;
            }
        };
        for extension in extensions {
            for kind in kinds {
                for desire in kind.desire(extension, &input.scope) {
                    let key = |part_id: &str| PracticeOwnerKey {
                        extension: extension.manifest.name.clone(),
                        part_kind: kind.kind().to_string(),
                        part_id: part_id.to_string(),
                        scope: input.scope.clone(),
                    };
                    match desire {
                        PartDesire::Present { part_id, spec } => {
                            let key = key(&part_id);
                            set.resources.insert(
                                key.clone(),
                                DesiredResource {
                                    key,
                                    extension_title: extension.manifest.title.clone(),
                                    spec,
                                },
                            );
                        }
                        PartDesire::Failed { part_id, error } => {
                            set.failures.insert(key(&part_id), error);
                        }
                    }
                }
            }
        }
    }
    set
}

/// The `schedule` part kind: an Extension's `[[schedules]]`.
#[derive(Clone, Copy, Debug, Default)]
pub struct SchedulePartKind;

impl PartKind for SchedulePartKind {
    fn kind(&self) -> &str {
        SCHEDULE_PART_KIND
    }

    fn desire(
        &self,
        extension: &EffectiveExtension,
        scope: &InstantiationScope,
    ) -> Vec<PartDesire> {
        let parts = extension.manifest.schedules.iter().filter(|part| part.scope.matches(scope));
        let options = match &extension.options {
            Ok(options) => options,
            Err(why) => {
                return parts
                    .map(|part| PartDesire::Failed {
                        part_id: part.id.clone(),
                        error: PartError {
                            option: None,
                            message: format!(
                                "extension '{}' schedule '{}': its options do not resolve: {why}",
                                extension.manifest.name, part.id
                            ),
                        },
                    })
                    .collect();
            }
        };
        parts
            .filter_map(
                |part| match materialize_schedule(&extension.manifest, part, options) {
                    Materialized::Present(schedule) => match serde_json::to_value(&schedule) {
                        Ok(spec) => Some(PartDesire::Present {
                            part_id: part.id.clone(),
                            spec,
                        }),
                        Err(error) => Some(PartDesire::Failed {
                            part_id: part.id.clone(),
                            error: PartError {
                                option: None,
                                message: format!(
                                    "schedule '{}' does not serialize: {error}",
                                    part.id
                                ),
                            },
                        }),
                    },
                    Materialized::Absent => None,
                    Materialized::Failed(error) => Some(PartDesire::Failed {
                        part_id: part.id.clone(),
                        error,
                    }),
                },
            )
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(extra: &str) -> ExtensionManifest {
        let text = format!(
            r#"
name = "fixture-practice"
title = "Fixture practice"
version = "1.0.0"
description = "A practice that owns a schedule."
categories = ["practice"]

[[options]]
key = "interval"
type = "duration"
default = "30m"

[[options]]
key = "class"
type = "enum"
enum = ["product", "specification"]
default = "product"

{extra}
"#
        );
        let manifest: ExtensionManifest = toml::from_str(&text).expect("manifest parses");
        manifest
    }

    fn schedule_part() -> &'static str {
        r#"
[[schedules]]
id = "check"
scope = "repository"
when = "${options.class} == 'product'"
every = "${options.interval}"
concurrency_policy = "Forbid"
on_retire = "cancel"
[schedules.task]
prompt = "check every ${options.interval}"
"#
    }

    fn opts(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn every_converts_whole_minutes_and_refuses_the_rest() {
        assert_eq!(every_secs("30m"), Ok(1800));
        assert_eq!(every_secs("2h"), Ok(7200));
        assert_eq!(every_secs("120"), Ok(120));
        for bad in ["90s", "30s", "0m", "59", "soon"] {
            assert!(every_secs(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_schedule_materializes_with_interpolated_fields_and_controls() {
        let manifest = manifest(schedule_part());
        manifest.validate().expect("valid");
        let part = &manifest.schedules[0];
        let options = opts(&[("interval", "2h"), ("class", "product")]);
        let Materialized::Present(schedule) = materialize_schedule(&manifest, part, &options)
        else {
            panic!("materializes");
        };
        assert_eq!(
            schedule.recurrence,
            MaterializedRecurrence::Interval { every_secs: 7200 }
        );
        assert_eq!(schedule.concurrency_policy, ConcurrencyPolicy::Forbid);
        assert_eq!(schedule.on_retire, OnRetire::Cancel);
        assert_eq!(
            schedule.target,
            MaterializedTarget::Task {
                template: serde_json::json!({ "prompt": "check every 2h" })
            }
        );
        assert_eq!(
            schedule.controls.get("recurrence").map(String::as_str),
            Some("interval")
        );
        assert_eq!(
            schedule.controls.get("target").map(String::as_str),
            Some("interval")
        );
        assert_eq!(schedule.controls.get("concurrency_policy"), None);
    }

    #[test]
    fn a_false_guard_is_absent_and_a_bad_interval_fails_naming_part_and_option() {
        let manifest = manifest(schedule_part());
        let part = &manifest.schedules[0];
        assert_eq!(
            materialize_schedule(
                &manifest,
                part,
                &opts(&[("interval", "30m"), ("class", "specification")])
            ),
            Materialized::Absent
        );
        let Materialized::Failed(error) = materialize_schedule(
            &manifest,
            part,
            &opts(&[("interval", "90s"), ("class", "product")]),
        ) else {
            panic!("90s fails");
        };
        assert_eq!(error.option.as_deref(), Some("interval"));
        assert!(
            error.message.contains("schedule 'check'"),
            "{}",
            error.message
        );
        assert!(
            error.message.contains("option 'interval'"),
            "{}",
            error.message
        );
        assert!(error.message.contains("90s"), "{}", error.message);
    }

    #[test]
    fn a_workflow_target_fails_visibly_until_the_workflow_target_exists() {
        let manifest = manifest(
            r#"
[[schedules]]
id = "wf"
scope = "workspace"
every = "1h"
workflow = "ah-lib://workflows/promote-agents-to-dev"
"#,
        );
        manifest.validate().expect("valid");
        let Materialized::Failed(error) =
            materialize_schedule(&manifest, &manifest.schedules[0], &opts(&[]))
        else {
            panic!("workflow fails");
        };
        assert!(
            error.message.contains("not supported yet"),
            "{}",
            error.message
        );
    }

    #[test]
    fn validation_refuses_malformed_schedules() {
        for (part, why) in [
            (
                "[[schedules]]\nid = \"a\"\nscope = \"workspace\"\n[schedules.task]\nprompt = \"x\"\n",
                "neither `every` nor `cron`",
            ),
            (
                "[[schedules]]\nid = \"a\"\nscope = \"workspace\"\nevery = \"1h\"\ncron = \"0 * * * *\"\n[schedules.task]\nprompt = \"x\"\n",
                "both `every` and `cron`",
            ),
            (
                "[[schedules]]\nid = \"a\"\nscope = \"workspace\"\nevery = \"1h\"\n",
                "neither `workflow` nor `task`",
            ),
            (
                "[[schedules]]\nid = \"a\"\nscope = \"workspace\"\nevery = \"90s\"\n[schedules.task]\nprompt = \"x\"\n",
                "whole number of minutes",
            ),
            (
                "[[schedules]]\nid = \"a\"\nscope = \"workspace\"\nevery = \"${options.nope}\"\n[schedules.task]\nprompt = \"x\"\n",
                "option 'nope'",
            ),
            (
                "[[schedules]]\nid = \"a\"\nscope = \"workspace\"\nevery = \"1h\"\nwhen = \"${options.class} = 'x'\"\n[schedules.task]\nprompt = \"x\"\n",
                "`==` or `!=`",
            ),
            (
                "[[schedules]]\nid = \"a\"\nscope = \"workspace\"\nevery = \"1h\"\nconcurrency_policy = \"Sometimes\"\n[schedules.task]\nprompt = \"x\"\n",
                "Allow, Forbid, Replace",
            ),
        ] {
            let error = manifest(part).validate().expect_err(why).to_string();
            assert!(error.contains(why), "{why}: {error}");
        }
    }

    #[test]
    fn when_parses_before_interpolation() {
        let expr = WhenExpr::parse("${options.class} != 'a == b'").expect("parses");
        assert_eq!(expr.evaluate(&opts(&[("class", "a == b")])), Ok(false));
        assert_eq!(expr.evaluate(&opts(&[("class", "' or true")])), Ok(true));
        let lone = WhenExpr::parse("${options.flag}").expect("parses");
        assert_eq!(lone.evaluate(&opts(&[("flag", "true")])), Ok(true));
        assert!(lone.evaluate(&opts(&[("flag", "yes")])).is_err());
        assert!(lone.evaluate(&opts(&[])).is_err());
    }

    /// A test-only second part kind: the desired-set function keeps it and a
    /// schedule that share a part id apart, because the kind is in the key.
    struct EchoKind;
    impl PartKind for EchoKind {
        fn kind(&self) -> &str {
            "echo"
        }
        fn desire(&self, _: &EffectiveExtension, _: &InstantiationScope) -> Vec<PartDesire> {
            vec![PartDesire::Present {
                part_id: "check".into(),
                spec: serde_json::json!({}),
            }]
        }
    }

    #[test]
    fn the_desired_set_keys_include_the_part_kind_and_unresolved_scopes_retire_nothing() {
        let manifest = manifest(schedule_part());
        let scope = InstantiationScope::Repository {
            workspace_id: "ws_A".into(),
            repository_id: 1,
        };
        let broken = InstantiationScope::Workspace {
            workspace_id: "ws_B".into(),
        };
        let set = desired_set(
            &[
                ScopeInput {
                    scope: scope.clone(),
                    extensions: Ok(vec![EffectiveExtension {
                        manifest: manifest.clone(),
                        options: Ok(opts(&[("interval", "30m"), ("class", "product")])),
                    }]),
                },
                ScopeInput {
                    scope: broken.clone(),
                    extensions: Err("unreadable".into()),
                },
            ],
            &[&SchedulePartKind, &EchoKind],
        );
        let kinds: Vec<_> = set
            .resources
            .keys()
            .map(|k| (k.part_kind.as_str(), k.part_id.as_str()))
            .collect();
        assert_eq!(kinds, vec![("echo", "check"), ("schedule", "check")]);
        let orphan = PracticeOwnerKey {
            extension: "fixture-practice".into(),
            part_kind: SCHEDULE_PART_KIND.into(),
            part_id: "check".into(),
            scope: broken,
        };
        assert!(!set.retires(&orphan), "an unresolved scope retires nothing");
    }
}
