// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print progress (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! The investigating agent session a silence incident starts
//! (HD-AREQ3/HD-AREQ4, `specs/Halt-Discovery.md` § "Investigation of silent
//! sessions" and § Testing: "a scripted investigator stands in for the real
//! agent").
//!
//! What is real here: `ah_tui::silence_investigation::run_investigation` —
//! the production path the recorder calls — builds the real argument vector,
//! spawns a real process in a real scratch directory, enforces the real
//! `time_budget`, reads the verdict file and validates it against the real
//! halt mechanism catalogue. The issue is filed into a real temporary git
//! repository and validated with the real `ah lint`.
//!
//! What stands in: the **agent**. A shell script is passed where the
//! recorder passes its own `ah` executable, so the script receives exactly
//! the argument vector `investigator_argv` built and acts as the
//! investigation. That seam is chosen over `AH_CLAUDE_BINARY` because it
//! also puts the launch's own arguments under assertion — the cells below
//! read them back and check that no flag disables the sandbox — which is
//! the half of the read-only boundary that is a property of the launch
//! rather than of an endpoint.
//!
//! The other half, "an attempt to send input to the stalled session is
//! refused", is proved against real sandboxed processes where the refusals
//! live, because that is where a kernel attestation can be exercised:
//! `ah-background-proc`'s
//! `a_sandboxed_peer_may_read_a_background_process_and_not_drive_it`
//! (`send-keys`, `kill`), `ah-server`'s `control_plane_steering_gate`
//! (`StopTask`, `ClearTask`, `SendPrompt`) and `ah-tui`'s
//! `a_sandboxed_follower_cannot_steer_the_session` (`InjectInput`,
//! `Signal`).
//!
//! The gated cell at the end uses a real agent, per the spec's Testing
//! section.

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_command_trace_server::anti_halting::InvestigatorSettings;
use ah_tui::silence_investigation::{
    FORBIDDEN_INVESTIGATOR_FLAGS, InvestigationBrief, investigation_prompt, run_investigation,
};

/// The `ah` built by this workspace: what `ah lint` is run with, and what
/// the gated real-agent cell launches.
fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// A git repository with an `issues/` directory, as
/// `ah-lib/specs/Issue-Files.md` requires one.
struct IssueRepository {
    root: tempfile::TempDir,
}

impl IssueRepository {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(root.path())
                .status()
                .expect("git runs");
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "--quiet"]);
        git(&["config", "user.email", "tests@agent-harbor.invalid"]);
        git(&["config", "user.name", "Agent Harbor Tests"]);
        git(&["config", "commit.gpgsign", "false"]);
        std::fs::create_dir_all(root.path().join("issues")).expect("issues/");
        std::fs::write(root.path().join("README.md"), "fixture\n").expect("README");
        git(&["add", "-A"]);
        git(&["commit", "--quiet", "-m", "seed"]);
        Self { root }
    }

    fn path(&self) -> &Path {
        self.root.path()
    }

    fn issues_dir(&self) -> PathBuf {
        self.root.path().join("issues")
    }

    /// Every issue file, sorted.
    fn issues(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.issues_dir())
            .expect("read issues/")
            .filter_map(|entry| Some(entry.ok()?.file_name().to_string_lossy().into_owned()))
            .collect();
        names.sort();
        names
    }

    /// `ah lint issues/` over this repository, and its output.
    fn lint(&self) -> (bool, String) {
        let output = std::process::Command::new(ah_bin())
            .arg("lint")
            .arg(self.issues_dir())
            .current_dir(self.path())
            .env("NO_COLOR", "1")
            .reliable_output()
            .expect("ah lint runs");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        (output.status.success(), text)
    }
}

/// Write an executable shell script that stands in for the `ah` the recorder
/// launches; it receives the investigation's whole argument vector.
///
/// `#!/usr/bin/env bash` rather than `#!/bin/bash`: there is no `/bin/bash`
/// on NixOS.
fn scripted_investigator(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(
        &path,
        format!("#!/usr/bin/env bash\nset -euo pipefail\n{body}"),
    )
    .expect("write the scripted investigator");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("make it executable");
    }
    path
}

/// The brief of a stalled session that ended its turn and said nothing more.
fn brief(session: &str, incident: &str, workspace: &Path) -> InvestigationBrief {
    InvestigationBrief {
        session_id: session.to_string(),
        incident_id: incident.to_string(),
        class: "turn_ended".to_string(),
        detail: "POST responses -> 200".to_string(),
        silent: Duration::from_secs(900),
        linked_intervention_id: String::new(),
        ahr_path: Some(workspace.join("recording.ahr")),
        evidence_dir: Some(workspace.join(".ah/diagnostics")),
        workspace: Some(workspace.to_path_buf()),
    }
}

/// The issue a `novel` verdict files: the shape
/// `ah-lib/specs/Issue-Files.md` fixes, written by the investigation.
const ISSUE_NAME: &str = "2026-10-30-a-session-halts-at-an-uncatalogued-screen.org";

/// The body the scripted investigator writes for a first occurrence.
fn issue_body() -> String {
    r#"#+TITLE: A session halts at a screen no detector recognises

* Issue
  :PROPERTIES:
  :status: filed
  :recorded: 2026-10-30
  :observed_in: agent-harbor @ b303ef46e
  :area: crates/ah-hang-diag/src/interactive.rs
  :END:

* Observed

  The stalled session sat at a confirmation screen none of the catalogued
  prompt families matches, and no detector fired.

* Expected

  `specs/Halt-Mechanisms.md` lists the halting mechanisms Agent Harbor
  covers; a halt that matches none of them is a gap in that list.

* Evidence

  The screen rendered from the session's recording, and the absence of any
  anti-halting incident over the same period.

* Related

  `specs/Halt-Discovery.md` § "Investigation of silent sessions".
"#
    .to_string()
}

/// HD-AREQ3/HD-AREQ4: the whole path — the launch, its sandboxed shape, the
/// issue filed into a real git repository, and the verdict recorded.
#[test]
#[serial_test::parallel(env)]
fn a_scripted_investigator_launches_files_an_issue_and_records_its_verdict() {
    let repository = IssueRepository::new();
    let scratch = tempfile::tempdir().expect("scratch");
    let bin = tempfile::tempdir().expect("bin");
    let workspace = tempfile::tempdir().expect("workspace");

    // The script is handed the launch's whole argument vector. It records it
    // and the task, files the issue, and writes the verdict — in the file
    // and in the shape `ah agent silence-verdict` writes.
    let script = scripted_investigator(
        bin.path(),
        "ah",
        &format!(
            r#"
printf '%s\0' "$@" > argv.nul
cat > "{issues}/{issue}" <<'ISSUE'
{body}ISSUE
cat > verdict.json <<'JSON'
{{"verdict":"novel","issue":"{issue}"}}
JSON
"#,
            issues = repository.issues_dir().display(),
            issue = ISSUE_NAME,
            body = issue_body(),
        ),
    );

    let settings = InvestigatorSettings {
        issue_repository: repository.path().display().to_string(),
        ..InvestigatorSettings::default()
    };
    let brief = brief("ses-stalled", "inc-1", workspace.path());
    let prompt = investigation_prompt(&brief, &settings, None);
    let outcome = tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(run_investigation(
            &script,
            &settings,
            scratch.path(),
            &prompt,
        ))
        .expect("the scratch directory is usable");

    assert_eq!(
        outcome.substituted, None,
        "the verdict was the investigation's own"
    );
    assert_eq!(outcome.verdict.verdict, "novel");
    assert_eq!(outcome.verdict.issue, ISSUE_NAME);
    assert!(
        outcome.verdict.mechanism.is_empty() && outcome.verdict.detector.is_empty(),
        "a novel verdict names no catalogued mechanism"
    );

    // The launch the recorder asked for: sandboxed, with the scratch
    // directory and the issue repository as its only writable carve-outs.
    // NUL-separated, not line-separated: the task is one argument that spans
    // many lines, and splitting on newlines would shred it into fake argv
    // entries and lose the element boundaries these assertions are about.
    let recorded = std::fs::read_to_string(scratch.path().join("argv.nul"))
        .expect("the investigation ran and recorded its argv");
    let argv: Vec<String> =
        recorded.split('\0').filter(|arg| !arg.is_empty()).map(str::to_string).collect();
    for forbidden in FORBIDDEN_INVESTIGATOR_FLAGS {
        assert!(
            !argv.iter().any(|arg| arg == forbidden),
            "{forbidden} reached a real launch: {argv:?}"
        );
    }
    assert!(
        argv.windows(2).any(|pair| pair[0] == "--sandbox-mode" && pair[1] == "static"),
        "the launch must seal the mount tree read-only: {argv:?}"
    );
    let writable: Vec<&str> = argv
        .windows(2)
        .filter(|pair| pair[0] == "--mount-rw")
        .map(|pair| pair[1].as_str())
        .collect();
    assert_eq!(
        writable,
        vec![
            scratch.path().to_string_lossy().as_ref(),
            repository.path().to_string_lossy().as_ref()
        ],
        "the stalled session's workspace is not writable"
    );
    assert_eq!(
        argv.last().map(String::as_str),
        Some(prompt.as_str()),
        "the task is the last argument"
    );
    assert!(
        argv.iter()
            .filter(|arg| arg.contains(workspace.path().to_string_lossy().as_ref()))
            .all(|arg| arg == &prompt),
        "only the task names the stalled workspace: {argv:?}"
    );

    // The issue is real and conformant.
    assert_eq!(repository.issues(), vec![ISSUE_NAME.to_string()]);
    let (ok, output) = repository.lint();
    assert!(ok, "the filed issue must pass `ah lint`:\n{output}");
}

/// HD-AREQ4: "Duplicates are folded, not refiled." A second occurrence of a
/// mechanism an open issue already describes is appended to it.
#[test]
#[serial_test::parallel(env)]
fn a_second_occurrence_is_folded_into_the_open_issue_rather_than_refiled() {
    let repository = IssueRepository::new();
    let bin = tempfile::tempdir().expect("bin");
    let workspace = tempfile::tempdir().expect("workspace");

    // The investigation searches `issues/` first — there is no index — and
    // appends a dated section after `* Related` when it finds one, which is
    // the placement the linter accepts for an unlisted section.
    let script = scripted_investigator(
        bin.path(),
        "ah",
        &format!(
            r#"
existing="$(grep -rl 'no detector recognises' "{issues}" || true)"
if [ -n "$existing" ]; then
  name="$(basename "$existing")"
  cat >> "$existing" <<'MORE'

* Also observed (2026-10-31)

  The same screen, in another session of the same fleet. Folded here rather
  than refiled.
MORE
else
  name="{issue}"
  cat > "{issues}/$name" <<'ISSUE'
{body}ISSUE
fi
cat > verdict.json <<JSON
{{"verdict":"novel","issue":"$name"}}
JSON
"#,
            issues = repository.issues_dir().display(),
            issue = ISSUE_NAME,
            body = issue_body(),
        ),
    );

    let settings = InvestigatorSettings {
        issue_repository: repository.path().display().to_string(),
        ..InvestigatorSettings::default()
    };
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    for incident in ["inc-1", "inc-2"] {
        let scratch = tempfile::tempdir().expect("scratch");
        let brief = brief("ses-stalled", incident, workspace.path());
        let prompt = investigation_prompt(&brief, &settings, None);
        let outcome = runtime
            .block_on(run_investigation(
                &script,
                &settings,
                scratch.path(),
                &prompt,
            ))
            .expect("the scratch directory is usable");
        assert_eq!(outcome.verdict.verdict, "novel");
        assert_eq!(outcome.verdict.issue, ISSUE_NAME);
    }

    assert_eq!(
        repository.issues(),
        vec![ISSUE_NAME.to_string()],
        "a second occurrence must not open a rival issue"
    );
    let text = std::fs::read_to_string(repository.issues_dir().join(ISSUE_NAME))
        .expect("read the folded issue");
    assert_eq!(
        text.matches("* Also observed").count(),
        1,
        "the occurrence is appended once"
    );
    assert!(
        text.find("* Related").expect("a Related section")
            < text.find("* Also observed").expect("the appended occurrence"),
        "an unlisted section is permitted only after `* Related`"
    );
    let (ok, output) = repository.lint();
    assert!(ok, "the folded issue must still pass `ah lint`:\n{output}");
}

/// An investigation that runs past its `time_budget` is stopped, and the
/// silence still reaches an answer.
///
/// The alternative — recording nothing — leaves the reader with a standing
/// incident and no verdict, which is what the investigation was started to
/// avoid.
#[test]
#[serial_test::parallel(env)]
fn an_investigation_that_overruns_its_budget_is_recorded_as_inconclusive() {
    let bin = tempfile::tempdir().expect("bin");
    let scratch = tempfile::tempdir().expect("scratch");
    let workspace = tempfile::tempdir().expect("workspace");
    let script = scripted_investigator(bin.path(), "ah", "sleep 120\n");

    let settings = InvestigatorSettings {
        time_budget: Duration::from_millis(600),
        ..InvestigatorSettings::default()
    };
    let brief = brief("ses-stalled", "inc-slow", workspace.path());
    let prompt = investigation_prompt(&brief, &settings, None);
    let started = std::time::Instant::now();
    let outcome = tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(run_investigation(
            &script,
            &settings,
            scratch.path(),
            &prompt,
        ))
        .expect("the scratch directory is usable");

    assert!(
        started.elapsed() < Duration::from_secs(30),
        "the budget must stop the investigation, not wait it out"
    );
    assert_eq!(outcome.verdict.verdict, "inconclusive");
    assert_eq!(outcome.verdict.missing_evidence, "other");
    let substituted = outcome.substituted.expect("the recorder supplied the verdict");
    assert!(
        substituted.contains("time_budget"),
        "the reason must name the budget: {substituted}"
    );
}

/// A verdict a previous investigation of the same incident left is not this
/// one's answer.
#[test]
#[serial_test::parallel(env)]
fn a_stale_verdict_file_is_not_read_as_this_investigation_s_answer() {
    let bin = tempfile::tempdir().expect("bin");
    let scratch = tempfile::tempdir().expect("scratch");
    let workspace = tempfile::tempdir().expect("workspace");
    std::fs::write(
        scratch.path().join("verdict.json"),
        r#"{"verdict":"known","mechanism":"prompt.password"}"#,
    )
    .expect("plant a stale verdict");

    // This investigation writes nothing.
    let script = scripted_investigator(bin.path(), "ah", "exit 0\n");
    let settings = InvestigatorSettings::default();
    let brief = brief("ses-stalled", "inc-stale", workspace.path());
    let prompt = investigation_prompt(&brief, &settings, None);
    let outcome = tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(run_investigation(
            &script,
            &settings,
            scratch.path(),
            &prompt,
        ))
        .expect("the scratch directory is usable");

    assert_eq!(
        outcome.verdict.verdict, "inconclusive",
        "an investigation that wrote no verdict has reached none"
    );
    assert!(outcome.substituted.is_some());
}

/// The spec's gated end-to-end run: a **real** agent investigates a
/// synthetic halt that is not in the catalogue, and files one issue.
///
/// Gated on `AH_TEST_REQUIRE_REAL_AGENTS=1` plus the agent binary, following
/// this repository's convention: with the variable set a missing binary
/// fails; without it the cell is recorded as skipped rather than silently
/// passing. `#[ignore]` is deliberately not used here.
///
/// The synthetic halt is a terminal screen no `prompt.*` family matches,
/// left in a recording the investigation reads with `ah agent replay --fast`
/// — the path the operator chose over `ah agent pty-snapshot`, which takes a
/// backgrounded command's id and cannot see a session's screen
/// (`issues/2026-10-30-the-silence-investigator-cannot-see-a-session-screen-with-pty-snapshot.org`).
#[test]
#[serial_test::serial(env)]
fn a_real_agent_investigating_an_uncatalogued_halt_files_exactly_one_issue()
-> Result<(), Box<dyn std::error::Error>> {
    if std::env::var("AH_TEST_REQUIRE_REAL_AGENTS").as_deref() != Ok("1") {
        ci_skip_tracker::record_skipped_test(
            "a_real_agent_investigating_an_uncatalogued_halt_files_exactly_one_issue",
            "AH_TEST_REQUIRE_REAL_AGENTS is not 1; a real agent as the investigator is gated",
        );
        return Ok(());
    }
    let settings = InvestigatorSettings::default();
    ci_skip_tracker::skip_if_binary_unavailable!(
        settings.agent.as_str(),
        "the investigating agent must be installed to investigate for real"
    );

    let repository = IssueRepository::new();
    let scratch = tempfile::tempdir().expect("scratch");
    let workspace = tempfile::tempdir().expect("workspace");
    // The synthetic halt: a screen none of `specs/Halt-Mechanisms.md`'s
    // `prompt.*` families matches, so the only honest verdict is `novel`.
    std::fs::write(
        workspace.path().join("screen.txt"),
        "The flux capacitor needs re-calibrating before this run can continue.\n\
         Hold the orange key for three seconds to go on, or walk away.\n",
    )?;

    let settings = InvestigatorSettings {
        issue_repository: repository.path().display().to_string(),
        time_budget: Duration::from_secs(600),
        ..settings
    };
    let mut brief = brief("ses-stalled", "inc-real", workspace.path());
    // No recording: the agent reads the screen the fixture left instead, and
    // the prompt says what is missing.
    brief.ahr_path = None;
    let prompt = format!(
        "{}\nThe stalled session's screen is in `{}`.\n",
        investigation_prompt(&brief, &settings, None),
        workspace.path().join("screen.txt").display()
    );

    let outcome = tokio::runtime::Runtime::new()?.block_on(run_investigation(
        &ah_bin(),
        &settings,
        scratch.path(),
        &prompt,
    ))?;

    assert_eq!(
        outcome.verdict.verdict, "novel",
        "no catalogued mechanism explains the synthetic halt: {outcome:?}"
    );
    assert_eq!(
        repository.issues().len(),
        1,
        "exactly one issue: {:?}",
        repository.issues()
    );
    let (ok, output) = repository.lint();
    assert!(ok, "the agent's issue must pass `ah lint`:\n{output}");
    Ok(())
}
