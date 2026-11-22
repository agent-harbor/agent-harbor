// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests of the workflow-run layer (`workflow_run.rs`) over the task
//! graph scheduler it lowers into (`task_graph.rs`).
//!
//! The run layer and the scheduler are pure, so these tests drive them the
//! way the handler does — step, commit, perform effects — with a SIMULATED
//! operation API standing in for `handlers::operations`: an ensured
//! instance's operation appears `running`, a cancelled one `cancelled`, a
//! preempted one `cancelled` without ever running, and the test settles
//! operations as an executor would. That double is the point of the unit
//! layer: every lowering, budget and gate rule is exercised
//! deterministically and exhaustively here, while
//! `tests/gw_structured_execution.rs` runs the same code against the real
//! operation API, real executors and real restarts.
//!
//! Each simulated commit also round-trips the run and every instance through
//! their database rows (`to_row`/`from_row`), so every step of every test
//! also proves the run decides only from what it stored.

use std::collections::{BTreeMap, HashMap};

use ah_rest_api_contract::workflow::{
    ContractErrorCode, CreateOperationRequest, OperationCaller, OperationStatus, bytes_digest,
};
use ah_rest_api_contract::workflow_run::{
    InstanceFrame, NodeInstanceRecord, NodeInstanceStatus, RunEventKind, WorkflowRunStatus,
    node_instance_id,
};
use serde_json::{Value, json};

use super::*;

const TASK: &str = "task-gw4";

/// A definition compiled by the server's own validator (GW3), with its
/// asset bundle.
fn compile(definition: Value, assets: &[(&str, &str)]) -> (WorkflowDefinition, String) {
    let bundle: BTreeMap<String, Vec<u8>> = assets
        .iter()
        .map(|(path, content)| (path.to_string(), content.as_bytes().to_vec()))
        .collect();
    let compiled = crate::workflow_graph::compile_definition(&definition, Some(&bundle))
        .unwrap_or_else(|error| panic!("the test definition must be valid: {error:?}"));
    (compiled.definition, compiled.digest)
}

fn asset(path: &str, content: &str) -> Value {
    json!({"path": path, "digest": bytes_digest(content.as_bytes())})
}

fn script(id: &str, path: &str) -> Value {
    json!({"kind": "script", "id": id, "asset": path})
}

const STEP: &str = "echo step\n";

/// A run harness: the run layer plus a simulated operation API.
struct Harness {
    run: StoredRun,
    instances: BTreeMap<String, StoredInstance>,
    operations: HashMap<String, OperationView>,
    requests: HashMap<String, CreateOperationRequest>,
    refusals: HashMap<String, ContractError>,
    /// Instances whose next ensure is refused with this error.
    refuse_next: HashMap<String, ContractError>,
    now: chrono::DateTime<chrono::Utc>,
    cost: Option<f64>,
    /// Every operation the simulated API created, in order (duplicates would
    /// show here).
    created: Vec<String>,
}

impl Harness {
    fn new(definition: Value, assets: &[(&str, &str)], input: Value) -> Self {
        let (definition, digest) = compile(definition, assets);
        let now = chrono::DateTime::parse_from_rfc3339("2026-10-26T10:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let mut run = StoredRun::new(
            TASK,
            "k",
            definition,
            digest,
            "sha256:request".into(),
            assets
                .iter()
                .map(|(path, content)| (path.to_string(), content.to_string()))
                .collect(),
            input,
            None,
            Vec::new(),
            OperationCaller {
                role: "manager".into(),
                subject: "manager:task-gw4".into(),
            },
            &now.to_rfc3339(),
        );
        run.stored_revision = Some(1);
        Self {
            run,
            instances: BTreeMap::new(),
            operations: HashMap::new(),
            requests: HashMap::new(),
            refusals: HashMap::new(),
            refuse_next: HashMap::new(),
            now,
            cost: None,
            created: Vec::new(),
        }
    }

    /// One step, committed (and round-tripped through the stored rows), and
    /// its effects performed by the simulated operation API.
    fn step(&mut self) -> StepOutcome {
        let env = StepEnv {
            now: self.now,
            operations: &self.operations,
            refusals: &self.refusals,
            cost_tokens_used: self.cost,
        };
        let outcome = step(&mut self.run, &mut self.instances, &env);
        if outcome.changed {
            self.run.record.revision += 1;
            self.run.stored_revision = Some(self.run.record.revision);
            // The commit, as the store would read it back.
            let row = self.run.to_row().unwrap();
            self.run = StoredRun::from_row(row).unwrap();
            let rows: Vec<_> =
                self.instances.values().map(|instance| instance.to_row(TASK).unwrap()).collect();
            self.instances = rows
                .into_iter()
                .map(|row| {
                    let instance = StoredInstance::from_row(row).unwrap();
                    (instance.node.id.clone(), instance)
                })
                .collect();
        } else {
            assert!(
                self.instances.values().all(|instance| instance.stored_revision.is_some()),
                "an unchanged step materialized nothing"
            );
        }
        self.refusals.clear();
        for id in &outcome.effects.ensure {
            if let Some(refusal) = self.refuse_next.remove(id) {
                self.refusals.insert(id.clone(), refusal);
                continue;
            }
            let instance = &self.instances[id];
            let request = instance.control.request.clone().expect("an admitted request");
            let operation = instance.state.operation_id.clone().expect("an operation id");
            assert_eq!(
                operation,
                ah_rest_api_contract::workflow::operation_id(TASK, request.scope(), request.key()),
                "the recorded operation id is the one the key derives"
            );
            if let Some(existing) = self.requests.get(&operation) {
                // A replay must carry exactly the request first recorded.
                assert_eq!(existing, &request, "a re-ensure replays the same request");
                continue;
            }
            self.requests.insert(operation.clone(), request);
            self.created.push(operation.clone());
            self.operations.insert(
                operation,
                OperationView {
                    status: OperationStatus::Running,
                    result: None,
                    error: None,
                    attempts: 1,
                    session_id: Some(format!("session-{id}")),
                },
            );
        }
        for operation in &outcome.effects.cancel {
            if let Some(view) = self.operations.get_mut(operation) {
                if !view.status.is_terminal() {
                    view.status = OperationStatus::Cancelled;
                    view.error = Some(ContractError::new(
                        ContractErrorCode::Cancelled,
                        "cancelled",
                    ));
                    view.result = None;
                }
            }
        }
        for id in &outcome.effects.preempt {
            let instance = &self.instances[id];
            let operation = instance.state.operation_id.clone().expect("an operation id");
            let view = self.operations.entry(operation).or_insert(OperationView {
                status: OperationStatus::Cancelled,
                result: None,
                error: Some(ContractError::new(
                    ContractErrorCode::Cancelled,
                    "preempted",
                )),
                attempts: 0,
                session_id: None,
            });
            if !view.status.is_terminal() {
                view.status = OperationStatus::Cancelled;
            }
        }
        outcome
    }

    /// Step until nothing changes and nothing is left to perform.
    fn quiesce(&mut self) {
        for _ in 0..64 {
            let outcome = self.step();
            if !outcome.changed
                && outcome.effects.ensure.is_empty()
                && outcome.effects.cancel.is_empty()
                && outcome.effects.preempt.is_empty()
            {
                return;
            }
        }
        panic!("the run never quiesced");
    }

    fn id(&self, node: &str, frames: &[InstanceFrame]) -> String {
        node_instance_id(&self.run.record.id, node, frames)
    }

    fn instance(&self, node: &str, frames: &[InstanceFrame]) -> &StoredInstance {
        let id = self.id(node, frames);
        self.instances
            .get(&id)
            .unwrap_or_else(|| panic!("no instance of {node} in {frames:?}"))
    }

    fn record(&self, node: &str, frames: &[InstanceFrame]) -> NodeInstanceRecord {
        self.instance(node, frames).record()
    }

    fn has(&self, node: &str, frames: &[InstanceFrame]) -> bool {
        self.instances.contains_key(&self.id(node, frames))
    }

    fn status(&self, node: &str, frames: &[InstanceFrame]) -> NodeInstanceStatus {
        self.record(node, frames).status
    }

    /// Whether `node` in `frames` was ever admitted (its operation id
    /// recorded).
    fn admitted_at(&self, node: &str, frames: &[InstanceFrame]) -> bool {
        self.has(node, frames) && self.record(node, frames).operation_id.is_some()
    }

    fn operation_of(&self, node: &str, frames: &[InstanceFrame]) -> String {
        self.record(node, frames)
            .operation_id
            .unwrap_or_else(|| panic!("{node} was not admitted"))
    }

    /// Set the simulated operation of `node` to `status` without stepping.
    fn report(
        &mut self,
        node: &str,
        frames: &[InstanceFrame],
        status: OperationStatus,
        result: Option<Value>,
    ) {
        let operation = self.operation_of(node, frames);
        let view = self.operations.get_mut(&operation).expect("the operation exists");
        view.status = status;
        view.result = result;
        view.error = (status != OperationStatus::Succeeded && status != OperationStatus::Running)
            .then(|| ContractError::new(ContractErrorCode::ExecutionFailed, "it failed"));
    }

    /// Settle the operation of `node` in `frames` as an executor would.
    fn settle(
        &mut self,
        node: &str,
        frames: &[InstanceFrame],
        status: OperationStatus,
        result: Option<Value>,
    ) {
        self.report(node, frames, status, result);
        self.quiesce();
    }

    fn succeed(&mut self, node: &str, frames: &[InstanceFrame], result: Value) {
        self.settle(node, frames, OperationStatus::Succeeded, Some(result));
    }

    /// The paths of the operation instances in flight (admitted, running).
    fn admitted(&self) -> Vec<String> {
        let mut ids: Vec<(String, String)> = self
            .instances
            .values()
            .map(StoredInstance::record)
            .filter(|record| record.status == NodeInstanceStatus::Running)
            .filter(|record| record.operation_id.is_some())
            .map(|record| (record.node_id.clone(), record.path.clone()))
            .collect();
        ids.sort();
        ids.into_iter().map(|(_, path)| path).collect()
    }
}

fn iteration(node: &str, iteration: u32) -> InstanceFrame {
    InstanceFrame::Iteration {
        node: node.into(),
        iteration,
    }
}

fn item(node: &str, key: &str) -> InstanceFrame {
    InstanceFrame::Item {
        node: node.into(),
        key: key.into(),
    }
}

/// The scheduler node id of a control node's router.
fn router(node: &str, part: RouterPart) -> String {
    instance_key(node, Some(part))
}

// ---------------------------------------------------------------------------
// Lowering into the scheduler
// ---------------------------------------------------------------------------

#[test]
fn a_sequence_admits_each_step_only_after_the_previous_one_succeeded() {
    let definition = json!({
        "id": "seq", "schemaVersion": 1,
        "assets": [asset("s.sh", STEP)],
        "body": {"kind": "sequence", "id": "root", "steps": [
            script("a", "s.sh"), script("b", "s.sh"), script("c", "s.sh")
        ]},
        "output": {"op": "ref", "path": "c.value"}
    });
    let mut h = Harness::new(definition, &[("s.sh", STEP)], json!({}));
    h.quiesce();
    assert_eq!(h.admitted(), vec!["a".to_string()]);
    // The round is one scheduler document: b exists, depending on a, and the
    // scheduler does not admit it before a succeeded.
    assert_eq!(h.status("b", &[]), NodeInstanceStatus::Pending);
    assert!(!h.admitted_at("b", &[]));
    assert_eq!(h.instance("b", &[]).node.depends_on, vec![h.id("a", &[])]);
    h.succeed("a", &[], json!({"value": 1}));
    assert_eq!(h.admitted(), vec!["b".to_string()]);
    h.succeed("b", &[], json!({"value": 2}));
    h.succeed("c", &[], json!({"value": 3}));
    assert_eq!(h.run.record.status, WorkflowRunStatus::Succeeded);
    assert_eq!(h.run.record.output, Some(json!(3)));
    assert_eq!(h.created.len(), 3, "each step ran exactly once");
    // Every operation is scoped to the run and its pinned revision.
    for request in h.requests.values() {
        assert_eq!(
            request.scope().run_id.as_deref(),
            Some(h.run.record.id.as_str())
        );
        assert_eq!(
            request.scope().definition_revision.as_deref(),
            Some(h.run.record.definition_digest.as_str())
        );
    }
    // Every instance is a node of the scheduler's versioned union.
    for instance in h.instances.values() {
        assert!(instance.node.extended.is_some(), "{:?}", instance.node);
    }
    // A settled run takes no further step.
    assert_eq!(h.step(), StepOutcome::default());
}

#[test]
fn a_restarted_run_reconstructs_its_position_and_repeats_no_effect() {
    let definition = json!({
        "id": "seq", "schemaVersion": 1,
        "assets": [asset("s.sh", STEP)],
        "body": {"kind": "sequence", "id": "root", "steps": [
            script("a", "s.sh"), script("b", "s.sh")
        ]}
    });
    let mut h = Harness::new(definition, &[("s.sh", STEP)], json!({}));
    h.quiesce();
    let before = h.instances.clone();
    // A replica that read the same rows: nothing to decide, nothing to start.
    let outcome = h.step();
    assert!(!outcome.changed, "{outcome:?}");
    assert!(outcome.effects.ensure.is_empty());
    assert_eq!(h.instances, before);
    // A replica that stopped after committing the admission but before
    // creating the operation: the next step asks for the SAME operation.
    let a = h.operation_of("a", &[]);
    h.operations.remove(&a);
    h.requests.remove(&a);
    let outcome = h.step();
    assert_eq!(outcome.effects.ensure, vec![h.id("a", &[])]);
    assert!(
        !outcome.changed,
        "re-creating the operation is not a new decision"
    );
    assert_eq!(
        h.created,
        vec![a.clone(), a],
        "the same operation id both times"
    );
}

#[test]
fn a_condition_records_its_branch_and_never_reads_unknown_as_false() {
    let definition = json!({
        "id": "cond", "schemaVersion": 1,
        "assets": [asset("s.sh", STEP)],
        "body": {"kind": "sequence", "id": "root", "steps": [
            script("probe", "s.sh"),
            {"kind": "condition", "id": "check",
             "test": {"op": "eq", "left": {"op": "ref", "path": "probe.ok"},
                      "right": {"op": "literal", "value": true}},
             "whenTrue": script("yes", "s.sh"),
             "whenFalse": script("no", "s.sh")}
        ]}
    });
    let test = router("check", RouterPart::Test);
    // Known true: whenTrue only; whenFalse is skipped, never run.
    let mut h = Harness::new(definition.clone(), &[("s.sh", STEP)], json!({}));
    h.quiesce();
    h.succeed("probe", &[], json!({"ok": true}));
    assert!(h.admitted_at("yes", &[]));
    assert_eq!(h.status("no", &[]), NodeInstanceStatus::Skipped);
    assert!(!h.admitted_at("no", &[]));
    assert_eq!(
        h.record(&test, &[]).decision,
        Some(json!({"test": true, "branch": "yes"}))
    );
    assert_eq!(h.record(&test, &[]).kind, ROUTER_KIND);
    assert_eq!(h.record(&test, &[]).node_id, "check");
    h.succeed("yes", &[], json!({}));
    assert_eq!(h.status("check", &[]), NodeInstanceStatus::Succeeded);
    assert_eq!(h.run.record.status, WorkflowRunStatus::Succeeded);

    // Known false: whenFalse only.
    let mut h = Harness::new(definition.clone(), &[("s.sh", STEP)], json!({}));
    h.quiesce();
    h.succeed("probe", &[], json!({"ok": false}));
    assert!(h.admitted_at("no", &[]));
    assert_eq!(h.status("yes", &[]), NodeInstanceStatus::Skipped);

    // Unknown (the field is missing): the condition BLOCKS; neither branch
    // is ever admitted, and whenFalse is not selected.
    let mut h = Harness::new(definition, &[("s.sh", STEP)], json!({}));
    h.quiesce();
    h.succeed("probe", &[], json!({}));
    assert_eq!(h.status(&test, &[]), NodeInstanceStatus::Blocked);
    assert_eq!(h.status("check", &[]), NodeInstanceStatus::Running);
    assert!(!h.admitted_at("no", &[]) && !h.admitted_at("yes", &[]));
    assert_eq!(h.status("no", &[]), NodeInstanceStatus::Pending);
    assert_eq!(h.run.record.status, WorkflowRunStatus::Blocked);
    assert_eq!(
        h.run.record.blockers[0].code,
        ContractErrorCode::ConditionUnknown
    );
    assert_eq!(h.run.record.blockers[0].node_id.as_deref(), Some("check"));
    // Stepping again decides nothing more.
    assert!(!h.step().changed);
}

#[test]
fn an_all_join_failing_on_a_failed_branch_cancels_the_rest_and_fails_the_run() {
    let definition = json!({
        "id": "par", "schemaVersion": 1,
        "body": {"kind": "parallel", "id": "fan", "join": {"mode": "all"}, "branches": [
            {"kind": "wait", "id": "w1", "until": {"on": "event", "event": "one"}},
            {"kind": "wait", "id": "w2", "until": {"on": "event", "event": "two"}},
            {"kind": "wait", "id": "w3", "until": {"on": "event", "event": "three"}}
        ]}
    });
    let mut h = Harness::new(definition, &[], json!({}));
    h.quiesce();
    assert_eq!(h.admitted().len(), 3);
    h.settle("w1", &[], OperationStatus::Failed, None);
    assert_eq!(h.status("fan", &[]), NodeInstanceStatus::Failed);
    // The branches still in flight can no longer change the join: cancelled.
    assert_eq!(h.status("w2", &[]), NodeInstanceStatus::Cancelled);
    assert_eq!(h.status("w3", &[]), NodeInstanceStatus::Cancelled);
    assert_eq!(h.run.record.status, WorkflowRunStatus::Failed);
    assert_eq!(h.created.len(), 3);
    assert_eq!(
        h.record("fan", &[]).decision.as_ref().unwrap()["failed"],
        json!(["w1"])
    );
}

#[test]
fn an_any_join_succeeds_on_the_first_success_and_settles_only_after_cancelling_the_rest() {
    let definition = json!({
        "id": "any", "schemaVersion": 1,
        "body": {"kind": "parallel", "id": "race", "join": {"mode": "any"}, "branches": [
            {"kind": "wait", "id": "fast", "until": {"on": "event", "event": "fast"}},
            {"kind": "wait", "id": "slow", "until": {"on": "event", "event": "slow"}}
        ]}
    });
    let mut h = Harness::new(definition, &[], json!({}));
    h.quiesce();
    assert_eq!(h.admitted().len(), 2);
    let slow = h.operation_of("slow", &[]);
    // Succeed `fast` but keep the simulated cancel from landing at once, so
    // the run is seen waiting for its in-flight branch.
    h.report("fast", &[], OperationStatus::Succeeded, Some(json!({})));
    let env_operations = h.operations.clone();
    let env = StepEnv {
        now: h.now,
        operations: &env_operations,
        refusals: &h.refusals,
        cost_tokens_used: None,
    };
    let outcome = step(&mut h.run, &mut h.instances, &env);
    assert!(outcome.effects.cancel.contains(&slow), "{outcome:?}");
    assert_eq!(h.status("race", &[]), NodeInstanceStatus::Succeeded);
    assert_eq!(
        h.run.record.status,
        WorkflowRunStatus::Running,
        "a run with an operation still being cancelled is not over"
    );
    h.run.record.revision += 1;
    h.run.stored_revision = Some(h.run.record.revision);
    h.quiesce();
    assert_eq!(h.status("slow", &[]), NodeInstanceStatus::Cancelled);
    assert_eq!(h.run.record.status, WorkflowRunStatus::Succeeded);
}

#[test]
fn a_quorum_join_that_excludes_failures_fails_only_when_the_count_is_out_of_reach() {
    let definition = json!({
        "id": "quorum", "schemaVersion": 1,
        "body": {"kind": "parallel", "id": "q",
                 "join": {"mode": "quorum", "count": 2, "onFailed": "exclude"},
                 "branches": [
            {"kind": "wait", "id": "a", "until": {"on": "event", "event": "a"}},
            {"kind": "wait", "id": "b", "until": {"on": "event", "event": "b"}},
            {"kind": "wait", "id": "c", "until": {"on": "event", "event": "c"}}
        ]}
    });
    let mut h = Harness::new(definition.clone(), &[], json!({}));
    h.quiesce();
    h.settle("a", &[], OperationStatus::Failed, None);
    assert_eq!(
        h.status("q", &[]),
        NodeInstanceStatus::Running,
        "two can still succeed"
    );
    h.succeed("b", &[], json!({}));
    h.succeed("c", &[], json!({}));
    assert_eq!(h.run.record.status, WorkflowRunStatus::Succeeded);
    assert_eq!(
        h.record("q", &[]).decision.as_ref().unwrap()["failed"],
        json!(["a"])
    );

    let mut h = Harness::new(definition, &[], json!({}));
    h.quiesce();
    h.settle("a", &[], OperationStatus::Failed, None);
    h.settle("b", &[], OperationStatus::Cancelled, None);
    assert_eq!(
        h.status("q", &[]),
        NodeInstanceStatus::Failed,
        "one success left is too few"
    );
    assert_eq!(h.status("c", &[]), NodeInstanceStatus::Cancelled);
    assert_eq!(h.run.record.status, WorkflowRunStatus::Failed);
}

#[test]
fn a_failed_step_skips_the_rest_of_its_sequence_and_an_exclude_join_absorbs_it() {
    let definition = json!({
        "id": "skip", "schemaVersion": 1,
        "body": {"kind": "parallel", "id": "fan",
                 "join": {"mode": "all", "onFailed": "exclude"}, "branches": [
            {"kind": "sequence", "id": "left", "steps": [
                {"kind": "wait", "id": "l1", "until": {"on": "event", "event": "l1"}},
                {"kind": "wait", "id": "l2", "until": {"on": "event", "event": "l2"}}
            ]},
            {"kind": "wait", "id": "right", "until": {"on": "event", "event": "r"}}
        ]}
    });
    let mut h = Harness::new(definition, &[], json!({}));
    h.quiesce();
    h.settle("l1", &[], OperationStatus::Failed, None);
    // The step after a failed one never runs: skipped, with the reason.
    assert_eq!(h.status("l2", &[]), NodeInstanceStatus::Skipped);
    assert!(!h.admitted_at("l2", &[]));
    assert!(
        h.record("l2", &[]).error.unwrap().detail.contains("'l1' ended failed"),
        "the skip names its cause"
    );
    assert_eq!(h.status("left", &[]), NodeInstanceStatus::Failed);
    // The exclude join leaves the failed branch out and waits for the rest.
    assert_eq!(h.status("fan", &[]), NodeInstanceStatus::Running);
    h.succeed("right", &[], json!({}));
    assert_eq!(h.status("fan", &[]), NodeInstanceStatus::Succeeded);
    assert_eq!(h.run.record.status, WorkflowRunStatus::Succeeded);
}

#[test]
fn a_for_each_keys_its_items_bounds_its_concurrency_and_binds_its_variable() {
    let definition = json!({
        "id": "each", "schemaVersion": 1,
        "inputSchema": {"type": "object", "properties": {"targets": {"type": "array",
            "items": {"type": "object", "properties": {"name": {"type": "string"}}}}}},
        "policies": {"resources": {"maxConcurrency": 2}},
        "body": {"kind": "forEach", "id": "each", "items": {"op": "ref", "path": "input.targets"},
                 "as": "target", "itemKey": "name", "maxConcurrency": 2,
                 "body": {"kind": "wait", "id": "hold",
                          "until": {"on": "event", "event": "done",
                                    "correlation": {"op": "ref", "path": "target.name"}}}}
    });
    let input = json!({"targets": [{"name": "api"}, {"name": "web"}, {"name": "db"}]});
    let mut h = Harness::new(definition, &[], input);
    h.quiesce();
    assert_eq!(
        h.admitted(),
        vec!["each{api}/hold".to_string(), "each{web}/hold".to_string()]
    );
    // The third item waits for a slot: its body depends on the first item's.
    assert!(!h.admitted_at("hold", &[item("each", "db")]));
    assert!(
        h.instance("hold", &[item("each", "db")])
            .node
            .depends_on
            .contains(&h.id("hold", &[item("each", "api")]))
    );
    let items = h.record(&router("each", RouterPart::Items), &[]).decision.unwrap();
    assert_eq!(
        items["items"][2],
        json!({"key": "db", "value": {"name": "db"}})
    );
    // The loop variable reached the wait's correlation.
    let request = h.instance("hold", &[item("each", "web")]).control.request.clone().unwrap();
    let CreateOperationRequest::Wait(wait) = request else {
        panic!("a wait")
    };
    assert_eq!(
        wait.until,
        ah_rest_api_contract::workflow::WaitUntil::Event {
            event: "done".into(),
            correlation: Some("web".into())
        }
    );
    h.succeed("hold", &[item("each", "api")], json!({}));
    assert!(h.admitted_at("hold", &[item("each", "db")]));
    h.succeed("hold", &[item("each", "web")], json!({}));
    h.succeed("hold", &[item("each", "db")], json!({}));
    assert_eq!(h.run.record.status, WorkflowRunStatus::Succeeded);
    // Item instances carry their key.
    assert_eq!(
        h.record("hold", &[item("each", "db")]).item_key.as_deref(),
        Some("db")
    );
}

#[test]
fn a_for_each_refuses_items_without_unique_keys() {
    let definition = json!({
        "id": "each", "schemaVersion": 1,
        "body": {"kind": "forEach", "id": "each", "items": {"op": "ref", "path": "input.list"},
                 "as": "x", "itemKey": "id", "maxConcurrency": 1,
                 "body": {"kind": "wait", "id": "w", "until": {"on": "event", "event": "e"}}}
    });
    let mut h = Harness::new(
        definition.clone(),
        &[],
        json!({"list": [{"id": 1}, {"id": 1}]}),
    );
    h.quiesce();
    assert_eq!(h.status("each", &[]), NodeInstanceStatus::Failed);
    assert_eq!(h.run.record.status, WorkflowRunStatus::Failed);
    assert_eq!(
        h.run.record.error.clone().unwrap().error,
        ContractErrorCode::InvalidOperation
    );
    assert!(
        h.created.is_empty(),
        "nothing ran for a for-each whose items are ambiguous"
    );
    let mut h = Harness::new(definition, &[], json!({"list": [{"name": "no id"}]}));
    h.quiesce();
    assert_eq!(h.run.record.status, WorkflowRunStatus::Failed);
}

#[test]
fn unknown_for_each_items_block_and_run_nothing() {
    let definition = json!({
        "id": "each", "schemaVersion": 1,
        "body": {"kind": "forEach", "id": "each", "items": {"op": "ref", "path": "input.list"},
                 "as": "x", "itemKey": "id", "maxConcurrency": 1,
                 "body": {"kind": "wait", "id": "w", "until": {"on": "event", "event": "e"}}}
    });
    // `input.list` is missing: the items are UNKNOWN, not an empty list.
    let mut h = Harness::new(definition, &[], json!({}));
    h.quiesce();
    let items = router("each", RouterPart::Items);
    assert_eq!(h.status(&items, &[]), NodeInstanceStatus::Blocked);
    assert_eq!(
        h.record(&items, &[]).error.unwrap().error,
        ContractErrorCode::ConditionUnknown
    );
    assert_eq!(h.status("each", &[]), NodeInstanceStatus::Running);
    assert_eq!(h.run.record.status, WorkflowRunStatus::Blocked);
    assert_eq!(h.run.record.blockers[0].node_id.as_deref(), Some("each"));
    assert!(h.created.is_empty());
    assert!(
        h.run.record.completion.is_none(),
        "a for-each with unknown items never completes"
    );
}

fn promotion(max_iterations: u32, run_budget: Option<u32>) -> Value {
    let mut definition = json!({
        "id": "promote", "schemaVersion": 1,
        "assets": [asset("s.sh", STEP)],
        "body": {"kind": "repeatUntil", "id": "loop", "maxIterations": max_iterations,
                 "carried": [{"name": "rounds", "initial": {"op": "literal", "value": 0},
                              "next": {"op": "ref", "path": "measure.round"}}],
                 "body": {"kind": "sequence", "id": "round", "steps": [
                    {"kind": "script", "id": "measure", "asset": "s.sh",
                     "input": {"previous": {"op": "ref", "path": "state.rounds"}}}
                 ]},
                 "until": {"op": "eq", "left": {"op": "ref", "path": "measure.ahead"},
                           "right": {"op": "literal", "value": 0}}},
        "output": {"op": "ref", "path": "measure.round"}
    });
    if let Some(budget) = run_budget {
        definition["policies"] = json!({"resources": {"maxIterations": budget}});
    }
    definition
}

#[test]
fn a_repeat_runs_each_iteration_as_a_new_round_with_its_carried_state() {
    let mut h = Harness::new(promotion(5, None), &[("s.sh", STEP)], json!({}));
    h.quiesce();
    let first = h.record("measure", &[iteration("loop", 1)]);
    assert_eq!(first.round, 1);
    assert_eq!(first.input, Some(json!({"previous": 0})));
    assert!(
        !h.has("measure", &[iteration("loop", 2)]),
        "a round is materialized only when the previous one decided to go on"
    );
    h.succeed(
        "measure",
        &[iteration("loop", 1)],
        json!({"ahead": 3, "round": 1}),
    );
    // Iteration 2 is a NEW instance in a new round; iteration 1 is untouched.
    let second = h.record("measure", &[iteration("loop", 2)]);
    assert_ne!(second.id, first.id);
    assert_eq!(second.round, 2);
    assert_eq!(second.iteration, Some(2));
    assert_eq!(
        second.input,
        Some(json!({"previous": 1})),
        "carried state flowed"
    );
    // Round 2 starts after round 1 decided to go on: an edge, never a cycle.
    assert_eq!(
        h.instance("measure", &[iteration("loop", 2)]).node.depends_on,
        vec![h.id(&router("loop", RouterPart::Until), &[iteration("loop", 1)])]
    );
    let preserved = h.record("measure", &[iteration("loop", 1)]);
    assert_eq!(preserved.status, NodeInstanceStatus::Succeeded);
    assert_eq!(preserved.result, Some(json!({"ahead": 3, "round": 1})));
    assert_eq!(preserved.revision, {
        let after = h.record("measure", &[iteration("loop", 1)]);
        after.revision
    });
    h.succeed(
        "measure",
        &[iteration("loop", 2)],
        json!({"ahead": 0, "round": 2}),
    );
    assert_eq!(h.run.record.status, WorkflowRunStatus::Succeeded);
    // The output reads the LAST round of the completed repeat.
    assert_eq!(h.run.record.output, Some(json!(2)));
    let rounds: Vec<(u32, Option<u32>, Option<NodeInstanceStatus>)> = h
        .run
        .record
        .rounds
        .iter()
        .map(|round| (round.round, round.iteration, round.status))
        .collect();
    assert_eq!(
        rounds,
        vec![
            (0, None, Some(NodeInstanceStatus::Succeeded)),
            (1, Some(1), Some(NodeInstanceStatus::Succeeded)),
            (2, Some(2), Some(NodeInstanceStatus::Succeeded)),
        ]
    );
    let decision = h.record("loop", &[]).decision.unwrap();
    assert_eq!(decision["converged"], json!(true));
    assert_eq!(decision["history"][0]["until"], json!(false));
    assert_eq!(decision["history"][1]["until"], json!(true));
    assert_eq!(decision["history"][1]["state"], json!({"rounds": 1}));
    assert_eq!(h.run.record.budgets.iterations_used, 2);
}

#[test]
fn an_exhausted_repeat_blocks_and_never_claims_convergence() {
    let mut h = Harness::new(promotion(2, None), &[("s.sh", STEP)], json!({}));
    h.quiesce();
    h.succeed(
        "measure",
        &[iteration("loop", 1)],
        json!({"ahead": 3, "round": 1}),
    );
    h.succeed(
        "measure",
        &[iteration("loop", 2)],
        json!({"ahead": 1, "round": 2}),
    );
    assert!(!h.has("measure", &[iteration("loop", 3)]));
    assert_eq!(h.status("loop", &[]), NodeInstanceStatus::Blocked);
    assert_eq!(h.run.record.status, WorkflowRunStatus::Blocked);
    assert_eq!(h.run.record.output, None);
    let blocker = &h.run.record.blockers[0];
    assert_eq!(blocker.code, ContractErrorCode::BudgetExhausted);
    assert_eq!(blocker.budget.as_ref().unwrap().unit, "iterations");
    assert_eq!(
        h.record("loop", &[]).decision.unwrap()["converged"],
        json!(false)
    );
    // Further steps change nothing: still blocked, still not converged.
    let outcome = h.step();
    assert!(!outcome.changed);
}

#[test]
fn an_unknown_until_blocks_the_repeat_and_never_counts_as_convergence() {
    let mut h = Harness::new(promotion(5, None), &[("s.sh", STEP)], json!({}));
    h.quiesce();
    // The body succeeded without the field `until` reads.
    h.succeed("measure", &[iteration("loop", 1)], json!({"round": 1}));
    let until = router("loop", RouterPart::Until);
    assert_eq!(
        h.status(&until, &[iteration("loop", 1)]),
        NodeInstanceStatus::Blocked
    );
    let error = h.record(&until, &[iteration("loop", 1)]).error.unwrap();
    assert_eq!(error.error, ContractErrorCode::ConditionUnknown);
    assert!(
        error.detail.contains("never counts as convergence"),
        "{error:?}"
    );
    assert!(!h.has("measure", &[iteration("loop", 2)]), "no next round");
    assert_eq!(h.status("loop", &[]), NodeInstanceStatus::Running);
    assert_eq!(h.run.record.status, WorkflowRunStatus::Blocked);
    assert_eq!(h.run.record.output, None);
    assert_eq!(
        h.record("loop", &[]).decision.unwrap()["converged"],
        Value::Null
    );
}

#[test]
fn unknown_carried_values_block_the_repeat() {
    // An initial value that reads nothing known.
    let mut definition = promotion(5, None);
    definition["body"]["carried"][0]["initial"] = json!({"op": "ref", "path": "input.seed"});
    let mut h = Harness::new(definition, &[("s.sh", STEP)], json!({}));
    h.quiesce();
    let init = router("loop", RouterPart::Init);
    assert_eq!(h.status(&init, &[]), NodeInstanceStatus::Blocked);
    assert!(
        h.record(&init, &[])
            .error
            .unwrap()
            .detail
            .contains("initial value of carried 'rounds'")
    );
    assert!(
        !h.has("measure", &[iteration("loop", 1)]),
        "no round starts"
    );
    assert_eq!(h.run.record.status, WorkflowRunStatus::Blocked);

    // A next value that reads nothing known after an iteration that did not
    // converge.
    let mut h = Harness::new(promotion(5, None), &[("s.sh", STEP)], json!({}));
    h.quiesce();
    h.succeed("measure", &[iteration("loop", 1)], json!({"ahead": 2}));
    let until = router("loop", RouterPart::Until);
    assert_eq!(
        h.status(&until, &[iteration("loop", 1)]),
        NodeInstanceStatus::Blocked
    );
    assert!(
        h.record(&until, &[iteration("loop", 1)])
            .error
            .unwrap()
            .detail
            .contains("next value of carried 'rounds'")
    );
    assert!(!h.has("measure", &[iteration("loop", 2)]));
    assert_eq!(h.run.record.status, WorkflowRunStatus::Blocked);
}

#[test]
fn the_run_wide_iteration_budget_spans_every_repeat() {
    let definition = json!({
        "id": "budget", "schemaVersion": 1,
        "assets": [asset("s.sh", STEP)],
        "policies": {"resources": {"maxIterations": 3}},
        "body": {"kind": "sequence", "id": "root", "steps": [
            {"kind": "repeatUntil", "id": "first", "maxIterations": 3,
             "body": script("one", "s.sh"),
             "until": {"op": "ref", "path": "one.done"}},
            {"kind": "repeatUntil", "id": "second", "maxIterations": 3,
             "body": script("two", "s.sh"),
             "until": {"op": "ref", "path": "two.done"}}
        ]}
    });
    let mut h = Harness::new(definition, &[("s.sh", STEP)], json!({}));
    h.quiesce();
    h.succeed("one", &[iteration("first", 1)], json!({"done": false}));
    h.succeed("one", &[iteration("first", 2)], json!({"done": true}));
    h.succeed("two", &[iteration("second", 1)], json!({"done": false}));
    // Three iterations used across both repeats: the second cannot start a
    // second iteration.
    assert!(!h.has("two", &[iteration("second", 2)]));
    assert_eq!(h.status("second", &[]), NodeInstanceStatus::Blocked);
    assert_eq!(h.run.record.budgets.iterations_used, 3);
    assert_eq!(h.run.record.status, WorkflowRunStatus::Blocked);
}

#[test]
fn run_wide_concurrency_spans_nested_fan_outs_and_items() {
    let definition = json!({
        "id": "conc", "schemaVersion": 1,
        "policies": {"resources": {"maxConcurrency": 3}},
        "body": {"kind": "parallel", "id": "fan", "join": {"mode": "all"}, "branches": [
            {"kind": "forEach", "id": "left", "items": {"op": "ref", "path": "input.left"},
             "as": "l", "itemKey": "k", "maxConcurrency": 3,
             "body": {"kind": "wait", "id": "lw", "until": {"on": "event", "event": "l"}}},
            {"kind": "forEach", "id": "right", "items": {"op": "ref", "path": "input.right"},
             "as": "r", "itemKey": "k", "maxConcurrency": 3,
             "body": {"kind": "wait", "id": "rw", "until": {"on": "event", "event": "r"}}}
        ]}
    });
    let input = json!({"left": [{"k": "a"}, {"k": "b"}], "right": [{"k": "c"}, {"k": "d"}]});
    let mut h = Harness::new(definition, &[], input);
    h.quiesce();
    assert_eq!(h.admitted().len(), 3, "{:?}", h.admitted());
    assert_eq!(h.run.record.budgets.running_operations, 3);
    let waiting: Vec<_> = h
        .instances
        .values()
        .map(StoredInstance::record)
        .filter(|record| record.kind == "wait" && record.status == NodeInstanceStatus::Pending)
        .collect();
    assert_eq!(
        waiting.len(),
        1,
        "the fourth operation is paused, not refused"
    );
    assert_eq!(h.run.record.status, WorkflowRunStatus::Running);
    h.succeed("lw", &[item("left", "a")], json!({}));
    assert_eq!(h.admitted().len(), 3);
    for (node, frames) in [
        ("lw", vec![item("left", "b")]),
        ("rw", vec![item("right", "c")]),
        ("rw", vec![item("right", "d")]),
    ] {
        h.succeed(node, &frames, json!({}));
    }
    assert_eq!(h.run.record.status, WorkflowRunStatus::Succeeded);
}

#[test]
fn blocked_and_deferred_operations_keep_their_concurrency_slots() {
    // Three waits ready at once under maxConcurrency 2.
    let definition = json!({
        "id": "slots", "schemaVersion": 1,
        "policies": {"resources": {"maxConcurrency": 2}},
        "body": {"kind": "parallel", "id": "outer", "join": {"mode": "all"}, "branches": [
            {"kind": "parallel", "id": "inner", "join": {"mode": "all"}, "branches": [
                {"kind": "wait", "id": "a", "until": {"on": "event", "event": "a"}},
                {"kind": "wait", "id": "b", "until": {"on": "event", "event": "b"}}
            ]},
            {"kind": "wait", "id": "c", "until": {"on": "event", "event": "c"}}
        ]}
    });
    let mut h = Harness::new(definition, &[], json!({}));
    h.quiesce();
    assert_eq!(h.admitted(), vec!["a".to_string(), "b".to_string()]);
    assert!(!h.admitted_at("c", &[]));
    // `a` blocks (placement) and `b` is deferred (the task's ceiling). Both
    // can resume through their own lifecycle, so both keep their slots: a
    // third operation admitted now could run beside them once they resume,
    // past maxConcurrency.
    h.report("a", &[], OperationStatus::Blocked, None);
    h.report("b", &[], OperationStatus::Deferred, None);
    h.quiesce();
    assert_eq!(h.status("a", &[]), NodeInstanceStatus::Blocked);
    assert_eq!(h.status("b", &[]), NodeInstanceStatus::Deferred);
    assert!(
        !h.admitted_at("c", &[]),
        "blocked and deferred operations still hold their slots"
    );
    assert_eq!(h.run.record.budgets.running_operations, 2);
    assert_eq!(h.run.record.status, WorkflowRunStatus::Blocked);
    // `b` resumes: still two in flight, still no room for `c`.
    h.report("b", &[], OperationStatus::Running, None);
    h.quiesce();
    assert_eq!(h.status("b", &[]), NodeInstanceStatus::Running);
    assert!(!h.admitted_at("c", &[]));
    assert_eq!(h.run.record.status, WorkflowRunStatus::Running);
    // `a` ends: its slot is free, and `c` is admitted.
    h.succeed("a", &[], json!({}));
    assert!(h.admitted_at("c", &[]));
    assert_eq!(h.run.record.budgets.running_operations, 2);
    h.succeed("b", &[], json!({}));
    h.succeed("c", &[], json!({}));
    assert_eq!(h.run.record.status, WorkflowRunStatus::Succeeded);
}

#[test]
fn an_expired_duration_blocks_the_run_and_admits_nothing_more() {
    let definition = json!({
        "id": "slow", "schemaVersion": 1,
        "assets": [asset("s.sh", STEP)],
        "policies": {"resources": {"maxDurationSeconds": 60}},
        "body": {"kind": "sequence", "id": "root", "steps": [
            script("a", "s.sh"), script("b", "s.sh")
        ]}
    });
    let mut h = Harness::new(definition, &[("s.sh", STEP)], json!({}));
    h.quiesce();
    assert_eq!(
        h.run.record.budgets.deadline.as_deref(),
        Some("2026-10-26T10:01:00+00:00")
    );
    h.now += chrono::Duration::seconds(61);
    h.succeed("a", &[], json!({}));
    assert!(
        !h.admitted_at("b", &[]),
        "nothing is admitted past the run's deadline"
    );
    assert_eq!(h.created.len(), 1);
    assert_eq!(h.run.record.status, WorkflowRunStatus::Blocked);
    let blocker = &h.run.record.blockers[0];
    assert_eq!(blocker.code, ContractErrorCode::BudgetExhausted);
    assert_eq!(blocker.budget.as_ref().unwrap().unit, "seconds");
    // What was in flight still reports: `a` settled.
    assert_eq!(h.status("a", &[]), NodeInstanceStatus::Succeeded);
    assert!(
        h.run
            .record
            .events
            .iter()
            .any(|event| event.kind == RunEventKind::BudgetExhausted)
    );
}

#[test]
fn the_token_budget_refuses_a_session_it_cannot_cover() {
    let definition = json!({
        "id": "cost", "schemaVersion": 1,
        "policies": {"resources": {"maxCostTokens": 100000}},
        "body": {"kind": "sequence", "id": "root", "steps": [
            {"kind": "session", "id": "first", "role": "reviewer", "prompt": "review"},
            {"kind": "session", "id": "second", "role": "reviewer", "prompt": "review again"}
        ]}
    });
    let mut h = Harness::new(definition, &[], json!({}));
    h.cost = Some(0.0);
    h.quiesce();
    assert_eq!(h.admitted(), vec!["first".to_string()]);
    // The first review spent 70k tokens; another 40k reviewer estimate would
    // overshoot the run's 100k ceiling.
    h.cost = Some(70_000.0);
    h.succeed("first", &[], json!({"verdict": "clean"}));
    assert!(!h.admitted_at("second", &[]));
    assert_eq!(h.run.record.status, WorkflowRunStatus::Blocked);
    let blocker = &h.run.record.blockers[0];
    assert_eq!(blocker.code, ContractErrorCode::BudgetExhausted);
    assert_eq!(blocker.budget.as_ref().unwrap().unit, "tokens");
    assert_eq!(blocker.node_id.as_deref(), Some("second"));
    assert_eq!(h.run.record.budgets.cost_tokens_used, Some(70_000.0));
}

#[test]
fn spend_past_the_token_budget_while_work_runs_freezes_the_run_short_of_convergence() {
    let definition = json!({
        "id": "cost", "schemaVersion": 1,
        "policies": {"resources": {"maxCostTokens": 100000}},
        "body": {"kind": "sequence", "id": "root", "steps": [
            {"kind": "session", "id": "only", "role": "reviewer", "prompt": "review"}
        ]}
    });
    let mut h = Harness::new(definition, &[], json!({}));
    h.cost = Some(0.0);
    h.quiesce();
    assert_eq!(h.admitted(), vec!["only".to_string()]);
    // Admitted within its estimate, the session then spends 130k tokens and
    // finishes: the body is complete, but over budget.
    h.cost = Some(130_000.0);
    h.succeed("only", &[], json!({"verdict": "clean"}));
    assert_eq!(h.status("only", &[]), NodeInstanceStatus::Succeeded);
    assert_eq!(h.status("root", &[]), NodeInstanceStatus::Succeeded);
    assert_eq!(
        h.run.record.status,
        WorkflowRunStatus::Blocked,
        "a run never converges over its budget"
    );
    assert!(h.run.record.output.is_none());
    assert!(h.run.record.completion.is_none());
    let blocker = &h.run.record.blockers[0];
    assert_eq!(blocker.code, ContractErrorCode::BudgetExhausted);
    assert_eq!(blocker.budget.as_ref().unwrap().unit, "tokens");
    assert!(blocker.detail.contains("130000"), "{blocker:?}");
    // It stays frozen.
    assert!(!h.step().changed);
    assert_eq!(h.run.record.status, WorkflowRunStatus::Blocked);
}

// ---------------------------------------------------------------------------
// Gates
// ---------------------------------------------------------------------------

fn reviewed(join: Value) -> Value {
    json!({
        "id": "reviewed", "schemaVersion": 1,
        "policies": {"completion": {"kind": "commandGate", "gate": "review"}},
        "body": {"kind": "parallel", "id": "reviews", "join": join, "branches": [
            {"kind": "session", "id": "r1", "role": "reviewer", "prompt": "review 1"},
            {"kind": "session", "id": "r2", "role": "reviewer", "prompt": "review 2"},
            {"kind": "session", "id": "r3", "role": "reviewer", "prompt": "review 3"}
        ]}
    })
}

#[test]
fn the_review_gate_counts_only_distinct_successful_clean_reviewers() {
    // Two clean, one failed and excluded: the join completes, and the gate
    // counts two clean reviewers — the failed one is uncounted, not clean.
    let mut h = Harness::new(
        reviewed(json!({"mode": "all", "onFailed": "exclude"})),
        &[],
        json!({}),
    );
    h.quiesce();
    h.succeed("r1", &[], json!({"verdict": "clean"}));
    h.succeed("r2", &[], json!({"findings": []}));
    h.settle("r3", &[], OperationStatus::Failed, None);
    assert_eq!(h.run.record.status, WorkflowRunStatus::Succeeded);
    let review = h.run.record.completion.clone().unwrap().review.unwrap();
    assert_eq!(review.clean_reviewers.len(), 2);
    assert_eq!(review.uncounted_reviewers.len(), 1);
    assert_eq!(review.uncounted_reviewers[0].node_id, "r3");
    assert_eq!(
        review.uncounted_reviewers[0].status,
        NodeInstanceStatus::Failed
    );

    // One clean, two failed and excluded: the body completes but the gate is
    // NOT met — a skipped or failed review never counts as clean.
    let mut h = Harness::new(
        reviewed(json!({"mode": "all", "onFailed": "exclude"})),
        &[],
        json!({}),
    );
    h.quiesce();
    h.succeed("r1", &[], json!({"verdict": "clean"}));
    h.settle("r2", &[], OperationStatus::Failed, None);
    h.settle("r3", &[], OperationStatus::Cancelled, None);
    assert_eq!(h.status("reviews", &[]), NodeInstanceStatus::Succeeded);
    assert_eq!(h.run.record.status, WorkflowRunStatus::Failed);
    let error = h.run.record.error.clone().unwrap();
    assert_eq!(error.error, ContractErrorCode::CompletionGateUnmet);
    let completion = h.run.record.completion.clone().unwrap();
    assert_eq!(completion.passed, Some(false));
    assert_eq!(completion.review.unwrap().uncounted_reviewers.len(), 2);

    // Dirty findings fail the gate even with two clean reviewers.
    let mut h = Harness::new(reviewed(json!({"mode": "all"})), &[], json!({}));
    h.quiesce();
    h.succeed("r1", &[], json!({"verdict": "clean"}));
    h.succeed("r2", &[], json!({"verdict": "clean"}));
    h.succeed("r3", &[], json!({"findings": [{"title": "bug"}]}));
    assert_eq!(h.run.record.status, WorkflowRunStatus::Failed);
    assert_eq!(
        h.run.record.completion.clone().unwrap().review.unwrap().dirty_reviewers.len(),
        1
    );

    // A quorum join that cancels the losing reviewer: cancelled is uncounted.
    let mut h = Harness::new(
        reviewed(json!({"mode": "quorum", "count": 2})),
        &[],
        json!({}),
    );
    h.quiesce();
    h.succeed("r1", &[], json!({"verdict": "clean"}));
    h.succeed("r2", &[], json!({"verdict": "clean"}));
    assert_eq!(h.status("r3", &[]), NodeInstanceStatus::Cancelled);
    assert_eq!(h.run.record.status, WorkflowRunStatus::Succeeded);
}

#[test]
fn the_review_gate_reads_the_final_reviewed_round() {
    let definition = json!({
        "id": "rounds", "schemaVersion": 1,
        "policies": {"completion": {"kind": "commandGate", "gate": "review"}},
        "body": {"kind": "repeatUntil", "id": "loop", "maxIterations": 3,
                 "body": {"kind": "parallel", "id": "reviews", "join": {"mode": "all"},
                          "branches": [
                    {"kind": "session", "id": "r1", "role": "reviewer", "prompt": "a",
                     "outputSchema": {"type": "object"}},
                    {"kind": "session", "id": "r2", "role": "reviewer", "prompt": "b",
                     "outputSchema": {"type": "object"}}
                 ]},
                 "until": {"op": "and", "args": [
                    {"op": "eq", "left": {"op": "ref", "path": "r1.verdict"},
                     "right": {"op": "literal", "value": "clean"}},
                    {"op": "eq", "left": {"op": "ref", "path": "r2.verdict"},
                     "right": {"op": "literal", "value": "clean"}}]}}
    });
    let mut h = Harness::new(definition, &[], json!({}));
    h.quiesce();
    h.succeed("r1", &[iteration("loop", 1)], json!({"verdict": "dirty"}));
    h.succeed("r2", &[iteration("loop", 1)], json!({"verdict": "clean"}));
    h.succeed("r1", &[iteration("loop", 2)], json!({"verdict": "clean"}));
    h.succeed("r2", &[iteration("loop", 2)], json!({"verdict": "clean"}));
    assert_eq!(h.run.record.status, WorkflowRunStatus::Succeeded);
    let review = h.run.record.completion.clone().unwrap().review.unwrap();
    assert_eq!(
        review.round,
        Some(2),
        "round 1's dirty review is history, not the verdict"
    );
    assert_eq!(review.clean_reviewers.len(), 2);
    assert!(review.dirty_reviewers.is_empty());
}

#[test]
fn a_command_gate_runs_after_the_body_and_decides_the_outcome() {
    let definition = json!({
        "id": "gated", "schemaVersion": 1,
        "policies": {"completion": {"kind": "commandGate", "gate": "milestone-integrity"}},
        "body": {"kind": "wait", "id": "work", "until": {"on": "event", "event": "w"}},
        "output": {"op": "ref", "path": "work.summary"}
    });
    for (answer, expected) in [
        (json!({"passed": true}), WorkflowRunStatus::Succeeded),
        (
            json!({"passed": false, "detail": "M2 has unchecked deliverables"}),
            WorkflowRunStatus::Failed,
        ),
    ] {
        let mut h = Harness::new(definition.clone(), &[], json!({}));
        h.quiesce();
        assert!(!h.has(GATE_NODE_ID, &[]), "the gate waits for the body");
        h.succeed("work", &[], json!({"summary": "done"}));
        let gate = h.instance(GATE_NODE_ID, &[]).clone();
        assert_eq!(gate.meta.kind, GATE_KIND);
        assert_eq!(gate.node.depends_on, vec![h.id("work", &[])]);
        let Some(CreateOperationRequest::Workflow(request)) = gate.control.request.clone() else {
            panic!("the gate runs as a workflow command");
        };
        assert_eq!(request.command, "milestone-integrity");
        assert_eq!(request.input.unwrap()["output"], json!("done"));
        h.succeed(GATE_NODE_ID, &[], answer);
        assert_eq!(h.run.record.status, expected);
        let completion = h.run.record.completion.clone().unwrap();
        assert_eq!(
            completion.gate_instance.as_deref(),
            Some(gate.node.id.as_str())
        );
        if expected == WorkflowRunStatus::Failed {
            assert_eq!(
                h.run.record.error.clone().unwrap().error,
                ContractErrorCode::CompletionGateUnmet
            );
            assert!(completion.detail.contains("unchecked deliverables"));
        } else {
            assert_eq!(h.run.record.output, Some(json!("done")));
        }
    }
}

#[test]
fn an_output_predicate_decides_completion_and_blocks_when_unknown() {
    let definition = |predicate: Value| {
        json!({
            "id": "pred", "schemaVersion": 1,
            "policies": {"completion": {"kind": "outputPredicate", "predicate": predicate}},
            "body": {"kind": "wait", "id": "w", "until": {"on": "event", "event": "e"}}
        })
    };
    let check = |predicate: Value, result: Value, expected: WorkflowRunStatus| {
        let mut h = Harness::new(definition(predicate), &[], json!({}));
        h.quiesce();
        h.succeed("w", &[], result);
        assert_eq!(h.run.record.status, expected);
        h
    };
    let ok = json!({"op": "eq", "left": {"op": "ref", "path": "w.count"},
                    "right": {"op": "literal", "value": 0}});
    check(
        ok.clone(),
        json!({"count": 0}),
        WorkflowRunStatus::Succeeded,
    );
    let h = check(ok.clone(), json!({"count": 2}), WorkflowRunStatus::Failed);
    assert_eq!(
        h.run.record.error.unwrap().error,
        ContractErrorCode::CompletionGateUnmet
    );
    let h = check(ok, json!({}), WorkflowRunStatus::Blocked);
    assert_eq!(
        h.run.record.blockers[0].code,
        ContractErrorCode::ConditionUnknown
    );
}

// ---------------------------------------------------------------------------
// Waits, refusals and cancellation
// ---------------------------------------------------------------------------

#[test]
fn a_wait_on_a_node_waits_for_that_nodes_operation_to_exist() {
    let definition = json!({
        "id": "waits", "schemaVersion": 1,
        "assets": [asset("s.sh", STEP)],
        "body": {"kind": "parallel", "id": "both", "join": {"mode": "all"}, "branches": [
            {"kind": "sequence", "id": "left", "steps": [
                {"kind": "wait", "id": "gate", "until": {"on": "event", "event": "go"}},
                script("work", "s.sh")
            ]},
            {"kind": "wait", "id": "watch", "until": {"on": "operation", "node": "work"}}
        ]}
    });
    let mut h = Harness::new(definition, &[("s.sh", STEP)], json!({}));
    h.quiesce();
    assert_eq!(h.status("watch", &[]), NodeInstanceStatus::Pending);
    assert!(h.record("watch", &[]).operation_id.is_none());
    h.succeed("gate", &[], json!({}));
    let work = h.operation_of("work", &[]);
    let Some(CreateOperationRequest::Wait(wait)) = h.instance("watch", &[]).control.request.clone()
    else {
        panic!("the watch is admitted once work exists");
    };
    assert_eq!(
        wait.until,
        ah_rest_api_contract::workflow::WaitUntil::Operation { operation_id: work }
    );
}

#[test]
fn creation_refusals_fail_the_node_or_block_it_until_it_can_run() {
    let definition = json!({
        "id": "refused", "schemaVersion": 1,
        "assets": [asset("s.sh", STEP)],
        "body": script("only", "s.sh")
    });
    let mut h = Harness::new(definition.clone(), &[("s.sh", STEP)], json!({}));
    let only = node_instance_id(&h.run.record.id, "only", &[]);
    h.refuse_next.insert(
        only.clone(),
        ContractError::new(
            ContractErrorCode::UnsupportedOperationKind,
            "no executor now",
        ),
    );
    h.quiesce();
    // Executors may come back: blocked, and retried on every step.
    assert_eq!(h.status("only", &[]), NodeInstanceStatus::Running);
    assert_eq!(
        h.created.len(),
        1,
        "the retry created it once the refusal lifted"
    );

    let mut h = Harness::new(definition, &[("s.sh", STEP)], json!({}));
    h.refuse_next.insert(
        only,
        ContractError::new(ContractErrorCode::InputSchemaViolation, "bad input"),
    );
    h.quiesce();
    assert_eq!(h.status("only", &[]), NodeInstanceStatus::Failed);
    assert_eq!(h.run.record.status, WorkflowRunStatus::Failed);
}

#[test]
fn cancelling_a_run_preempts_an_admitted_node_whose_operation_may_not_exist() {
    let definition = json!({
        "id": "cancel", "schemaVersion": 1,
        "body": {"kind": "parallel", "id": "both", "join": {"mode": "all"}, "branches": [
            {"kind": "wait", "id": "a", "until": {"on": "event", "event": "a"}},
            {"kind": "wait", "id": "b", "until": {"on": "event", "event": "b"}}
        ]}
    });
    let mut h = Harness::new(definition, &[], json!({}));
    h.quiesce();
    // `b`'s operation was admitted but a stalled replica never created it.
    let b = h.operation_of("b", &[]);
    h.operations.remove(&b);
    h.requests.remove(&b);
    h.run.control.cancel_requested_by = Some("manager".into());
    let outcome = h.step();
    assert!(outcome.effects.cancel.contains(&h.operation_of("a", &[])));
    assert_eq!(outcome.effects.preempt, vec![h.id("b", &[])]);
    h.quiesce();
    assert_eq!(h.run.record.status, WorkflowRunStatus::Cancelled);
    assert_eq!(h.status("b", &[]), NodeInstanceStatus::Cancelled);
    assert!(
        h.run
            .record
            .events
            .iter()
            .any(|event| event.kind == RunEventKind::CancelRequested)
    );
}

#[test]
fn a_late_operation_of_a_node_the_run_no_longer_needs_is_cancelled() {
    let definition = json!({
        "id": "late", "schemaVersion": 1,
        "body": {"kind": "sequence", "id": "root", "steps": [
            {"kind": "parallel", "id": "race", "join": {"mode": "any"}, "branches": [
                {"kind": "wait", "id": "a", "until": {"on": "event", "event": "a"}},
                {"kind": "wait", "id": "b", "until": {"on": "event", "event": "b"}}
            ]},
            {"kind": "wait", "id": "after", "until": {"on": "event", "event": "c"}}
        ]}
    });
    let mut h = Harness::new(definition, &[], json!({}));
    h.quiesce();
    h.succeed("a", &[], json!({}));
    assert_eq!(h.status("b", &[]), NodeInstanceStatus::Cancelled);
    // A replica that stalled re-creates b's operation after the decision:
    // while the run is still going, the stray is stopped.
    let b = h.operation_of("b", &[]);
    h.operations.get_mut(&b).unwrap().status = OperationStatus::Running;
    let outcome = h.step();
    assert_eq!(outcome.effects.cancel, vec![b]);
}

// ---------------------------------------------------------------------------
// Admission
// ---------------------------------------------------------------------------

fn kinds(list: &[OperationKind]) -> Vec<OperationKind> {
    list.to_vec()
}

#[test]
fn admission_refuses_kinds_this_server_cannot_execute() {
    let all = kinds(&[
        OperationKind::Session,
        OperationKind::Script,
        OperationKind::Workflow,
        OperationKind::Integration,
        OperationKind::Wait,
    ]);
    let observe = compile(
        json!({"id": "o", "schemaVersion": 1, "body": {"kind": "sequence", "id": "s", "steps": [
            {"kind": "observe", "id": "look", "observation": "repository.divergence"}]}}),
        &[],
    )
    .0;
    let error = admission_check(&observe, &all, false).unwrap_err();
    assert_eq!(error.error, ContractErrorCode::UnsupportedOperationKind);
    assert_eq!(error.context.node.as_deref(), Some("look"));
    assert_eq!(error.context.field.as_deref(), Some("body.steps[0].kind"));

    let extension = compile(
        json!({"id": "x", "schemaVersion": 1, "body":
            {"kind": "extension", "id": "ext", "extension": "acme.thing", "version": "1"}}),
        &[],
    )
    .0;
    let error = admission_check(&extension, &all, false).unwrap_err();
    assert_eq!(error.error, ContractErrorCode::UnsupportedOperationKind);
    assert_eq!(error.context.node.as_deref(), Some("ext"));

    let action = compile(
        json!({"id": "a", "schemaVersion": 1, "body":
            {"kind": "action", "id": "post", "action": "http.post"}}),
        &[],
    )
    .0;
    let multi_tenant = kinds(&[OperationKind::Session, OperationKind::Wait]);
    assert_eq!(
        admission_check(&action, &multi_tenant, false).unwrap_err().error,
        ContractErrorCode::UnsupportedOperationKind
    );
    assert!(admission_check(&action, &all, false).is_ok());

    let gated = compile(
        json!({"id": "g", "schemaVersion": 1,
               "policies": {"completion": {"kind": "commandGate", "gate": "integrity"}},
               "body": {"kind": "wait", "id": "w", "until": {"on": "event", "event": "e"}}}),
        &[],
    )
    .0;
    let error = admission_check(&gated, &multi_tenant, false).unwrap_err();
    assert_eq!(
        error.context.field.as_deref(),
        Some("policies.completion.gate")
    );
}

#[test]
fn admission_requires_isolation_or_a_serial_declaration_for_concurrent_workspace_writers() {
    let all = kinds(&[
        OperationKind::Session,
        OperationKind::Script,
        OperationKind::Wait,
    ]);
    let parallel_scripts = |resources: Value| {
        // (A parallel's width may not exceed the definition's
        // maxConcurrency, so a parallel cannot be declared serial.)
        compile(
            json!({"id": "p", "schemaVersion": 1, "assets": [asset("s.sh", STEP)],
                   "policies": {"resources": resources},
                   "body": {"kind": "parallel", "id": "fan", "join": {"mode": "all"},
                            "branches": [script("a", "s.sh"), script("b", "s.sh")]}}),
            &[("s.sh", STEP)],
        )
        .0
    };
    // Scripts always run in the task's workspace: two parallel branches of
    // them conflict however the task's sessions are isolated.
    let error = admission_check(&parallel_scripts(json!({})), &all, true).unwrap_err();
    assert_eq!(error.error, ContractErrorCode::PolicyViolation);
    assert_eq!(error.context.node.as_deref(), Some("fan"));
    assert_eq!(error.context.field.as_deref(), Some("body.branches"));
    // The same steps in a sequence are serial by construction.
    let sequential = compile(
        json!({"id": "q", "schemaVersion": 1, "assets": [asset("s.sh", STEP)],
               "body": {"kind": "sequence", "id": "seq",
                        "steps": [script("a", "s.sh"), script("b", "s.sh")]}}),
        &[("s.sh", STEP)],
    )
    .0;
    assert!(admission_check(&sequential, &all, false).is_ok());

    let parallel_sessions = compile(
        json!({"id": "s", "schemaVersion": 1,
               "body": {"kind": "parallel", "id": "fan", "join": {"mode": "all"}, "branches": [
                   {"kind": "session", "id": "a", "role": "reviewer", "prompt": "x"},
                   {"kind": "session", "id": "b", "role": "reviewer", "prompt": "y"}]}}),
        &[],
    )
    .0;
    // Sessions in place conflict; isolated sessions do not.
    assert!(admission_check(&parallel_sessions, &all, false).is_err());
    assert!(admission_check(&parallel_sessions, &all, true).is_ok());

    let each = |max: u32| {
        compile(
            json!({"id": "e", "schemaVersion": 1, "assets": [asset("s.sh", STEP)],
                   "body": {"kind": "forEach", "id": "each", "items": {"op": "ref", "path": "input.l"},
                            "as": "x", "itemKey": "k", "maxConcurrency": max,
                            "body": script("run", "s.sh")}}),
            &[("s.sh", STEP)],
        )
        .0
    };
    let error = admission_check(&each(2), &all, true).unwrap_err();
    assert_eq!(error.context.field.as_deref(), Some("body.maxConcurrency"));
    assert!(admission_check(&each(1), &all, true).is_ok());

    // Waits touch no workspace: any fan-out of them is fine.
    let waits = compile(
        json!({"id": "w", "schemaVersion": 1,
               "body": {"kind": "parallel", "id": "fan", "join": {"mode": "all"}, "branches": [
                   {"kind": "wait", "id": "a", "until": {"on": "event", "event": "a"}},
                   {"kind": "wait", "id": "b", "until": {"on": "event", "event": "b"}}]}}),
        &[],
    )
    .0;
    assert!(admission_check(&waits, &all, false).is_ok());
}

#[test]
fn a_script_node_pins_its_asset_and_requires_its_capabilities() {
    let content = "print('hi')\n";
    let definition = json!({
        "id": "caps", "schemaVersion": 1,
        "assets": [{"path": "check.py", "digest": bytes_digest(content.as_bytes()),
                    "requiredCapabilities": ["gpu.cuda"]}],
        "body": {"kind": "script", "id": "check", "asset": "check.py",
                 "input": {"n": {"op": "literal", "value": 3}}}
    });
    let mut h = Harness::new(definition, &[("check.py", content)], json!({}));
    h.quiesce();
    let Some(CreateOperationRequest::Script(request)) =
        h.instance("check", &[]).control.request.clone()
    else {
        panic!("a script operation");
    };
    assert_eq!(request.asset.content, content);
    assert_eq!(request.asset.interpreter, ScriptInterpreter::Python);
    assert_eq!(request.input, Some(json!({"n": 3})));
    assert_eq!(h.record("check", &[]).input, Some(json!({"n": 3})));
    assert!(
        !request.idempotent,
        "outward work is not retried unless declared idempotent"
    );
    let names: Vec<&str> = request.requires.iter().map(|feature| feature.name.as_str()).collect();
    assert_eq!(names, vec!["gpu.cuda"]);
}

// ---------------------------------------------------------------------------
// Storage and expressions
// ---------------------------------------------------------------------------

#[test]
fn a_stored_run_refuses_a_definition_that_no_longer_hashes_to_its_pin() {
    let mut h = Harness::new(promotion(3, None), &[("s.sh", STEP)], json!({}));
    h.quiesce();
    let mut row = h.run.to_row().unwrap();
    assert!(
        !row.document.contains("\"definition\""),
        "the definition is a column, not the document"
    );
    assert_eq!(StoredRun::from_row(row.clone()).unwrap(), h.run);
    row.definition = row.definition.replace("\"loop\"", "\"lop\"");
    let error = StoredRun::from_row(row).unwrap_err();
    assert!(error.contains("hashes to"), "{error}");
}

#[test]
fn a_stored_instance_is_a_versioned_scheduler_node_and_refuses_a_row_that_disagrees() {
    let mut h = Harness::new(promotion(3, None), &[("s.sh", STEP)], json!({}));
    h.quiesce();
    let instance = h.instance("measure", &[iteration("loop", 1)]).clone();
    let row = instance.to_row(TASK).unwrap();
    let document: Value = serde_json::from_str(&row.document).unwrap();
    assert_eq!(
        document["graphSchemaVersion"],
        json!(task_graph::EXTENDED_GRAPH_SCHEMA_VERSION)
    );
    assert_eq!(document["node"]["extended"]["kind"], json!("operation"));
    assert_eq!(StoredInstance::from_row(row.clone()).unwrap(), instance);
    let mut drifted = row.clone();
    drifted.status = "succeeded".into();
    assert!(StoredInstance::from_row(drifted).is_err());
    let mut legacy = row;
    legacy.document =
        legacy.document.replace("\"graphSchemaVersion\":2", "\"graphSchemaVersion\":1");
    assert!(StoredInstance::from_row(legacy).is_err());
}

fn eval_in(expression: Value, input: Value) -> Eval {
    let definition = json!({
        "id": "e", "schemaVersion": 1,
        "body": {"kind": "wait", "id": "w", "until": {"on": "event", "event": "e"}}
    });
    let h = Harness::new(definition, &[], input);
    let expression: Expression = serde_json::from_value(expression).unwrap();
    let nodes = index(&h.run.definition);
    let doc = GraphDocument::extended(None);
    let metas = BTreeMap::new();
    let values = Values {
        run_id: &h.run.record.id,
        input: &h.run.record.input,
        nodes: &nodes,
        doc: &doc,
        metas: &metas,
    };
    values.eval(&expression, &[])
}

#[test]
fn expressions_are_three_valued() {
    let input = json!({"n": 2, "s": "b", "list": [1, 2, 3], "flag": true});
    let r = |path: &str| json!({"op": "ref", "path": path});
    let lit = |value: Value| json!({"op": "literal", "value": value});
    let known = |expression: Value| eval_in(expression, input.clone()).known().unwrap();
    assert_eq!(
        known(json!({"op": "eq", "left": r("input.n"), "right": lit(json!(2.0))})),
        json!(true)
    );
    assert_eq!(
        known(json!({"op": "lt", "left": r("input.s"), "right": lit(json!("c"))})),
        json!(true)
    );
    assert_eq!(
        known(json!({"op": "length", "arg": r("input.list")})),
        json!(3)
    );
    assert_eq!(
        known(json!({"op": "ref", "path": "input.list.1"})),
        json!(2)
    );
    assert_eq!(
        known(json!({"op": "exists", "path": "input.missing"})),
        json!(false)
    );
    // Unknown propagates, except where Kleene logic decides anyway.
    let missing = json!({"op": "eq", "left": r("input.missing"), "right": lit(json!(1))});
    assert!(matches!(
        eval_in(missing.clone(), input.clone()),
        Eval::Unknown(_)
    ));
    assert_eq!(
        known(json!({"op": "and", "args": [missing.clone(), lit(json!(false))]})),
        json!(false)
    );
    assert_eq!(
        known(json!({"op": "or", "args": [missing.clone(), lit(json!(true))]})),
        json!(true)
    );
    assert!(matches!(
        eval_in(
            json!({"op": "and", "args": [missing.clone(), lit(json!(true))]}),
            input.clone()
        ),
        Eval::Unknown(_)
    ));
    assert!(matches!(
        eval_in(json!({"op": "not", "arg": missing}), input.clone()),
        Eval::Unknown(_)
    ));
    // Incomparable values are unknown, never false.
    assert!(matches!(
        eval_in(
            json!({"op": "gt", "left": r("input.s"), "right": lit(json!(1))}),
            input.clone()
        ),
        Eval::Unknown(_)
    ));
    assert!(matches!(
        eval_in(json!({"op": "length", "arg": r("input.n")}), input),
        Eval::Unknown(_)
    ));
}

// ---------------------------------------------------------------------------
// Computed session prompts and the run's agent (GW5)
// ---------------------------------------------------------------------------

/// A sequence that renders a prompt with a script, then launches a session
/// with it. `prompt_schema` is the declared type of the rendered prompt.
fn rendered_prompt_definition(prompt_schema: Value) -> Value {
    json!({
        "id": "computed", "schemaVersion": 1,
        "assets": [asset("s.sh", STEP)],
        "body": {"kind": "sequence", "id": "root", "steps": [
            {"kind": "script", "id": "render", "asset": "s.sh",
             "outputSchema": {"type": "object", "properties": {"prompt": prompt_schema}}},
            {"kind": "session", "id": "work", "role": "implementation",
             "prompt": {"op": "ref", "path": "render.prompt"}},
            {"kind": "session", "id": "fixed", "role": "reviewer", "prompt": "Review it."}
        ]}
    })
}

fn session_request(h: &Harness, node: &str) -> SessionOperationRequest {
    match &h.requests[&h.operation_of(node, &[])] {
        CreateOperationRequest::Session(session) => session.clone(),
        other => panic!("{node} is not a session operation: {other:?}"),
    }
}

#[test]
fn a_computed_prompt_is_evaluated_when_its_session_is_admitted() {
    let definition = rendered_prompt_definition(json!({"type": "string"}));
    let mut h = Harness::new(definition, &[("s.sh", STEP)], json!({}));
    h.quiesce();
    assert_eq!(h.admitted(), vec!["render".to_string()]);
    h.succeed(
        "render",
        &[],
        json!({"prompt": "Implement M2, iteration 3."}),
    );
    assert_eq!(
        session_request(&h, "work").prompt.as_deref(),
        Some("Implement M2, iteration 3."),
        "the session is launched with the prompt its expression evaluated to"
    );
    h.succeed("work", &[], json!(null));
    assert_eq!(
        session_request(&h, "fixed").prompt.as_deref(),
        Some("Review it.")
    );
}

#[test]
fn an_unknown_computed_prompt_blocks_the_session_and_launches_nothing() {
    let definition = rendered_prompt_definition(json!({"type": "string"}));
    let mut h = Harness::new(definition, &[("s.sh", STEP)], json!({}));
    h.quiesce();
    // The script answered without the prompt: it is unknown, and a session is
    // never launched on a guessed one.
    h.succeed("render", &[], json!({}));
    assert_eq!(h.status("work", &[]), NodeInstanceStatus::Blocked);
    assert!(!h.admitted_at("work", &[]), "nothing was launched");
    let error = h.record("work", &[]).error.expect("the block says why");
    assert_eq!(error.error, ContractErrorCode::ConditionUnknown);
    assert_eq!(error.context.field.as_deref(), Some("prompt"));
}

#[test]
fn a_computed_prompt_that_is_not_a_non_empty_string_fails_its_session() {
    for (value, what) in [
        (json!(5), "a number"),
        (json!("   "), "a blank string"),
        (json!(["a"]), "an array"),
    ] {
        // An untyped port, so only the run can tell what the value is.
        let definition = rendered_prompt_definition(json!({}));
        let mut h = Harness::new(definition, &[("s.sh", STEP)], json!({}));
        h.quiesce();
        h.succeed("render", &[], json!({"prompt": value}));
        assert_eq!(h.status("work", &[]), NodeInstanceStatus::Failed, "{what}");
        assert!(!h.admitted_at("work", &[]), "{what}: nothing was launched");
        let error = h.record("work", &[]).error.expect("the failure says why");
        assert_eq!(error.error, ContractErrorCode::InvalidOperation, "{what}");
        assert!(error.detail.contains(what), "{what}: {}", error.detail);
        assert_eq!(h.run.record.status, WorkflowRunStatus::Failed, "{what}");
    }
}

#[test]
fn a_runs_agent_is_named_on_its_session_operations_unless_the_node_names_a_tier() {
    let definition = json!({
        "id": "agents", "schemaVersion": 1,
        "body": {"kind": "sequence", "id": "root", "steps": [
            {"kind": "session", "id": "plain", "role": "implementation", "prompt": "p"},
            {"kind": "session", "id": "tiered", "role": "reviewer", "prompt": "p", "tier": "fast"}
        ]}
    });
    let mut h = Harness::new(definition.clone(), &[], json!({}));
    h.run.record.agent = Some("codex".into());
    h.quiesce();
    assert_eq!(session_request(&h, "plain").agent.as_deref(), Some("codex"));
    h.succeed("plain", &[], json!(null));
    assert_eq!(
        session_request(&h, "tiered").agent,
        None,
        "a node's tier is its own placement answer; naming the run's agent beside it would be refused"
    );

    // A run that names no agent names none on its operations: the task's own
    // agent decides, as for any operation.
    let mut h = Harness::new(definition, &[], json!({}));
    h.quiesce();
    assert_eq!(session_request(&h, "plain").agent, None);
}
