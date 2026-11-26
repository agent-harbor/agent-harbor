// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros.
#![allow(clippy::disallowed_methods)]

//! Where a Manager session is placed (FM22, Bridge Manager BRM1;
//! `specs/Manager-Agent.md` FM-AREQ51, operator decision D1, 2026-11-24:
//! "The manager session is not different from any other session. The user can
//! start by designating an executor and the system can use its standard
//! algorithm to pick an executor when it's not specified."): a turn posted to
//! a Manager conversation spawns a session of the Manager that is an ordinary
//! task, placed like any session.
//!
//! The hub is the production server over the harness's `TestTaskController`
//! (see `common/manager_hub.rs`), with executors enrolled the way the gateway
//! leaves them. The placement is read from the durable placement of the
//! session the turn spawned (`hosted_executor_assignments`), the record any
//! placed session leaves, and compared with where an ordinary task with no
//! `--executor` is placed by the same hub.
//!
//! # Mocks
//!
//! The runtime backend is `TestTaskController`, which runs no agent (the
//! plan names the LLM API Proxy scenario mock for the LLM only; no test here
//! needs an LLM answer, because the session's placement is decided before any
//! agent speaks). The executors are a database fleet nothing claims work
//! from.
//!
//! `a_pinned_manager_keeps_its_executor` builds the request of a Manager
//! session with the production builder (`manager_task_request`), whose launch
//! settings carry `managerFeed.launchConfig.pinnedExecutor`
//! (`ManagerFeedLaunch`), and submits it as a task of the tenant to the same
//! hub, so the placement read is the hub's own. The `managerFeed` setting is
//! removed from the submitted copy: only the Manager's own in-process launch
//! may carry it, and `validate_manager_feed` refuses it on a session placed on
//! an executor (a spec/code disagreement reported with the change).

mod common;
#[path = "common/manager_hub.rs"]
mod manager_hub;

use manager_hub::{DUE, Findings, Hub, HubSpec, Shape, default_org, manager_choice, run_large};

const EXECUTOR_ONE: &str = "fleet-executor-one";
const EXECUTOR_TWO: &str = "fleet-executor-two";

/// Post a turn to a fresh conversation of `org` and read where the session it
/// spawns was placed: `Ok(Some(executor))` for a placed session, `Ok(None)`
/// for one that ran on the hub itself, `Err` with what was seen when no
/// session was spawned.
async fn spawned_session_placement(hub: &Hub, org: &str) -> Result<Option<String>, String> {
    hub.start_conversation(org, "how is the release train doing?").await;
    let sessions = hub.manager_sessions_within(org, 1, DUE).await;
    let Some(session) = sessions.first() else {
        return Err(format!(
            "the turn spawned no Manager session within {DUE:?}; the Manager is {}",
            hub.manager_state(org).await
        ));
    };
    let id = session["id"].as_str().expect("a session id");
    Ok(hub.placed_on(org, id).await)
}

/// FM-AREQ51, "Executor": a turn posted to a conversation spawns a Manager
/// session on the executor `manager.executor` names when it is set, on a
/// self-hosted fleet hub as on a hosted one, and on the executor the standard
/// selection picks (the one an ordinary task with no `--executor` gets) when
/// it is unset. The session is an ordinary task: nothing in its request makes
/// it run on the hub's own host (the falsifying mutation, restoring
/// `runtime: local` and the fixed `workspace_path`, makes the session land on
/// the hub and this test fail).
#[test]
fn a_conversation_turn_spawns_a_session_on_the_selected_executor() {
    run_large("manager-placement", || async {
        let mut findings = Findings::default();

        // A self-hosted fleet hub (single-user, two enrolled executors) with
        // `manager.executor` naming the second: the session is placed there.
        let org = default_org().to_string();
        let fleet = Hub::start(HubSpec {
            manager_executor: Some(EXECUTOR_TWO.to_string()),
            executors: vec![
                (org.clone(), EXECUTOR_ONE.to_string()),
                (org.clone(), EXECUTOR_TWO.to_string()),
            ],
            ..HubSpec::new(Shape::SingleUser)
        })
        .await;
        let fleet_status = fleet.manager_status(&org).await;
        findings.check(fleet_status["executor"] == EXECUTOR_TWO, || {
            format!("the status does not report manager.executor {EXECUTOR_TWO}: {fleet_status}")
        });
        findings.check(fleet_status["tenant"] == org.as_str(), || {
            format!("the status does not name the tenant {org}: {fleet_status}")
        });
        match spawned_session_placement(&fleet, &org).await {
            Ok(Some(executor)) => findings.check(executor == EXECUTOR_TWO, || {
                format!(
                    "self-hosted hub, manager.executor = {EXECUTOR_TWO}: the session was placed on \
                     {executor}"
                )
            }),
            Ok(None) => findings.note(format!(
                "self-hosted hub, manager.executor = {EXECUTOR_TWO}: the session ran on the hub's own \
                 host (its request carries runtime: local and a fixed workspace_path, so no executor \
                 is asked for), not on {EXECUTOR_TWO}"
            )),
            Err(why) => findings.note(format!("self-hosted hub, manager.executor set: {why}")),
        }

        // A hosted hub (every session is placed on one of its tenant's executors),
        // one tenant with two executors.
        let tenant = uuid::Uuid::new_v4().to_string();
        let executors = vec![
            (tenant.clone(), EXECUTOR_ONE.to_string()),
            (tenant.clone(), EXECUTOR_TWO.to_string()),
        ];

        // `manager.executor` unset: the standard selection decides, as it does for
        // an ordinary task of the same tenant.
        let unset = Hub::start(HubSpec {
            executors: executors.clone(),
            ..HubSpec::new(Shape::Hosted)
        })
        .await;
        let standard = unset.standard_selection(&tenant).await;
        findings.check(standard.is_some(), || {
            "hosted hub: an ordinary task with no --executor was not placed on an executor"
                .to_string()
        });
        match spawned_session_placement(&unset, &tenant).await {
            Ok(placed) => findings.check(placed.is_some() && placed == standard, || {
                format!(
                    "hosted hub, manager.executor unset: the standard selection places an ordinary \
                     task on {standard:?}, the Manager's session was placed on {placed:?}"
                )
            }),
            Err(why) => findings.note(format!("hosted hub, manager.executor unset: {why}")),
        }

        // `manager.executor` set to the executor the standard selection does not
        // pick: the key decides, not the selection.
        let named = match standard.as_deref() {
            Some(EXECUTOR_ONE) => EXECUTOR_TWO,
            _ => EXECUTOR_ONE,
        };
        let set = Hub::start(HubSpec {
            manager_executor: Some(named.to_string()),
            executors,
            ..HubSpec::new(Shape::Hosted)
        })
        .await;
        match spawned_session_placement(&set, &tenant).await {
            Ok(placed) => findings.check(placed.as_deref() == Some(named), || {
                format!(
                    "hosted hub, manager.executor = {named}: the Manager's session was placed on \
                     {placed:?}"
                )
            }),
            Err(why) => findings.note(format!("hosted hub, manager.executor = {named}: {why}")),
        }
        findings.finish();
    });
}

const EXECUTOR_THREE: &str = "fleet-executor-three";

/// A Manager session's launch settings: a fork of a baseline, pinned to
/// `pinned` when it is set.
fn launch_settings(pinned: Option<&str>) -> serde_json::Map<String, serde_json::Value> {
    let mut feed = serde_json::json!({
        "conversation": "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f",
        "launch": "fork",
        "stateDir": "/var/lib/ah/manager-feed",
    });
    if let Some(executor) = pinned {
        feed["launchConfig"] = serde_json::json!({
            "workdir": "/home/op/dotfiles",
            "pinnedExecutor": executor,
        });
    }
    let mut settings = serde_json::Map::new();
    settings.insert("managerFeed".to_string(), feed);
    settings
}

/// Submit `request`, as a Manager session's request is made, as a task of
/// `org` and read where the hub placed its session. The Manager's own launch
/// setting and role label are dropped from the submitted copy (see the module
/// documentation); the executor label is the request's.
async fn placement_of(hub: &Hub, org: &str, mut request: serde_json::Value) -> Option<String> {
    request["agents"][0].as_object_mut().unwrap().remove("settings");
    request["labels"]
        .as_object_mut()
        .unwrap()
        .remove(ah_rest_server::manager_session::MANAGER_ROLE_LABEL);
    request.as_object_mut().unwrap().remove("workspace_path");
    request.as_object_mut().unwrap().remove("working_copy_mode");
    let (status, body) = hub.post(org, "/tasks", &request).await;
    assert!(
        (200..300).contains(&status),
        "the Manager's request was refused ({status}): {body}"
    );
    let session = body["session_ids"][0].as_str().expect("the task's session").to_string();
    hub.placed_on(org, &session).await
}

/// FM-AREQ51, "A pinned launch keeps its executor": a Manager whose launch
/// configuration pins executor X runs on X, though `manager.executor` names Y
/// and the standard selection would choose Z; an unpinned Manager follows
/// `manager.executor`, and with none the standard selection.
#[test]
fn a_pinned_manager_keeps_its_executor() {
    run_large("manager-pinned", || async {
        let mut findings = Findings::default();
        let tenant = uuid::Uuid::new_v4().to_string();
        let all = [EXECUTOR_ONE, EXECUTOR_TWO, EXECUTOR_THREE];
        let executors = |org: &str| -> Vec<(String, String)> {
            all.iter().map(|id| (org.to_string(), (*id).to_string())).collect()
        };

        // The executor the standard selection chooses (Z), on a hub that
        // names none for its Manager.
        let plain = Hub::start(HubSpec {
            executors: executors(&tenant),
            ..HubSpec::new(Shape::Hosted)
        })
        .await;
        let selected = plain.standard_selection(&tenant).await.expect("a placed ordinary task");
        let others: Vec<&str> = all.iter().copied().filter(|id| *id != selected).collect();
        let (pinned, configured) = (others[0], others[1]);

        let choice = manager_choice();
        let request = |settings, executor: Option<&str>| {
            ah_rest_server::manager_fresh_spawn::manager_task_request(
                &choice,
                ah_rest_server::manager_fresh_spawn::FixedDir {
                    path: "/var/lib/ah/manager-workdir",
                    unpinned_runs_here: false,
                },
                executor,
                "evaluate".to_string(),
                "evaluation",
                settings,
                None,
            )
        };

        // Pinned to X, `manager.executor` = Y, the selection would say Z.
        let hub = Hub::start(HubSpec {
            manager_executor: Some(configured.to_string()),
            executors: executors(&tenant),
            ..HubSpec::new(Shape::Hosted)
        })
        .await;
        let pinned_request = request(launch_settings(Some(pinned)), Some(configured));
        findings.check(
            pinned_request["labels"][ah_rest_server::manager_fresh_spawn::EXECUTOR_LABEL] == pinned,
            || format!("a pinned Manager's request does not name {pinned}: {pinned_request}"),
        );
        findings.check(
            pinned_request["workspace_path"] == "/home/op/dotfiles",
            || format!("a pinned launch runs in its launch directory: {pinned_request}"),
        );
        let placed = placement_of(&hub, &tenant, pinned_request).await;
        findings.check(placed.as_deref() == Some(pinned), || {
            format!(
                "pinned to {pinned} (manager.executor {configured}, selection {selected}): placed on {placed:?}"
            )
        });

        // Unpinned: `manager.executor` decides ...
        let unpinned = request(serde_json::Map::new(), Some(configured));
        findings.check(unpinned.get("workspace_path").is_none(), || {
            format!("an unpinned Manager session names a workspace of its own: {unpinned}")
        });
        let placed = placement_of(&hub, &tenant, unpinned).await;
        findings.check(placed.as_deref() == Some(configured), || {
            format!("unpinned, manager.executor {configured}: placed on {placed:?}")
        });
        // ... and with no key, the standard selection.
        let keyless = request(serde_json::Map::new(), None);
        findings.check(
            keyless["labels"]
                .get(ah_rest_server::manager_fresh_spawn::EXECUTOR_LABEL)
                .is_none(),
            || format!("a Manager with no executor names none: {keyless}"),
        );
        let placed = placement_of(&hub, &tenant, keyless).await;
        findings.check(placed.as_deref() == Some(selected.as_str()), || {
            format!(
                "unpinned, no manager.executor: placed on {placed:?}, selection says {selected}"
            )
        });
        findings.finish();
    });
}
