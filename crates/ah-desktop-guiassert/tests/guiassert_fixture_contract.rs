// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GA3 and GA4 contract tests: Agent Harbor's GuiAssert binding against the
//! **real, Nix-pinned `guiassert-fixture` binary**, over both transports.
//!
//! Spec: `specs/Computer-Use/GuiAssert-Substrate.md` § "Correctness gate";
//! milestones GA3 and GA4 (the vision verbs, the X11 scroll unit) of
//! `milestones/2026-10-20-GuiAssert-Desktop-Substrate.milestones.org`. Wire
//! contract: GuiAssert `Planned-Work/Desktop-Substrate.md` §7–§9.
//!
//! # What is real, and what stands in (mock justification)
//!
//! Per the workspace policy ("mock as little as possible"), nothing on the
//! Agent Harbor side and nothing in GuiAssert's CLI, `serve` daemon, NDJSON
//! framing, envelope, exit codes or state directory is faked. The one stand-in
//! is GuiAssert's **own sanctioned fixture backend** (spec §9.2), which the
//! `guiassert-fixture` package selects: a deterministic, file-backed desktop
//! below GuiAssert's backend interface, whose state composes across separate
//! processes (typing into the form's field changes the tree; clicking Submit
//! adds a status label that both `tree` and `ocr` see). It is not a mock of
//! GuiAssert; it is the fixture GuiAssert ships precisely so consumers like
//! this binding can run their contract tests with no display, no permission
//! and no network. Its failure injection (`GUIASSERT_FIXTURE_FAIL`, `_DENY`,
//! `_UNAVAILABLE`, `_DELAY_MS`) is GuiAssert's own, documented in §9.2.
//!
//! Three narrow `#!/bin/sh` shims sit in front of the real binary, each adding
//! no behaviour of its own beyond what is stated, and each only where the real
//! binary cannot be made to produce the case under test:
//!
//! - **argv recorder** (`test_ah_never_puts_typed_text_in_guiassert_argv`):
//!   appends its argv to a log file, then `exec`s the fixture unchanged. It
//!   makes the argv of every spawned process observable on every Unix; on
//!   Linux the test additionally reads `/proc/<pid>/cmdline` of the live
//!   fixture process, with no shim involved.
//! - **contract-major rewriter** (`test_ah_rejects_unsupported_guiassert_contract_major`):
//!   the pinned binary implements major 1, so a binary that does *not* is
//!   produced by rewriting the `--contract 1` the binding sends to
//!   `--contract 2` before `exec`ing the real fixture, which then gives its
//!   genuine `contract-unsupported` answer.
//! - **hello rewriter** (same test): pipes the daemon's stdin through `awk`,
//!   changing the binding's `hello` `"contract":[1]` to `[2]`, so the real
//!   daemon answers its genuine `accepted: false`.
//!
//! The argv recorder is also put in front of the fixture by
//! `test_ah_scroll_keeps_pixels_where_the_backend_takes_them`, to observe the
//! scroll unit the binding sends.
//!
//! **GA4, X11 scroll units** (`test_ah_scrolls_x11_sessions_in_wheel_notches`,
//! Linux only): no stand-in at all. The test starts its own private `Xvfb`
//! (on a display number Xvfb picks, `-displayfd`) and drives the real,
//! Nix-pinned production `guiassert` on it, whose `linux-xtest` input backend
//! is what refuses pixel scrolls; only the argv recorder sits in front of it.
//! It needs no permission and no network, and kills and reaps its Xvfb.
//!
//! The fixture environment (`GUIASSERT_BACKEND=fixture` and the injection
//! variables) is passed to the GuiAssert children through
//! `GuiAssertConfig::child_env`, never by mutating this process's environment.
//!
//! # Locating the fixture
//!
//! The `guiassert` flake input pins GuiAssert and the dev shell puts
//! `guiassert-fixture` on `PATH` (`AH_GUIASSERT_FIXTURE_BIN` may name it
//! explicitly). When it is absent each test records a skip through
//! `ci-skip-tracker` — unless `AH_REQUIRE_GUIASSERT_FIXTURE=1` (set by
//! `just test-guiassert-binding`, which CI runs), in which case absence FAILS.
//!
//! Each test writes its step log to `$TMPDIR/ah-test-<test>.log`; on failure
//! the path and size are printed.
//!
//! Every scenario value (names, typed text) is invented.

#![cfg(unix)]
// Test-harness output (a skip notice, the failing test's log path) goes to the
// console by design (specs/Logging-Guidelines.md, test exceptions).
#![allow(clippy::disallowed_methods)]

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_desktop_guiassert::contract::{Lifetime, Node, SessionKind, SessionState, TreeData};
use ah_desktop_guiassert::requests::{
    AppLaunchRequest, CaptureTarget, ClickRequest, DragRequest, ElementAction, ElementQuery,
    OcrRequest, OcrSource, PointerButton, ScrollRequest, ScrollUnit, SessionStartRequest,
    TreeScope, VerbCall, VisionSegmentRequest, WindowsQuery,
};
use ah_desktop_guiassert::{
    GuiAssert, GuiAssertConfig, GuiAssertError, NotFoundObject, TimeoutCause, TransportKind,
};

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// The built-in fixture-form scenario's paths (GuiAssert spec §9.2).
const NAME_FIELD: &str = "/app[4242]/window[0]/text-field[0]";
const SUBMIT_BUTTON: &str = "/app[4242]/window[0]/button[0]";
const FORM_WINDOW: &str = "fixture-window-1";

fn locate_fixture() -> Option<PathBuf> {
    let fixture = std::env::var_os("AH_GUIASSERT_FIXTURE_BIN")
        .map(PathBuf::from)
        .or_else(|| which::which("guiassert-fixture").ok())?;
    fs::canonicalize(fixture).ok().filter(|p| p.is_file())
}

/// The fixture binary, or `None` after recording a skip. With
/// `AH_REQUIRE_GUIASSERT_FIXTURE=1` a missing fixture fails the test.
fn require_fixture(test: &str) -> Option<PathBuf> {
    if let Some(fixture) = locate_fixture() {
        return Some(fixture);
    }
    let reason = "GuiAssert `guiassert-fixture` not found (enter the Nix dev shell, \
                  or set AH_GUIASSERT_FIXTURE_BIN)";
    if std::env::var("AH_REQUIRE_GUIASSERT_FIXTURE").as_deref() == Ok("1") {
        panic!("AH_REQUIRE_GUIASSERT_FIXTURE=1 but {reason}");
    }
    ci_skip_tracker::record_skipped_test(test, reason);
    eprintln!("SKIP {test}: {reason}");
    None
}

/// Per-test step log (AGENTS.md: every test writes a unique log file; on
/// failure the path and size are printed instead of flooding the console).
struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let path = std::env::temp_dir().join(format!("ah-test-{test}.log"));
        let file = fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn step(&mut self, what: &str, outcome: &dyn std::fmt::Debug) {
        let _ = writeln!(self.file, "{what}: {outcome:#?}");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// A private, 0700 scratch directory (GuiAssert refuses a socket directory
/// with looser permissions, and its state records are 0600 in 0700 dirs).
fn scratch() -> tempfile::TempDir {
    let dir = tempfile::Builder::new().prefix("ah-guiassert-").tempdir().expect("tempdir");
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).expect("chmod 0700");
    dir
}

/// A binding that runs `binary` on the fixture backend with its state in
/// `state`, plus `env` for the GuiAssert children.
fn binding(
    binary: &Path,
    transport: TransportKind,
    state: &Path,
    env: &[(&str, &str)],
) -> GuiAssert {
    let mut config = GuiAssertConfig::new(binary, transport);
    config.state_dir = Some(state.to_path_buf());
    config.timeout_ms = Some(20_000);
    config = config.with_child_env("GUIASSERT_BACKEND", "fixture");
    for (key, value) in env {
        config = config.with_child_env(*key, *value);
    }
    GuiAssert::new(config)
}

/// Write an executable `#!/bin/sh` script.
fn write_script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}")).expect("write shim");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod shim");
}

/// Single-quote `s` for `/bin/sh`.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn center(bounds: [i64; 4]) -> [i64; 2] {
    [bounds[0] + bounds[2] / 2, bounds[1] + bounds[3] / 2]
}

/// Every node of a tree, depth first.
fn flatten(node: &Node) -> Vec<&Node> {
    let mut out = vec![node];
    for child in &node.children {
        out.extend(flatten(child));
    }
    out
}

fn has_label(tree: &TreeData, name: &str) -> bool {
    flatten(&tree.root)
        .iter()
        .any(|n| n.role == "label" && n.name.as_deref() == Some(name))
}

// ---------------------------------------------------------------------------
// The shared fixture-form scenario
// ---------------------------------------------------------------------------

/// The invented value typed into the form.
const TYPED_NAME: &str = "Mira Quillfeather";
const STATUS_LABEL: &str = "Submitted Mira Quillfeather";

/// Drive every verb Agent Harbor uses through `ga`, against the fixture-form
/// scenario in `state`. With `click_submit` false, the Submit click is
/// skipped: the negative control in which no status label may appear.
fn drive_form_scenario(ga: &GuiAssert, state: &Path, click_submit: bool, log: &mut TestLog) {
    // --- meta ------------------------------------------------------------
    let version = ga.version().expect("version");
    log.step("version", &version);
    assert_eq!(version.contract.name, "guiassert-desktop");
    assert_eq!(version.contract.major, 1);
    let caps = ga.capabilities(false).expect("capabilities");
    assert!(
        caps.features.iter().any(|f| f.feature == "tree-read"),
        "capabilities lists the closed feature vocabulary: {caps:?}"
    );
    let perms = ga.permissions(None).expect("permissions");
    log.step("permissions", &perms);

    // --- sessions and applications ----------------------------------------
    let mut start = SessionStartRequest::new(SessionKind::Headless);
    start.name = Some("ah-e2e-session".to_string());
    start.size = Some((1024, 768));
    let session = ga.session_start(&start).expect("session-start");
    log.step("session-start", &session);
    assert_eq!(session.id, "ah-e2e-session");
    assert_eq!(session.state, SessionState::Running);
    assert_eq!(session.lifetime, Lifetime::Detached);
    let listed = ga.session_list().expect("session-list");
    assert!(
        listed.iter().any(|s| s.id == "ah-e2e-session"),
        "{listed:?}"
    );
    assert!(
        listed.iter().any(|s| s.id == "host"),
        "session-list includes host"
    );
    assert_eq!(
        ga.session_info("ah-e2e-session").expect("session-info").state,
        SessionState::Running
    );

    let in_session = ga.with_session("ah-e2e-session");
    let launched = in_session
        .app_launch(&AppLaunchRequest {
            argv: vec![
                "/opt/invented/ledger-app".to_string(),
                "--profile=demo".to_string(),
            ],
            wait_window_ms: Some(2_000),
            env: vec![("LEDGER_THEME".to_string(), "dusk".to_string())],
        })
        .expect("app-launch");
    log.step("app-launch", &launched);
    assert!(
        launched.window.is_some(),
        "the launched app opened a window"
    );
    // The fixture records the environment the process would get (§9.2), so
    // Agent Harbor's launch policy is observable without a real process.
    let launch_record: serde_json::Value = serde_json::from_slice(
        &fs::read(state.join(format!("fixture/launches/{}.json", launched.app.pid)))
            .expect("launch record"),
    )
    .expect("launch record JSON");
    assert_eq!(launch_record["env"]["LEDGER_THEME"], "dusk");
    assert_eq!(launch_record["env"]["GUIASSERT_SESSION"], "ah-e2e-session");
    assert!(
        launch_record["envUnset"]
            .as_array()
            .is_some_and(|names| names.iter().any(|n| n == "WAYLAND_DISPLAY")),
        "{launch_record}"
    );
    let session_windows = in_session.windows(&WindowsQuery::default()).expect("windows in session");
    assert!(
        session_windows.windows.iter().any(|w| w.pid == launched.app.pid),
        "{session_windows:?}"
    );

    // --- the host desktop: the fixture form --------------------------------
    let apps = ga.apps().expect("apps");
    assert!(apps.iter().any(|a| a.name == "Fixture Form"), "{apps:?}");
    let windows = ga
        .windows(&WindowsQuery {
            app: Some("Fixture Form".to_string()),
            ..WindowsQuery::default()
        })
        .expect("windows");
    let form = windows.windows.iter().find(|w| w.id == FORM_WINDOW).expect("form window");
    assert!(form.document.is_some(), "Window.document (C4) is reported");
    ga.window_focus(FORM_WINDOW).expect("window-focus");

    let tree = ga.tree(&TreeScope::Focused, Some(10), None).expect("tree");
    assert!(
        !has_label(&tree, STATUS_LABEL),
        "no status label before the scenario"
    );
    let fields = ga
        .find(&ElementQuery {
            role: Some("text-field".to_string()),
            name: Some("Name".to_string()),
            ..ElementQuery::default()
        })
        .expect("find");
    assert_eq!(fields.elements.len(), 1, "{fields:?}");
    assert_eq!(fields.elements[0].path, NAME_FIELD);

    let focused = ga
        .element_action(NAME_FIELD, ElementAction::Focus, None)
        .expect("element-action focus");
    assert!(
        focused.element.states.iter().any(|s| s == "focused"),
        "{focused:?}"
    );

    // Type with a typo, correct it with BackSpace, finish the word: `type`
    // and `key` both change the field, across separate invocations.
    let typo = &TYPED_NAME[..TYPED_NAME.len() - 1];
    let mut typed = ga.type_text(&format!("{typo}x"), None).expect("type");
    assert_eq!(typed.length, Some(typo.chars().count() as i64 + 1));
    assert_eq!(typed.kind, "type");
    let key = ga.key("BackSpace").expect("key");
    assert_eq!(key.keys.as_deref(), Some("BackSpace"));
    typed = ga
        .type_text(&TYPED_NAME[TYPED_NAME.len() - 1..], None)
        .expect("type the last char");
    assert_eq!(typed.length, Some(1));
    let field = ga.element(NAME_FIELD).expect("element");
    assert_eq!(field.value.as_deref(), Some(TYPED_NAME));
    assert_eq!(field.text.as_deref(), Some(TYPED_NAME), "Node.text (C2)");

    ga.move_to([10, 10]).expect("move");
    let scrolled = ga
        .scroll(&ScrollRequest {
            at: [400, 300],
            dx: 0,
            dy: 3,
            unit: ScrollUnit::Line,
        })
        .expect("scroll");
    assert_eq!(scrolled.at, Some([400, 300]));
    let dragged = ga
        .drag(&DragRequest {
            from: [20, 20],
            to: [60, 60],
            path: vec![[40, 30]],
            button: None,
            duration_ms: None,
        })
        .expect("drag");
    assert_eq!(
        dragged.path,
        Some(vec![[20, 20], [40, 30], [60, 60]]),
        "drag --path (C17)"
    );

    if click_submit {
        // Click the Submit button at the centre of its desktop bounds (C1).
        let submit = ga.element(SUBMIT_BUTTON).expect("submit element");
        let at = center(submit.bounds.expect("Submit has bounds"));
        let click = ga
            .click(&ClickRequest {
                at,
                button: PointerButton::Left,
                count: 1,
                modifiers: Vec::new(),
            })
            .expect("click");
        assert_eq!(click.at, Some(at));
    }

    // --- the effect, through both readers ---------------------------------
    let tree = ga.tree(&TreeScope::Focused, Some(10), None).expect("tree after");
    let labels = ga
        .find(&ElementQuery {
            role: Some("label".to_string()),
            name_contains: Some("submitted".to_string()),
            ignore_case: true,
            ..ElementQuery::default()
        })
        .expect("find label");
    let shot_path = state.join("form.png");
    let shot = ga
        .screenshot(
            shot_path.to_str().unwrap(),
            &CaptureTarget::Window(FORM_WINDOW.to_string()),
        )
        .expect("screenshot");
    assert!(
        shot_path.is_file(),
        "the screenshot is where Agent Harbor said"
    );
    let ocr = ga
        .ocr(&OcrRequest {
            source: OcrSource::Image(shot.path.clone()),
            languages: vec!["eng".to_string()],
        })
        .expect("ocr");
    log.step("tree after", &tree);
    log.step("ocr after", &ocr);
    if click_submit {
        assert!(
            has_label(&tree, STATUS_LABEL),
            "the tree shows the status label"
        );
        assert_eq!(labels.elements.len(), 1, "{labels:?}");
        assert!(
            ocr.text.contains(STATUS_LABEL),
            "OCR sees the status label: {}",
            ocr.text
        );
        let waited = ga
            .wait_element(
                &ElementQuery {
                    role: Some("label".to_string()),
                    name: Some(STATUS_LABEL.to_string()),
                    ..ElementQuery::default()
                },
                2_000,
                None,
            )
            .expect("wait --element");
        assert!(waited.matched);
    } else {
        assert!(
            !has_label(&tree, STATUS_LABEL),
            "negative control: no click, no label"
        );
        assert!(labels.elements.is_empty(), "{labels:?}");
        assert!(
            !ocr.text.contains("Submitted"),
            "negative control OCR: {}",
            ocr.text
        );
        let waited = ga.wait_element(
            &ElementQuery {
                role: Some("label".to_string()),
                name: Some(STATUS_LABEL.to_string()),
                ..ElementQuery::default()
            },
            300,
            Some(100),
        );
        assert!(
            matches!(
                waited,
                Err(GuiAssertError::TimedOut {
                    cause: TimeoutCause::ConditionNotMet,
                    ..
                })
            ),
            "{waited:?}"
        );
    }
    // The typed text is the field's own state, never part of a label without
    // the click.
    assert_eq!(
        ga.element(NAME_FIELD).unwrap().value.as_deref(),
        Some(TYPED_NAME)
    );

    // --- recordings ---------------------------------------------------------
    let recording = ga
        .record(
            state.join("clip.mp4").to_str().unwrap(),
            300,
            &CaptureTarget::PrimaryDisplay,
        )
        .expect("record");
    assert!(recording.frames.unwrap_or(0) > 0, "{recording:?}");
    let started = ga
        .record_start(
            state.join("long.mp4").to_str().unwrap(),
            &CaptureTarget::PrimaryDisplay,
        )
        .expect("record-start");
    let stopped = ga.record_stop(&started.id).expect("record-stop");
    assert_eq!(stopped.id, started.id);
    assert!(stopped.duration_ms.is_some(), "{stopped:?}");
    assert!(ga.recordings().expect("recordings").iter().any(|r| r.id == started.id));

    // --- teardown -------------------------------------------------------------
    let ended = ga.session_stop("ah-e2e-session", false).expect("session-stop");
    assert_eq!(ended.state, SessionState::Stopped);
}

// ---------------------------------------------------------------------------
// e2e: CLI transport
// ---------------------------------------------------------------------------

/// Every verb Agent Harbor uses, each a separate `guiassert-fixture` process,
/// with state composing across processes; then the same scenario without the
/// Submit click as the negative control.
#[test]
fn e2e_ah_drives_guiassert_fixture_over_cli() {
    let test = "e2e_ah_drives_guiassert_fixture_over_cli";
    let Some(fixture) = require_fixture(test) else {
        return;
    };
    let mut log = TestLog::new(test);

    let state = scratch();
    let ga = binding(&fixture, TransportKind::Cli, state.path(), &[]);
    drive_form_scenario(&ga, state.path(), true, &mut log);

    let control = scratch();
    let ga = binding(&fixture, TransportKind::Cli, control.path(), &[]);
    drive_form_scenario(&ga, control.path(), false, &mut log);

    // Input verbs from concurrent clones of one binding queue in-process per
    // session instead of interleaving: every character arrives exactly once.
    let queued = scratch();
    let ga = binding(&fixture, TransportKind::Cli, queued.path(), &[]);
    ga.element_action(NAME_FIELD, ElementAction::SetValue, Some("")).expect("clear");
    let workers: Vec<_> = "abcdef"
        .chars()
        .map(|c| {
            let clone = ga.clone();
            std::thread::spawn(move || clone.type_text(&c.to_string(), None))
        })
        .collect();
    for worker in workers {
        worker.join().expect("worker").expect("type from a clone");
    }
    let value = ga.element(NAME_FIELD).unwrap().value.unwrap_or_default();
    let mut chars: Vec<char> = value.chars().collect();
    chars.sort_unstable();
    assert_eq!(
        chars.into_iter().collect::<String>(),
        "abcdef",
        "got {value:?}"
    );
}

// ---------------------------------------------------------------------------
// e2e: serve transport
// ---------------------------------------------------------------------------

/// The same scenario over `guiassert-fixture serve --stdio`, plus the ready
/// line and `hello`, cancellation of a delayed verb, per-session ordering of
/// pipelined input, an owner-lifetime session stopped at shutdown, and CLI /
/// serve parity of the parsed results.
#[test]
fn e2e_ah_drives_guiassert_fixture_over_serve() {
    let test = "e2e_ah_drives_guiassert_fixture_over_serve";
    let Some(fixture) = require_fixture(test) else {
        return;
    };
    let mut log = TestLog::new(test);

    let state = scratch();
    let ga = binding(&fixture, TransportKind::Serve, state.path(), &[]);
    let ready = ga.serve_ready().expect("ready + hello");
    log.step("ready", &ready);
    assert_eq!(ready.contract.major, 1);
    assert_eq!(ready.transport, "stdio");
    drive_form_scenario(&ga, state.path(), true, &mut log);

    // Parity: the CLI and serve envelopes for the same argv and state parse to
    // the same typed result.
    let cli = binding(&fixture, TransportKind::Cli, state.path(), &[]);
    let over_serve = ga.tree(&TreeScope::Focused, Some(10), None).expect("serve tree");
    let over_cli = cli.tree(&TreeScope::Focused, Some(10), None).expect("cli tree");
    assert_eq!(over_serve, over_cli);

    // Per-session ordering: requests pipelined on one connection for one
    // session run in arrival order, so the field ends with exactly "XYZ".
    ga.element_action(NAME_FIELD, ElementAction::Focus, None)
        .expect("refocus the field");
    ga.element_action(NAME_FIELD, ElementAction::SetValue, Some("")).expect("clear");
    let pipelined: Vec<_> = ["X", "Y", "Z"]
        .iter()
        .map(|c| ga.begin(&VerbCall::type_text(c, None)).expect("begin type"))
        .collect();
    for request in pipelined {
        request.wait().expect("pipelined type");
    }
    assert_eq!(
        ga.element(NAME_FIELD).unwrap().value.as_deref(),
        Some("XYZ")
    );

    // An owner-lifetime session exists only over serve and is stopped when
    // the daemon shuts down.
    let mut owned = SessionStartRequest::new(SessionKind::Headless);
    owned.name = Some("ah-owned-session".to_string());
    owned.lifetime = Lifetime::Owner;
    let session = ga.session_start(&owned).expect("owner session-start");
    assert_eq!(session.lifetime, Lifetime::Owner);
    let summary = ga.shutdown(false).expect("shutdown").expect("a daemon was running");
    log.step("shutdown", &summary);
    assert_eq!(summary.sessions_stopped, 1);
    let after = cli.session_info("ah-owned-session");
    log.step("owner session after shutdown", &after);
    assert!(
        matches!(
            after,
            Err(GuiAssertError::NotFound {
                object: NotFoundObject::Session,
                ..
            })
        ) || matches!(after, Ok(ref s) if s.state == SessionState::Stopped),
        "{after:?}"
    );

    // Cancellation of a delayed verb answers exit 8 / request.
    let slow_state = scratch();
    let slow = binding(
        &fixture,
        TransportKind::Serve,
        slow_state.path(),
        &[("GUIASSERT_FIXTURE_DELAY_MS", "record:10000")],
    );
    let out = slow_state.path().join("slow.mp4");
    let request = slow
        .begin(&VerbCall::record(
            out.to_str().unwrap(),
            200,
            &CaptureTarget::PrimaryDisplay,
        ))
        .expect("begin record");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(request.cancel().expect("cancel"), "cancelled");
    let outcome = request.wait();
    log.step("cancelled record", &outcome);
    assert!(
        matches!(outcome, Err(GuiAssertError::Cancelled { ref reason, .. }) if reason.as_deref() == Some("request")),
        "{outcome:?}"
    );
    // After a cancel the connection still serves requests.
    slow.version().expect("version after cancel");
    let summary = slow.shutdown(true).expect("shutdown").expect("daemon");
    assert_eq!(summary.cancelled, 0);

    // A socket daemon: the binding connects instead of spawning.
    let socket_state = scratch();
    let socket = socket_state.path().join("serve.sock");
    let mut daemon = std::process::Command::new(&fixture)
        .args(["--contract", "1", "--state-dir"])
        .arg(socket_state.path())
        .arg("serve")
        .arg("--listen")
        .arg(format!("unix:{}", socket.display()))
        .env("GUIASSERT_BACKEND", "fixture")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn socket daemon");
    let mut config = GuiAssertConfig::new(&fixture, TransportKind::Serve);
    config.socket = Some(socket.clone());
    config.state_dir = Some(socket_state.path().to_path_buf());
    let over_socket = GuiAssert::new(config);
    // CAREFUL: this used to wait for `socket.exists()` and then dial exactly
    // once, and that is the wrong event to wait for. The path appears at
    // `bind(2)`, but connections are refused until the daemon reaches
    // `listen(2)`, and a `connect(2)` landing in that window fails with
    // ECONNREFUSED -- "Connection refused (os error 61)" on macOS. It is how
    // this test failed on the aarch64-darwin leg of run 44031075022 (job
    // 133863380621) while the identical test set passed 146/146 on the parent
    // commit. ECONNREFUSED on an AF_UNIX path means the path is there and
    // nobody is accepting on it -- either not listening *yet*, or listening and
    // then gone. A single dial cannot tell those apart, and the old loop also
    // fell through on timeout and dialled anyway, so a slow daemon reported
    // itself identically to a dead one.
    //
    // Retrying the handshake is the correct wait, and it is safe to retry:
    // `GuiAssert::connection` stores a connection only after `open` succeeds,
    // so a refused attempt caches nothing and the next one dials afresh.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let ready = loop {
        let attempt = over_socket.serve_ready();
        if attempt.is_ok() || std::time::Instant::now() >= deadline {
            break attempt;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    log.step("socket ready", &ready);
    assert_eq!(ready.expect("socket ready").transport, "unix");
    assert_eq!(
        over_socket.element(NAME_FIELD).expect("element over socket").path,
        NAME_FIELD
    );
    drop(over_socket);
    let _ = daemon.kill();
    let _ = daemon.wait();
}

// ---------------------------------------------------------------------------
// Error mapping
// ---------------------------------------------------------------------------

/// Exit codes 1–8, injected through the fixture and produced naturally, map
/// to the spec's table over both transports. The fixture's injected message
/// ("injected by GUIASSERT_FIXTURE_FAIL …") is unrelated to every mapped
/// error, so a binding that read message text could not pass.
#[test]
fn test_ah_maps_every_guiassert_exit_code() {
    let test = "test_ah_maps_every_guiassert_exit_code";
    let Some(fixture) = require_fixture(test) else {
        return;
    };
    let mut log = TestLog::new(test);

    let injected: &[(&str, &str)] = &[
        ("click:1:exception", "internal"),
        ("click:2:invalid-value", "invalid-request"),
        ("click:3:session", "session-gone"),
        ("click:3:element", "not-found"),
        ("click:4:missing-tool", "capability-unavailable"),
        ("click:4:session-not-running", "session-dead"),
        ("click:5:input-failed", "operation-failed"),
        ("click:5:stale-path", "stale-path"),
        ("click:5:busy", "operation-failed"),
        ("click:6:tcc-accessibility", "permission-denied"),
        ("click:7:deadline", "timed-out"),
        ("click:7:condition-not-met", "timed-out"),
        ("click:8:request", "cancelled"),
    ];
    let click = ClickRequest {
        at: [5, 5],
        button: PointerButton::Left,
        count: 1,
        modifiers: Vec::new(),
    };
    for transport in [TransportKind::Cli, TransportKind::Serve] {
        for (spec, expected) in injected {
            let state = scratch();
            let ga = binding(
                &fixture,
                transport,
                state.path(),
                &[("GUIASSERT_FIXTURE_FAIL", spec)],
            );
            let err = ga.click(&click).expect_err(spec);
            log.step(&format!("{transport:?} {spec}"), &err);
            assert_eq!(err.code(), *expected, "{transport:?} {spec}: {err:?}");
            // The message is carried to the user unchanged.
            assert!(
                err.to_string().contains("injected by GUIASSERT_FIXTURE_FAIL"),
                "{err}"
            );
            let payload = err.to_desktop_error(ga.session());
            assert_eq!(payload.code, *expected);
            assert_eq!(payload.source, "guiassert");
            match (spec.split(':').nth(2), &err) {
                (Some("element"), GuiAssertError::NotFound { object, .. }) => {
                    assert_eq!(*object, NotFoundObject::Element)
                }
                (Some("deadline"), GuiAssertError::TimedOut { cause, .. }) => {
                    assert_eq!(*cause, TimeoutCause::Deadline)
                }
                (Some("condition-not-met"), GuiAssertError::TimedOut { cause, .. }) => {
                    assert_eq!(*cause, TimeoutCause::ConditionNotMet)
                }
                _ => {}
            }
        }

        // Produced by the fixture itself, not injected.
        let state = scratch();
        let ga = binding(&fixture, transport, state.path(), &[]);
        let natural: Vec<(GuiAssertError, &str, Option<&str>)> = vec![
            (
                ga.key("not-a-key-name").expect_err("unknown key"),
                "invalid-request",
                None,
            ),
            (
                ga.with_session("no-such-session").apps().expect_err("unknown session"),
                "session-gone",
                None,
            ),
            (
                ga.element("/app[4242]/window[0]/slider[7]").expect_err("no such element"),
                "not-found",
                None,
            ),
            (
                binding(
                    &fixture,
                    transport,
                    state.path(),
                    &[("GUIASSERT_FIXTURE_UNAVAILABLE", "input")],
                )
                .click(&click)
                .expect_err("input unavailable"),
                "capability-unavailable",
                Some("pointer-input"),
            ),
            (
                binding(
                    &fixture,
                    transport,
                    state.path(),
                    &[("GUIASSERT_FIXTURE_DENY", "accessibility")],
                )
                .tree(&TreeScope::Focused, None, None)
                .expect_err("accessibility denied"),
                "permission-denied",
                Some("tree-read"),
            ),
            (
                binding(
                    &fixture,
                    transport,
                    state.path(),
                    &[("GUIASSERT_FIXTURE_HOST", "exit-before-ready")],
                )
                .session_start(&SessionStartRequest::new(SessionKind::Headless))
                .expect_err("host exits before ready"),
                "operation-failed",
                None,
            ),
            (
                ga.wait_element(
                    &ElementQuery {
                        role: Some("slider".to_string()),
                        ..ElementQuery::default()
                    },
                    200,
                    Some(50),
                )
                .expect_err("no slider ever"),
                "timed-out",
                None,
            ),
        ];
        for (err, expected, feature) in natural {
            log.step(&format!("{transport:?} natural {expected}"), &err);
            assert_eq!(err.code(), expected, "{err:?}");
            if feature.is_some() {
                assert_eq!(err.feature(), feature, "{err:?}");
                if expected == "permission-denied" {
                    // The remedy (permission, identity, settings path) reaches the
                    // payload unchanged.
                    assert!(
                        !err.to_desktop_error("s").recovery_hint.is_empty(),
                        "{err:?}"
                    );
                }
            }
        }
        if transport == TransportKind::Serve {
            ga.shutdown(false).expect("shutdown");
        }
    }

    // The binary itself missing is a capability error naming `guiassert`, on
    // both transports; nothing falls back.
    for transport in [TransportKind::Cli, TransportKind::Serve] {
        let missing = GuiAssert::new(GuiAssertConfig::new(
            "/nonexistent/ah-test/guiassert",
            transport,
        ));
        let err = missing.version().expect_err("missing binary");
        log.step(&format!("{transport:?} missing binary"), &err);
        assert_eq!(err.code(), "capability-unavailable");
        assert!(
            matches!(err.feature(), Some("guiassert") | Some("guiassert serve")),
            "{err:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Contract version
// ---------------------------------------------------------------------------

/// A binary that does not implement major 1 is a contract mismatch naming
/// the required major and the binary, and no verb runs — on the CLI
/// (`--contract` answered `contract-unsupported`), on a serve daemon that
/// refuses to start, and on a serve `hello` answered `accepted: false`.
#[test]
fn test_ah_rejects_unsupported_guiassert_contract_major() {
    let test = "test_ah_rejects_unsupported_guiassert_contract_major";
    let Some(fixture) = require_fixture(test) else {
        return;
    };
    let mut log = TestLog::new(test);
    let state = scratch();
    let shims = scratch();
    let fixture_q = sh_quote(fixture.to_str().unwrap());

    // Rewrites the binding's `--contract 1` to `--contract 2`.
    let major_two = shims.path().join("guiassert-major-two");
    write_script(
        &major_two,
        &format!(
            "prev=\nfor a in \"$@\"; do\n  shift\n  if [ \"$prev\" = --contract ]; then set -- \"$@\" 2; \
             else set -- \"$@\" \"$a\"; fi\n  prev=$a\ndone\nexec {fixture_q} \"$@\"\n"
        ),
    );
    // Rewrites the `hello` request's `"contract":[1]` to `[2]`.
    let hello_two = shims.path().join("guiassert-hello-two");
    write_script(
        &hello_two,
        &format!(
            "awk '{{ gsub(/\"contract\":\\[1\\]/, \"\\\"contract\\\":[2]\"); print; fflush() }}' \
             | exec {fixture_q} \"$@\"\n"
        ),
    );

    let real = binding(&fixture, TransportKind::Cli, state.path(), &[]);
    let before = real.element(NAME_FIELD).expect("element").value;

    for (shim, transport) in [
        (&major_two, TransportKind::Cli),
        (&major_two, TransportKind::Serve),
        (&hello_two, TransportKind::Serve),
    ] {
        let ga = binding(shim, transport, state.path(), &[]);
        let err = ga.type_text("should never arrive", None).expect_err("mismatch");
        log.step(&format!("{} {transport:?}", shim.display()), &err);
        let GuiAssertError::ContractMismatch {
            required_major,
            ref binary,
            ..
        } = err
        else {
            panic!("expected a contract mismatch, got {err:?}");
        };
        assert_eq!(required_major, 1);
        assert!(binary.contains("guiassert-"), "names the binary: {binary}");
        assert!(err.to_string().contains("major 1"), "{err}");
        assert_eq!(err.code(), "contract-mismatch");
    }

    // No verb ran: the field is exactly as it was.
    assert_eq!(real.element(NAME_FIELD).expect("element").value, before);
}

// ---------------------------------------------------------------------------
// Secrets off argv
// ---------------------------------------------------------------------------

/// On the CLI transport the typed text (and a `set-value` value) never
/// appears in any spawned process's argv; the envelope reports only the
/// length; and the text was delivered (vacuity guard).
#[test]
fn test_ah_never_puts_typed_text_in_guiassert_argv() {
    let test = "test_ah_never_puts_typed_text_in_guiassert_argv";
    let Some(fixture) = require_fixture(test) else {
        return;
    };
    let mut log = TestLog::new(test);
    let state = scratch();
    let shims = scratch();
    let argv_log = shims.path().join("argv.log");
    let recorder = shims.path().join("guiassert-argv-recorder");
    write_script(
        &recorder,
        &format!(
            "printf '%s\\n' \"$*\" >> {log}\nexec {fixture} \"$@\"\n",
            log = sh_quote(argv_log.to_str().unwrap()),
            fixture = sh_quote(fixture.to_str().unwrap()),
        ),
    );

    let secret = "hunter2-Opal-Lantern-917";
    let ga = binding(&recorder, TransportKind::Cli, state.path(), &[]);
    ga.element_action(NAME_FIELD, ElementAction::SetValue, Some("")).expect("clear");
    let report = ga.type_text(secret, None).expect("type");
    assert_eq!(report.length, Some(secret.chars().count() as i64));
    assert_eq!(report.keys, None);
    assert!(
        !format!("{report:?}").contains(secret),
        "the report never echoes the text"
    );
    // Vacuity guard: the text was delivered.
    assert_eq!(
        ga.element(NAME_FIELD).unwrap().value.as_deref(),
        Some(secret)
    );

    let second = "Velvet-Comet-4410";
    ga.element_action(NAME_FIELD, ElementAction::SetValue, Some(second))
        .expect("set-value");
    assert_eq!(
        ga.element(NAME_FIELD).unwrap().value.as_deref(),
        Some(second)
    );

    let recorded = fs::read_to_string(&argv_log).expect("argv log");
    log.step("recorded argv", &recorded);
    assert!(
        !recorded.contains(secret) && !recorded.contains(second),
        "typed text reached a GuiAssert argv: {recorded}"
    );
    assert!(
        recorded.contains("type --stdin"),
        "the recorder saw the type call: {recorded}"
    );
    assert!(
        recorded.contains("--value-stdin"),
        "and the set-value call: {recorded}"
    );

    // Linux: read the live fixture process's own /proc/<pid>/cmdline while a
    // delayed `type` is running, with no shim in the way.
    #[cfg(target_os = "linux")]
    {
        let live_state = scratch();
        let marker = live_state.path().to_str().unwrap().to_string();
        let ga = binding(
            &fixture,
            TransportKind::Cli,
            live_state.path(),
            &[("GUIASSERT_FIXTURE_DELAY_MS", "type:1500")],
        );
        let typing = {
            let ga = ga.clone();
            std::thread::spawn(move || ga.type_text(secret, None))
        };
        let mut seen = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while seen.is_empty() && std::time::Instant::now() < deadline {
            for entry in fs::read_dir("/proc").expect("/proc").flatten() {
                let Ok(raw) = fs::read(entry.path().join("cmdline")) else {
                    continue;
                };
                let cmdline = String::from_utf8_lossy(&raw).replace('\0', " ");
                if cmdline.contains(&marker) && cmdline.contains(" type ") {
                    seen.push(cmdline);
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        typing.join().expect("typing thread").expect("delayed type");
        log.step("live cmdlines", &seen);
        assert!(!seen.is_empty(), "observed the live fixture process");
        assert!(seen.iter().all(|c| !c.contains(secret)), "{seen:?}");
    }
}

// ---------------------------------------------------------------------------
// OCR boxes to desktop coordinates
// ---------------------------------------------------------------------------

/// An invented scenario on a display with scale 2: one window whose Confirm
/// button adds a label when pressed.
const SCALED_SCENARIO: &str = r#"{
  "schema": "guiassert/fixture-scenario/1",
  "name": "ah-scaled-confirm",
  "displays": [
    {"id": "hidpi-1", "name": "Invented HiDPI", "bounds": [0, 0, 800, 600],
     "scale": 2.0, "primary": true, "virtual": false}
  ],
  "apps": [
    {"pid": 5150, "name": "Invented Ledger", "bundleId": null, "appId": null,
     "frontmost": true, "hidden": false, "accessible": true}
  ],
  "windows": [
    {"id": "ledger-window", "pid": 5150, "app": "Invented Ledger", "appId": null,
     "title": "Invented Ledger", "document": null, "bounds": [200, 120, 400, 300],
     "display": "hidpi-1", "layer": 0, "onScreen": true, "focused": true,
     "minimized": false}
  ],
  "trees": [
    {"pid": 5150, "root": {
      "role": "application", "name": "Invented Ledger",
      "children": [
        {"role": "window", "name": "Invented Ledger", "bounds": [200, 120, 400, 300],
         "states": ["visible"],
         "children": [
           {"role": "button", "name": "Confirm", "bounds": [260, 300, 140, 40],
            "states": ["focusable", "enabled", "visible"], "actions": ["press"],
            "onPress": {"addLabel": {"name": "Order confirmed",
                                     "bounds": [240, 360, 300, 24]}}}
         ]}
      ]}}
  ]
}"#;

/// An OCR word from a capture with a non-zero origin and scale 2 maps, through
/// `desktop = origin + image / scale`, into the element's desktop bounds; a
/// click there presses the button. Assuming scale 1 would miss it.
#[test]
fn test_ah_maps_ocr_boxes_to_desktop_coordinates() {
    let test = "test_ah_maps_ocr_boxes_to_desktop_coordinates";
    let Some(fixture) = require_fixture(test) else {
        return;
    };
    let mut log = TestLog::new(test);
    let state = scratch();
    let scenario = state.path().join("scaled-scenario.json");
    fs::write(&scenario, SCALED_SCENARIO).expect("write scenario");
    let ga = binding(
        &fixture,
        TransportKind::Cli,
        state.path(),
        &[("GUIASSERT_FIXTURE_SCENARIO", scenario.to_str().unwrap())],
    );

    let window_bounds = [200, 120, 400, 300];
    let frame = state.path().join("ledger.png");
    let ocr = ga
        .ocr(&OcrRequest {
            source: OcrSource::Capture {
                target: CaptureTarget::Region(window_bounds),
                out: frame.to_str().unwrap().to_string(),
            },
            languages: vec!["eng".to_string()],
        })
        .expect("ocr");
    log.step("ocr", &ocr);
    assert_eq!(
        ocr.image.origin,
        [200, 120],
        "the capture's origin is reported"
    );
    assert_eq!(ocr.image.scale, 2.0, "and its scale");
    assert_eq!(ocr.image.width, 800, "image pixels are physical pixels");

    let word = ocr.words.iter().find(|w| w.text == "Confirm").expect("the Confirm word");
    let (x, y) = word.desktop_center(&ocr.image);
    let button = ga
        .find(&ElementQuery {
            role: Some("button".to_string()),
            name: Some("Confirm".to_string()),
            ..ElementQuery::default()
        })
        .expect("find button")
        .elements
        .remove(0);
    let [bx, by, bw, bh] = button.bounds.expect("button bounds");
    let inside = |px: f64, py: f64| {
        px >= bx as f64 && px < (bx + bw) as f64 && py >= by as f64 && py < (by + bh) as f64
    };
    assert!(
        inside(x, y),
        "OCR centre ({x}, {y}) lies in the button {:?}",
        button.bounds
    );
    // Negative control: ignoring the scale (image px + origin) misses it.
    let naive = (
        ocr.image.origin[0] as f64 + (word.bbox[0] + word.bbox[2] / 2) as f64,
        ocr.image.origin[1] as f64 + (word.bbox[1] + word.bbox[3] / 2) as f64,
    );
    assert!(
        !inside(naive.0, naive.1),
        "a scale-1 mapping would miss: {naive:?}"
    );

    let at = ah_desktop_guiassert::mapping::desktop_point(x, y).expect("point");
    ga.click(&ClickRequest {
        at,
        button: PointerButton::Left,
        count: 1,
        modifiers: Vec::new(),
    })
    .expect("click the OCR word");
    let confirmed = ga
        .find(&ElementQuery {
            role: Some("label".to_string()),
            name: Some("Order confirmed".to_string()),
            ..ElementQuery::default()
        })
        .expect("find label");
    assert_eq!(
        confirmed.elements.len(),
        1,
        "the click pressed the button: {confirmed:?}"
    );
}

/// `ocr` with no capture target reads the session's primary display, as
/// `ah desktop ocr` without `--region` / `--app` does on the native path:
/// GuiAssert's `ocr` itself requires a target (exit 2 / `missing-argument`),
/// so the binding resolves the primary display through `displays` and sends
/// `--display <id>` (`GuiAssert::ocr`). Negative control: the same request
/// sent verbatim, with no target flag, is the real binary's own refusal.
#[test]
fn test_ah_ocr_without_a_target_reads_the_primary_display() {
    let test = "test_ah_ocr_without_a_target_reads_the_primary_display";
    let Some(fixture) = require_fixture(test) else {
        return;
    };
    let mut log = TestLog::new(test);
    let state = scratch();
    for transport in [TransportKind::Cli, TransportKind::Serve] {
        let ga = binding(&fixture, transport, state.path(), &[]);
        let primary = ga.primary_display().expect("primary display");
        log.step(&format!("{transport:?} primary display"), &primary);
        let out = state.path().join(format!("primary-{transport:?}.png"));
        let request = OcrRequest {
            source: OcrSource::Capture {
                target: CaptureTarget::PrimaryDisplay,
                out: out.to_str().unwrap().to_string(),
            },
            languages: vec!["eng".to_string()],
        };
        let raw = ga.call(&VerbCall::ocr(&request)).expect_err("ocr with no target");
        log.step(&format!("{transport:?} verbatim"), &raw);
        assert!(
            matches!(
                &raw,
                GuiAssertError::InvalidRequest { reason: Some(r), .. } if r == "missing-argument"
            ),
            "GuiAssert itself refuses ocr with no target: {raw:?}"
        );
        let ocr = ga.ocr(&request).expect("ocr of the primary display");
        log.step(&format!("{transport:?} ocr"), &ocr);
        assert_eq!(
            ocr.image.source.kind,
            ah_desktop_guiassert::contract::ImageSourceKind::Display,
            "a display capture"
        );
        assert_eq!(
            ocr.image.origin,
            [primary.bounds[0], primary.bounds[1]],
            "of the primary display"
        );
        assert_eq!(
            (ocr.image.width as f64 / ocr.image.scale).round() as i64,
            primary.bounds[2],
            "the whole display"
        );
        assert!(out.is_file(), "the frame is where Agent Harbor said");
        if transport == TransportKind::Serve {
            ga.shutdown(false).expect("shutdown");
        }
    }
}

// ---------------------------------------------------------------------------
// GA4: the vision verbs
// ---------------------------------------------------------------------------

/// An invented scenario with two separate, non-overlapping windows on a plain
/// background, so pixel-only window detection has exactly two to find.
const TWO_WINDOW_SCENARIO: &str = r#"{
  "schema": "guiassert/fixture-scenario/1",
  "name": "ah-two-windows",
  "launchWindow": false,
  "displays": [
    {"id": "desk-1", "name": "Invented Desk", "bounds": [0, 0, 800, 600],
     "scale": 1.0, "primary": true, "virtual": false}
  ],
  "apps": [
    {"pid": 6101, "name": "Invented Ledger", "bundleId": null, "appId": null,
     "frontmost": true, "hidden": false, "accessible": true},
    {"pid": 6102, "name": "Invented Notes", "bundleId": null, "appId": null,
     "frontmost": false, "hidden": false, "accessible": true}
  ],
  "windows": [
    {"id": "ledger-window", "pid": 6101, "app": "Invented Ledger", "appId": null,
     "title": "Ledger", "document": null, "bounds": [40, 60, 320, 240],
     "display": "desk-1", "layer": 0, "onScreen": true, "focused": true,
     "minimized": false},
    {"id": "notes-window", "pid": 6102, "app": "Invented Notes", "appId": null,
     "title": "Notes", "document": null, "bounds": [440, 200, 300, 260],
     "display": "desk-1", "layer": 0, "onScreen": true, "focused": false,
     "minimized": false}
  ],
  "trees": [
    {"pid": 6101, "root": {"role": "application", "name": "Invented Ledger", "children": [
      {"role": "window", "name": "Ledger", "bounds": [40, 60, 320, 240], "states": ["visible"],
       "children": [{"role": "label", "name": "Balance", "bounds": [60, 120, 120, 24],
                     "states": ["visible"]}]}]}},
    {"pid": 6102, "root": {"role": "application", "name": "Invented Notes", "children": [
      {"role": "window", "name": "Notes", "bounds": [440, 200, 300, 260], "states": ["visible"],
       "children": [{"role": "label", "name": "Groceries", "bounds": [460, 260, 160, 24],
                     "states": ["visible"]}]}]}}
  ]
}"#;

/// Whether two `[x, y, w, h]` rectangles agree to within `tolerance` pixels
/// on every edge (pixel detection may lose the last row of a window border).
fn rect_close(a: [i64; 4], b: [i64; 4], tolerance: i64) -> bool {
    a.iter().zip(b.iter()).all(|(x, y)| (x - y).abs() <= tolerance)
}

/// Capture the fixture form at its current state into `path`.
fn capture(ga: &GuiAssert, path: &Path) -> String {
    let path = path.to_str().unwrap().to_string();
    ga.screenshot(&path, &CaptureTarget::PrimaryDisplay).expect("screenshot");
    path
}

/// Press the fixture form's Submit button by its tree bounds (adds the status
/// label to every later frame).
fn press_submit(ga: &GuiAssert) {
    let bounds = ga.element(SUBMIT_BUTTON).expect("element").bounds.expect("bounds");
    ga.click(&ClickRequest {
        at: center(bounds),
        button: PointerButton::Left,
        count: 1,
        modifiers: Vec::new(),
    })
    .expect("click Submit");
}

/// Identical fixture frames compare with SSIM 1.0; a frame after the Submit
/// click compares lower; differently sized frames are a bad-args error. Over
/// both transports, through a session-bound handle (the vision verbs refuse
/// `--session`, so the binding must leave it out).
#[test]
fn test_ah_vision_compare_via_guiassert_fixture() {
    let test = "test_ah_vision_compare_via_guiassert_fixture";
    let Some(fixture) = require_fixture(test) else {
        return;
    };
    let mut log = TestLog::new(test);
    for transport in [TransportKind::Cli, TransportKind::Serve] {
        let state = scratch();
        let ga = binding(&fixture, transport, state.path(), &[]);
        let vision = ga.with_session("host");

        let before = capture(&ga, &state.path().join("before.png"));
        let again = capture(&ga, &state.path().join("again.png"));
        let same = vision.vision_compare(&before, &again, Some((4, 4))).expect("compare same");
        log.step(&format!("{transport:?} identical"), &same);
        assert_eq!(same.ssim, 1.0, "identical frames");
        assert_eq!((same.width, same.height), (800, 600));
        assert_eq!(same.phash_distance, 0);
        assert_eq!(same.edge_change_ratio, 0.0);
        let tiles = same.tiles.as_ref().expect("--tiles was given");
        assert_eq!(tiles.grid, [4, 4]);
        assert_eq!(tiles.values.len(), 16);
        assert_eq!(tiles.min, 1.0);

        press_submit(&ga);
        let after = capture(&ga, &state.path().join("after.png"));
        let changed = vision.vision_compare(&before, &after, Some((4, 4))).expect("compare");
        log.step(&format!("{transport:?} after Submit"), &changed);
        assert!(
            changed.ssim < 1.0,
            "the status label changed the frame: {changed:?}"
        );
        let tiles = changed.tiles.as_ref().expect("tiles");
        assert!(
            tiles.min < changed.ssim,
            "the label's cell changed more than the frame as a whole: {changed:?}"
        );
        assert!(changed.edge_change_ratio > 0.0);
        // Without --tiles the result carries none.
        let untiled = vision.vision_compare(&before, &after, None).expect("untiled");
        assert_eq!(untiled.tiles, None);
        assert_eq!(untiled.ssim, changed.ssim);

        let small = state.path().join("small.png");
        ga.screenshot(
            small.to_str().unwrap(),
            &CaptureTarget::Region([0, 0, 100, 100]),
        )
        .expect("small capture");
        let err = vision
            .vision_compare(&before, small.to_str().unwrap(), None)
            .expect_err("differently sized frames are refused");
        log.step(&format!("{transport:?} sizes differ"), &err);
        assert!(
            matches!(err, GuiAssertError::InvalidRequest { .. }),
            "bad-args, not {err:?}"
        );
        // A missing image is GuiAssert's own not-found, never a silent result.
        let missing = state.path().join("missing.png");
        let err = vision
            .vision_compare(&before, missing.to_str().unwrap(), None)
            .expect_err("missing image");
        assert_eq!(err.code(), "not-found", "{err:?}");
        ga.shutdown(true).expect("shutdown");
    }
}

/// A two-state PNG frame sequence yields two segments through the binding,
/// and a two-window frame yields two window rects. Over both transports.
#[test]
fn test_ah_vision_segment_and_windows_via_guiassert_fixture() {
    let test = "test_ah_vision_segment_and_windows_via_guiassert_fixture";
    let Some(fixture) = require_fixture(test) else {
        return;
    };
    let mut log = TestLog::new(test);
    for transport in [TransportKind::Cli, TransportKind::Serve] {
        // --- vision-segment over a two-state sequence ----------------------
        let state = scratch();
        let ga = binding(&fixture, transport, state.path(), &[]);
        let frames = state.path().join("frames");
        fs::create_dir(&frames).expect("frames dir");
        capture(&ga, &frames.join("000.png"));
        capture(&ga, &frames.join("001.png"));
        press_submit(&ga);
        capture(&ga, &frames.join("002.png"));
        capture(&ga, &frames.join("003.png"));

        let dir = frames.to_str().unwrap().to_string();
        let request = VisionSegmentRequest {
            threshold: Some(0.1),
            ..VisionSegmentRequest::frames(dir.clone())
        };
        let segmented = ga.with_session("host").vision_segment(&request).expect("segment");
        log.step(&format!("{transport:?} segment"), &segmented);
        assert_eq!(
            segmented.params.threshold, 0.1,
            "the threshold reached GuiAssert"
        );
        assert_eq!(segmented.params.fps, Some(1.0), "frames default to 1 fps");
        assert_eq!(
            (segmented.source.width, segmented.source.height),
            (800, 600)
        );
        assert_eq!(segmented.source.duration_s, Some(4.0));
        let starts: Vec<f64> = segmented.segments.iter().map(|s| s.t_start).collect();
        assert_eq!(starts, [0.0, 2.0], "two states, the second at frame 2");
        assert_eq!(segmented.segments[1].t_end, 4.0);
        assert!(segmented.segments[1].change_score > 0.1);
        // Negative control: the same frames under a threshold above the
        // label's change score are one state, so the two above come from the
        // frames, not from the call.
        let coarse = ga
            .vision_segment(&VisionSegmentRequest {
                threshold: Some(0.9),
                ..VisionSegmentRequest::frames(dir)
            })
            .expect("coarse segment");
        assert_eq!(coarse.segments.len(), 1, "{coarse:?}");
        ga.shutdown(true).expect("shutdown");

        // --- vision-windows over a two-window frame ------------------------
        let state = scratch();
        let scenario = state.path().join("two-windows.json");
        fs::write(&scenario, TWO_WINDOW_SCENARIO).expect("write scenario");
        let ga = binding(
            &fixture,
            transport,
            state.path(),
            &[("GUIASSERT_FIXTURE_SCENARIO", scenario.to_str().unwrap())],
        );
        let frame = capture(&ga, &state.path().join("desk.png"));
        let found = ga.with_session("host").vision_windows(&frame, false).expect("windows");
        log.step(&format!("{transport:?} windows"), &found);
        assert_eq!((found.image.width, found.image.height), (800, 600));
        assert_eq!(found.windows.len(), 2, "{found:?}");
        let mut boxes: Vec<[i64; 4]> = found.windows.iter().map(|w| w.bbox).collect();
        boxes.sort();
        assert!(rect_close(boxes[0], [40, 60, 320, 240], 1), "{boxes:?}");
        assert!(rect_close(boxes[1], [440, 200, 300, 260], 1), "{boxes:?}");
        assert!(found.windows.iter().all(|w| w.title_text.is_none() && w.text.is_none()));
        assert!(found.windows.iter().all(|w| w.confidence > 0.5 && w.confidence <= 1.0));

        let read = ga.vision_windows(&frame, true).expect("windows --ocr");
        let mut titles: Vec<String> =
            read.windows.iter().filter_map(|w| w.title_text.clone()).collect();
        titles.sort();
        assert_eq!(titles, ["Ledger", "Notes"], "{read:?}");
        assert!(
            read.windows
                .iter()
                .any(|w| w.text.as_deref().is_some_and(|t| t.contains("Groceries"))),
            "{read:?}"
        );
        ga.shutdown(true).expect("shutdown");
    }
}

// ---------------------------------------------------------------------------
// GA4: scroll units (GuiAssert GS8 consumer follow-up)
// ---------------------------------------------------------------------------

/// On a backend that takes pixel scrolls (the fixture), Agent Harbor's pixel
/// amount is sent as pixels, unchanged; the binding asked the session's
/// selected input backend first.
#[test]
fn test_ah_scroll_keeps_pixels_where_the_backend_takes_them() {
    let test = "test_ah_scroll_keeps_pixels_where_the_backend_takes_them";
    let Some(fixture) = require_fixture(test) else {
        return;
    };
    let mut log = TestLog::new(test);
    let state = scratch();
    let shims = scratch();
    let argv_log = shims.path().join("argv.log");
    let recorder = shims.path().join("guiassert-argv-recorder");
    write_script(
        &recorder,
        &format!(
            "printf '%s\\n' \"$*\" >> {log}\nexec {fixture} \"$@\"\n",
            log = sh_quote(argv_log.to_str().unwrap()),
            fixture = sh_quote(fixture.to_str().unwrap()),
        ),
    );
    let ga = binding(&recorder, TransportKind::Cli, state.path(), &[]);
    let request = ScrollRequest {
        at: [300, 200],
        dx: 0,
        dy: 45,
        unit: ScrollUnit::Pixel,
    };
    assert_eq!(ga.scroll_request_for_session(&request), request);
    let report = ga.scroll(&request).expect("scroll");
    log.step("scroll", &report);
    assert_eq!(report.kind, "scroll");
    ga.scroll(&request).expect("second scroll");
    let recorded = fs::read_to_string(&argv_log).expect("argv log");
    log.step("recorded argv", &recorded);
    let scrolls: Vec<&str> = recorded.lines().filter(|l| l.contains(" scroll ")).collect();
    assert_eq!(scrolls.len(), 2, "{recorded}");
    assert!(
        scrolls.iter().all(|l| l.ends_with("--dx 0 --dy 45 --unit pixel")),
        "{recorded}"
    );
    assert_eq!(
        recorded.lines().filter(|l| l.contains(" capabilities")).count(),
        1,
        "the session's input backend is asked once, then remembered: {recorded}"
    );

    // A failed scroll forgets the remembered backend (the session may have
    // been replaced under the same name), so the next scroll asks again.
    // GuiAssert refuses an amount beyond 100 000 as bad-args.
    let refused = ga
        .scroll(&ScrollRequest {
            dy: 200_000,
            ..request.clone()
        })
        .expect_err("an out-of-range scroll is refused");
    log.step("refused scroll", &refused);
    assert!(
        matches!(refused, GuiAssertError::InvalidRequest { .. }),
        "bad-args, not {refused:?}"
    );
    ga.scroll(&request).expect("scroll after the failure");
    let recorded = fs::read_to_string(&argv_log).expect("argv log");
    log.step("recorded argv after the failure", &recorded);
    assert_eq!(
        recorded.lines().filter(|l| l.contains(" capabilities")).count(),
        2,
        "a failed scroll makes the next one ask again: {recorded}"
    );
}

/// Locate the production `guiassert` binary (the dev shell's Nix-pinned one,
/// or `AH_GUIASSERT_PRODUCTION_BIN`) and `Xvfb`, or record a skip. Under
/// `AH_REQUIRE_GUIASSERT_FIXTURE=1` their absence fails, like the fixture's.
#[cfg(target_os = "linux")]
fn require_x11_tools(test: &str) -> Option<(PathBuf, PathBuf)> {
    let guiassert = std::env::var_os("AH_GUIASSERT_PRODUCTION_BIN")
        .map(PathBuf::from)
        .or_else(|| which::which("guiassert").ok())
        .and_then(|p| fs::canonicalize(p).ok());
    let xvfb = which::which("Xvfb").ok();
    if let (Some(g), Some(x)) = (guiassert, xvfb) {
        return Some((g, x));
    }
    let reason = "`guiassert` or `Xvfb` not found (enter the Nix dev shell)";
    if std::env::var("AH_REQUIRE_GUIASSERT_FIXTURE").as_deref() == Ok("1") {
        panic!("AH_REQUIRE_GUIASSERT_FIXTURE=1 but {reason}");
    }
    ci_skip_tracker::record_skipped_test(test, reason);
    eprintln!("SKIP {test}: {reason}");
    None
}

/// A private Xvfb server this test started, killed and reaped on drop.
#[cfg(target_os = "linux")]
struct PrivateXvfb {
    child: std::process::Child,
    display: String,
}

#[cfg(target_os = "linux")]
impl PrivateXvfb {
    /// Start Xvfb on a display number it picks itself (`-displayfd`), so no
    /// other X server on the host is touched or raced for.
    fn start(xvfb: &Path) -> Self {
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};
        let mut child = Command::new(xvfb)
            .args([
                "-displayfd",
                "1",
                "-screen",
                "0",
                "800x600x24",
                "-nolisten",
                "tcp",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start Xvfb");
        let mut line = String::new();
        let read = BufReader::new(child.stdout.take().expect("Xvfb stdout")).read_line(&mut line);
        let number = line.trim().to_string();
        if read.is_err() || number.is_empty() || !number.chars().all(|c| c.is_ascii_digit()) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("Xvfb reported no display number: {line:?}");
        }
        Self {
            child,
            display: format!(":{number}"),
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for PrivateXvfb {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// On an X11 session (a private Xvfb, the real `guiassert`, its `linux-xtest`
/// input backend) Agent Harbor's pixel scroll is sent as wheel notches and
/// succeeds, over both transports. Negative control: the same request sent in
/// pixels is GuiAssert's genuine exit 4 / `unsupported-option`, which is what
/// every Agent Harbor scroll on X11 answered before.
///
/// Nothing stands in here: the X server, GuiAssert and its X11 backend are
/// the real programs; only the argv recorder shim sits in front of
/// `guiassert`, as in the typed-text test.
#[cfg(target_os = "linux")]
#[test]
fn test_ah_scrolls_x11_sessions_in_wheel_notches() {
    let test = "test_ah_scrolls_x11_sessions_in_wheel_notches";
    let Some((guiassert, xvfb)) = require_x11_tools(test) else {
        return;
    };
    let mut log = TestLog::new(test);
    let x = PrivateXvfb::start(&xvfb);
    let state = scratch();
    let shims = scratch();
    let argv_log = shims.path().join("argv.log");
    let recorder = shims.path().join("guiassert-argv-recorder");
    write_script(
        &recorder,
        &format!(
            "printf '%s\\n' \"$*\" >> {log}\nexec {binary} \"$@\"\n",
            log = sh_quote(argv_log.to_str().unwrap()),
            binary = sh_quote(guiassert.to_str().unwrap()),
        ),
    );

    for transport in [TransportKind::Cli, TransportKind::Serve] {
        let mut config = GuiAssertConfig::new(&recorder, transport);
        config.state_dir = Some(state.path().to_path_buf());
        config.timeout_ms = Some(20_000);
        // The caller's own X session, and nothing that would make GuiAssert
        // follow a Wayland one instead (it reads only non-empty values).
        config = config
            .with_child_env("DISPLAY", x.display.as_str())
            .with_child_env("WAYLAND_DISPLAY", "")
            .with_child_env("SWAYSOCK", "")
            .with_child_env("XDG_CURRENT_DESKTOP", "");
        let ga = GuiAssert::new(config);

        let caps = ga.capabilities(false).expect("capabilities");
        log.step(&format!("{transport:?} capabilities"), &caps.selected);
        assert_eq!(
            caps.selected.get("input").map(String::as_str),
            Some("linux-xtest"),
            "the session is an X11 one: {caps:?}"
        );

        let request = ScrollRequest {
            at: [400, 300],
            dx: 0,
            dy: 45,
            unit: ScrollUnit::Pixel,
        };
        let sent = ga.scroll_request_for_session(&request);
        assert_eq!(
            sent,
            ScrollRequest {
                at: [400, 300],
                dx: 0,
                dy: 3,
                unit: ScrollUnit::Line
            },
            "45 px is three notches"
        );
        let report = ga.scroll(&request).expect("an X11 scroll succeeds");
        log.step(&format!("{transport:?} scroll"), &report);
        assert_eq!(report.kind, "scroll");
        assert_eq!(report.at, Some([400, 300]));
        let left = ga
            .scroll(&ScrollRequest {
                at: [400, 300],
                dx: -20,
                dy: 0,
                unit: ScrollUnit::Pixel,
            })
            .expect("a horizontal X11 scroll succeeds");
        assert_eq!(left.kind, "scroll");

        // Negative control: the unconverted request is refused by GuiAssert.
        let refused = ga.call(&VerbCall::scroll(&request)).expect_err("pixel scroll on X11");
        log.step(&format!("{transport:?} pixel refused"), &refused);
        assert_eq!(refused.code(), "capability-unavailable", "{refused:?}");
        assert_eq!(refused.feature(), Some("pointer-input"));
        ga.shutdown(true).expect("shutdown");
    }

    let recorded = fs::read_to_string(&argv_log).expect("argv log");
    log.step("recorded argv", &recorded);
    // The CLI children's argv: both converted scrolls went out in lines.
    assert!(
        recorded.contains("scroll --at 400,300 --dx 0 --dy 3 --unit line"),
        "{recorded}"
    );
    assert!(
        recorded.contains("scroll --at 400,300 --dx -1 --dy 0 --unit line"),
        "{recorded}"
    );
}

// ---------------------------------------------------------------------------
// GA5a: the session options and the paced drag Agent Harbor now sends
// ---------------------------------------------------------------------------

/// `session-start` with Agent Harbor's session options (its `sessionId` as
/// `--name`, a display size and scale, `--vnc`) and a `drag` with a
/// duration, over both transports, against the real fixture.
#[test]
fn test_ah_session_options_and_paced_drag_via_guiassert_fixture() {
    let test = "test_ah_session_options_and_paced_drag_via_guiassert_fixture";
    let Some(fixture) = require_fixture(test) else {
        return;
    };
    let mut log = TestLog::new(test);
    for transport in [TransportKind::Cli, TransportKind::Serve] {
        let state = scratch();
        let ga = binding(&fixture, transport, state.path(), &[]);
        let name = "d-0a1b2c3d4e5f";
        let mut request = SessionStartRequest::new(SessionKind::Headless);
        request.name = Some(name.to_string());
        request.size = Some((800, 600));
        request.scale = Some(2.0);
        let session = ga.session_start(&request).expect("session-start");
        log.step("session-start with size and scale", &session);
        assert_eq!(session.id, name, "the Agent Harbor id is the GuiAssert id");
        assert_eq!(session.state, SessionState::Running);
        assert_eq!(session.displays[0].bounds, [0, 0, 800, 600]);
        assert_eq!(session.displays[0].scale, 2.0, "--scale reached GuiAssert");
        // Negative control: the same name again is GuiAssert's name-in-use,
        // which Agent Harbor never mistakes for another session.
        let again = ga.session_start(&request).expect_err("name in use");
        log.step("session-start again", &again);
        assert!(
            matches!(&again, GuiAssertError::InvalidRequest { reason: Some(r), .. } if r == "name-in-use"),
            "{again:?}"
        );
        // `--vnc` is passed through: the fixture has no VNC endpoint and says
        // so as a missing capability naming its feature.
        let mut vnc = SessionStartRequest::new(SessionKind::Headless);
        vnc.vnc = true;
        let refused = ga.session_start(&vnc).expect_err("the fixture has no VNC");
        log.step("session-start --vnc", &refused);
        assert_eq!(refused.feature(), Some("session-vnc"), "{refused:?}");

        let bound = ga.with_session(name);
        let dragged = bound
            .drag(&DragRequest {
                from: [10, 10],
                to: [50, 50],
                path: vec![[20, 20], [30, 40]],
                button: None,
                duration_ms: Some(300),
            })
            .expect("drag with a duration");
        log.step("drag --duration-ms", &dragged);
        assert_eq!(
            dragged.path,
            Some(vec![[10, 10], [20, 20], [30, 40], [50, 50]])
        );
        let stopped = ga.session_stop(name, false).expect("session-stop");
        assert_eq!(stopped.state, SessionState::Stopped);
        let gone = ga.session_info(name).expect_err("stopped");
        assert!(
            matches!(
                gone,
                GuiAssertError::NotFound {
                    object: NotFoundObject::Session,
                    ..
                }
            ),
            "{gone:?}"
        );
        if transport == TransportKind::Serve {
            let _ = ga.shutdown(false);
        }
    }
}
