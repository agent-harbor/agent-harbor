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

use ah_extensions::setup::{SetupOperation, SetupScope, profile_name};
use ah_local_db::{
    ConfigFragmentsStore, Database, ExtensionSetupStore, FragmentScope, NewConfigFragment,
    SetupPlanRow, SetupPlanState, SetupRecordRow,
};
use serde::Serialize;
use serde_json::Value;

/// The setup's own configuration fragment for an Extension.
pub fn fragment_name(extension: &str) -> String {
    format!("extension-setup:{extension}")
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
                let mut document = store
                    .get_fragment(self.org, *scope, scope_key, &name)
                    .await?
                    .map_or_else(|| Value::Object(Default::default()), |f| f.document);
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

/// Apply `operation` if it is the approved plan's next unapplied one.
pub async fn apply_next(
    targets: &SetupTargets<'_>,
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
    let operations = operations_of(plan)?;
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
