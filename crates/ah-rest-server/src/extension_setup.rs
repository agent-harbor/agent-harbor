// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's side of an Extension's setup (`specs/Extensions.md` § "`[setup]`:
//! adapting an Extension after installation" and § "The setup plan and its
//! operations"; milestone VA-I4).
//!
//! - **Targets.** A `config_key` operation writes into the setup's own
//!   configuration fragment, `extension-setup:<extension>`, at the operation's
//!   scope; an `execution_profile` operation writes `execution-profiles."ext:
//!   <extension>/<id>"` in the same fragment at the org scope. The
//!   before-value recorded is the key's effective value in that scope's
//!   assembled layer, so removing the setup's own key restores it, and the
//!   user's own fragments are never written. A `state_file` operation writes
//!   `<config dir>/extension-state/<extension>/<path>`, and its before-value
//!   is the file's previous contents.
//! - **Applying** ([`apply_next`]) takes only the approved plan's next
//!   unapplied operation, byte for byte, records its before- and after-values,
//!   and on a write failure stops the plan and reverts what it applied (the
//!   failure rule).
//! - **Reverting** ([`revert_plan`]) walks the records in reverse. Each is
//!   reverted only while its target still holds the after-value (a
//!   compare-and-swap); one changed since is left, with both values.

use std::path::{Path, PathBuf};

use ah_extensions::setup::{
    SetupOperation, SetupScope, profile_name, refused_setup_fragment_key, setup_fragment_name,
    validate_plan,
};
use ah_local_db::{
    ConfigFragmentsStore, Database, ExtensionSetupStore, FragmentScope, NewConfigFragment,
    SetupPlanRow, SetupPlanState, SetupRecordRow,
};
use serde::Serialize;
use serde_json::Value;

/// The setup's own configuration fragment for an Extension.
pub fn fragment_name(extension: &str) -> String {
    setup_fragment_name(extension)
}

/// The directory an Extension's state files live in, under `root` (the
/// user's configuration directory unless a caller says otherwise).
pub fn state_dir(root: &Path, extension: &str) -> PathBuf {
    root.join("extension-state").join(extension)
}

/// Why setup work could not be done.
#[derive(Debug, thiserror::Error)]
pub enum SetupError {
    #[error("the configuration store: {0}")]
    Db(#[from] ah_local_db::Error),
    #[error("writing {target}: {message}")]
    Write { target: String, message: String },
    #[error("{0}")]
    Invalid(String),
}

/// Where one operation writes.
#[derive(Debug, Clone, PartialEq)]
enum Target {
    Fragment {
        scope: FragmentScope,
        scope_key: String,
        path: Vec<String>,
    },
    File(PathBuf),
}

fn fragment_scope(scope: SetupScope) -> FragmentScope {
    match scope {
        SetupScope::Org => FragmentScope::Org,
        SetupScope::Team => FragmentScope::Team,
        SetupScope::Workspace => FragmentScope::Workspace,
        SetupScope::Repo => FragmentScope::Repo,
    }
}

fn target_of(extension: &str, op: &SetupOperation, state_root: &Path) -> (Target, Value) {
    match op {
        SetupOperation::ConfigKey {
            scope,
            scope_key,
            key,
            value,
        } => (
            Target::Fragment {
                scope: fragment_scope(*scope),
                scope_key: scope_key.clone(),
                path: key.split('.').map(str::to_string).collect(),
            },
            value.clone(),
        ),
        SetupOperation::ExecutionProfile { id, profile } => (
            Target::Fragment {
                scope: FragmentScope::Org,
                scope_key: String::new(),
                path: vec![
                    ah_config_types::execution_profiles::PROFILES_KEY.to_string(),
                    profile_name(extension, id),
                ],
            },
            profile.clone(),
        ),
        SetupOperation::StateFile { path, contents } => (
            Target::File(state_dir(state_root, extension).join(path)),
            Value::String(contents.clone()),
        ),
    }
}

fn get_path<'v>(doc: &'v Value, path: &[String]) -> Option<&'v Value> {
    path.iter().try_fold(doc, |node, part| node.get(part))
}

/// Set `path` in `doc` to `value`, or remove it (`None`), dropping tables the
/// removal leaves empty.
fn set_path(doc: &mut Value, path: &[String], value: Option<Value>) {
    let Some((last, parents)) = path.split_last() else {
        return;
    };
    if !doc.is_object() {
        *doc = Value::Object(Default::default());
    }
    match value {
        Some(value) => {
            let mut node = doc;
            for part in parents {
                let map = node.as_object_mut().expect("an object");
                node = map.entry(part.clone()).or_insert_with(|| Value::Object(Default::default()));
                if !node.is_object() {
                    *node = Value::Object(Default::default());
                }
            }
            node.as_object_mut().expect("an object").insert(last.clone(), value);
        }
        None => {
            fn remove(node: &mut Value, path: &[String]) {
                let Some(map) = node.as_object_mut() else {
                    return;
                };
                match path {
                    [last] => {
                        map.remove(last);
                    }
                    [first, rest @ ..] => {
                        if let Some(child) = map.get_mut(first) {
                            remove(child, rest);
                            if child.as_object().is_some_and(|c| c.is_empty()) {
                                map.remove(first);
                            }
                        }
                    }
                    [] => {}
                }
            }
            remove(doc, path);
        }
    }
}

/// Reads and writes the targets of one organization's setup.
pub struct SetupTargets<'a> {
    pub db: &'a Database,
    pub org: &'a str,
    pub extension: &'a str,
    pub state_root: &'a Path,
}

impl SetupTargets<'_> {
    fn fragments(&self) -> ConfigFragmentsStore<'_> {
        ConfigFragmentsStore::for_database(self.db)
    }

    /// The target's value as the user sees it: the effective value in the
    /// scope's assembled layer, or the file's contents.
    async fn effective(&self, target: &Target) -> Result<Option<Value>, SetupError> {
        match target {
            Target::Fragment {
                scope,
                scope_key,
                path,
            } => {
                let (layer, _) =
                    self.fragments().assemble_layer_document(self.org, *scope, scope_key).await?;
                Ok(get_path(&layer, path).cloned())
            }
            Target::File(file) => read_file(file),
        }
    }

    /// The value the setup itself holds there: its own fragment's key, or the
    /// file's contents.
    async fn own(&self, target: &Target) -> Result<Option<Value>, SetupError> {
        match target {
            Target::Fragment {
                scope,
                scope_key,
                path,
            } => Ok(self
                .fragments()
                .get_fragment(self.org, *scope, scope_key, &fragment_name(self.extension))
                .await?
                .and_then(|fragment| get_path(&fragment.document, path).cloned())),
            Target::File(file) => read_file(file),
        }
    }

    /// Whether a fragment other than the setup's own, at the target's scope,
    /// holds the target's key (never, for a file).
    async fn held_elsewhere(&self, target: &Target) -> Result<bool, SetupError> {
        let Target::Fragment {
            scope,
            scope_key,
            path,
        } = target
        else {
            return Ok(false);
        };
        let own = fragment_name(self.extension);
        Ok(
            self.fragments().list_fragments(self.org, *scope, scope_key).await?.iter().any(
                |fragment| {
                    fragment.fragment_name != own && get_path(&fragment.document, path).is_some()
                },
            ),
        )
    }

    /// The setup's own fragment at `scope`, an empty table when there is none.
    async fn own_document(
        &self,
        scope: FragmentScope,
        scope_key: &str,
    ) -> Result<Value, SetupError> {
        Ok(self
            .fragments()
            .get_fragment(self.org, scope, scope_key, &fragment_name(self.extension))
            .await?
            .map_or_else(|| Value::Object(Default::default()), |f| f.document))
    }

    /// Write `value` at the target in the setup's own place, or remove it.
    async fn write_own(
        &self,
        target: &Target,
        value: Option<Value>,
        label: &str,
    ) -> Result<(), SetupError> {
        match target {
            Target::Fragment {
                scope,
                scope_key,
                path,
            } => {
                let store = self.fragments();
                let name = fragment_name(self.extension);
                let mut document = self.own_document(*scope, scope_key).await?;
                set_path(&mut document, path, value);
                store
                    .upsert_fragment(
                        self.org,
                        &NewConfigFragment {
                            scope: *scope,
                            scope_key: scope_key.clone(),
                            fragment_name: name,
                            document,
                            enforced: Vec::new(),
                            updated_by: Some(format!("extension-setup:{}", self.extension)),
                        },
                    )
                    .await?;
                Ok(())
            }
            Target::File(file) => {
                write_file(file, value.as_ref()).map_err(|message| SetupError::Write {
                    target: label.to_string(),
                    message,
                })
            }
        }
    }
}

fn read_file(file: &Path) -> Result<Option<Value>, SetupError> {
    match std::fs::read_to_string(file) {
        Ok(text) => Ok(Some(Value::String(text))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(SetupError::Write {
            target: file.display().to_string(),
            message: e.to_string(),
        }),
    }
}

/// Write `value` (a JSON string) to `file`, or delete it (`None`); the write
/// replaces the file atomically.
fn write_file(file: &Path, value: Option<&Value>) -> Result<(), String> {
    match value {
        None => match std::fs::remove_file(file) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.to_string()),
        },
        Some(value) => {
            let text = value.as_str().ok_or("a state file's value is text")?;
            if let Some(dir) = file.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            let tmp = file.with_extension("setup-tmp");
            std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
            std::fs::rename(&tmp, file).map_err(|e| e.to_string())
        }
    }
}

/// What applying the next operation did.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ApplyOutcome {
    /// The operation was applied; `done` when it was the plan's last.
    Applied { record: RecordView, done: bool },
    /// The operation failed: the plan stopped and the applied ones were
    /// reverted (the failure rule).
    Failed { error: String, revert: RevertReport },
}

/// Why the next operation is not applied.
#[derive(Debug, PartialEq, Eq)]
pub enum ApplyRefusal {
    /// The plan is not approved (yet, or at all).
    NotApproved(SetupPlanState),
    /// Every operation is applied already.
    Complete,
    /// The operation is not the plan's next unapplied one.
    NotNext { expected_index: usize },
}

/// One record, as the routes show it.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RecordView {
    pub index: i64,
    pub target: String,
    pub before: Option<Value>,
    pub after: Value,
    pub applied_at: String,
    pub reverted_at: Option<String>,
    pub left_reason: Option<String>,
}

impl RecordView {
    pub fn of(record: &SetupRecordRow) -> Self {
        let parse = |text: &str| serde_json::from_str(text).unwrap_or(Value::Null);
        Self {
            index: record.op_index,
            target: record.target.clone(),
            before: record.before_value.as_deref().map(parse),
            after: parse(&record.after_value),
            applied_at: record.applied_at.clone(),
            reverted_at: record.reverted_at.clone(),
            left_reason: record.left_reason.clone(),
        }
    }
}

/// What a revert did: the operations reverted and those left.
#[derive(Debug, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RevertReport {
    pub reverted: Vec<String>,
    pub left: Vec<LeftOperation>,
}

/// An operation a revert left as it was, because its target changed since.
#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LeftOperation {
    pub target: String,
    pub expected: Value,
    pub found: Option<Value>,
    pub reason: String,
}

/// The plan's operations, parsed.
pub fn operations_of(plan: &SetupPlanRow) -> Result<Vec<SetupOperation>, SetupError> {
    serde_json::from_str(&plan.operations)
        .map_err(|e| SetupError::Invalid(format!("stored plan: {e}")))
}

/// What an apply request finds of an Extension's setup now ([`setup_now`]).
#[derive(Debug)]
pub enum SetupNow {
    /// Installed in the organization, with a manifest that declares `[setup]`.
    Declared(Box<ah_extensions::ExtensionManifest>),
    /// Gone: not installed in the organization, or installed with a manifest
    /// that declares no `[setup]`. The text says which.
    Gone(String),
    /// Installed in the organization, but the store holds no manifest for it:
    /// an update may be replacing its folder, or it was removed from the store.
    Missing,
    /// Installed in the organization, with a manifest that does not load. The
    /// text says why.
    Unloadable(String),
}

/// Decide [`SetupNow`] for `extension`. The organization's install record
/// decides first (`recorded`: it names `extension` as installed); the
/// manifest the store holds, read by `load` only then, decides the rest.
pub fn setup_now<E: std::fmt::Display>(
    extension: &str,
    recorded: bool,
    load: impl FnOnce() -> Result<Option<ah_extensions::ExtensionManifest>, E>,
) -> SetupNow {
    if !recorded {
        return SetupNow::Gone(format!("Extension {extension} is not installed"));
    }
    match load() {
        Ok(Some(manifest)) if manifest.setup.is_some() => SetupNow::Declared(Box::new(manifest)),
        Ok(Some(_)) => SetupNow::Gone(format!("Extension {extension} declares no [setup]")),
        Ok(None) => SetupNow::Missing,
        Err(e) => SetupNow::Unloadable(e.to_string()),
    }
}

/// Apply `operation` if it is the approved plan's next unapplied one.
///
/// `setup` is the Extension's manifest installed now, or the reason its setup
/// is gone ([`SetupNow::Gone`]): the approved plan then fails like any other,
/// whichever operation is named, and what it applied is reverted
/// (`specs/Extensions.md` § "Applying").
pub async fn apply_next(
    targets: &SetupTargets<'_>,
    setup: Result<&ah_extensions::ExtensionManifest, &str>,
    plan: &SetupPlanRow,
    operation: &SetupOperation,
) -> Result<Result<ApplyOutcome, ApplyRefusal>, SetupError> {
    if plan.state != SetupPlanState::Approved {
        return Ok(Err(if plan.state == SetupPlanState::Applied {
            ApplyRefusal::Complete
        } else {
            ApplyRefusal::NotApproved(plan.state)
        }));
    }
    let manifest = match setup {
        Ok(manifest) => manifest,
        Err(gone) => {
            let revert = revert_plan(targets, plan, SetupPlanState::Failed).await?;
            return Ok(Ok(ApplyOutcome::Failed {
                error: gone.to_string(),
                revert,
            }));
        }
    };
    let operations = operations_of(plan)?;
    // The plan is held to what a setup may change when it is applied, as when
    // it was submitted. A plan that breaks it writes nothing more: the failure
    // rule stops it and reverts what it applied.
    if let Err(refusal) = validate_plan(targets.extension, manifest, &operations) {
        let revert = revert_plan(targets, plan, SetupPlanState::Failed).await?;
        return Ok(Ok(ApplyOutcome::Failed {
            error: refusal.to_string(),
            revert,
        }));
    }
    let store = ExtensionSetupStore::for_database(targets.db);
    let records = store.records(targets.org, &plan.plan_id).await?;
    let next = records.len();
    let Some(expected) = operations.get(next) else {
        return Ok(Err(ApplyRefusal::Complete));
    };
    // Byte for byte: the same canonical JSON as the approved plan's entry.
    if serde_json::to_value(expected).ok() != serde_json::to_value(operation).ok() {
        return Ok(Err(ApplyRefusal::NotNext {
            expected_index: next,
        }));
    }
    let label = operation.target(targets.extension);
    let (target, after) = target_of(targets.extension, operation, targets.state_root);
    // Reading the target's before-value and writing it are both the
    // operation: either failing is the operation failing (a file whose parent
    // is a file, a permission, a full disk), so the failure rule applies.
    let attempt = async {
        let before = targets.effective(&target).await?;
        // Fragments in a layer own disjoint keys: a key another fragment at
        // this scope holds (the user's options, for one) is that fragment's,
        // also when the setup's own fragment still holds it from an earlier
        // run, and the operation fails rather than write beside it.
        if targets.held_elsewhere(&target).await? {
            return Err(SetupError::Write {
                target: label.clone(),
                message: "another fragment at this scope holds this key".into(),
            });
        }
        // A setup's fragment that holds a key a setup may not write is left
        // out of every layer: the operation fails and names that key, rather
        // than answer "applied" for a value nothing reads.
        if let Target::Fragment {
            scope,
            scope_key,
            path,
        } = &target
        {
            let mut document = targets.own_document(*scope, scope_key).await?;
            set_path(&mut document, path, Some(after.clone()));
            if let Some(refused) =
                refused_setup_fragment_key(&fragment_name(targets.extension), &document)
            {
                return Err(SetupError::Write {
                    target: label.clone(),
                    message: format!(
                        "the setup's fragment at this scope holds `{refused}`, which a setup may \
                         not write, so the fragment is left out of the configuration"
                    ),
                });
            }
        }
        targets.write_own(&target, Some(after.clone()), &label).await?;
        Ok::<_, SetupError>(before)
    };
    let before = match attempt.await {
        Ok(before) => before,
        Err(error @ SetupError::Write { .. }) => {
            // The failure rule: stop the plan, revert what it applied, tell.
            let revert = revert_plan(targets, plan, SetupPlanState::Failed).await?;
            return Ok(Ok(ApplyOutcome::Failed {
                error: error.to_string(),
                revert,
            }));
        }
        Err(other) => return Err(other),
    };
    let record = SetupRecordRow {
        plan_id: plan.plan_id.clone(),
        op_index: next as i64,
        operation: serde_json::to_string(operation).unwrap_or_default(),
        target: label,
        before_value: before.as_ref().map(|v| v.to_string()),
        after_value: after.to_string(),
        applied_at: String::new(),
        reverted_at: None,
        left_reason: None,
    };
    store.record_applied(targets.org, &record).await?;
    let done = next + 1 == operations.len();
    if done {
        store
            .transition(
                targets.org,
                &plan.plan_id,
                SetupPlanState::Approved,
                SetupPlanState::Applied,
            )
            .await?;
    }
    let saved = store.records(targets.org, &plan.plan_id).await?;
    let view = saved
        .iter()
        .find(|r| r.op_index == next as i64)
        .map(RecordView::of)
        .ok_or_else(|| SetupError::Invalid("the record just written is missing".into()))?;
    Ok(Ok(ApplyOutcome::Applied { record: view, done }))
}

/// Revert every applied, unreverted record of `plan` in reverse order, each
/// only while its target still holds the after-value, and move the plan to
/// `to` (from whichever state it is in).
pub async fn revert_plan(
    targets: &SetupTargets<'_>,
    plan: &SetupPlanRow,
    to: SetupPlanState,
) -> Result<RevertReport, SetupError> {
    let store = ExtensionSetupStore::for_database(targets.db);
    let operations = operations_of(plan)?;
    let mut report = RevertReport::default();
    let records = store.records(targets.org, &plan.plan_id).await?;
    for record in records.iter().rev().filter(|r| r.reverted_at.is_none()) {
        let Some(operation) = operations.get(record.op_index as usize) else {
            continue;
        };
        let (target, _) = target_of(targets.extension, operation, targets.state_root);
        let after: Value = serde_json::from_str(&record.after_value).unwrap_or(Value::Null);
        let found = targets.own(&target).await?;
        if found.as_ref() != Some(&after) {
            let reason = "changed since setup applied it".to_string();
            store
                .mark_reverted(targets.org, &plan.plan_id, record.op_index, Some(&reason))
                .await?;
            report.left.push(LeftOperation {
                target: record.target.clone(),
                expected: after,
                found,
                reason,
            });
            continue;
        }
        // A fragment key is removed (the layer's earlier value shows again);
        // a file is restored to its earlier contents, or deleted.
        let restore = match &target {
            Target::Fragment { .. } => None,
            Target::File(_) => {
                record.before_value.as_deref().and_then(|b| serde_json::from_str(b).ok())
            }
        };
        targets.write_own(&target, restore, &record.target).await?;
        store.mark_reverted(targets.org, &plan.plan_id, record.op_index, None).await?;
        report.reverted.push(record.target.clone());
    }
    let current = store
        .plan(targets.org, &plan.plan_id)
        .await?
        .map(|p| p.state)
        .unwrap_or(plan.state);
    if current != to {
        store.transition(targets.org, &plan.plan_id, current, to).await?;
    }
    Ok(report)
}

/// Revert every plan of an Extension that still has applied operations (on
/// removal, disable, or an update that drops `[setup]`).
pub async fn revert_extension(
    targets: &SetupTargets<'_>,
    to: SetupPlanState,
) -> Result<RevertReport, SetupError> {
    let store = ExtensionSetupStore::for_database(targets.db);
    let mut total = RevertReport::default();
    for plan in store.plans(targets.org, targets.extension).await? {
        if matches!(
            plan.state,
            SetupPlanState::Approved | SetupPlanState::Applied
        ) {
            let report = revert_plan(targets, &plan, to).await?;
            total.reverted.extend(report.reverted);
            total.left.extend(report.left);
        }
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn p(path: &[&str]) -> Vec<String> {
        path.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn paths_are_set_and_removed_with_their_empty_parents() {
        let mut doc = json!({"keep": 1});
        set_path(&mut doc, &p(&["toy", "room"]), Some(json!("kitchen")));
        set_path(
            &mut doc,
            &p(&["execution-profiles", "ext:toy/lesson"]),
            Some(json!({"agent": "x"})),
        );
        assert_eq!(
            get_path(&doc, &p(&["toy", "room"])),
            Some(&json!("kitchen"))
        );
        assert_eq!(
            get_path(&doc, &p(&["execution-profiles", "ext:toy/lesson", "agent"])),
            Some(&json!("x"))
        );
        set_path(&mut doc, &p(&["toy", "room"]), None);
        set_path(
            &mut doc,
            &p(&["execution-profiles", "ext:toy/lesson"]),
            None,
        );
        assert_eq!(doc, json!({"keep": 1}));
        // Removing what is not there changes nothing.
        set_path(&mut doc, &p(&["absent", "key"]), None);
        assert_eq!(doc, json!({"keep": 1}));
    }

    #[test]
    fn a_state_file_is_written_restored_and_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a/b.md");
        assert_eq!(read_file(&file).unwrap(), None);
        write_file(&file, Some(&json!("one"))).unwrap();
        assert_eq!(read_file(&file).unwrap(), Some(json!("one")));
        write_file(&file, None).unwrap();
        assert_eq!(read_file(&file).unwrap(), None);
        write_file(&file, None).unwrap();
        assert!(write_file(&file, Some(&json!(1))).is_err(), "only text");
    }

    /// The manifest of the Extension `toy`, declaring the string option
    /// `option`.
    fn toy_declaring(option: &str) -> ah_extensions::ExtensionManifest {
        toml::from_str(&format!(
            "name = \"toy\"\nversion = \"1.0.0\"\ndescription = \"toy\"\n\n\
             [[options]]\nkey = \"{option}\"\ntype = \"string\"\n"
        ))
        .expect("the toy manifest parses")
    }

    /// A plan `id` of `toy` in `org-1` of the one operation `op`, stored and
    /// approved.
    async fn approved_plan(
        store: &ExtensionSetupStore<'_>,
        id: &str,
        op: SetupOperation,
    ) -> SetupPlanRow {
        let row = SetupPlanRow {
            plan_id: id.into(),
            org_id: "org-1".into(),
            extension: "toy".into(),
            operations: serde_json::to_string(&[op]).unwrap(),
            plan_hash: "h".repeat(64),
            approval_request_id: None,
            state: SetupPlanState::Pending,
            requested_by: "extension-setup:toy".into(),
            created_at: String::new(),
            updated_at: String::new(),
        };
        store.create_plan(&row).await.unwrap();
        assert!(
            store
                .transition(
                    "org-1",
                    id,
                    SetupPlanState::Pending,
                    SetupPlanState::Approved
                )
                .await
                .unwrap()
        );
        store.plan("org-1", id).await.unwrap().expect("stored")
    }

    /// An approved plan that lists a key a setup may not write fails when it is
    /// applied: it writes nothing and ends `failed`. The same plan with an
    /// option the manifest declares applies.
    #[tokio::test]
    async fn an_approved_plan_holding_a_refused_key_is_not_applied() {
        let db = Database::open_in_memory().await.expect("open in-memory db");
        let dir = tempfile::tempdir().unwrap();
        let targets = SetupTargets {
            db: &db,
            org: "org-1",
            extension: "toy",
            state_root: dir.path(),
        };
        let store = ExtensionSetupStore::for_database(&db);
        let manifest = toy_declaring("classification");
        let key_op = |key: &str| SetupOperation::ConfigKey {
            scope: SetupScope::Workspace,
            scope_key: "ws-1".into(),
            key: key.into(),
            value: json!("open-source"),
        };

        let refused = key_op("repositories.x.llm-policy.classification");
        let plan = approved_plan(&store, "setup-refused", refused.clone()).await;
        let outcome = apply_next(&targets, Ok(&manifest), &plan, &refused).await.unwrap();
        assert!(
            matches!(&outcome, Ok(ApplyOutcome::Failed { error, revert })
                if error == "operation 0: a setup may not write \
                    `repositories.x.llm-policy.classification`: a setup writes only an option \
                    its manifest declares, `extensions.toy.options.<option>`"
                    && revert.left.is_empty()),
            "{outcome:?}"
        );
        assert_eq!(
            store.plan("org-1", "setup-refused").await.unwrap().expect("stored").state,
            SetupPlanState::Failed
        );
        let (layer, _) = targets
            .fragments()
            .assemble_layer_document("org-1", FragmentScope::Workspace, "ws-1")
            .await
            .unwrap();
        assert_eq!(layer.get("repositories"), None, "nothing written: {layer}");
        assert!(store.records("org-1", "setup-refused").await.unwrap().is_empty());

        // Control: an option the manifest declares is applied, through the same
        // path.
        let ordinary = key_op("extensions.toy.options.classification");
        let plan = approved_plan(&store, "setup-ordinary", ordinary.clone()).await;
        let outcome = apply_next(&targets, Ok(&manifest), &plan, &ordinary).await.unwrap();
        assert!(
            matches!(outcome, Ok(ApplyOutcome::Applied { done: true, .. })),
            "{outcome:?}"
        );
    }

    /// An approved plan stored with an `execution_profile` operation, from before
    /// a plan could no longer hold one, fails when it is applied: it writes
    /// nothing, ends `failed`, and the failure names the profile.
    #[tokio::test]
    async fn an_approved_plan_creating_an_execution_profile_is_not_applied() {
        let db = Database::open_in_memory().await.expect("open in-memory db");
        let dir = tempfile::tempdir().unwrap();
        let targets = SetupTargets {
            db: &db,
            org: "org-1",
            extension: "toy",
            state_root: dir.path(),
        };
        let store = ExtensionSetupStore::for_database(&db);
        let manifest = toy_declaring("classification");
        let profile = SetupOperation::ExecutionProfile {
            id: "lesson".into(),
            profile: json!({"sudo": {"run-as": "root"}}),
        };
        let plan = approved_plan(&store, "setup-profile", profile.clone()).await;
        let outcome = apply_next(&targets, Ok(&manifest), &plan, &profile).await.unwrap();
        assert!(
            matches!(&outcome, Ok(ApplyOutcome::Failed { error, revert })
                if error == "operation 0: a setup may not create the execution profile \
                    `ext:toy/lesson` yet: the hub does not check yet that a profile is \
                    narrower than the install grant"
                    && revert.left.is_empty()),
            "{outcome:?}"
        );
        assert_eq!(
            store.plan("org-1", "setup-profile").await.unwrap().expect("stored").state,
            SetupPlanState::Failed
        );
        let (layer, _) = targets
            .fragments()
            .assemble_layer_document("org-1", FragmentScope::Org, "")
            .await
            .unwrap();
        assert_eq!(
            layer.get("execution-profiles"),
            None,
            "nothing written: {layer}"
        );
        assert!(store.records("org-1", "setup-profile").await.unwrap().is_empty());
    }

    /// An approved plan stored with a protected key, from before a plan could no
    /// longer hold one, fails when it is applied, for a sample of every
    /// security-critical key (`SecurityCriticalKey::ALL`, every seventh) and
    /// the protected tables, as its key and as a table under its first segment:
    /// nothing is written and the plan ends `failed`. A declared option
    /// applies.
    #[tokio::test]
    async fn an_approved_plan_holding_a_protected_key_is_not_applied() {
        use ah_config_types::policy_floor::SecurityCriticalKey;
        let db = Database::open_in_memory().await.expect("open in-memory db");
        let dir = tempfile::tempdir().unwrap();
        let targets = SetupTargets {
            db: &db,
            org: "org-1",
            extension: "toy",
            state_root: dir.path(),
        };
        let store = ExtensionSetupStore::for_database(&db);
        let manifest = toy_declaring("classification");
        let sample: Vec<String> = SecurityCriticalKey::ALL
            .iter()
            .step_by(7)
            .map(|critical| critical.dotted())
            .chain([
                "credentials.account-policy",
                "credentials.routing",
                "repositories.*.llm-policy",
            ])
            .map(|key| key.replace('*', "toy"))
            .collect();
        assert!(sample.len() > 3, "{sample:?}");
        let mut applied = 0usize;
        for (index, key) in sample.iter().enumerate() {
            let (first, rest) = key.split_once('.').unwrap_or((key.as_str(), ""));
            let table = rest.split('.').filter(|segment| !segment.is_empty()).rev().fold(
                json!("x"),
                |inner, segment| {
                    let mut table = serde_json::Map::new();
                    table.insert(segment.to_string(), inner);
                    Value::Object(table)
                },
            );
            for (form, (written, value)) in
                [(key.clone(), json!("x")), (first.to_string(), table)].into_iter().enumerate()
            {
                let op = SetupOperation::ConfigKey {
                    scope: SetupScope::Workspace,
                    scope_key: "ws-1".into(),
                    key: written.clone(),
                    value,
                };
                let id = format!("setup-protected-{index}-{form}");
                let plan = approved_plan(&store, &id, op.clone()).await;
                let outcome = apply_next(&targets, Ok(&manifest), &plan, &op).await.unwrap();
                assert!(
                    matches!(&outcome, Ok(ApplyOutcome::Failed { error, revert })
                        if error.starts_with("operation 0: ") && revert.left.is_empty()),
                    "`{written}` (protected key `{key}`): {outcome:?}"
                );
                assert_eq!(
                    store.plan("org-1", &id).await.unwrap().expect("stored").state,
                    SetupPlanState::Failed,
                    "`{written}`"
                );
                assert!(store.records("org-1", &id).await.unwrap().is_empty());
                applied += 1;
            }
        }
        assert_eq!(applied, sample.len() * 2);
        let (layer, _) = targets
            .fragments()
            .assemble_layer_document("org-1", FragmentScope::Workspace, "ws-1")
            .await
            .unwrap();
        assert!(
            layer.as_object().is_none_or(|table| table.is_empty()),
            "nothing written: {layer}"
        );

        // Control: a declared option is applied, through the same path.
        let ordinary = SetupOperation::ConfigKey {
            scope: SetupScope::Workspace,
            scope_key: "ws-1".into(),
            key: "extensions.toy.options.classification".into(),
            value: json!("open-source"),
        };
        let plan = approved_plan(&store, "setup-protected-control", ordinary.clone()).await;
        let outcome = apply_next(&targets, Ok(&manifest), &plan, &ordinary).await.unwrap();
        assert!(
            matches!(outcome, Ok(ApplyOutcome::Applied { done: true, .. })),
            "{outcome:?}"
        );
    }

    /// An option another fragment at the scope already holds (the user's own
    /// `extensions` fragment) is not written beside it: the operation fails
    /// under the failure rule, the plan ends `failed`, and the user's value
    /// stands. The same option elsewhere is applied.
    #[tokio::test]
    async fn an_option_another_fragment_holds_fails_the_plan() {
        let db = Database::open_in_memory().await.expect("open in-memory db");
        let dir = tempfile::tempdir().unwrap();
        let targets = SetupTargets {
            db: &db,
            org: "org-1",
            extension: "toy",
            state_root: dir.path(),
        };
        let manifest = toy_declaring("room");
        let users = serde_json::json!({"extensions": {"toy": {"options": {"room": "attic"}}}});
        targets
            .fragments()
            .upsert_fragment(
                "org-1",
                &NewConfigFragment {
                    scope: FragmentScope::Workspace,
                    scope_key: "ws-1".into(),
                    fragment_name: "extensions".into(),
                    document: users.clone(),
                    enforced: Vec::new(),
                    updated_by: None,
                },
            )
            .await
            .unwrap();
        let store = ExtensionSetupStore::for_database(&db);
        let room_in = |scope_key: &str| SetupOperation::ConfigKey {
            scope: SetupScope::Workspace,
            scope_key: scope_key.into(),
            key: "extensions.toy.options.room".into(),
            value: json!("kitchen"),
        };

        let held = room_in("ws-1");
        let plan = approved_plan(&store, "setup-held", held.clone()).await;
        let outcome = apply_next(&targets, Ok(&manifest), &plan, &held).await.unwrap();
        assert!(
            matches!(&outcome, Ok(ApplyOutcome::Failed { error, revert })
                if error == "writing config workspace ws-1: extensions.toy.options.room: \
                    another fragment at this scope holds this key"
                    && revert.left.is_empty()),
            "{outcome:?}"
        );
        assert_eq!(
            store.plan("org-1", "setup-held").await.unwrap().expect("stored").state,
            SetupPlanState::Failed
        );
        let (layer, _) = targets
            .fragments()
            .assemble_layer_document("org-1", FragmentScope::Workspace, "ws-1")
            .await
            .unwrap();
        assert_eq!(layer, users, "the user's value stands, nothing beside it");
        assert!(
            targets
                .fragments()
                .get_fragment(
                    "org-1",
                    FragmentScope::Workspace,
                    "ws-1",
                    "extension-setup:toy"
                )
                .await
                .unwrap()
                .is_none_or(|fragment| get_path(&fragment.document, &p(&["extensions"])).is_none()),
            "the setup's fragment holds no option"
        );

        // Control: the same option in a workspace where no fragment holds it.
        let free = room_in("ws-2");
        let plan = approved_plan(&store, "setup-free", free.clone()).await;
        let outcome = apply_next(&targets, Ok(&manifest), &plan, &free).await.unwrap();
        assert!(
            matches!(outcome, Ok(ApplyOutcome::Applied { done: true, .. })),
            "{outcome:?}"
        );
    }

    /// An operation fails and names the key when the setup's fragment at its
    /// scope holds a key a setup may not write: the configuration leaves that
    /// fragment out, so the write would answer "applied" for a value nothing
    /// reads. The fragment is left as it was; the same operation applies where
    /// the setup's fragment holds none.
    #[tokio::test]
    async fn an_operation_into_a_fragment_the_configuration_leaves_out_fails() {
        let db = Database::open_in_memory().await.expect("open in-memory db");
        let dir = tempfile::tempdir().unwrap();
        let targets = SetupTargets {
            db: &db,
            org: "org-1",
            extension: "toy",
            state_root: dir.path(),
        };
        let manifest = toy_declaring("room");
        let stale = json!({"toy": {"room": "attic"}});
        targets
            .fragments()
            .upsert_fragment(
                "org-1",
                &NewConfigFragment {
                    scope: FragmentScope::Workspace,
                    scope_key: "ws-1".into(),
                    fragment_name: "extension-setup:toy".into(),
                    document: stale.clone(),
                    enforced: Vec::new(),
                    updated_by: None,
                },
            )
            .await
            .unwrap();
        let store = ExtensionSetupStore::for_database(&db);
        let room_in = |scope_key: &str| SetupOperation::ConfigKey {
            scope: SetupScope::Workspace,
            scope_key: scope_key.into(),
            key: "extensions.toy.options.room".into(),
            value: json!("kitchen"),
        };

        let left_out = room_in("ws-1");
        let plan = approved_plan(&store, "setup-left-out", left_out.clone()).await;
        let outcome = apply_next(&targets, Ok(&manifest), &plan, &left_out).await.unwrap();
        assert!(
            matches!(&outcome, Ok(ApplyOutcome::Failed { error, revert })
                if error == "writing config workspace ws-1: extensions.toy.options.room: the \
                    setup's fragment at this scope holds `toy`, which a setup may not write, so \
                    the fragment is left out of the configuration"
                    && revert.left.is_empty()),
            "{outcome:?}"
        );
        assert_eq!(
            store.plan("org-1", "setup-left-out").await.unwrap().expect("stored").state,
            SetupPlanState::Failed
        );
        assert_eq!(
            targets
                .fragments()
                .get_fragment(
                    "org-1",
                    FragmentScope::Workspace,
                    "ws-1",
                    "extension-setup:toy"
                )
                .await
                .unwrap()
                .map(|fragment| fragment.document),
            Some(stale),
            "nothing is written into the fragment"
        );

        // Control: the same operation where the setup's fragment is clean.
        let clean = room_in("ws-2");
        let plan = approved_plan(&store, "setup-clean", clean.clone()).await;
        let outcome = apply_next(&targets, Ok(&manifest), &plan, &clean).await.unwrap();
        assert!(
            matches!(outcome, Ok(ApplyOutcome::Applied { done: true, .. })),
            "{outcome:?}"
        );
    }

    /// A re-run writes over the setup's own earlier value; once the user has
    /// set the option in their own fragment at the scope, a re-run fails
    /// although the setup's fragment still holds the key. The user's value
    /// stands, and the setup's earlier value is left as it was.
    #[tokio::test]
    async fn a_rerun_over_an_option_the_user_set_since_fails() {
        let db = Database::open_in_memory().await.expect("open in-memory db");
        let dir = tempfile::tempdir().unwrap();
        let targets = SetupTargets {
            db: &db,
            org: "org-1",
            extension: "toy",
            state_root: dir.path(),
        };
        let manifest = toy_declaring("room");
        let store = ExtensionSetupStore::for_database(&db);
        let room = |value: &str| SetupOperation::ConfigKey {
            scope: SetupScope::Workspace,
            scope_key: "ws-1".into(),
            key: "extensions.toy.options.room".into(),
            value: json!(value),
        };
        /// The option `room` in workspace `ws-1`'s layer, as the user sees it.
        async fn layer_room(targets: &SetupTargets<'_>) -> Option<Value> {
            let (layer, _) = targets
                .fragments()
                .assemble_layer_document("org-1", FragmentScope::Workspace, "ws-1")
                .await
                .unwrap();
            get_path(&layer, &p(&["extensions", "toy", "options", "room"])).cloned()
        }

        for (id, value) in [("setup-first", "kitchen"), ("setup-again", "study")] {
            let op = room(value);
            let plan = approved_plan(&store, id, op.clone()).await;
            let outcome = apply_next(&targets, Ok(&manifest), &plan, &op).await.unwrap();
            assert!(
                matches!(outcome, Ok(ApplyOutcome::Applied { done: true, .. })),
                "{id}: {outcome:?}"
            );
        }
        assert_eq!(
            layer_room(&targets).await,
            Some(json!("study")),
            "the re-run's value"
        );

        let users = json!({"extensions": {"toy": {"options": {"room": "attic"}}}});
        targets
            .fragments()
            .upsert_fragment(
                "org-1",
                &NewConfigFragment {
                    scope: FragmentScope::Workspace,
                    scope_key: "ws-1".into(),
                    fragment_name: "extensions".into(),
                    document: users,
                    enforced: Vec::new(),
                    updated_by: None,
                },
            )
            .await
            .unwrap();
        let op = room("hall");
        let plan = approved_plan(&store, "setup-over-the-user", op.clone()).await;
        let outcome = apply_next(&targets, Ok(&manifest), &plan, &op).await.unwrap();
        assert!(
            matches!(&outcome, Ok(ApplyOutcome::Failed { error, revert })
                if error == "writing config workspace ws-1: extensions.toy.options.room: \
                    another fragment at this scope holds this key"
                    && revert.left.is_empty()),
            "{outcome:?}"
        );
        assert_eq!(
            store.plan("org-1", "setup-over-the-user").await.unwrap().expect("stored").state,
            SetupPlanState::Failed
        );
        let (target, _) = target_of("toy", &op, dir.path());
        assert_eq!(
            targets.own(&target).await.unwrap(),
            Some(json!("study")),
            "the setup's earlier value is left as it was"
        );
        assert_eq!(
            layer_room(&targets).await,
            Some(json!("attic")),
            "the user's value stands"
        );
    }

    /// When the Extension or its `[setup]` is gone, the next operation of an
    /// approved plan fails it like any other failure: the operations it
    /// applied are reverted and the plan ends `failed`.
    #[tokio::test]
    async fn a_plan_whose_setup_is_gone_fails_and_is_reverted() {
        let db = Database::open_in_memory().await.expect("open in-memory db");
        let dir = tempfile::tempdir().unwrap();
        let targets = SetupTargets {
            db: &db,
            org: "org-1",
            extension: "toy",
            state_root: dir.path(),
        };
        let manifest = toy_declaring("room");
        let store = ExtensionSetupStore::for_database(&db);
        let room = SetupOperation::ConfigKey {
            scope: SetupScope::Workspace,
            scope_key: "ws-1".into(),
            key: "extensions.toy.options.room".into(),
            value: json!("kitchen"),
        };
        let notes = SetupOperation::StateFile {
            path: "notes.md".into(),
            contents: "A".into(),
        };
        let row = SetupPlanRow {
            plan_id: "setup-gone".into(),
            org_id: "org-1".into(),
            extension: "toy".into(),
            operations: serde_json::to_string(&[room.clone(), notes.clone()]).unwrap(),
            plan_hash: "h".repeat(64),
            approval_request_id: None,
            state: SetupPlanState::Pending,
            requested_by: "extension-setup:toy".into(),
            created_at: String::new(),
            updated_at: String::new(),
        };
        store.create_plan(&row).await.unwrap();
        assert!(
            store
                .transition(
                    "org-1",
                    "setup-gone",
                    SetupPlanState::Pending,
                    SetupPlanState::Approved
                )
                .await
                .unwrap()
        );
        let plan = store.plan("org-1", "setup-gone").await.unwrap().expect("stored");
        let outcome = apply_next(&targets, Ok(&manifest), &plan, &room).await.unwrap();
        assert!(
            matches!(outcome, Ok(ApplyOutcome::Applied { done: false, .. })),
            "{outcome:?}"
        );

        // The Extension's `[setup]` is gone before the second operation.
        let outcome = apply_next(
            &targets,
            Err("Extension toy declares no [setup]"),
            &plan,
            &notes,
        )
        .await
        .unwrap();
        assert!(
            matches!(&outcome, Ok(ApplyOutcome::Failed { error, revert })
                if error == "Extension toy declares no [setup]"
                    && revert.reverted == ["config workspace ws-1: extensions.toy.options.room"]
                    && revert.left.is_empty()),
            "{outcome:?}"
        );
        assert_eq!(
            store.plan("org-1", "setup-gone").await.unwrap().expect("stored").state,
            SetupPlanState::Failed
        );
        let (layer, _) = targets
            .fragments()
            .assemble_layer_document("org-1", FragmentScope::Workspace, "ws-1")
            .await
            .unwrap();
        assert_eq!(
            get_path(&layer, &p(&["extensions", "toy", "options", "room"])),
            None,
            "the applied option is reverted: {layer}"
        );
        assert!(
            !state_dir(dir.path(), "toy").join("notes.md").exists(),
            "nothing more is written"
        );
    }

    /// The organization's install record decides first: without it the setup
    /// is gone, and the store is not read. With it, the manifest decides: one
    /// without `[setup]` is gone, a missing one is an update in progress, and
    /// one that does not load is reported.
    #[test]
    fn the_install_record_then_the_manifest_decide_the_setup() {
        let mut declaring = toy_declaring("room");
        declaring.setup = Some(ah_extensions::setup::SetupSection {
            prompt: "setup/setup.md".into(),
            execution_profile: None,
        });
        let without = toy_declaring("room");
        let decide =
            |recorded: bool, loaded: Result<Option<ah_extensions::ExtensionManifest>, &str>| {
                setup_now("toy", recorded, move || loaded)
            };

        assert!(
            matches!(decide(true, Ok(Some(declaring))), SetupNow::Declared(m) if m.setup.is_some())
        );
        let unread = setup_now("toy", false, || -> Result<_, String> {
            panic!("the store is not read without an install record")
        });
        assert!(
            matches!(&unread, SetupNow::Gone(why) if why == "Extension toy is not installed"),
            "{unread:?}"
        );
        let no_setup = decide(true, Ok(Some(without)));
        assert!(
            matches!(&no_setup, SetupNow::Gone(why) if why == "Extension toy declares no [setup]"),
            "{no_setup:?}"
        );
        let missing = decide(true, Ok(None));
        assert!(matches!(missing, SetupNow::Missing), "{missing:?}");
        let unloadable = decide(true, Err("bad manifest"));
        assert!(
            matches!(&unloadable, SetupNow::Unloadable(why) if why == "bad manifest"),
            "{unloadable:?}"
        );
    }

    #[test]
    fn targets_are_where_the_spec_says() {
        let root = Path::new("/cfg");
        let (t, v) = target_of(
            "toy",
            &SetupOperation::ExecutionProfile {
                id: "lesson".into(),
                profile: json!({}),
            },
            root,
        );
        assert_eq!(
            t,
            Target::Fragment {
                scope: FragmentScope::Org,
                scope_key: String::new(),
                path: p(&["execution-profiles", "ext:toy/lesson"])
            }
        );
        assert_eq!(v, json!({}));
        let (t, _) = target_of(
            "toy",
            &SetupOperation::StateFile {
                path: "x/y".into(),
                contents: "c".into(),
            },
            root,
        );
        assert_eq!(
            t,
            Target::File(PathBuf::from("/cfg/extension-state/toy/x/y"))
        );
    }
}
