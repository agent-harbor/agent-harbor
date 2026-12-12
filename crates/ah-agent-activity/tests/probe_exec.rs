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
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ah_agent_activity::{
    ExecutableIdentity, ExecutableProbeRunner, LiveUpgradeDeclaration, ProbeCache, ProbeCheck,
    ProbeOutcome, ProbeStore, ProbeUnavailable, ScenarioDriver, ScenarioObservation, VersionError,
    declaration_for, run_version,
};
use ah_test_process_tree::write_executable;

fn claude() -> &'static LiveUpgradeDeclaration {
    declaration_for("claude-code").expect("claude-code is declared")
}

/// Writes an executable shell script and returns its path.
///
/// `write_executable` writes it in a child process, so this process never
/// holds it open for writing. The tests here run on parallel threads, and
/// nearly all of them spawn processes: a process spawned while a script's
/// write descriptor was open here held a copy of it until it executed its
/// own program, and running the script in that window failed with ETXTBSY
/// ("Text file busy"), which the probe reports as a host that could not
/// start the executable.
fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    write_executable(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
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
        _version: &str,
    ) -> Result<ScenarioObservation, ProbeUnavailable> {
        Ok(ScenarioObservation {
            turn_end_fired: true,
            tool_is_relay_child: true,
            sub_agent_reported: Some(true),
            background_seen: true,
            watcher_seen: true,
            quit_exits: true,
            resume_restores_history: true,
            unavailable: Vec::new(),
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

/// An installer can keep both the size and the modification time (a tarball
/// normalises times), and a filesystem can give the new file the old inode; the
/// change time still moves.
#[test]
fn identity_tells_a_replaced_file_of_the_same_size_and_time() {
    let dir = scratch();
    let agent = script(dir.path(), "agent", "echo aaaa");
    let before = ExecutableIdentity::of(&agent).unwrap();
    let modified = std::fs::metadata(&agent).unwrap().modified().unwrap();
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(&agent, "#!/bin/sh\necho bbbb\n").unwrap();
    let file = std::fs::OpenOptions::new().write(true).open(&agent).unwrap();
    file.set_modified(modified).unwrap();
    assert_eq!(
        std::fs::metadata(&agent).unwrap().len(),
        "#!/bin/sh\necho aaaa\n".len() as u64,
        "the same size"
    );
    assert_ne!(before, ExecutableIdentity::of(&agent).unwrap());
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

/// The executable writes the answer a wrong-version error repeats, and the
/// error is shown on terminals and in logs: its control characters are
/// shown as `\xNN`, never sent to the terminal, and its printable text is
/// kept.
#[test]
fn a_wrong_answer_is_repeated_with_its_control_characters_escaped() {
    let dir = scratch();
    // A title change (OSC 0 … BEL) and a clear screen (CSI 2 J).
    let agent = script(
        dir.path(),
        "agent",
        r"printf 'agent \033]0;evil\007 1.0.0 \033[2J\n'",
    );
    let error = run_version(&agent, "9.9.9", Duration::from_secs(10)).unwrap_err();
    let message = error.to_string();
    assert!(!message.chars().any(char::is_control), "{message:?}");
    assert_eq!(
        message,
        r"did not report version 9.9.9 (said: agent \x1b]0;evil\x07 1.0.0 \x1b[2J)"
    );
}

/// C1 controls (the 8-bit CSI among them) and DEL are escaped as well, so
/// is the version asked for, and the echo stays within 200 characters
/// however many escapes it takes, without cutting one in two.
#[test]
fn the_echo_of_a_wrong_answer_escapes_c1_and_del_and_stays_bounded() {
    let wrong = |expected: &str, output: String| {
        VersionError::WrongVersion {
            expected: expected.to_string(),
            output,
        }
        .to_string()
    };
    assert_eq!(
        wrong("1.0\x1b[0m", "a\u{9b}31mb\u{85}c\u{7f}d".to_string()),
        r"did not report version 1.0\x1b[0m (said: a\x9b31mb\x85c\x7fd)"
    );
    let said = |message: String| {
        message
            .strip_prefix("did not report version 1.0 (said: ")
            .and_then(|rest| rest.strip_suffix(')'))
            .map(str::to_string)
            .unwrap_or_else(|| panic!("{message:?}"))
    };
    assert_eq!(said(wrong("1.0", "x".repeat(1_000))), "x".repeat(200));
    assert_eq!(said(wrong("1.0", "\x07".repeat(1_000))), r"\x07".repeat(50));
    assert_eq!(
        said(wrong("1.0", format!("{}\x1b[2J", "x".repeat(198)))),
        "x".repeat(198),
        "an escape that does not fit whole is left out"
    );
}

/// The probe must never touch the real home or read the host's secrets: the
/// executable runs in a scratch home with the rest of the environment dropped.
/// The script lists the variables it was given, so the test fails if any other
/// one (a token, `AH_HOME`) gets through.
#[test]
fn run_version_scrubs_the_environment() {
    let dir = scratch();
    let agent = script(
        dir.path(),
        "agent",
        "case \"$HOME\" in */probe-home-*) ;; *) echo \"home leaked: $HOME\"; exit 1;; esac\n\
         env | sed 's/=.*//' | sort | tr '\\n' ' '; echo\n\
         echo 'agent 9.9.9'",
    );
    let output = run_version(&agent, "9.9.9", Duration::from_secs(10)).unwrap();
    // `LD_PRELOAD` and its macOS counterpart are not the probe's: a host that
    // runs this under the command-trace shim has the shim add them to every
    // process it sees spawned, whatever environment the spawner chose; so do its
    // socket (`AH_CMDTRACE_SOCKET`) and spawn-mode (`POSIX_SPAWN_USEVFORK`) variables.
    let allowed = [
        "HOME",
        "LANG",
        "NO_COLOR",
        "PATH",
        "PWD",
        "TERM",
        "XDG_CACHE_HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "OLDPWD",
        "SHLVL",
        "_",
        "LD_PRELOAD",
        "DYLD_INSERT_LIBRARIES",
        "AH_CMDTRACE_SOCKET",
        "POSIX_SPAWN_USEVFORK",
    ];
    let names = output.lines().next().unwrap_or_default();
    for name in names.split_whitespace() {
        assert!(
            allowed.contains(&name),
            "{name} reached the probed executable: {names}"
        );
    }
}

/// Whether a process is alive: a zombie is not (`/proc/<pid>/stat` state `Z`).
fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| stat.rsplit(')').next().map(|rest| !rest.trim_start().starts_with('Z')))
        .unwrap_or(false)
}

fn wait_until_gone(pid: u32) -> bool {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(5) {
        if !alive(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

#[test]
fn run_version_kills_an_executable_that_never_answers_and_what_it_started() {
    let dir = scratch();
    let pidfile = dir.path().join("grandchild.pid");
    let agent = script(
        dir.path(),
        "agent",
        &format!("sleep 60 &\necho $! > {}\nwait", pidfile.display()),
    );
    let started = Instant::now();
    let error = run_version(&agent, "1.0.0", Duration::from_millis(600)).unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "bounded by the timeout"
    );
    assert!(error.to_string().contains("timed out"), "{error}");
    let grandchild: u32 = std::fs::read_to_string(&pidfile).unwrap().trim().parse().unwrap();
    assert!(wait_until_gone(grandchild), "the group outlived the probe");
}

/// A launcher that prints its version, leaves a server holding the output pipe
/// and exits must neither hang the probe nor leave the server running.
#[test]
fn run_version_does_not_wait_for_what_the_executable_left_behind() {
    let dir = scratch();
    let pidfile = dir.path().join("server.pid");
    let agent = script(
        dir.path(),
        "agent",
        &format!(
            "sleep 60 &\necho $! > {}\necho 'agent 1.0.0'",
            pidfile.display()
        ),
    );
    let started = Instant::now();
    let output = run_version(&agent, "1.0.0", Duration::from_secs(20)).unwrap();
    assert!(output.contains("1.0.0"));
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "no wait for the pipe's other holder"
    );
    let server: u32 = std::fs::read_to_string(&pidfile).unwrap().trim().parse().unwrap();
    assert!(wait_until_gone(server), "a successful run leaked a process");
}

#[test]
fn a_version_is_matched_as_a_whole() {
    let dir = scratch();
    let say = |text: &str| script(dir.path(), "agent", &format!("echo '{text}'"));
    let ok = |text: &str, expected: &str| {
        run_version(&say(text), expected, Duration::from_secs(10)).is_ok()
    };
    assert!(ok("agent 2.1.4", "2.1.4"));
    assert!(ok("agent v2.1.4 (build 7)", "2.1.4"));
    assert!(ok("2.1.4.", "2.1.4"), "a full stop closing the sentence");
    assert!(!ok("agent 12.1.40", "2.1.4"));
    assert!(!ok("agent 2.1.40", "2.1.4"));
    assert!(!ok("agent 2.1.4.1", "2.1.4"));
    assert!(
        !ok("agent 2.1.4-beta.2", "2.1.4"),
        "a pre-release is another version"
    );
    assert!(!ok("agent dev2.1.4", "2.1.4"));
    assert!(!ok("agent 2.1.4", ""), "an empty version names nothing");
}

/// The race behind the ETXTBSY flake, forced: while other threads spawn
/// processes without pause, as the other tests here do now and then, each
/// stand-in [`script`] writes is run by the probe the moment it is written.
/// With `std::fs::write` and `chmod` in `script`, about one stand-in in 25
/// failed to start with "Text file busy" on a 4-CPU host (each of 10 runs
/// failed, the last at its 99th stand-in), so all of the 250 here running
/// shows the race gone, not missed.
#[test]
fn a_stand_in_runs_the_moment_it_is_written_while_other_threads_spawn() {
    const SPAWNERS: usize = 8;
    const STAND_INS: usize = 250;
    let dir = scratch();
    let stop = Arc::new(AtomicBool::new(false));
    let spawners: Vec<_> = (0..SPAWNERS)
        .map(|_| {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    // Only the spawns matter here, not how they end.
                    let _ = std::process::Command::new("/bin/sh").args(["-c", ":"]).status();
                }
            })
        })
        .collect();
    let runs = std::panic::catch_unwind(|| {
        for n in 0..STAND_INS {
            let agent = script(dir.path(), &format!("agent-{n}"), "echo 'agent 1.0.0'");
            if let Err(error) = run_version(&agent, "1.0.0", Duration::from_secs(10)) {
                panic!("stand-in {n} did not run: {error}");
            }
        }
    });
    stop.store(true, Ordering::Relaxed);
    for spawner in spawners {
        spawner.join().expect("a spawner thread");
    }
    if let Err(panic) = runs {
        std::panic::resume_unwind(panic);
    }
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

/// A host that cannot start the executable at all has said nothing about it:
/// that is unavailable, never a failure, and never cached.
#[test]
fn an_executable_the_host_cannot_start_is_unavailable_not_failed() {
    let dir = scratch();
    let missing = dir.path().join("not-installed-yet");
    let mut cache = ProbeCache::default();
    let runner = ExecutableProbeRunner::with_driver(HealthyDriver, Duration::from_secs(10));
    assert_eq!(
        cache.outcome("id-3", &missing, claude(), "2.1.400", &runner),
        ProbeOutcome::Unavailable {
            check: ProbeCheck::VersionAnswers
        }
    );
}

/// A result holds for what was checked: the same file probed for another
/// version, or against a declaration that checks more, is probed again.
#[test]
fn a_result_does_not_outlive_the_version_or_declaration_it_was_for() {
    let dir = scratch();
    let agent = script(dir.path(), "agent", "echo 'agent 2.1.400'");
    let file = dir.path().join("probe-results.json");
    let runner = ExecutableProbeRunner::with_driver(HealthyDriver, Duration::from_secs(10));
    let mut cache = ProbeCache::with_store(ProbeStore::open(&file));
    assert_eq!(
        cache.outcome("same-file", &agent, claude(), "2.1.400", &runner),
        ProbeOutcome::Probed
    );
    // The same identity claiming another version is not the cached answer.
    assert_eq!(
        cache.outcome("same-file", &agent, claude(), "2.1.999", &runner),
        ProbeOutcome::Failed {
            check: ProbeCheck::VersionAnswers
        }
    );
    // A declaration that checks fewer signals passes a build whose turn-end
    // hook is broken; the declaration that checks it must not be served that
    // answer from the cache.
    let mut lenient = claude().clone();
    lenient.sub_agent_report = None;
    lenient.turn_end_report = None;
    struct NoTurnEnd;
    impl ScenarioDriver for NoTurnEnd {
        fn run(
            &self,
            _: &Path,
            _: &LiveUpgradeDeclaration,
            _: &str,
        ) -> Result<ScenarioObservation, ProbeUnavailable> {
            Ok(ScenarioObservation {
                turn_end_fired: false,
                tool_is_relay_child: true,
                sub_agent_reported: Some(true),
                background_seen: true,
                watcher_seen: true,
                quit_exits: true,
                resume_restores_history: true,
                unavailable: Vec::new(),
            })
        }
    }
    let broken = ExecutableProbeRunner::with_driver(NoTurnEnd, Duration::from_secs(10));
    assert_eq!(
        cache.outcome("another-file", &agent, &lenient, "2.1.400", &broken),
        ProbeOutcome::Probed
    );
    assert_eq!(
        cache.outcome("another-file", &agent, claude(), "2.1.400", &broken),
        ProbeOutcome::Failed {
            check: ProbeCheck::TurnEndReport
        },
        "the lenient declaration's answer is not this declaration's"
    );
}

/// Two processes that each opened the store keep each other's results.
#[test]
fn concurrent_writers_keep_each_others_results() {
    let dir = scratch();
    let file = dir.path().join("probe-results.json");
    let mut first = ProbeStore::open(&file);
    let mut second = ProbeStore::open(&file);
    first.put("one", &ProbeOutcome::Probed);
    second.put(
        "two",
        &ProbeOutcome::Failed {
            check: ProbeCheck::QuitExits,
        },
    );
    let reopened = ProbeStore::open(&file);
    assert_eq!(reopened.get("one"), Some(ProbeOutcome::Probed));
    assert_eq!(
        reopened.get("two"),
        Some(ProbeOutcome::Failed {
            check: ProbeCheck::QuitExits
        })
    );
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "a write leaves no temporary file behind"
    );
}

/// A newer build may write entries this one does not understand; this one
/// neither reads them as results nor discards them.
#[test]
fn entries_of_a_newer_build_are_kept_and_not_misread() {
    let dir = scratch();
    let file = dir.path().join("probe-results.json");
    std::fs::write(
        &file,
        r#"{"future": {"outcome": "something-new"}, "odd": "unheard-of-state"}"#,
    )
    .unwrap();
    let mut store = ProbeStore::open(&file);
    assert_eq!(store.get("future"), None);
    assert_eq!(store.get("odd"), None);
    store.put("mine", &ProbeOutcome::Probed);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(
        text.contains("something-new") && text.contains("unheard-of-state"),
        "{text}"
    );
}

#[test]
fn a_planted_temporary_file_is_not_followed() {
    let dir = scratch();
    let file = dir.path().join("probe-results.json");
    let target = dir.path().join("victim");
    std::fs::write(&target, "precious").unwrap();
    // Every temporary name a write could take, planted as a link to the victim.
    for pid in [std::process::id()] {
        for serial in 0..64 {
            let planted = dir.path().join(format!("probe-results.json.{pid}-{serial}.tmp"));
            let _ = std::os::unix::fs::symlink(&target, planted);
        }
    }
    let mut store = ProbeStore::open(&file);
    store.put("one", &ProbeOutcome::Probed);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "precious");
}
