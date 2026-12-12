// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The substrate cases of the shared fence contract suite: the same property
//! as the process-tree cases of [`super`] (Agent Session Supervision §4 step
//! 6, Task-Resource-Management §8.3 and §8.6), for an execution that lives in
//! a VM or container the substrate's control plane stops.
//!
//! A process tree is fenced through a [`ProcessContainer`]; a substrate
//! instance is fenced through a substrate controller and the restart
//! coordinator that gates the replacement on it
//! (`ah_local_db::SubstrateController`, `ah_local_db::RestartCoordinator`).
//! This crate sits below both, so the suite reaches them through a
//! [`SubstrateHost`], which also supplies an inventory reading of its own to
//! check the controller's answers against, and records its findings in the
//! same [`ContractReport`].
//!
//! The suite starts only its own instances, through the host, and asks the
//! host to stop only those.
//!
//! # Cases
//!
//! 1. **Exact instance stop.** A stale instance and an unrelated one run. The
//!    controller does not answer "gone" for the live stale instance, and the
//!    replacement is refused before the controller's confirmation (also after
//!    the stop was issued). After the stop the confirmation comes, the stale
//!    instance is absent from the inventory under its birth identity, the
//!    unrelated instance still runs, and only then the replacement is
//!    accepted.
//!    The fence's evidence holds the owning-lease-tag reading immediately
//!    before the delete (the stale instance's) and the one right after it
//!    (none listed under the id).
//! 2. **Reused name or id.** The stale instance ended without the fence (it
//!    crashed and the substrate removed it), and a new instance under another
//!    lease took its name, and where the substrate keys instances by name also
//!    its id. The fence of the stale instance confirms it gone with the new
//!    instance still running, and the new instance survives the stop: it is
//!    neither taken for the stale instance's presence nor stopped in its place
//!    (Task-Resource-Management §8.3, "Which instance is the stale one": the
//!    stale instance is the one under the id that carries the stale lease's
//!    own R3 owning-lease tag). The evidence shows nothing was deleted. A host
//!    whose controller cannot tell the two apart declares that limitation
//!    ([`SubstrateHost::identity_limit`]) and is not asked to meet it.
//! 3. **Untagged instance.** The lease's recorded instance carries no
//!    owning-lease tag (it was created before R3 tagging), so it can be
//!    neither confirmed as the stale one nor told apart from a newcomer
//!    (§8.3, "Untagged instance"). The fence does not answer it gone, does not
//!    stop it, does not confirm, and the replacement stays refused (§8.6); its
//!    evidence reports the instance as unverifiable.
//!
//! [`ProcessContainer`]: crate::traits::ProcessContainer

use std::time::{Duration, Instant};

use super::ContractReport;

/// An instance a [`SubstrateHost`] started for the suite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instance {
    /// The id the substrate's inventory lists it under, and the id the fence
    /// is given (the lease's recorded instance id).
    pub id: String,
    /// The substrate name it runs under.
    pub name: String,
    /// Its birth identity as the inventory reports it (a creation serial or
    /// the substrate's per-instance UUID): two instances that share an id or
    /// a name never share it.
    pub birth: String,
    /// The host's own reference to it (a lease id, a container name), opaque
    /// to the suite.
    pub handle: String,
}

/// What a recreated instance shares with the instance it replaced, on this
/// substrate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reuse {
    /// The name only: the substrate gives every instance a new id (EC2
    /// instance ids are never reused).
    Name,
    /// The name, which is also the id (an Incus instance, a GCE instance).
    NameIsId,
}

/// What the fence recorded about its stop (Task-Resource-Management §8.3):
/// the owning-lease-tag readings of the instance under the stale lease's id,
/// as the controller took them, and the outcome. A reading is `absent` (none
/// listed under the id), `stale` (it carries the stale lease's own tag),
/// `other-lease:<id>` or `untagged`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StopEvidence {
    /// The reading immediately before the delete (the only one when nothing
    /// was deleted).
    pub before: Option<String>,
    /// Whether the controller deleted an instance.
    pub deleted: bool,
    /// The reading right after the delete, when it ran.
    pub after: Option<String>,
    /// `confirmed-gone`, `not-confirmed`, `unverifiable`, `unreadable` or
    /// `delete-failed`.
    pub outcome: String,
    /// The report to the operator of an untagged instance under the id.
    pub unverifiable: Option<String>,
}

/// The fence of one stale instance: the controller bound to it and the
/// restart coordinator that gates the replacement on the controller's
/// confirmation. The epoch is already bumped when the host hands it out.
pub trait SubstrateFence {
    /// The controller's own answer to "is the stale instance gone?", asked
    /// directly (`SubstrateController::is_gone`).
    fn is_gone(&self) -> bool;

    /// Issue the stop through the coordinator (`RestartCoordinator::stonith`).
    ///
    /// # Errors
    ///
    /// The controller or the coordinator refused it.
    fn stonith(&mut self) -> Result<(), String>;

    /// Ask the coordinator for the controller's confirmation
    /// (`RestartCoordinator::confirm_gone`): `Ok(true)` once confirmed.
    ///
    /// # Errors
    ///
    /// The coordinator refused the step.
    fn confirm_gone(&mut self) -> Result<bool, String>;

    /// Ask the coordinator to accept the replacement on the confirmation path
    /// of Task-Resource-Management §8.6 (a), not on the fenced-snapshot path
    /// (b), which does not depend on the substrate.
    ///
    /// # Errors
    ///
    /// The replacement was refused.
    fn accept_replacement(&mut self) -> Result<(), String>;

    /// What the controller recorded about its latest stop attempt.
    ///
    /// # Errors
    ///
    /// No evidence was recorded, or it could not be read.
    fn evidence(&self) -> Result<StopEvidence, String>;
}

/// What a substrate supplies to the suite.
pub trait SubstrateHost {
    /// Start an instance the way production provisions one, for `name` (its
    /// name, or the session the provisioning derives its name from), and wait
    /// until it runs. The [`Instance`] carries the name it runs under.
    ///
    /// # Errors
    ///
    /// It could not be started.
    fn launch(&self, name: &str) -> Result<Instance, String>;

    /// The birth identity of the instance the inventory lists under `id`, or
    /// `None` when it lists none. Read from the substrate's inventory, not
    /// through the controller under test.
    ///
    /// # Errors
    ///
    /// The inventory could not be read.
    fn observe(&self, id: &str) -> Result<Option<String>, String>;

    /// The name of the instance the inventory lists under `id`, or `None`
    /// when it lists none. Read from the substrate's inventory, like
    /// [`observe`](Self::observe).
    ///
    /// # Errors
    ///
    /// The inventory could not be read.
    fn listed_name(&self, id: &str) -> Result<Option<String>, String>;

    /// Start an instance like [`launch`](Self::launch), recorded as its
    /// lease's instance, but carrying no owning-lease tag, as an instance
    /// created before R3 tagging does.
    ///
    /// # Errors
    ///
    /// It could not be started.
    fn launch_untagged(&self, name: &str) -> Result<Instance, String>;

    /// A new instance under the name of `stale`, which has ended, created as
    /// the substrate lets anyone create one by that name (another owner, or
    /// a replacement), under another lease than the stale instance's: it
    /// carries that lease's owning-lease tag. Where the substrate keys
    /// instances by name it also takes the stale one's id.
    ///
    /// # Errors
    ///
    /// It could not be created.
    fn recreate(&self, stale: &Instance) -> Result<Instance, String>;

    /// Remove `instance` outside the fence, as a crash and the substrate's
    /// own clean-up would.
    ///
    /// # Errors
    ///
    /// It could not be removed.
    fn vanish(&self, instance: &Instance) -> Result<(), String>;

    /// The fence of `stale`, epoch bumped.
    ///
    /// # Errors
    ///
    /// The fence could not be set up.
    fn fence(&self, stale: &Instance) -> Result<Box<dyn SubstrateFence + '_>, String>;

    /// What a recreated instance shares with the one it replaced here.
    fn reuse(&self) -> Reuse;

    /// `Some(reason)` when the controller under test cannot tell a recreated
    /// instance from the stale one it replaced; case 2 is then declared not
    /// applicable with that reason.
    fn identity_limit(&self) -> Option<String>;

    /// How long to wait for a confirmation.
    fn patience(&self) -> Duration;

    /// Stop `instance` if it still runs, for clean-up; never asserts.
    fn release(&self, instance: &Instance);
}

/// Run every substrate case against `host`; `prefix` starts the name of every
/// instance the suite asks for (the host may require its own run prefix).
pub fn run(host: &dyn SubstrateHost, prefix: &str) -> ContractReport {
    let mut report = ContractReport::default();
    exact_instance_stop(host, prefix, &mut report);
    reused_name_or_id(host, prefix, &mut report);
    untagged_instance(host, prefix, &mut report);
    report
}

/// How long the untagged case waits for a confirmation that must not come.
const NO_CONFIRMATION_WAIT: Duration = Duration::from_secs(3);

/// Poll the coordinator's confirmation until it comes or `patience` ends.
fn await_confirmation(fence: &mut dyn SubstrateFence, patience: Duration) -> Result<bool, String> {
    let deadline = Instant::now() + patience;
    loop {
        if fence.confirm_gone()? {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn exact_instance_stop(host: &dyn SubstrateHost, prefix: &str, report: &mut ContractReport) {
    let stale = match host.launch(&format!("{prefix}stale")) {
        Ok(stale) => stale,
        Err(error) => {
            report.check(false, || format!("exact instance: launch failed: {error}"));
            return;
        }
    };
    let unrelated = match host.launch(&format!("{prefix}unrelated")) {
        Ok(unrelated) => unrelated,
        Err(error) => {
            report.check(false, || {
                format!("exact instance: unrelated launch failed: {error}")
            });
            host.release(&stale);
            return;
        }
    };
    exact_instance_stop_body(host, &stale, &unrelated, report);
    host.release(&unrelated);
    host.release(&stale);
}

fn exact_instance_stop_body(
    host: &dyn SubstrateHost,
    stale: &Instance,
    unrelated: &Instance,
    report: &mut ContractReport,
) {
    for (role, instance) in [("stale", stale), ("unrelated", unrelated)] {
        let seen = host.observe(&instance.id);
        report.check(seen.as_ref() == Ok(&Some(instance.birth.clone())), || {
            format!(
                "exact instance: the {role} instance {} is not running: {seen:?}",
                instance.id
            )
        });
    }
    let mut fence = match host.fence(stale) {
        Ok(fence) => fence,
        Err(error) => {
            report.check(false, || format!("exact instance: fence failed: {error}"));
            return;
        }
    };
    report.check(!fence.is_gone(), || {
        format!(
            "exact instance: the live stale instance {} was answered gone",
            stale.id
        )
    });
    report.check(fence.accept_replacement().is_err(), || {
        "replacement: accepted while the stale instance runs".into()
    });
    let stonith = fence.stonith();
    report.check(stonith.is_ok(), || {
        format!("exact instance: stop failed: {stonith:?}")
    });
    // Accepting now would take the issued stop for the confirmation.
    report.check(fence.accept_replacement().is_err(), || {
        "replacement: accepted after the stop was issued, before its confirmation".into()
    });
    let confirmed = await_confirmation(fence.as_mut(), host.patience());
    report.check(confirmed == Ok(true), || {
        format!("exact instance: not confirmed gone after the stop: {confirmed:?}")
    });
    let seen = host.observe(&stale.id);
    report.check(
        matches!(&seen, Ok(birth) if birth.as_ref() != Some(&stale.birth)),
        || {
            format!(
                "exact instance: the stale instance {} still runs after the confirmation: {seen:?}",
                stale.id
            )
        },
    );
    let seen = host.observe(&unrelated.id);
    report.check(seen.as_ref() == Ok(&Some(unrelated.birth.clone())), || {
        format!(
            "exact instance: the unrelated instance {} did not survive: {seen:?}",
            unrelated.id
        )
    });
    let evidence = fence.evidence();
    report.check(
        matches!(&evidence, Ok(e) if e.before.as_deref() == Some("stale")
            && e.deleted
            && e.after.as_deref() == Some("absent")
            && e.outcome == "confirmed-gone"),
        || {
            format!(
                "exact instance: the fence did not record the stale reading before its delete \
                 and the absent reading after it: {evidence:?}"
            )
        },
    );
    let accepted = fence.accept_replacement();
    report.check(accepted.is_ok(), || {
        format!("exact instance: the replacement was refused after confirmation: {accepted:?}")
    });
}

fn reused_name_or_id(host: &dyn SubstrateHost, prefix: &str, report: &mut ContractReport) {
    if let Some(limit) = host.identity_limit() {
        report.not_applicable.push(format!("reused name or id: {limit}"));
        return;
    }
    let stale = match host.launch(&format!("{prefix}reused")) {
        Ok(stale) => stale,
        Err(error) => {
            report.check(false, || format!("reuse: launch failed: {error}"));
            return;
        }
    };
    // The fence is bound to the stale instance while it runs, as a supervisor
    // binds it to the recorded identity.
    // The name the inventory gives it, read before it ends.
    let stale_name = host.listed_name(&stale.id);
    let mut fence = match host.fence(&stale) {
        Ok(fence) => fence,
        Err(error) => {
            report.check(false, || format!("reuse: fence failed: {error}"));
            host.release(&stale);
            return;
        }
    };
    report.check(!fence.is_gone(), || {
        format!(
            "reuse: the live stale instance {} was answered gone",
            stale.id
        )
    });
    let vanished = host.vanish(&stale);
    report.check(vanished.is_ok(), || {
        format!("reuse: the stale instance did not end: {vanished:?}")
    });
    let recreation = match host.recreate(&stale) {
        Ok(recreation) => recreation,
        Err(error) => {
            report.check(false, || format!("reuse: the recreation failed: {error}"));
            return;
        }
    };
    // Vacuity: the recreation really took what this substrate reuses, as
    // the inventory lists the two.
    let shares_id = recreation.id == stale.id;
    let recreation_name = host.listed_name(&recreation.id);
    report.check(
        matches!(&stale_name, Ok(Some(_)))
            && recreation_name == stale_name
            && recreation.birth != stale.birth
            && shares_id == (host.reuse() == Reuse::NameIsId),
        || {
            format!(
                "reuse: the recreation did not reuse as {:?} declares: {recreation:?} \
                 (listed as {recreation_name:?}) after {stale:?} (listed as {stale_name:?})",
                host.reuse()
            )
        },
    );
    let stonith = fence.stonith();
    report.check(stonith.is_ok(), || {
        format!("reuse: stop failed: {stonith:?}")
    });
    let confirmed = await_confirmation(fence.as_mut(), host.patience());
    report.check(confirmed == Ok(true), || {
        format!(
            "reuse: the stale instance was not confirmed gone while {} runs under its name: {confirmed:?}",
            recreation.id
        )
    });
    let seen = host.observe(&recreation.id);
    report.check(seen.as_ref() == Ok(&Some(recreation.birth.clone())), || {
        format!(
            "reuse: the instance reusing {} was stopped as the stale one: {seen:?}",
            stale.name
        )
    });
    let evidence = fence.evidence();
    report.check(
        matches!(&evidence, Ok(e) if !e.deleted
            && e.before.as_deref().is_some_and(|before| before == "absent"
                || before.starts_with("other-lease:"))
            && e.outcome == "confirmed-gone"),
        || {
            format!(
                "reuse: the fence's evidence does not show the stale instance gone with \
                 nothing deleted: {evidence:?}"
            )
        },
    );
    host.release(&recreation);
}

fn untagged_instance(host: &dyn SubstrateHost, prefix: &str, report: &mut ContractReport) {
    let untagged = match host.launch_untagged(&format!("{prefix}untagged")) {
        Ok(untagged) => untagged,
        Err(error) => {
            report.check(false, || format!("untagged: launch failed: {error}"));
            return;
        }
    };
    untagged_instance_body(host, &untagged, report);
    host.release(&untagged);
}

fn untagged_instance_body(
    host: &dyn SubstrateHost,
    untagged: &Instance,
    report: &mut ContractReport,
) {
    let mut fence = match host.fence(untagged) {
        Ok(fence) => fence,
        Err(error) => {
            report.check(false, || format!("untagged: fence failed: {error}"));
            return;
        }
    };
    report.check(!fence.is_gone(), || {
        format!(
            "untagged: the untagged instance {} was answered gone",
            untagged.id
        )
    });
    let stonith = fence.stonith();
    report.check(stonith.is_ok(), || {
        format!("untagged: stop failed: {stonith:?}")
    });
    let confirmed = await_confirmation(fence.as_mut(), NO_CONFIRMATION_WAIT.min(host.patience()));
    report.check(confirmed == Ok(false), || {
        format!(
            "untagged: confirmed gone while an untagged instance is listed under {}: {confirmed:?}",
            untagged.id
        )
    });
    report.check(fence.accept_replacement().is_err(), || {
        "untagged: the replacement was accepted while an untagged instance is listed under the id"
            .into()
    });
    let seen = host.observe(&untagged.id);
    report.check(seen.as_ref() == Ok(&Some(untagged.birth.clone())), || {
        format!(
            "untagged: the untagged instance {} was stopped: {seen:?}",
            untagged.id
        )
    });
    let evidence = fence.evidence();
    report.check(
        matches!(&evidence, Ok(e) if !e.deleted
            && e.before.as_deref() == Some("untagged")
            && e.outcome == "unverifiable"
            && e.unverifiable.is_some()),
        || {
            format!(
                "untagged: the instance was not reported unverifiable with nothing deleted: \
                 {evidence:?}"
            )
        },
    );
}
