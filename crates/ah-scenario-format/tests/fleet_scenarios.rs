// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet scenarios (`specs/Scenario-Format.md` § Fleet scenarios; FES-M1 of
//! `milestones/2026-11-03-Front-End-Surfaces.milestones.org`): the file kind
//! the mock server plays to show a front-end a whole fleet.

use std::path::{Path, PathBuf};

use ah_domain_types::OriginFrontEnd;
use ah_scenario_format::{FleetEvent, FleetScenario, is_fleet_scenario_file};

fn scenarios_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/scenarios")
}

/// Every `.yaml`/`.yml` file under `dir`, recursively.
fn yaml_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read dir").flatten() {
        let path = entry.path();
        if path.is_dir() {
            yaml_files(&path, out);
        } else if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext == "yaml" || ext == "yml")
        {
            out.push(path);
        }
    }
}

/// A fleet scenario parses into its sessions, in the order they appear, each
/// with its front-end, and its fleet events in time order; every existing
/// scenario under `tests/scenarios` is not a fleet scenario, so it keeps
/// loading as it does today. Negative control: a fleet of one session with no
/// fleet events yields one session and no events.
///
/// @tag front-end-surfaces
/// @spec specs/Scenario-Format.md#fleet-scenarios-fes-m0
#[test]
fn test_fleet_scenario_parses_sessions_and_fleet_events() {
    let fleet = scenarios_dir().join("fleet");
    let scenario = FleetScenario::from_file(fleet.join("three_front_ends_one_waits.yaml"))
        .expect("the fleet scenario loads");
    assert_eq!(scenario.name, "three_front_ends_one_waits");

    let appear: Vec<(u64, &str, Option<OriginFrontEnd>, bool)> = scenario
        .sessions_in_order()
        .into_iter()
        .map(|(at, session)| {
            (
                at,
                session.id.as_str(),
                session.origin_front_end.clone(),
                session.direct,
            )
        })
        .collect();
    assert_eq!(
        appear,
        vec![
            (0, "s-webui", Some(OriginFrontEnd::WebUi), false),
            (1500, "s-lite", Some(OriginFrontEnd::AhLite), true),
            (3000, "s-tui", Some(OriginFrontEnd::Tui), false),
            (6000, "s-manager", Some(OriginFrontEnd::Manager), false),
        ]
    );
    assert!(
        !scenario.sessions[0].timeline.is_empty(),
        "the session timeline was dropped"
    );

    let events: Vec<(u64, &FleetEvent)> = scenario
        .events_in_order()
        .into_iter()
        .map(|entry| (entry.at_ms(), entry.event()))
        .collect();
    assert_eq!(events.len(), 4);
    assert_eq!(
        events[0],
        (
            4000,
            &FleetEvent::StatusChanged {
                session: "s-webui".to_string(),
                status: "completed".to_string()
            }
        )
    );
    assert!(matches!(events[1].1, FleetEvent::InboxItem { kind, .. } if kind == "agent_question"));
    assert_eq!(
        events[2],
        (
            6000,
            &FleetEvent::SessionStarted {
                session: "s-manager".to_string()
            }
        )
    );
    assert_eq!(
        events[3],
        (
            9000,
            &FleetEvent::SessionRemoved {
                session: "s-lite".to_string()
            }
        )
    );

    // Negative control.
    let single = FleetScenario::from_file(fleet.join("single_session.yaml")).expect("loads");
    assert_eq!(single.sessions.len(), 1);
    assert!(single.fleet.is_empty());

    // Compatibility: no existing scenario is taken for a fleet scenario.
    let mut files = Vec::new();
    yaml_files(&scenarios_dir(), &mut files);
    let others: Vec<&PathBuf> = files.iter().filter(|path| !path.starts_with(&fleet)).collect();
    assert!(
        others.len() > 10,
        "found only {} existing scenarios",
        others.len()
    );
    for path in others {
        assert!(
            !is_fleet_scenario_file(path),
            "{} read as a fleet scenario",
            path.display()
        );
    }
}

/// Each load error names the file and the entry at fault.
///
/// @tag front-end-surfaces
/// @spec specs/Scenario-Format.md#fleet-scenarios-fes-m0
#[test]
fn a_fleet_scenario_load_error_names_the_file_and_the_entry() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cases = [
        (
            "unknown_session",
            "sessions: [{ id: a, startAtMs: 0 }]\nfleet: [[10, { sessionRemoved: { session: b } }]]",
            "unknown session \"b\"",
        ),
        (
            "duplicate_id",
            "sessions: [{ id: a, startAtMs: 0 }, { id: a, startAtMs: 5 }]",
            "session \"a\" twice",
        ),
        (
            "before_start",
            "sessions: [{ id: a, startAtMs: 100 }]\nfleet: [[50, { statusChanged: { session: a, status: running } }]]",
            "comes before session \"a\" starts",
        ),
        (
            "direct_without_origin",
            "sessions: [{ id: a, startAtMs: 0, direct: true }]",
            "session \"a\" is direct but names no originFrontEnd",
        ),
        (
            "never_starts",
            "sessions: [{ id: a }]",
            "neither a startAtMs nor a sessionStarted",
        ),
    ];
    for (name, body, expected) in cases {
        let path = dir.path().join(format!("{name}.yaml"));
        std::fs::write(&path, format!("name: {name}\n{body}\n")).expect("write");
        let error = FleetScenario::from_file(&path).expect_err(name).to_string();
        assert!(
            error.contains(&format!("{name}.yaml")),
            "{name}: the file is not named: {error}"
        );
        assert!(error.contains(expected), "{name}: {error}");
    }
}
