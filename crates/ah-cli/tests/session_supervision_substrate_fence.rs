// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per Logging Guidelines: test code may use print macros (the skip notice, and
// the clean-up record when a failure stops the test before its log is kept).
#![allow(clippy::disallowed_methods)]

//! Agent Session Supervision §4 step 6, Task-Resource-Management §8.3 and
//! §8.6: the substrate cases of the shared fence contract suite
//! (`ah_proc_contain::contract::substrate`), run against
//! `ah_local_db::SubstrateController` behind the real
//! `ah_local_db::RestartCoordinator`. The process-tree cases of the same suite
//! run in `ah-proc-contain` (`session_supervision_process_tree_fence.rs`).
//!
//! 1. `test_session_supervision_process_tree_fence_substrate_contract` runs
//!    them against the production controller, `LedgerSubstrateController`:
//!    the stale instance is provisioned and stopped through the real
//!    operations ledger, drained by the real operations worker. The substrate
//!    is the stateful cloud simulator of Task-Resource-Management M11
//!    (`common/stateful_cloud.rs`). Why a simulator: the property is about the
//!    controller and the coordinator, the simulator keeps EC2's lifecycle
//!    (run, terminate, describe; ids never reused, names not unique) with
//!    state; the reuse case's recreation is a `RunInstances` by another lease
//!    under the stale instance's name,
//!    and a real cloud account cannot be used by a unit-level test. The real
//!    `AwsEc2Orchestrator` runs the M11 scenario against Moto in CI, and the
//!    Incus test below uses a real container substrate.
//!    `test_session_supervision_process_tree_fence_substrate_contract_keyed_by_name`
//!    runs the same suite with the simulator keyed by name, as GCE and Incus
//!    key their instances: the reuse case's recreation takes the stale
//!    instance's id, and the fence tells them apart by the R3 owning-lease
//!    tag (Task-Resource-Management §8.3, "Which instance is the stale one").
//! 2. `test_session_supervision_process_tree_fence_substrate_contract_incus`
//!    runs them against real Incus containers, with Incus's own
//!    `incus delete --force` and inventory as the arbiter, through the same
//!    coordinator. There is no production Incus controller; the one here
//!    (`IncusController`) has the M11 Incus rung's arbiter (an instance named
//!    by its container name) and the owning-lease fence of §8.3: a container
//!    is launched with its lease's tag as the Incus user key
//!    `user.ah-lease-id` (an untagged one without it), the tag is read from
//!    Incus's inventory immediately before the delete and right after it,
//!    only the container carrying the stale lease's tag is deleted, and the
//!    stale one is gone when no container of that name carries it. It runs only when
//!    `AH_M4_STONITH_INCUS_IMAGE` names a container image already in the
//!    local image store (it never downloads one), and it touches only the
//!    containers it created, by exact name under a prefix unique to the run,
//!    removing each at the end, also on failure.
//!
//! Each test writes its output to its own log file (`contract::TestLog`),
//! named on stderr only when it fails.

#[path = "common/stateful_cloud.rs"]
mod stateful_cloud;

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use ah_cli::agent::operations_worker::drain_once;
use ah_cli::agent::session_restart::LedgerSubstrateController;
use ah_cloud_vm::CloudOrchestrator;
use ah_local_db::{
    AnyPool, DEFAULT_CELL_ID, Database, EnqueueOp, IdentityTuple, IntendParams, LeaseKind,
    LeaseStore, LivenessVerdict, OperationsStore, RestartCoordinator, SessionEpochFence,
    SubstrateController, shard_id_for,
};
use ah_proc_contain::contract::substrate::{
    Instance, Reuse, StopEvidence, SubstrateFence, SubstrateHost, run,
};
use ah_proc_contain::contract::{ContractReport, TestLog};
use stateful_cloud::StatefulCloud;

const CLOUD: &str = "aws-ec2";
const DEPLOYMENT: &str = "deploy-m4-substrate";
const ORG: &str = "org-m4-substrate";
const WORKER: &str = "worker-m4-substrate";

/// A controller that can show what its latest stop recorded.
trait Evidenced {
    fn evidence(&self) -> Result<StopEvidence, String>;
}

/// The fence of one stale instance: `controller` bound to it, behind the
/// production restart coordinator, whose epoch is bumped on construction.
struct CoordinatedFence<C: SubstrateController + Evidenced> {
    coordinator: RestartCoordinator,
    controller: C,
    stale_id: String,
}

impl<C: SubstrateController + Evidenced> CoordinatedFence<C> {
    fn new(session: &str, stale_id: &str, controller: C) -> Result<Self, String> {
        let mut coordinator = RestartCoordinator::new(session, stale_id, "fenced-snapshot");
        coordinator
            .fence(LivenessVerdict::Suspect, &mut SessionEpochFence::new())
            .map_err(|error| format!("bump the epoch: {error}"))?;
        Ok(Self {
            coordinator,
            controller,
            stale_id: stale_id.to_string(),
        })
    }
}

impl<C: SubstrateController + Evidenced> SubstrateFence for CoordinatedFence<C> {
    fn is_gone(&self) -> bool {
        self.controller.is_gone(&self.stale_id)
    }

    fn stonith(&mut self) -> Result<(), String> {
        self.coordinator.stonith(&self.controller).map_err(|error| error.to_string())
    }

    fn confirm_gone(&mut self) -> Result<bool, String> {
        self.coordinator
            .confirm_gone(&self.controller)
            .map_err(|error| error.to_string())
    }

    fn accept_replacement(&mut self) -> Result<(), String> {
        self.coordinator
            .launch_replacement(false)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn evidence(&self) -> Result<StopEvidence, String> {
        self.controller.evidence()
    }
}

/// The evidence a fence recorded (the JSON the operations worker writes on
/// the `delete` op), as the suite reads it.
fn parse_evidence(json: &str) -> Result<StopEvidence, String> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|error| format!("evidence {json}: {error}"))?;
    let reading = |key: &str| match &value[key] {
        serde_json::Value::Null => None,
        serde_json::Value::String(reading) => Some(reading.clone()),
        other => Some(other.to_string()),
    };
    Ok(StopEvidence {
        before: reading("before"),
        deleted: value["deleted"].as_bool().unwrap_or(false),
        after: reading("after"),
        outcome: value["outcome"].as_str().unwrap_or_default().to_string(),
        unverifiable: value["unverifiable"].as_str().map(str::to_string),
    })
}

/// The production controller, with its evidence read from the ledger.
struct LedgerController {
    controller: LedgerSubstrateController,
    handle: tokio::runtime::Handle,
}

impl SubstrateController for LedgerController {
    fn terminate(&self, instance_id: &str) -> Result<(), String> {
        self.controller.terminate(instance_id)
    }

    fn is_gone(&self, instance_id: &str) -> bool {
        self.controller.is_gone(instance_id)
    }
}

impl Evidenced for LedgerController {
    fn evidence(&self) -> Result<StopEvidence, String> {
        let json = self
            .handle
            .block_on(self.controller.stop_evidence())?
            .ok_or("the fence recorded no evidence")?;
        parse_evidence(&json)
    }
}

fn summarize(substrate: &str, report: &ContractReport) -> String {
    format!(
        "{substrate}: {} checks, {} failures, not applicable: {:?}",
        report.checks,
        report.failures.len(),
        report.not_applicable
    )
}

// ===========================================================================
// The production controller over the operations ledger, on the simulator.
// ===========================================================================

/// Provisions and fences instances through the real lease store, operations
/// ledger and operations worker, on the simulator. Each launch is one lease of
/// its own whose session is the instance name, so the worker creates the
/// instance under that name (`vm_name_for_lease`).
struct LedgerHost {
    pool: AnyPool,
    cloud: Arc<StatefulCloud>,
    orchestrators: BTreeMap<String, Arc<dyn CloudOrchestrator>>,
    handle: tokio::runtime::Handle,
    serial: Cell<u32>,
    /// What a recreation shares with the instance it replaced on `cloud`.
    reuse: Reuse,
}

impl LedgerHost {
    fn next(&self) -> u32 {
        let serial = self.serial.get() + 1;
        self.serial.set(serial);
        serial
    }

    fn identity(operation_id: &str) -> IdentityTuple {
        IdentityTuple::new(
            DEFAULT_CELL_ID,
            ORG,
            shard_id_for(ORG, "session", "0"),
            0,
            operation_id,
        )
    }

    async fn provision(&self, lease_id: &str, session: &str) -> Result<String, String> {
        let leases = LeaseStore::new(&self.pool);
        leases
            .intend(&IntendParams {
                lease_id: lease_id.to_string(),
                org_id: "tenant-1".to_string(),
                team_id: None,
                orchestrator: CLOUD.to_string(),
                lease_kind: LeaseKind::SessionInstance,
                session_id: Some(session.to_string()),
                session_group_id: None,
                shard_id: Some(shard_id_for(ORG, "session", "0")),
                region: Some("us-east-1".to_string()),
                attributes: None,
                expires_at: None,
            })
            .await
            .map_err(|error| format!("intend {lease_id}: {error}"))?;
        OperationsStore::new(&self.pool)
            .enqueue(&EnqueueOp {
                identity: Self::identity(&format!("op-create-{lease_id}")),
                lease_id: Some(lease_id.to_string()),
                op_type: "create".to_string(),
                payload: None,
            })
            .await
            .map_err(|error| format!("enqueue the create of {lease_id}: {error}"))?;
        drain_once(&self.pool, &self.orchestrators, WORKER, DEPLOYMENT).await;
        leases
            .get(lease_id)
            .await
            .map_err(|error| format!("read {lease_id}: {error}"))?
            .and_then(|lease| lease.vm_id)
            .ok_or_else(|| format!("the worker did not create the instance of {lease_id}"))
    }
}

impl SubstrateHost for LedgerHost {
    fn launch(&self, name: &str) -> Result<Instance, String> {
        let lease_id = format!("lease-{}", self.next());
        let id = self.handle.block_on(self.provision(&lease_id, name))?;
        let (Some(birth), Some(listed)) = (self.cloud.birth_of(&id), self.cloud.name_of(&id))
        else {
            return Err(format!("{id} is not listed after its create"));
        };
        // The worker passes the session as the name; the adapter names the
        // instance after the create's idempotency token.
        Ok(Instance {
            id,
            name: listed,
            birth: birth.to_string(),
            handle: lease_id,
        })
    }

    fn listed_name(&self, id: &str) -> Result<Option<String>, String> {
        Ok(self.cloud.name_of(id))
    }

    fn launch_untagged(&self, name: &str) -> Result<Instance, String> {
        let instance = self.launch(name)?;
        // As created before R3 tagging: the lease records it, it carries no
        // owning-lease tag.
        if !self.cloud.strip_tags(&instance.id) {
            return Err(format!("{} is not listed after its create", instance.id));
        }
        Ok(instance)
    }

    fn recreate(&self, stale: &Instance) -> Result<Instance, String> {
        let other = format!("lease-other-{}", self.next());
        let tags = BTreeMap::from([("ah-lease-id".to_string(), other)]);
        let (id, birth) = self.cloud.run_named(&stale.name, tags)?;
        Ok(Instance {
            id: id.clone(),
            name: stale.name.clone(),
            birth: birth.to_string(),
            handle: id,
        })
    }

    fn observe(&self, id: &str) -> Result<Option<String>, String> {
        Ok(self.cloud.birth_of(id).map(|birth| birth.to_string()))
    }

    fn vanish(&self, instance: &Instance) -> Result<(), String> {
        self.cloud
            .vanish(&instance.id)
            .then_some(())
            .ok_or_else(|| format!("{} is not listed", instance.id))
    }

    fn fence(&self, stale: &Instance) -> Result<Box<dyn SubstrateFence + '_>, String> {
        let controller = LedgerController {
            controller: LedgerSubstrateController::new(
                self.pool.clone(),
                self.orchestrators.clone(),
                CLOUD,
                WORKER,
                DEPLOYMENT,
                stale.handle.clone(),
                Self::identity(&format!("op-delete-{}", stale.handle)),
            ),
            handle: self.handle.clone(),
        };
        Ok(Box::new(CoordinatedFence::new(
            &stale.name,
            &stale.id,
            controller,
        )?))
    }

    fn reuse(&self) -> Reuse {
        self.reuse
    }

    fn identity_limit(&self) -> Option<String> {
        None
    }

    fn patience(&self) -> Duration {
        Duration::from_secs(5)
    }

    fn release(&self, instance: &Instance) {
        if self.cloud.birth_of(&instance.id).map(|birth| birth.to_string()).as_ref()
            == Some(&instance.birth)
        {
            self.cloud.vanish(&instance.id);
        }
    }
}

/// Run the suite against the production controller on `cloud`, keyed as
/// `reuse` says, and assert it passed in full.
async fn ledger_contract(name: &str, cloud: Arc<StatefulCloud>, reuse: Reuse) {
    let mut log = TestLog::new(name).expect("test log");
    let db = Database::open_in_memory().await.expect("in-memory database");
    let orchestrator: Arc<dyn CloudOrchestrator> = cloud.clone();
    let host = LedgerHost {
        pool: db.pool().clone(),
        cloud: cloud.clone(),
        orchestrators: BTreeMap::from([(CLOUD.to_string(), orchestrator)]),
        handle: tokio::runtime::Handle::current(),
        serial: Cell::new(0),
        reuse,
    };
    // The controller and the host bridge to the async ledger with
    // `block_on`, which needs a thread that may block.
    let report = tokio::task::block_in_place(|| run(&host, "sess-m4-"));
    log.record(summarize(
        &format!("ledger controller on the simulator ({reuse:?})"),
        &report,
    ));
    log.record(format!("substrate calls: {:?}", cloud.call_log()));
    for failure in &report.failures {
        log.record(format!("failure: {failure}"));
    }
    // Vacuity guards: every case ran in full; the simulator gives a
    // recreated instance its predecessor's name (and id, keyed by name), so
    // the reuse case is not declared out of reach.
    assert!(report.checks >= 24, "too few checks ran: {}", report.checks);
    assert!(
        report.not_applicable.is_empty(),
        "a case was skipped: {:?}",
        report.not_applicable
    );
    assert!(
        report.failures.is_empty(),
        "contract failures:\n{}",
        report.failures.join("\n")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_session_supervision_process_tree_fence_substrate_contract() {
    ledger_contract(
        "test_session_supervision_process_tree_fence_substrate_contract",
        StatefulCloud::new(CLOUD),
        Reuse::Name,
    )
    .await;
}

/// The simulator keyed by name, as GCE and Incus key their instances: the
/// reuse case's recreation takes the stale instance's id
/// (Task-Resource-Management §8.3, "Observation").
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_session_supervision_process_tree_fence_substrate_contract_keyed_by_name() {
    ledger_contract(
        "test_session_supervision_process_tree_fence_substrate_contract_keyed_by_name",
        StatefulCloud::keyed_by_name(CLOUD),
        Reuse::NameIsId,
    )
    .await;
}

// ===========================================================================
// Real Incus containers.
// ===========================================================================

#[cfg(target_os = "linux")]
mod incus {
    use super::{
        CoordinatedFence, Evidenced, Instance, Reuse, StopEvidence, SubstrateFence, SubstrateHost,
    };
    use ah_m15_substrate::{IncusSubstrate as _, LinuxIncusSubstrate};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// Every container name of this suite starts with this; a run adds a
    /// random part of its own ([`IncusHost::prefix`]).
    pub const PREFIX: &str = "ah-m4-stonith-";
    /// The local image alias the containers are launched from.
    pub const IMAGE_ENV: &str = "AH_M4_STONITH_INCUS_IMAGE";

    /// Refuse any name this run did not mint. Every stop or delete goes
    /// through this first, so the suite can never touch another container on
    /// the host.
    fn owned<'a>(prefix: &str, name: &'a str) -> Result<&'a str, String> {
        if prefix.starts_with(PREFIX) && prefix.len() > PREFIX.len() && name.starts_with(prefix) {
            Ok(name)
        } else {
            Err(format!(
                "refusing to touch '{name}': not created by this run ({prefix}*)"
            ))
        }
    }

    /// The Incus user key a container carries its owning lease in: Incus's
    /// native free-form instance metadata (`user.*` keys), the R3
    /// owning-lease tag `ah-lease-id` as this substrate stamps it.
    pub const LEASE_KEY: &str = "user.ah-lease-id";

    /// One instance of `incus list --format json <name>` whose name is
    /// exactly `name`: its `volatile.uuid` (Incus's per-instance UUID, new at
    /// every creation), or `None` when none is listed.
    fn listed_uuid(incus: &LinuxIncusSubstrate, name: &str) -> Result<Option<String>, String> {
        Ok(listed(incus, name)?.map(|(uuid, _)| uuid))
    }

    /// The owning-lease reading of the container named `name` against
    /// `lease`, from one inventory read (`absent`, `stale`,
    /// `other-lease:<id>`, `untagged`), as the production fence's
    /// (`ah_cli::agent::operations_worker::OwningLeaseReading`).
    fn lease_reading(
        incus: &LinuxIncusSubstrate,
        name: &str,
        lease: &str,
    ) -> Result<String, String> {
        Ok(match listed(incus, name)? {
            None => "absent".to_string(),
            Some((_, Some(tag))) if tag == lease => "stale".to_string(),
            Some((_, Some(tag))) => format!("other-lease:{tag}"),
            Some((_, None)) => "untagged".to_string(),
        })
    }

    /// The container named exactly `name`: its `volatile.uuid` and its
    /// [`LEASE_KEY`], or `None` when none is listed.
    fn listed(
        incus: &LinuxIncusSubstrate,
        name: &str,
    ) -> Result<Option<(String, Option<String>)>, String> {
        let out = incus
            .incus_cli(&["list", "--format", "json", name])
            .map_err(|error| format!("incus list {name}: {error}"))?;
        if !out.ok() {
            return Err(format!(
                "incus list {name}: exit {}: {}",
                out.exit_code,
                out.stderr.trim()
            ));
        }
        let listed: Vec<serde_json::Value> = serde_json::from_str(&out.stdout)
            .map_err(|error| format!("incus list {name}: {error}"))?;
        let Some(instance) = listed.iter().find(|i| i["name"].as_str() == Some(name)) else {
            return Ok(None);
        };
        let uuid = instance["config"]["volatile.uuid"]
            .as_str()
            .ok_or_else(|| format!("{name} is listed without a volatile.uuid"))?;
        let lease = instance["config"][LEASE_KEY].as_str().map(str::to_string);
        Ok(Some((uuid.to_string(), lease)))
    }

    /// `incus delete --force` of a container this run created.
    fn delete_owned(incus: &LinuxIncusSubstrate, prefix: &str, name: &str) -> Result<(), String> {
        let name = owned(prefix, name)?;
        incus
            .destroy_container(name)
            .map_err(|error| format!("incus delete --force {name}: {error}"))
    }

    /// A substrate controller over Incus with the M11 Incus rung's arbiter
    /// (an instance named by its container name) and the owning-lease fence
    /// of Task-Resource-Management §8.3, as the production controller's
    /// worker does it: `terminate` reads the container's [`LEASE_KEY`]
    /// immediately before the delete, force-deletes it only when it carries
    /// the stale lease's tag, reads it again right after, and records both
    /// readings with the outcome; `is_gone` holds when no container of that
    /// name carries the tag and none is untagged. It refuses every name this
    /// run did not create.
    pub struct IncusController<'a> {
        incus: &'a LinuxIncusSubstrate,
        prefix: &'a str,
        lease: String,
        evidence: Mutex<Option<StopEvidence>>,
    }

    impl ah_local_db::SubstrateController for IncusController<'_> {
        fn terminate(&self, instance_id: &str) -> Result<(), String> {
            let name = owned(self.prefix, instance_id)?;
            let before = lease_reading(self.incus, name, &self.lease)?;
            let mut evidence = StopEvidence {
                before: Some(before.clone()),
                ..StopEvidence::default()
            };
            let last = if before == "stale" {
                delete_owned(self.incus, self.prefix, name)?;
                evidence.deleted = true;
                let after = lease_reading(self.incus, name, &self.lease)?;
                evidence.after = Some(after.clone());
                after
            } else {
                before
            };
            evidence.outcome = match last.as_str() {
                "absent" => "confirmed-gone",
                other if other.starts_with("other-lease:") => "confirmed-gone",
                "untagged" => "unverifiable",
                _ => "not-confirmed",
            }
            .to_string();
            if last == "untagged" {
                evidence.unverifiable = Some(format!(
                    "the container {name} carries no {LEASE_KEY}: it is not terminated and the \
                     stale instance is not counted absent while it is there"
                ));
            }
            *self.evidence.lock().map_err(|_| "the evidence is poisoned")? = Some(evidence);
            Ok(())
        }

        fn is_gone(&self, instance_id: &str) -> bool {
            owned(self.prefix, instance_id).is_ok()
                && lease_reading(self.incus, instance_id, &self.lease)
                    .is_ok_and(|reading| reading == "absent" || reading.starts_with("other-lease:"))
        }
    }

    impl Evidenced for IncusController<'_> {
        fn evidence(&self) -> Result<StopEvidence, String> {
            self.evidence
                .lock()
                .map_err(|_| "the evidence is poisoned".to_string())?
                .clone()
                .ok_or_else(|| "the fence recorded no evidence".to_string())
        }
    }

    pub struct IncusHost {
        pub incus: LinuxIncusSubstrate,
        pub image: String,
        /// `PREFIX` plus a random part: unique to this run.
        pub prefix: String,
        /// Every container name this run asked Incus to create, in order,
        /// recorded before the request.
        pub created: Mutex<Vec<String>>,
    }

    impl IncusHost {
        /// Delete every container this run created, by exact name, and
        /// confirm each absent. The names and their outcome.
        pub fn clean_up(&self) -> Vec<(String, Result<(), String>)> {
            let names = self.created.lock().map(|names| names.clone()).unwrap_or_default();
            names
                .into_iter()
                .map(|name| {
                    let outcome = delete_owned(&self.incus, &self.prefix, &name).and_then(|()| {
                        match listed_uuid(&self.incus, &name)? {
                            None => Ok(()),
                            Some(uuid) => Err(format!("still listed ({uuid})")),
                        }
                    });
                    (name, outcome)
                })
                .collect()
        }
    }

    impl Drop for IncusHost {
        fn drop(&mut self) {
            // On a panic, the test's own clean-up did not run.
            if std::thread::panicking() {
                for (name, outcome) in self.clean_up() {
                    eprintln!("incus clean-up after a failure: {name}: {outcome:?}");
                }
            }
        }
    }

    impl IncusHost {
        /// `incus launch` of a container this run names, carrying `lease` as
        /// its [`LEASE_KEY`] (none for an untagged one), and wait until it
        /// runs. `handle` is the lease that records it, which the fence of
        /// the container names as the stale lease.
        fn launch_with(
            &self,
            name: &str,
            lease: Option<&str>,
            handle: &str,
        ) -> Result<Instance, String> {
            let name = owned(&self.prefix, name)?;
            {
                let mut created = self
                    .created
                    .lock()
                    .map_err(|_| "the record of created containers is poisoned".to_string())?;
                // A recreation takes a name again; it is removed once.
                if !created.iter().any(|known| known == name) {
                    created.push(name.to_string());
                }
            }
            let image = format!("local:{}", self.image);
            let config = lease.map(|lease| format!("{LEASE_KEY}={lease}"));
            let mut args = vec!["launch", image.as_str(), name];
            if let Some(config) = config.as_deref() {
                args.extend(["-c", config]);
            }
            let out = self
                .incus
                .incus_cli(&args)
                .map_err(|error| format!("incus launch {image} {name}: {error}"))?;
            if !out.ok() {
                return Err(format!(
                    "incus launch {image} {name}: exit {}: {}",
                    out.exit_code,
                    out.stderr.trim()
                ));
            }
            let deadline = Instant::now() + Duration::from_secs(60);
            loop {
                let status = self
                    .incus
                    .incus_cli(&["list", "--format", "csv", "-c", "ns", name])
                    .map_err(|error| format!("incus list {name}: {error}"))?;
                if status.stdout.lines().any(|line| line.trim() == format!("{name},RUNNING")) {
                    break;
                }
                if Instant::now() >= deadline {
                    return Err(format!("{name} is not running: {}", status.stdout.trim()));
                }
                std::thread::sleep(Duration::from_millis(500));
            }
            let birth = listed_uuid(&self.incus, name)?
                .ok_or_else(|| format!("{name} is not listed after its launch"))?;
            Ok(Instance {
                id: name.to_string(),
                name: name.to_string(),
                birth,
                handle: handle.to_string(),
            })
        }
    }

    impl SubstrateHost for IncusHost {
        fn launch(&self, name: &str) -> Result<Instance, String> {
            let lease = format!("lease-{name}");
            self.launch_with(name, Some(&lease), &lease)
        }

        fn launch_untagged(&self, name: &str) -> Result<Instance, String> {
            // Recorded as its lease's instance, created before R3 tagging.
            self.launch_with(name, None, &format!("lease-{name}"))
        }

        fn observe(&self, id: &str) -> Result<Option<String>, String> {
            listed_uuid(&self.incus, id)
        }

        fn listed_name(&self, id: &str) -> Result<Option<String>, String> {
            // An Incus instance's id is its name.
            Ok(listed_uuid(&self.incus, id)?.map(|_| id.to_string()))
        }

        fn recreate(&self, stale: &Instance) -> Result<Instance, String> {
            // Another lease's container under the stale one's name (and id).
            let other = format!("lease-other-{}", stale.name);
            self.launch_with(&stale.name, Some(&other), &other)
        }

        fn vanish(&self, instance: &Instance) -> Result<(), String> {
            delete_owned(&self.incus, &self.prefix, &instance.id)
        }

        fn fence(&self, stale: &Instance) -> Result<Box<dyn SubstrateFence + '_>, String> {
            let controller = IncusController {
                incus: &self.incus,
                prefix: &self.prefix,
                lease: stale.handle.clone(),
                evidence: Mutex::new(None),
            };
            Ok(Box::new(CoordinatedFence::new(
                &stale.name,
                &stale.id,
                controller,
            )?))
        }

        fn reuse(&self) -> Reuse {
            Reuse::NameIsId
        }

        fn identity_limit(&self) -> Option<String> {
            None
        }

        fn patience(&self) -> Duration {
            Duration::from_secs(60)
        }

        fn release(&self, instance: &Instance) {
            if matches!(listed_uuid(&self.incus, &instance.id), Ok(Some(uuid)) if uuid == instance.birth)
            {
                let _ = delete_owned(&self.incus, &self.prefix, &instance.id);
            }
        }
    }

    /// Whether `alias` names an image already in the local image store.
    pub fn local_image(incus: &LinuxIncusSubstrate, alias: &str) -> Result<bool, String> {
        let out = incus
            .incus_cli(&["image", "list", "local:", "--format", "json"])
            .map_err(|error| format!("incus image list: {error}"))?;
        if !out.ok() {
            return Err(format!(
                "incus image list: exit {}: {}",
                out.exit_code,
                out.stderr.trim()
            ));
        }
        let images: Vec<serde_json::Value> = serde_json::from_str(&out.stdout)
            .map_err(|error| format!("incus image list: {error}"))?;
        Ok(images.iter().any(|image| {
            image["type"].as_str() == Some("container")
                && image["aliases"].as_array().is_some_and(|aliases| {
                    aliases.iter().any(|a| a["name"].as_str() == Some(alias))
                })
        }))
    }
}

#[cfg(target_os = "linux")]
#[test]
fn test_session_supervision_process_tree_fence_substrate_contract_incus() {
    use ah_m15_substrate::LinuxIncusSubstrate;
    use incus::{IMAGE_ENV, IncusHost, PREFIX, local_image};

    const NAME: &str = "test_session_supervision_process_tree_fence_substrate_contract_incus";
    let Ok(image) = std::env::var(IMAGE_ENV) else {
        eprintln!(
            "SKIP {NAME}: set {IMAGE_ENV} to a container image alias already in the local \
             Incus image store to run the substrate cases against real containers"
        );
        return;
    };
    let mut log = TestLog::new(NAME).expect("test log");
    let incus = LinuxIncusSubstrate::new();
    // Never download: the image must already be local.
    match local_image(&incus, &image) {
        Ok(true) => {}
        Ok(false) => panic!("M4-D5 BLOCKED: incus image: no local container image '{image}'"),
        Err(error) => panic!("incus is not usable here: {error}"),
    }
    let random = uuid::Uuid::new_v4().simple().to_string();
    let host = IncusHost {
        incus,
        image,
        prefix: format!("{PREFIX}{}-", &random[..8]),
        created: std::sync::Mutex::new(Vec::new()),
    };
    log.record(format!("run prefix: {}", host.prefix));
    let report = run(&host, &host.prefix);
    let cleaned = host.clean_up();
    log.record(summarize("incus controller on Incus", &report));
    for (name, outcome) in &cleaned {
        log.record(format!(
            "created {name}; removed and confirmed absent: {outcome:?}"
        ));
    }
    for failure in &report.failures {
        log.record(format!("failure: {failure}"));
    }
    let leaked: Vec<_> = cleaned.iter().filter(|(_, outcome)| outcome.is_err()).collect();
    assert!(leaked.is_empty(), "containers not removed: {leaked:?}");
    // Vacuity guards: every case ran in full, the reuse case on a
    // recreation that took the stale container's name, which is its id.
    assert!(report.checks >= 24, "too few checks ran: {}", report.checks);
    assert!(
        report.not_applicable.is_empty(),
        "a case was skipped: {:?}",
        report.not_applicable
    );
    assert!(
        report.failures.is_empty(),
        "contract failures:\n{}",
        report.failures.join("\n")
    );
}
