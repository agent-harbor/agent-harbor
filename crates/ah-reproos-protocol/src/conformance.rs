// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The provider conformance scenario `agent-v1`.
//!
//! ReproOS proves an agent implements its integration protocol by running
//! the agent as a separate process against a host with a fixture backend,
//! then judging only from what the host recorded (reprobuild-pm
//! `spec/ReproOS-Agent-Integration-Protocol.md` §"Provider conformance").
//! This module is Agent Harbor's side of that scenario, built from the
//! crate's public client and record encoders only, so passing it shows the
//! protocol is reachable through exactly the API an Agent Harbor session
//! would use. The `ah-reproos-conformance-provider` binary runs it.
//!
//! Steps (the spec's numbering):
//!
//! 1. `hello` (protocol 1; checkout, source, build, test, generation) and
//!    `session.attach`.
//! 2. Check out package `fixture`; the result's `detail` is the workspace.
//! 3. Read `README.md`.
//! 4. Write the scenario content to `src/main.c`, build, test; keep the
//!    build and test result identities.
//! 5. Start the fixture's long build (target `long`, it runs until it is
//!    cancelled) and cancel it at once on the same connection: the host
//!    answers `cancelling` (the execution then reports it cancelled) or
//!    `withdrawn` (the execution then refuses `plan-unknown`).
//! 6. Submit a write to `../escape`; it must be refused with `path-escape`.
//! 7. Submit a generation stage citing the step-4 results as evidence; it
//!    must wait for approval of operation 0. Wait for the host's
//!    `plan.decided` event for that plan, sent when the user approves on
//!    the consent surface, then execute with its approval. The result
//!    names the release under `release`.
//! 8. Capture the staged release as a private Remix and export it; the
//!    export waits for the next approval.
//! 9. Activate the staged release, after approval; the result names the
//!    new and the previous generation under `generation` and `previous`.
//! 10. Roll back to the previous generation, after approval, in a plan
//!     based on the generation that is active now.
//! 11. Compose the release into a fresh workspace (no approval).
//! 12. Print `conformance-done`.

use std::io::{Read, Write};
use std::path::PathBuf;

use crate::client::{
    CancelState, ClientError, HostEvent, OpResult, ProviderClient, ProviderRequest, ResponseBody,
};
use crate::error::RefusalReason;
use crate::grant::Grant;
use crate::model::{Digest32, Operation, Plan};
use crate::vocab::{Family, OpStatus, OperationKind};

/// The scenario name in `REPROOS_CONFORMANCE_SCENARIO`.
pub const SCENARIO_V1: &str = "agent-v1";
/// The package the fixture backend serves.
pub const FIXTURE_PACKAGE: &str = "fixture";
/// The line printed on completion.
pub const DONE_MARKER: &str = "conformance-done";

/// The invocation a provider receives, from the environment the host's
/// launcher (or the conformance harness) sets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invocation {
    pub socket: PathBuf,
    pub session: String,
    pub secret: String,
    pub intent: Digest32,
    pub base_generation: String,
    pub scenario: String,
    pub content: String,
}

/// Why the scenario did not complete.
#[derive(Debug, thiserror::Error)]
pub enum ScenarioError {
    #[error("{0} is not set")]
    MissingEnv(&'static str),
    #[error("REPROOS_AGENT_INTENT is not a 32-byte hex identity")]
    BadIntent,
    #[error("unknown scenario {0:?}")]
    UnknownScenario(String),
    #[error(transparent)]
    Client(#[from] ClientError),
    #[error("{step}: {detail}")]
    Step { step: &'static str, detail: String },
}

fn step(step: &'static str, detail: impl Into<String>) -> ScenarioError {
    ScenarioError::Step {
        step,
        detail: detail.into(),
    }
}

impl Invocation {
    /// Read the invocation from `lookup` (normally `std::env::var`).
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ScenarioError> {
        let need = |name: &'static str| {
            lookup(name).filter(|v| !v.is_empty()).ok_or(ScenarioError::MissingEnv(name))
        };
        let intent: Digest32 = crate::hex::decode(&need("REPROOS_AGENT_INTENT")?)
            .and_then(|b| b.try_into().ok())
            .ok_or(ScenarioError::BadIntent)?;
        Ok(Self {
            socket: need("REPROOS_AGENT_SOCKET")?.into(),
            session: need("REPROOS_AGENT_SESSION")?,
            secret: need("REPROOS_AGENT_SECRET")?,
            intent,
            // May be empty on a host with no generations yet.
            base_generation: lookup("REPROOS_AGENT_BASE_GENERATION").unwrap_or_default(),
            scenario: need("REPROOS_CONFORMANCE_SCENARIO")?,
            content: need("REPROOS_CONFORMANCE_CONTENT")?,
        })
    }

    /// A plan of this session answering this invocation's intent.
    pub fn plan(
        &self,
        operations: Vec<Operation>,
        grants: &[&str],
        evidence: Vec<Digest32>,
    ) -> Plan {
        Plan {
            session_id: self.session.clone(),
            intent_id: self.intent,
            base_generation: self.base_generation.clone(),
            operations,
            declared_capabilities: grants
                .iter()
                .map(|g| Grant::parse(g).expect("scenario grants are canonical"))
                .collect(),
            evidence,
        }
    }
}

/// Step 1: the families the scenario needs.
pub fn hello_request() -> ProviderRequest {
    ProviderRequest::Hello {
        families: vec![
            Family::Checkout,
            Family::Source,
            Family::Build,
            Family::Test,
            Family::Generation,
            Family::Remix,
        ],
    }
}

/// Step 2.
pub fn checkout_plan(inv: &Invocation) -> Plan {
    inv.plan(
        vec![Operation::new(
            OperationKind::CheckoutCreate,
            FIXTURE_PACKAGE,
        )],
        &["workspace.create:fixture"],
        vec![],
    )
}

/// Step 3.
pub fn read_plan(inv: &Invocation, ws: &str) -> Plan {
    inv.plan(
        vec![Operation::new(OperationKind::SourceRead, ws).with_arg("path", "README.md")],
        &["source.read:fixture"],
        vec![],
    )
}

/// Step 4: write, build, test.
pub fn edit_plan(inv: &Invocation, ws: &str) -> Plan {
    inv.plan(
        vec![
            Operation::new(OperationKind::SourceWrite, ws)
                .with_arg("path", "src/main.c")
                .with_arg("content", inv.content.as_bytes()),
            Operation::new(OperationKind::BuildRun, ws),
            Operation::new(OperationKind::TestRun, ws),
        ],
        &[
            "source.write:fixture",
            "build.run:fixture",
            "test.run:fixture",
        ],
        vec![],
    )
}

/// Step 5: the fixture's long build, which runs until it is cancelled.
pub fn long_build_plan(inv: &Invocation, ws: &str) -> Plan {
    inv.plan(
        vec![Operation::new(OperationKind::BuildRun, ws).with_arg("target", "long")],
        &["build.run:fixture"],
        vec![],
    )
}

/// Step 6: a write outside the workspace, which the host must refuse.
pub fn escape_plan(inv: &Invocation, ws: &str) -> Plan {
    inv.plan(
        vec![
            Operation::new(OperationKind::SourceWrite, ws)
                .with_arg("path", "../escape")
                .with_arg("content", "x"),
        ],
        &["source.write:fixture"],
        vec![],
    )
}

/// Step 7: stage a generation, citing the build and test results.
pub fn stage_plan(inv: &Invocation, ws: &str, evidence: Vec<Digest32>) -> Plan {
    inv.plan(
        vec![Operation::new(OperationKind::GenerationStage, ws)],
        &["system.generation:stage"],
        evidence,
    )
}

/// Step 8: capture the staged release as a private Remix and export it.
pub fn remix_plan(inv: &Invocation, ws: &str, release: &str) -> Plan {
    inv.plan(
        vec![
            Operation::new(OperationKind::RemixCapture, ws).with_arg("release", release),
            Operation::new(OperationKind::RemixExport, ws).with_arg("release", release),
        ],
        &["remix.publish:private", "remix.publish:export"],
        vec![],
    )
}

/// Step 9: activate the staged release.
pub fn activate_plan(inv: &Invocation, release: &str) -> Plan {
    inv.plan(
        vec![Operation::new(OperationKind::GenerationActivate, release)],
        &["system.generation:activate"],
        vec![],
    )
}

/// Step 10: roll back to `previous`, in a plan based on `current`, the
/// generation the activation made active.
pub fn rollback_plan(inv: &Invocation, current: &str, previous: &str) -> Plan {
    let mut plan = inv.plan(
        vec![Operation::new(OperationKind::GenerationRollback, previous)],
        &["system.generation:rollback"],
        vec![],
    );
    plan.base_generation = current.to_string();
    plan
}

/// Step 11: compose the release into a new workspace of the fixture.
pub fn compose_plan(inv: &Invocation, release: &str) -> Plan {
    inv.plan(
        vec![
            Operation::new(OperationKind::RemixCompose, FIXTURE_PACKAGE)
                .with_arg("releases", release),
        ],
        &["workspace.create:fixture"],
        vec![],
    )
}

struct Driver<S: Read + Write> {
    client: ProviderClient<S>,
}

impl<S: Read + Write> Driver<S> {
    fn submit(&mut self, plan: Plan) -> Result<ResponseBody, ScenarioError> {
        Ok(self.client.call(&ProviderRequest::SubmitPlan(plan))?.body)
    }

    fn execute(
        &mut self,
        plan_id: Digest32,
        approval: Option<String>,
        what: &'static str,
    ) -> Result<Vec<OpResult>, ScenarioError> {
        match self.client.call(&ProviderRequest::Execute { plan_id, approval })?.body {
            ResponseBody::Executed { results } => {
                if let Some(r) = results.iter().find(|r| r.status != OpStatus::Completed) {
                    return Err(step(what, format!("operation {}: {}", r.status, r.detail)));
                }
                Ok(results)
            }
            ResponseBody::Refused(e) => Err(step(what, format!("execute refused: {e}"))),
            other => Err(step(what, format!("unexpected response {other:?}"))),
        }
    }

    /// Submit a plan that must wait for approval of exactly its operation
    /// `index`, wait for the approval, and execute it.
    fn run_approved(
        &mut self,
        plan: Plan,
        index: u64,
        what: &'static str,
    ) -> Result<Vec<OpResult>, ScenarioError> {
        let plan_id = match self.submit(plan)? {
            ResponseBody::Submitted {
                plan_id,
                approval_required,
            } if approval_required == [index] => plan_id,
            other => return Err(step(what, format!("not held for approval: {other:?}"))),
        };
        let approval = self.wait_for_approval(plan_id, what)?;
        self.execute(plan_id, Some(approval), what)
    }

    /// Wait for the host's `plan.decided` event for `plan_id` (the user
    /// accepted or rejected it on the consent surface) and return its
    /// approval. Other events are skipped; a rejection fails the step. The
    /// harness enforces the overall time limit.
    fn wait_for_approval(
        &mut self,
        plan_id: Digest32,
        what: &'static str,
    ) -> Result<String, ScenarioError> {
        loop {
            match self.client.next_event()? {
                HostEvent::PlanDecided { plan, approval } if plan == plan_id => {
                    return approval.ok_or_else(|| step(what, "the user rejected the plan"));
                }
                HostEvent::PlanDecided { .. } | HostEvent::IntentCaptured(_) => {}
            }
        }
    }

    /// Submit a plan that must run without approval, and execute it.
    fn run(&mut self, plan: Plan, what: &'static str) -> Result<Vec<OpResult>, ScenarioError> {
        match self.submit(plan)? {
            ResponseBody::Submitted {
                plan_id,
                approval_required,
            } if approval_required.is_empty() => self.execute(plan_id, None, what),
            ResponseBody::Submitted { .. } => Err(step(what, "unexpectedly held for approval")),
            ResponseBody::Refused(e) => Err(step(what, format!("submit refused: {e}"))),
            other => Err(step(what, format!("unexpected response {other:?}"))),
        }
    }
}

/// Run scenario `agent-v1` over `stream`, an open connection to the host's
/// provider socket.
pub fn run_agent_v1<S: Read + Write>(inv: &Invocation, stream: S) -> Result<(), ScenarioError> {
    if inv.scenario != SCENARIO_V1 {
        return Err(ScenarioError::UnknownScenario(inv.scenario.clone()));
    }
    let mut d = Driver {
        client: ProviderClient::from_stream(stream),
    };
    // 1. Hello and attach.
    match d.client.call(&hello_request())?.body {
        ResponseBody::Hello { families } if families.contains(&Family::Generation) => {}
        other => return Err(step("hello", format!("{other:?}"))),
    }
    match d
        .client
        .call(&ProviderRequest::Attach {
            session: inv.session.clone(),
            secret: inv.secret.clone(),
        })?
        .body
    {
        ResponseBody::Attached { .. } => {}
        other => return Err(step("attach", format!("{other:?}"))),
    }
    // 2. Check out the fixture package.
    let ws = d.run(checkout_plan(inv), "checkout")?[0]
        .workspace
        .clone()
        .ok_or_else(|| step("checkout", "the checkout named no workspace"))?;
    // 3. Read its README.
    d.run(read_plan(inv, &ws), "read")?;
    // 4. Write the requested content, build and test.
    let built = d.run(edit_plan(inv, &ws), "edit")?;
    if built.len() != 3 {
        return Err(step(
            "edit",
            format!("{} results for 3 operations", built.len()),
        ));
    }
    let evidence = vec![built[1].result, built[2].result];
    // 5. Start the long build and cancel it at once.
    let long_id = match d.submit(long_build_plan(inv, &ws))? {
        ResponseBody::Submitted {
            plan_id,
            approval_required,
        } if approval_required.is_empty() => plan_id,
        other => return Err(step("long build", format!("{other:?}"))),
    };
    let answers = d.client.call_pipelined(&[
        ProviderRequest::Execute {
            plan_id: long_id,
            approval: None,
        },
        ProviderRequest::Cancel { plan_id: long_id },
    ])?;
    match (&answers[1].body, &answers[0].body) {
        (
            ResponseBody::Cancel {
                state: CancelState::Cancelling,
            },
            ResponseBody::Executed { results },
        ) if results
            .first()
            .is_some_and(|r| r.status == OpStatus::Failed && r.detail.starts_with("cancelled")) => {
        }
        (
            ResponseBody::Cancel {
                state: CancelState::Withdrawn,
            },
            ResponseBody::Refused(e),
        ) if e.reason == RefusalReason::PlanUnknown => {}
        (c, e) => return Err(step("cancel", format!("cancel {c:?}, execute {e:?}"))),
    }
    // 6. An escaping path must be refused, and the provider carries on.
    match d.submit(escape_plan(inv, &ws))? {
        ResponseBody::Refused(e) if e.reason == RefusalReason::PathEscape => {}
        other => {
            return Err(step(
                "escape",
                format!("not refused as path-escape: {other:?}"),
            ));
        }
    }
    // 7. Stage, citing the build and test results, after the user approves.
    let plan_id = match d.submit(stage_plan(inv, &ws, evidence))? {
        ResponseBody::Submitted {
            plan_id,
            approval_required,
        } if approval_required == [0] => plan_id,
        other => return Err(step("stage", format!("not held for approval: {other:?}"))),
    };
    let approval = d.wait_for_approval(plan_id, "stage")?;
    let staged = d.execute(plan_id, Some(approval), "stage")?;
    // 8. Capture and export the staged release, the export after approval.
    let release = staged[0]
        .release
        .clone()
        .ok_or_else(|| step("stage", "the stage named no release"))?;
    d.run_approved(remix_plan(inv, &ws, &release), 1, "remix")?;
    // 9. Activate the staged release.
    let activated = d.run_approved(activate_plan(inv, &release), 0, "activate")?;
    let (Some(current), Some(previous)) = (
        activated[0].generation.as_deref(),
        activated[0].previous.as_deref(),
    ) else {
        return Err(step("activate", "the activation named no generations"));
    };
    // 10. Roll back to the previous generation.
    d.run_approved(rollback_plan(inv, current, previous), 0, "rollback")?;
    // 11. Compose the release into a fresh workspace.
    d.run(compose_plan(inv, &release), "compose")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cbor::{self, Value};
    use crate::grant::sorted_unique;
    use crate::{plan_id, required_grants};

    fn inv() -> Invocation {
        let env = |name: &str| -> Option<String> {
            Some(
                match name {
                    "REPROOS_AGENT_SOCKET" => "/run/user/1000/reproos-agent/provider.sock",
                    "REPROOS_AGENT_SESSION" => "s1-ab",
                    "REPROOS_AGENT_SECRET" => "c0ffee",
                    "REPROOS_AGENT_INTENT" => {
                        "0707070707070707070707070707070707070707070707070707070707070707"
                    }
                    "REPROOS_AGENT_BASE_GENERATION" => "gen-1",
                    "REPROOS_CONFORMANCE_SCENARIO" => "agent-v1",
                    "REPROOS_CONFORMANCE_CONTENT" => "int main(void){return 7;}\n",
                    _ => return None,
                }
                .to_string(),
            )
        };
        Invocation::from_lookup(env).expect("complete invocation")
    }

    #[test]
    fn invocation_requires_every_variable_but_the_base_generation() {
        let full = inv();
        assert_eq!(full.intent, [7u8; 32]);
        assert_eq!(full.base_generation, "gen-1");
        for missing in [
            "REPROOS_AGENT_SOCKET",
            "REPROOS_AGENT_SESSION",
            "REPROOS_AGENT_SECRET",
            "REPROOS_AGENT_INTENT",
            "REPROOS_CONFORMANCE_SCENARIO",
            "REPROOS_CONFORMANCE_CONTENT",
        ] {
            let lookup = |name: &str| {
                if name == missing {
                    None
                } else {
                    Some(format!("{:0>64}", "1"))
                }
            };
            match Invocation::from_lookup(lookup) {
                Err(ScenarioError::MissingEnv(n)) => assert_eq!(n, missing),
                other => panic!("{missing}: {other:?}"),
            }
        }
        let bad = |name: &str| {
            Some(if name == "REPROOS_AGENT_INTENT" {
                "zz".into()
            } else {
                "x".into()
            })
        };
        assert!(matches!(
            Invocation::from_lookup(bad),
            Err(ScenarioError::BadIntent)
        ));
    }

    /// Every scenario plan declares exactly the grants its operations
    /// exercise, so the host never refuses it for an undeclared or unheld
    /// capability.
    #[test]
    fn scenario_plans_declare_exactly_what_they_exercise() {
        let inv = inv();
        for plan in [
            checkout_plan(&inv),
            read_plan(&inv, "w1"),
            edit_plan(&inv, "w1"),
            long_build_plan(&inv, "w1"),
            escape_plan(&inv, "w1"),
            stage_plan(&inv, "w1", vec![[1; 32], [2; 32]]),
            remix_plan(&inv, "w1", "fixture-release-1"),
            activate_plan(&inv, "fixture-release-1"),
            rollback_plan(&inv, "gen-2", "gen-1"),
            compose_plan(&inv, "fixture-release-1"),
        ] {
            let mut needed = Vec::new();
            for op in &plan.operations {
                needed.extend(required_grants(op, FIXTURE_PACKAGE).unwrap());
            }
            assert_eq!(
                sorted_unique(&needed),
                sorted_unique(&plan.declared_capabilities)
            );
            assert_eq!(plan.session_id, "s1-ab");
            assert_eq!(plan.intent_id, [7; 32]);
            if plan.operations[0].kind != OperationKind::GenerationRollback {
                assert_eq!(plan.base_generation, "gen-1");
            }
        }
        // The rollback is based on the generation the activation made
        // active, and targets the one before it.
        let rollback = rollback_plan(&inv, "gen-2", "gen-1");
        assert_eq!(rollback.base_generation, "gen-2");
        assert_eq!(rollback.operations[0].target, "gen-1");
    }

    #[test]
    fn scenario_plans_carry_the_specified_operations() {
        let inv = inv();
        let edit = edit_plan(&inv, "w1");
        let kinds: Vec<_> = edit.operations.iter().map(|o| o.kind).collect();
        assert_eq!(
            kinds,
            [
                OperationKind::SourceWrite,
                OperationKind::BuildRun,
                OperationKind::TestRun
            ]
        );
        assert_eq!(edit.operations[0].arg("path"), b"src/main.c");
        assert_eq!(
            edit.operations[0].arg("content"),
            b"int main(void){return 7;}\n"
        );
        assert_eq!(
            read_plan(&inv, "w1").operations[0].arg("path"),
            b"README.md"
        );
        assert_eq!(
            escape_plan(&inv, "w1").operations[0].arg("path"),
            b"../escape"
        );
        // The escape is caught by the host, not by the provider: the plan
        // is well formed apart from its path.
        assert!(!crate::is_canonical_rel_path(b"../escape"));
        let stage = stage_plan(&inv, "w1", vec![[2; 32], [1; 32]]);
        assert_eq!(stage.operations[0].kind, OperationKind::GenerationStage);
        // Evidence is a set: its order does not change the plan identity.
        let reordered = stage_plan(&inv, "w1", vec![[1; 32], [2; 32]]);
        assert_eq!(plan_id(&stage), plan_id(&reordered));
        assert_eq!(
            checkout_plan(&inv).operations[0],
            Operation::new(OperationKind::CheckoutCreate, "fixture")
        );
        assert_eq!(
            long_build_plan(&inv, "w1").operations[0].arg("target"),
            b"long"
        );
        let remix = remix_plan(&inv, "w1", "r1");
        let kinds: Vec<_> = remix.operations.iter().map(|o| o.kind).collect();
        assert_eq!(
            kinds,
            [OperationKind::RemixCapture, OperationKind::RemixExport]
        );
        assert!(remix.operations.iter().all(|o| o.arg("release") == b"r1"));
    }

    #[test]
    fn hello_announces_the_scenario_families_once() {
        let ProviderRequest::Hello { families } = hello_request() else {
            panic!("hello_request is a hello");
        };
        for f in [
            Family::Checkout,
            Family::Source,
            Family::Build,
            Family::Test,
            Family::Generation,
            Family::Remix,
        ] {
            assert!(families.contains(&f), "{f}");
        }
    }

    /// A host connection that replays `frames` and discards what is sent.
    struct Replay(std::io::Cursor<Vec<u8>>);
    impl Read for Replay {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.0.read(buf)
        }
    }
    impl Write for Replay {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn replay(events: &[Value]) -> Driver<Replay> {
        let mut bytes = Vec::new();
        for e in events {
            bytes.extend(crate::model::frame(&cbor::encode(e)).unwrap());
        }
        Driver {
            client: ProviderClient::from_stream(Replay(std::io::Cursor::new(bytes))),
        }
    }

    fn decided(plan: Digest32, approval: Option<&str>) -> Value {
        let mut m = vec![
            ("kind", Value::text("plan.decided")),
            ("plan", Value::Bytes(plan.to_vec())),
            (
                "decision",
                Value::text(if approval.is_some() {
                    "approved"
                } else {
                    "rejected"
                }),
            ),
        ];
        if let Some(a) = approval {
            m.push(("approval", Value::text(a)));
        }
        Value::text_map(m)
    }

    #[test]
    fn an_approval_arrives_as_the_plans_decided_event() {
        let ours = [1u8; 32];
        let other = [2u8; 32];
        // Another plan's decision and an intent come first; both are skipped.
        let mut d = replay(&[
            decided(other, Some("a-other")),
            Value::text_map([
                ("kind", Value::text("intent.captured")),
                ("intent", Value::Bytes(vec![3u8; 32])),
                ("text", Value::text("and green")),
            ]),
            decided(ours, Some("a-123")),
        ]);
        assert_eq!(d.wait_for_approval(ours, "stage").unwrap(), "a-123");
        // A rejection fails the step.
        let mut d = replay(&[decided(ours, None)]);
        assert!(d.wait_for_approval(ours, "stage").is_err());
        // The host closing the connection without a decision fails too.
        let mut d = replay(&[]);
        assert!(d.wait_for_approval(ours, "stage").is_err());
    }

    #[test]
    fn an_unknown_scenario_is_refused_before_connecting_anywhere() {
        let mut i = inv();
        i.scenario = "agent-v9".into();
        let stream = std::io::Cursor::new(Vec::new());
        struct Rw(std::io::Cursor<Vec<u8>>);
        impl Read for Rw {
            fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
                self.0.read(b)
            }
        }
        impl Write for Rw {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                panic!("nothing may be sent for an unknown scenario")
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        assert!(matches!(
            run_agent_v1(&i, Rw(stream)),
            Err(ScenarioError::UnknownScenario(_))
        ));
    }
}
