// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M5 version probe, the part that starts a real executable
//! (Live-Upgrades.md § Versions no declaration covers, OD-20): the executable's
//! identity, a real `--version` run in a scratch home with a scrubbed
//! environment and a timeout, a per-host result cache that survives a restart,
//! and the outcome for a host that cannot run the scenario.
//!
//! No mocks: the executables are real files and real processes (shell scripts
//! standing in for an agent's `--version`), and the cache is a real file. The
//! scenario run itself needs the scenario mock and a real agent in a terminal,
//! which is the lab's; `ScenarioDriver` is the seam it plugs into, and the
//! driver the tests here supply returns what a healthy run showed.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_agent_activity::{
    ExecutableIdentity, ExecutableProbeRunner, LiveUpgradeDeclaration, ProbeCache, ProbeCheck,
    ProbeOutcome, ProbeStore, ProbeUnavailable, ScenarioDriver, ScenarioObservation,
    declaration_for, run_version,
};

fn claude() -> &'static LiveUpgradeDeclaration {
    declaration_for("claude-code").expect("claude-code is declared")
}

/// Writes an executable shell script and returns its path.
fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

/// What a healthy scenario run showed (the lab's driver supplies the real one).
struct HealthyDriver;

impl ScenarioDriver for HealthyDriver {
    fn run(
        &self,
        _executable: &Path,
        _declaration: &LiveUpgradeDeclaration,
    ) -> Result<ScenarioObservation, ProbeUnavailable> {
        Ok(ScenarioObservation {
            turn_end_fired: true,
            tool_is_relay_child: true,
            sub_agent_reported: Some(true),
            background_seen: true,
            watcher_seen: true,
            quit_exits: true,
            resume_restores_history: true,
        })
    }
}

#[test]
fn identity_follows_the_file_not_its_path() {
    let dir = scratch();
    let agent = script(dir.path(), "agent", "echo one");
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&agent, &link).unwrap();

    let first = ExecutableIdentity::of(&agent).unwrap();
    assert_eq!(first, ExecutableIdentity::of(&agent).unwrap(), "stable");
    assert_eq!(
        first,
        ExecutableIdentity::of(&link).unwrap(),
        "a link names the same file"
    );

    // An install that overwrites the same path changes the identity (a new
    // size here; the modification time covers the same-size case).
    std::fs::write(&agent, "#!/bin/sh\necho a different and longer program\n").unwrap();
    assert_ne!(first, ExecutableIdentity::of(&agent).unwrap());
    assert!(ExecutableIdentity::of(&dir.path().join("missing")).is_err());
}

#[test]
fn run_version_reads_the_real_executable() {
    let dir = scratch();
    let agent = script(dir.path(), "agent", "echo 'agent 2.1.400'");
    let output = run_version(&agent, "2.1.400", Duration::from_secs(10)).unwrap();
    assert!(output.contains("2.1.400"));

    let wrong = run_version(&agent, "2.1.401", Duration::from_secs(10)).unwrap_err();
    assert!(wrong.to_string().contains("2.1.401"), "{wrong}");

    let failing = script(dir.path(), "failing", "echo 'agent 2.1.400'; exit 3");
    assert!(
        run_version(&failing, "2.1.400", Duration::from_secs(10)).is_err(),
        "a non-zero exit is not an answer"
    );
    assert!(run_version(&dir.path().join("missing"), "1", Duration::from_secs(1)).is_err());
}

/// The probe must never touch the real home or read the host's secrets: the
/// executable runs in a scratch home with the rest of the environment dropped.
#[test]
fn run_version_scrubs_the_environment() {
    let dir = scratch();
    let agent = script(
        dir.path(),
        "agent",
        // Prints the version only if HOME is a scratch directory that holds
        // nothing of the real home, and no ah or credential variable leaks.
        "case \"$HOME\" in */probe-home-*) ;; *) echo \"home leaked: $HOME\"; exit 1;; esac\n\
         [ -z \"$AH_HOME\" ] || { echo ah-home-leaked; exit 1; }\n\
         [ -z \"$ANTHROPIC_API_KEY\" ] || { echo key-leaked; exit 1; }\n\
         echo 'agent 9.9.9'",
    );
    let output = run_version(&agent, "9.9.9", Duration::from_secs(10)).unwrap();
    assert!(output.contains("9.9.9"), "{output}");
}

#[test]
fn run_version_kills_an_executable_that_never_answers() {
    let dir = scratch();
    let agent = script(dir.path(), "agent", "sleep 60");
    let started = Instant::now();
    let error = run_version(&agent, "1.0.0", Duration::from_millis(400)).unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "bounded by the timeout"
    );
    assert!(error.to_string().contains("timed out"), "{error}");
}

/// Without a scenario driver the probe cannot show the declared signals. That
/// is "unavailable", which is neither a pass nor a failure of the new version,
/// and is not cached, so a host that gains a driver probes again.
#[test]
fn a_host_without_a_scenario_driver_is_unavailable_and_not_cached() {
    let dir = scratch();
    let agent = script(dir.path(), "agent", "echo 'agent 2.1.400'");
    let mut cache = ProbeCache::default();
    let identity = ExecutableIdentity::of(&agent).unwrap();
    let runner = ExecutableProbeRunner::<HealthyDriver>::without_driver(Duration::from_secs(10));
    let outcome = cache.outcome(identity.as_str(), &agent, claude(), "2.1.400", &runner);
    assert_eq!(
        outcome,
        ProbeOutcome::Unavailable {
            check: ProbeCheck::ScenarioRun
        }
    );
    assert_eq!(ProbeCheck::ScenarioRun.name(), "scenario_run");

    let with_driver = ExecutableProbeRunner::with_driver(HealthyDriver, Duration::from_secs(10));
    assert_eq!(
        cache.outcome(identity.as_str(), &agent, claude(), "2.1.400", &with_driver),
        ProbeOutcome::Probed,
        "the earlier unavailable answer was not remembered"
    );
}

#[test]
fn a_build_that_does_not_answer_version_fails_before_any_scenario() {
    let dir = scratch();
    let agent = script(dir.path(), "agent", "echo 'something else entirely'");
    let mut cache = ProbeCache::default();
    let runner = ExecutableProbeRunner::with_driver(HealthyDriver, Duration::from_secs(10));
    assert_eq!(
        cache.outcome("id", &agent, claude(), "2.1.400", &runner),
        ProbeOutcome::Failed {
            check: ProbeCheck::VersionAnswers
        }
    );
    // The same without a driver: a failed version is a failure, not "unavailable".
    let bare = ExecutableProbeRunner::<HealthyDriver>::without_driver(Duration::from_secs(10));
    assert_eq!(
        ProbeCache::default().outcome("id", &agent, claude(), "2.1.400", &bare),
        ProbeOutcome::Failed {
            check: ProbeCheck::VersionAnswers
        }
    );
}

#[test]
fn probe_results_survive_a_restart() {
    let dir = scratch();
    let agent = script(dir.path(), "agent", "echo 'agent 2.1.400'");
    let file = dir.path().join("probe-results.json");
    let identity = ExecutableIdentity::of(&agent).unwrap();
    let runner = ExecutableProbeRunner::with_driver(HealthyDriver, Duration::from_secs(10));

    let mut first = ProbeCache::with_store(ProbeStore::open(&file));
    assert_eq!(
        first.outcome(identity.as_str(), &agent, claude(), "2.1.400", &runner),
        ProbeOutcome::Probed
    );
    let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "the results are the host's own");

    // A new process: the runner must not be asked again.
    struct MustNotRun;
    impl ah_agent_activity::ProbeRunner for MustNotRun {
        fn observe(
            &self,
            _: &Path,
            _: &LiveUpgradeDeclaration,
            _: &str,
        ) -> Result<ah_agent_activity::ProbeObservation, ProbeUnavailable> {
            panic!("a cached identity is not probed again");
        }
    }
    let mut second = ProbeCache::with_store(ProbeStore::open(&file));
    assert_eq!(
        second.outcome(identity.as_str(), &agent, claude(), "2.1.400", &MustNotRun),
        ProbeOutcome::Probed
    );
}

#[test]
fn a_failed_probe_is_remembered_too() {
    let dir = scratch();
    let agent = script(dir.path(), "agent", "echo 'nothing'");
    let file = dir.path().join("probe-results.json");
    let runner = ExecutableProbeRunner::with_driver(HealthyDriver, Duration::from_secs(10));
    let mut first = ProbeCache::with_store(ProbeStore::open(&file));
    let outcome = first.outcome("id-1", &agent, claude(), "2.1.400", &runner);
    assert!(matches!(outcome, ProbeOutcome::Failed { .. }));
    let mut second = ProbeCache::with_store(ProbeStore::open(&file));
    assert_eq!(
        second.outcome("id-1", &agent, claude(), "2.1.400", &runner),
        outcome
    );
}

#[test]
fn an_unreadable_results_file_is_an_empty_cache_not_a_crash() {
    let dir = scratch();
    let agent = script(dir.path(), "agent", "echo 'agent 2.1.400'");
    let file = dir.path().join("probe-results.json");
    std::fs::write(&file, "{ this is not json").unwrap();
    let runner = ExecutableProbeRunner::with_driver(HealthyDriver, Duration::from_secs(10));
    let mut cache = ProbeCache::with_store(ProbeStore::open(&file));
    assert_eq!(
        cache.outcome("id-2", &agent, claude(), "2.1.400", &runner),
        ProbeOutcome::Probed
    );
    // ... and the file is whole again.
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(
        serde_json::from_str::<serde_json::Value>(&text).is_ok(),
        "{text}"
    );
}
