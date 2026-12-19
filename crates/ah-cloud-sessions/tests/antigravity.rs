// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CENV-M8 (`milestones/2026-12-15-Cloud-Environments.milestones.org`):
//! Antigravity's `CloudService` over `agy --remote-agent` in a pty.
//!
//! # Mocks
//!
//! - **agy** is `tests/support/mock_agy.py`, a TUI run in a real pty that
//!   implements the screens of `src/antigravity/screen.rs` (Track G's
//!   captures, and the assumed screens that module marks). The real agy
//!   cannot run here: it needs a Google AI Pro/Ultra login and creates real
//!   cloud VMs. Its "cloud" is one JSON state file shared by every instance,
//!   so the shared current project of real agy CLIs (Track G, 2026-12-16) is
//!   reproduced, and every action is logged as an event the tests read.
//! - **GitHub** is local bare repositories reached through `file://`; the
//!   mock VM pushes the branch the prompt names, and `git ls-remote` reads it.
//!
//! Real: the pty, the driver's keys and waits, the editor stand-in agy runs,
//! the current-project lock (`flock`), the renderer and its digest, the
//! binding store, git.

#[path = "support/world.rs"]
mod world;

use ah_cloud_sessions::antigravity::AntigravityService;
use ah_cloud_sessions::cloud_service::{
    Account, Answer, CloudService, Cursor, PendingRequest, SessionRef, TaskResult, UserMessage,
};
use ah_cloud_sessions::state::CloudState;
use ah_cloud_sessions::{ApplyOutcome, RenderedEnvironment, ServiceId, binding};
use serde_json::json;
use world::{CANARY, World, bound, declaration, rendered, setup_script, task};

async fn apply(
    world: &World,
    r: &RenderedEnvironment,
) -> Result<ApplyOutcome, binding::ApplyError> {
    binding::apply(
        &world.service(),
        &world.store(),
        &Account("default".into()),
        r,
        false,
        false,
        1,
    )
    .await
}

/// Every poll's states until `finished` (or the limit), with the last cursor.
async fn follow(svc: &AntigravityService, s: &SessionRef, max: usize) -> (Vec<CloudState>, Cursor) {
    let mut cursor = Cursor::default();
    let mut states = Vec::new();
    for _ in 0..max {
        let (events, next) = svc.poll(s, cursor).await.unwrap();
        cursor = next;
        states.extend(events.iter().map(|e| e.state));
        if states.last() == Some(&CloudState::Finished) {
            break;
        }
    }
    (states, cursor)
}

#[tokio::test(flavor = "multi_thread")]
async fn antigravity_env_apply_writes_the_rendered_setup_script() {
    let world = World::new();
    let first = rendered(&declaration(
        "canary",
        &[CANARY],
        "repro hooks ensure --vcs",
    ));

    // Not applied: the project is created, the repository attached and the
    // rendered setup script written through the editor stand-in.
    let outcome = apply(&world, &first).await.unwrap();
    let ApplyOutcome::Applied { binding: b } = outcome else {
        panic!("{outcome:?}")
    };
    assert_eq!(b.environment_id, "canary");
    assert_eq!(b.digest, first.digest());
    let project = &world.mock_state()["projects"]["canary"];
    assert_eq!(
        project["setup_script"],
        setup_script(&first),
        "the rendered script is what agy saved"
    );
    assert_eq!(project["repos"], json!([CANARY]));
    assert_eq!(world.events("saved").len(), 1);
    let starts = world.events("start").len();

    // Unchanged: agy is not started at all.
    let outcome = apply(&world, &first).await.unwrap();
    assert!(
        matches!(outcome, ApplyOutcome::Unchanged { .. }),
        "{outcome:?}"
    );
    assert_eq!(
        world.events("start").len(),
        starts,
        "an unchanged digest never runs agy"
    );

    // A changed on-start: the existing project is edited, only its script.
    let second = rendered(&declaration("canary", &[CANARY], "echo second"));
    assert_ne!(setup_script(&first), setup_script(&second));
    let outcome = apply(&world, &second).await.unwrap();
    assert!(
        matches!(outcome, ApplyOutcome::Applied { .. }),
        "{outcome:?}"
    );
    let state = world.mock_state();
    assert_eq!(
        state["projects"]["canary"]["setup_script"],
        setup_script(&second)
    );
    assert!(setup_script(&second).contains("echo second"));
    assert_eq!(
        state["projects"].as_object().unwrap().len(),
        2,
        "edited, not created again"
    );
    assert_eq!(world.events("saved").len(), 2);
    assert_eq!(
        world
            .store()
            .get(ServiceId::Antigravity, "default", "reprobuild")
            .unwrap()
            .unwrap()
            .digest,
        second.digest()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn antigravity_env_apply_names_the_owner_when_the_github_app_is_missing() {
    let world = World::new();
    let r = rendered(&declaration(
        "mixed",
        &[CANARY, "metacraft-labs/reprobuild"],
        "true",
    ));
    let err = apply(&world, &r).await.unwrap_err();
    let binding::ApplyError::Service(err) = err else {
        panic!("{err:?}")
    };
    assert_eq!(err.code(), "github_app_missing", "{err}");
    let text = err.to_string();
    for needle in [
        "metacraft-labs/reprobuild",
        "An owner of metacraft-labs",
        "antigravity-for-github",
        "https://github.com/apps/antigravity-for-github/installations/new",
    ] {
        assert!(text.contains(needle), "{needle:?} missing from: {text}");
    }
    assert!(
        !text.contains("agent-harbor,"),
        "an installed owner is not blamed: {text}"
    );
    assert!(
        world.mock_state()["projects"].get("mixed").is_none(),
        "nothing saved"
    );
    assert!(
        world.store().load().unwrap().is_empty(),
        "no binding recorded"
    );

    // GitHub not connected at all: a different, equally actionable error.
    world.set("github_connected", json!(false));
    let r = rendered(&declaration("canary", &[CANARY], "true"));
    let binding::ApplyError::Service(err) = apply(&world, &r).await.unwrap_err() else {
        panic!()
    };
    assert_eq!(err.code(), "github_not_connected", "{err}");
    assert!(err.to_string().contains("connect it"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn antigravity_sign_in_is_required_and_named() {
    let world = World::new();
    world.set("signed_in", json!(false));
    let r = rendered(&declaration("canary", &[CANARY], "true"));
    let binding::ApplyError::Service(err) = apply(&world, &r).await.unwrap_err() else {
        panic!()
    };
    assert_eq!(err.code(), "login_required", "{err}");
    assert!(err.to_string().contains("sign in"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn antigravity_launch_follow_result_send() {
    let world = World::new();
    let svc = world.service();
    apply(&world, &rendered(&declaration("canary", &[CANARY], "true")))
        .await
        .unwrap();

    let s = svc
        .launch(
            &Account("default".into()),
            &bound("canary"),
            &task("readme-hello"),
        )
        .await
        .unwrap();
    assert_eq!(s.service, ServiceId::Antigravity);
    let conv = world.mock_state()["conversations"][&s.session_id].clone();
    assert_eq!(
        conv["project"], "canary",
        "the prompt went to the bound project"
    );
    let prompt = conv["prompt"].as_str().unwrap();
    assert!(
        prompt.starts_with("Make the canary's README say hello."),
        "{prompt}"
    );
    assert!(
        prompt.contains("`ah/antigravity/readme-hello`") && prompt.contains(CANARY),
        "{prompt}"
    );
    assert_eq!(
        svc.result(&s).await.unwrap(),
        TaskResult::None,
        "nothing pushed yet"
    );

    // Follow: running, then finished once the VM pushed and the turn ended.
    let (states, cursor) = follow(&svc, &s, 4).await;
    assert_eq!(states, [CloudState::Running, CloudState::Finished]);
    let (again, _) = svc.poll(&s, cursor).await.unwrap();
    assert!(
        again.is_empty(),
        "an unchanged state is not reported twice: {again:?}"
    );
    assert_eq!(
        svc.result(&s).await.unwrap(),
        TaskResult::Branch {
            repo: Some(CANARY.into()),
            branch: "ah/antigravity/readme-hello".into()
        }
    );

    // Send: typed into the conversation, sent at once even when queued.
    svc.send(&s, &UserMessage("Also add a test.".into())).await.unwrap();
    let messages = world.events("message");
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0][2], s.session_id.as_str());
    assert_eq!(messages[0][3], "Also add a test.");
    assert_eq!(world.events("sent_now").len(), 1);

    // Answer is not a route agy offers.
    let err = svc
        .answer(
            &s,
            &PendingRequest {
                request_id: "r".into(),
                tool: None,
                input: None,
            },
            Answer::Allow,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "unsupported");
    // A conversation this device did not launch is not followed blindly.
    let stranger = SessionRef {
        session_id: "conv-unknown".into(),
        ..s.clone()
    };
    assert_eq!(
        svc.poll(&stranger, Cursor::default()).await.unwrap_err().code(),
        "not_found"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn antigravity_launch_reads_the_id_from_agys_records_when_the_screen_has_none() {
    let world = World::new();
    world.set("show_conversation_id", json!(false));
    apply(&world, &rendered(&declaration("canary", &[CANARY], "true")))
        .await
        .unwrap();
    let svc = world.service();
    let s = svc
        .launch(&Account("default".into()), &bound("canary"), &task("k2"))
        .await
        .unwrap();
    assert!(
        world.mock_state()["conversations"].get(&s.session_id).is_some(),
        "{}",
        s.session_id
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn antigravity_launch_refusals_are_actionable() {
    let world = World::new();
    let svc = world.service();
    let acct = Account("default".into());
    // A project that was never applied.
    let err = svc.launch(&acct, &bound("never-applied"), &task("k")).await.unwrap_err();
    assert_eq!(err.code(), "project_not_found", "{err}");
    assert!(err.to_string().contains("ah cloud env apply"), "{err}");
    // A project whose repository's owner lost the GitHub App.
    apply(&world, &rendered(&declaration("canary", &[CANARY], "true")))
        .await
        .unwrap();
    world.set("installed_owners", json!([]));
    let err = svc.launch(&acct, &bound("canary"), &task("k")).await.unwrap_err();
    assert_eq!(err.code(), "github_app_missing", "{err}");
    assert!(err.to_string().contains("agent-harbor"), "{err}");
    // The day's environment time.
    world.set("installed_owners", json!(["agent-harbor"]));
    let s = svc.launch(&acct, &bound("canary"), &task("k3")).await.unwrap();
    world.set("env_time_exhausted", json!(true));
    let (events, _) = svc.poll(&s, Cursor::default()).await.unwrap();
    assert_eq!(events[0].state, CloudState::WaitingLimit, "{events:?}");
    // Usage errors are found before agy runs.
    let starts = world.events("start").len();
    let mut bad = task("k4");
    bad.repos = vec!["not-a-slug".into()];
    assert_eq!(
        svc.launch(&acct, &bound("canary"), &bad).await.unwrap_err().code(),
        "usage"
    );
    assert_eq!(
        svc.launch(&acct, &bound("canary"), &task("a b")).await.unwrap_err().code(),
        "usage"
    );
    assert_eq!(world.events("start").len(), starts);
}

/// agy CLIs share one current project. Concurrent launches into different
/// projects (and an apply among them) must each reach their own project:
/// the lock serializes them, so no switch happens between another call's
/// switch and its prompt.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn antigravity_project_switches_are_serialized() {
    let world = World::new();
    let projects = ["p-one", "p-two", "p-three", "p-four"];
    let mut state = world.mock_state();
    for p in projects {
        state["projects"][p] = json!({"repos": [CANARY], "setup_script": ""});
    }
    // A wide window between a prompt's Enter and agy reading the current
    // project: without the lock, another call's switch lands in it.
    state["submit_delay"] = json!(0.6);
    world.write_mock_state(state);

    let svc = world.service();
    let mut handles = Vec::new();
    for (i, p) in projects.into_iter().enumerate() {
        let svc = svc.clone();
        handles.push(tokio::spawn(async move {
            let s = svc
                .launch(
                    &Account("default".into()),
                    &bound(p),
                    &task(&format!("serial-{i}")),
                )
                .await;
            (p, s)
        }));
    }
    let r = rendered(&declaration("p-five", &[CANARY], "true"));
    let applied = apply(&world, &r).await;
    let mut launched = Vec::new();
    for h in handles {
        let (p, s) = h.await.unwrap();
        let s = s.unwrap_or_else(|e| panic!("launch into {p}: {e}"));
        launched.push((p, s.session_id));
    }
    assert!(
        matches!(applied, Ok(ApplyOutcome::Applied { .. })),
        "{applied:?}"
    );
    let state = world.mock_state();
    for (p, id) in &launched {
        assert_eq!(
            state["conversations"][id]["project"], *p,
            "conversation {id} landed in another project"
        );
    }
    assert_eq!(
        state["projects"]["p-five"]["setup_script"],
        setup_script(&r)
    );
    // The event log: each agy run's events are contiguous (no other run's
    // event between a run's start and its last event).
    let events = state["events"].as_array().unwrap();
    let mut finished = std::collections::BTreeSet::new();
    let mut current: Option<i64> = None;
    for e in events {
        let pid = e[0].as_i64().unwrap();
        if current != Some(pid) {
            assert!(
                finished.insert(pid),
                "agy run {pid} resumed after another started: {events:#?}"
            );
            current = Some(pid);
        }
    }
}
