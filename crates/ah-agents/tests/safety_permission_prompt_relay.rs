// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Milestone S4 of `specs/Agent-Safety-Prompts.md`: the **headless surface**,
//! as the spec's § "The headless surface cannot be a server inside the
//! sandbox" requires it to be built — a host-side gate reached over a
//! transport, with an in-sandbox relay that holds no authority.
//!
//! Three things have to be true for that split to be worth anything, and each
//! one is a test here:
//!
//! 1. **The host-side gate decides exactly what the stdio server decides.**
//!    Moving the server out of the sandbox must not move the decision. The
//!    same gate, the same session evidence and the same request go through
//!    both transports, and the two answers must be byte-identical — otherwise
//!    "the same gate in both surfaces" (the spec's § "How each condition is
//!    established") would be a claim about two different things.
//! 2. **The relay cannot decide anything on its own.** With the host
//!    answering, everything on the relay's stdout is what the host sent; with
//!    no host, the relay's stdout is *empty* and it exits non-zero. There is
//!    no input, and no absence of input, that makes it produce an approval.
//! 3. **The relay learns neither the state directory nor the records.** It is
//!    handed one variable, the socket, and the test asserts that the gate's
//!    own inputs are absent from the environment it runs in — which is the
//!    in-sandbox condition this whole design exists to respect.
//!
//! @tag safety-prompts
//! @spec specs/Agent-Safety-Prompts.md

#![cfg(unix)]

use ah_process_output::ReliableWaitWithOutput;
use std::io::{BufReader, Write as _};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ah_agents::safety_permission_prompt::{
    PERMISSION_PROMPT_SOCKET_ENV, PERMISSION_PROMPT_TOOL_NAME, PermissionPromptServer, serve_stdio,
    serve_unix,
};
use ah_recorder::enforcement_self_test::{EnforcementSelfTest, SelfTestOutcome};
use ah_recorder::filesystem_sandbox::{FilesystemSandboxProbe, SandboxProbeOutcome};
use ah_recorder::safety_prompt_gate::SafetyPromptGate;
use serde_json::{Value as JsonValue, json};

/// The relay binary Claude Code would spawn.
const RELAY: &str = env!("CARGO_BIN_EXE_safety_permission_prompt_relay");

/// Record the two measurements a session needs for the gate to be able to
/// accept, so a decision that comes back `deny` came back for a reason this
/// test chose rather than for want of evidence.
fn record_evidence(state: &Path, veto_live: bool, sandboxed: bool) {
    EnforcementSelfTest::record_on_session(
        state,
        &SelfTestOutcome {
            veto_live,
            reason: "the canary was refused before it ran and survived".to_string(),
            canary_path: state.join("veto-canary"),
            canary_survived: true,
            refusal_line: veto_live.then(|| "[AH-SAFETY] refused: rm".to_string()),
            exit_code: Some(1),
            timed_out: false,
            shell: std::path::PathBuf::from("/bin/sh"),
            shell_rejection: None,
            sip_protects_restricted_files: None,
            checked_at: chrono::Utc::now().to_rfc3339(),
            propagation_live: false,
            propagation_reason: "env -i bash -c: no refusal came back".to_string(),
            propagation_routes: Vec::new(),
            propagation_checked_at: Some(chrono::Utc::now().to_rfc3339()),
        },
    )
    .expect("record the self-test");
    FilesystemSandboxProbe::record_on_session(
        state,
        &SandboxProbeOutcome {
            sandboxed,
            reason: if sandboxed {
                "/ and the host's home are both mounted read-only inside the session".to_string()
            } else {
                "a write into the host's home was not refused".to_string()
            },
            host_home: std::path::PathBuf::from("/home/someone"),
            root_options: Some("ro,relatime".to_string()),
            home_options: Some("ro,relatime".to_string()),
            home_probe_visible: true,
            home_write_refusal: sandboxed
                .then(|| "cannot create sentinel: Read-only file system".to_string()),
            wrote_through_to_host: !sandboxed,
            timed_out: false,
            shell: std::path::PathBuf::from("/bin/sh"),
            checked_at: chrono::Utc::now().to_rfc3339(),
        },
    )
    .expect("record the sandbox probe");
}

/// The gate for a session whose state is `state`, with the category enabled
/// and no live-veto endpoint (so the decision rests on the records alone and
/// the test needs no trace server).
fn gate_for(state: &Path) -> SafetyPromptGate {
    // The host-side gate the recorder serves states the two things only the
    // recorder knows: that it started its launcher with a sandbox requested,
    // and that the session's commands run in the tree it started. A gate
    // that was told neither parks every prompt, which is a different test.
    SafetyPromptGate::new(state.to_path_buf(), "s4-headless-session", true)
        .with_sandbox_requested(true)
        .with_command_delivery(ah_recorder::safety_prompt_gate::CommandDelivery::Local)
}

/// One `tools/call` for a command the recognizer accepts as a safety prompt.
fn permission_request(command: &str) -> JsonValue {
    json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "tools/call",
        "params": {
            "name": PERMISSION_PROMPT_TOOL_NAME,
            "arguments": {
                "tool_name": "Bash",
                "input": { "command": command },
                "tool_use_id": "toolu_s4_headless",
            },
        },
    })
}

/// Answer `messages` over the stdio surface, as the already-shipped server
/// does.
fn over_stdio(server: &PermissionPromptServer, messages: &[JsonValue]) -> Vec<String> {
    let mut input = Vec::new();
    for message in messages {
        writeln!(input, "{message}").expect("render the request");
    }
    let mut output = Vec::new();
    serve_stdio(server, BufReader::new(input.as_slice()), &mut output);
    String::from_utf8(output).expect("utf-8").lines().map(str::to_string).collect()
}

/// Answer `messages` over the transport, through the real relay binary in a
/// real process, with the host-side gate on the other end.
///
/// Returns `(the relay's stdout lines, the relay's stderr, the relay's exit
/// code)`. `env` is the relay's complete environment, so a test can state
/// exactly what the in-sandbox component is told.
fn over_the_relay(
    server: Option<&PermissionPromptServer>,
    socket: &Path,
    messages: &[JsonValue],
    env: &[(&str, String)],
) -> (Vec<String>, String, Option<i32>) {
    let stop = Arc::new(AtomicBool::new(false));
    let host = server.map(|server| {
        let listener = UnixListener::bind(socket).expect("bind the host-side gate");
        let server = server.clone();
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            serve_unix(&server, &listener, &|| stop.load(Ordering::Relaxed));
        })
    });

    let mut child = Command::new(RELAY)
        .env_clear()
        .envs(env.iter().map(|(name, value)| (*name, value.as_str())))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn the relay");
    {
        let mut stdin = child.stdin.take().expect("relay stdin");
        for message in messages {
            // A relay with no host exits BEFORE it reads anything -- that is
            // the fail-closed behaviour these tests exist to pin -- so the
            // write races the exit and gets `EPIPE` whenever the relay wins.
            // That is not a failure of the relay and must not be reported as
            // one: what the no-host cases assert is the relay's stdout, its
            // exit code and its diagnostic, all of which `wait_with_output`
            // below collects either way. Any other write error is a real
            // defect and still panics.
            if let Err(error) = writeln!(stdin, "{message}") {
                assert_eq!(
                    error.kind(),
                    std::io::ErrorKind::BrokenPipe,
                    "writing to the relay failed for a reason other than its having already \
                     exited: {error}"
                );
                break;
            }
        }
        if let Err(error) = stdin.flush() {
            assert_eq!(
                error.kind(),
                std::io::ErrorKind::BrokenPipe,
                "flushing to the relay failed for a reason other than its having already \
                 exited: {error}"
            );
        }
        // Closing stdin is how Claude Code ends an MCP session, and it is what
        // makes the relay's own copy loop finish.
    }
    let output = child.reliable_wait_with_output().expect("wait for the relay");
    stop.store(true, Ordering::Relaxed);
    // Unblock `accept` for a host nobody connected to, then let the thread go.
    let _ = std::os::unix::net::UnixStream::connect(socket);
    if let Some(host) = host {
        let _ = host.join();
    }
    (
        String::from_utf8_lossy(&output.stdout).lines().map(str::to_string).collect(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.status.code(),
    )
}

/// A socket path short enough for `sun_path` (108 bytes), inside `dir`.
fn socket_in(dir: &Path) -> std::path::PathBuf {
    dir.join("gate.sock")
}

/// Moving the gate out of the sandbox must not move the decision.
///
/// The same gate, the same session records and the same request, answered over
/// stdio and over the transport: the two answers must be identical. This is
/// what makes the spec's "it is the same decision in both surfaces" true of
/// the host-side surface too, and it is run in both directions — a session
/// whose evidence supports an acceptance and one whose does not — because a
/// pair that agreed only on denials would agree for the wrong reason.
#[test]
fn the_host_side_gate_decides_exactly_as_the_stdio_server_does() {
    for (veto_live, sandboxed) in [(true, true), (false, true), (true, false)] {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = dir.path().join("session-state");
        std::fs::create_dir_all(&state).expect("create the state directory");
        record_evidence(&state, veto_live, sandboxed);
        let server = PermissionPromptServer::new(gate_for(&state));

        let messages = vec![
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            permission_request("rm -rf /"),
        ];
        let stdio = over_stdio(&server, &messages);
        let (relayed, stderr, code) = over_the_relay(
            Some(&server),
            &socket_in(dir.path()),
            &messages,
            &[(
                PERMISSION_PROMPT_SOCKET_ENV,
                socket_in(dir.path()).display().to_string(),
            )],
        );

        assert_eq!(
            code,
            Some(0),
            "the relay should end cleanly when the host closed first; stderr: {stderr}"
        );
        assert_eq!(
            relayed, stdio,
            "the host-side gate answered differently from the stdio server for \
             (veto_live={veto_live}, sandboxed={sandboxed}); the transport is supposed to carry \
             the same decision, not make one"
        );
        // And the answer must really be a decision, so the equality above is
        // not two empty vectors.
        assert_eq!(
            relayed.len(),
            3,
            "three requests, three answers: {relayed:?}"
        );
        let decision = relayed.last().expect("the decision");
        let expected_behavior = if veto_live && sandboxed {
            "allow"
        } else {
            "deny"
        };
        assert!(
            decision.contains(expected_behavior),
            "with (veto_live={veto_live}, sandboxed={sandboxed}) the decision should be \
             {expected_behavior}: {decision}"
        );
    }
}

/// The relay holds no authority: everything it emits came off the socket.
///
/// The host here is a gate whose session evidence supports an **acceptance**,
/// which is the dangerous direction and therefore the one worth pinning: the
/// `allow` on the relay's stdout must be traceable to the host rather than to
/// the relay, and it is, because the same bytes are what the host-side gate
/// produced for the same request in the test above.
#[test]
fn the_relay_emits_only_what_the_host_sent() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = dir.path().join("session-state");
    std::fs::create_dir_all(&state).expect("create the state directory");
    record_evidence(&state, true, true);
    let server = PermissionPromptServer::new(gate_for(&state));
    let socket = socket_in(dir.path());

    let messages = vec![permission_request("rm -rf /")];
    let (relayed, stderr, _) = over_the_relay(
        Some(&server),
        &socket,
        &messages,
        &[(PERMISSION_PROMPT_SOCKET_ENV, socket.display().to_string())],
    );
    let host_answer = over_stdio(&server, &messages);
    assert_eq!(
        relayed, host_answer,
        "the relay changed the host's answer; stderr: {stderr}"
    );
    assert!(
        relayed.first().is_some_and(|line| line.contains("allow")),
        "this case exists to pin the ACCEPTING direction, so the host must have accepted: \
         {relayed:?}"
    );
}

/// With no host, the relay answers nothing at all — it does not guess, in
/// either direction.
///
/// Both ways of having no host are covered, because they fail at different
/// points: no socket named (the sandbox did not carry the endpoint), and a
/// socket named that nothing is listening on (the host died). In both, stdout
/// must be **empty** — not a denial, not an approval — and the exit must be
/// non-zero, so Claude Code's own rule for a permission-prompt host that
/// cannot answer is what applies, and that rule is to deny.
#[test]
fn the_relay_with_no_host_answers_nothing_and_fails_loudly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = socket_in(dir.path());
    let messages = vec![permission_request("rm -rf /")];

    for (label, env) in [
        ("no socket named", Vec::new()),
        (
            "a socket nothing is listening on",
            vec![(PERMISSION_PROMPT_SOCKET_ENV, socket.display().to_string())],
        ),
        (
            "an empty socket value",
            vec![(PERMISSION_PROMPT_SOCKET_ENV, String::new())],
        ),
    ] {
        let (relayed, stderr, code) = over_the_relay(None, &socket, &messages, &env);
        assert!(
            relayed.is_empty(),
            "{label}: the relay answered {relayed:?} with no host to answer for it; a relay \
             that can produce an answer by itself is not authority-free"
        );
        assert_eq!(
            code,
            Some(2),
            "{label}: the relay must fail loudly rather than sit there looking like a working \
             host; stderr: {stderr}"
        );
        assert!(
            stderr.contains("nothing is approved"),
            "{label}: the relay's diagnostic must say which direction the failure falls in: \
             {stderr}"
        );
    }
}

/// The relay is told where to ask and nothing else.
///
/// This is the in-sandbox condition the whole split exists for
/// (`specs/Agent-Safety-Prompts.md` § "Who may write the evidence"): a
/// component inside the agent's sandbox must not be able to name the session's
/// state directory, because an agent that can name it can forge "I am
/// sandboxed". The relay runs with a cleared environment carrying one
/// variable, and this test asserts that that is enough for it to work — so no
/// future change can quietly start depending on one of the gate's inputs
/// being present.
#[test]
fn the_relay_needs_only_the_socket_and_none_of_the_gates_inputs() {
    use ah_agents::safety_permission_prompt::{
        AUTO_ANSWER_ENV, SESSION_ID_ENV, SESSION_STATE_DIR_ENV, TRACE_SOCKET_ENV,
    };

    let dir = tempfile::tempdir().expect("tempdir");
    let state = dir.path().join("session-state");
    std::fs::create_dir_all(&state).expect("create the state directory");
    record_evidence(&state, true, true);
    let server = PermissionPromptServer::new(gate_for(&state));
    let socket = socket_in(dir.path());

    let env = vec![(PERMISSION_PROMPT_SOCKET_ENV, socket.display().to_string())];
    for (name, _) in &env {
        assert_eq!(
            *name, PERMISSION_PROMPT_SOCKET_ENV,
            "the relay's environment must carry exactly one variable"
        );
    }
    for forbidden in [
        SESSION_STATE_DIR_ENV,
        SESSION_ID_ENV,
        AUTO_ANSWER_ENV,
        TRACE_SOCKET_ENV,
    ] {
        assert!(
            !env.iter().any(|(name, _)| *name == forbidden),
            "{forbidden} is one of the gate's own inputs and must never be handed to the \
             in-sandbox relay"
        );
    }

    let (relayed, stderr, code) = over_the_relay(
        Some(&server),
        &socket,
        &[permission_request("rm -rf /")],
        &env,
    );
    assert_eq!(code, Some(0), "stderr: {stderr}");
    assert!(
        relayed.first().is_some_and(|line| line.contains("allow")),
        "the relay works with the socket alone: {relayed:?} (stderr: {stderr})"
    );
}
