// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A launch that would not get the secret shielding somebody asked for ends
//! before it writes, sends or starts anything, on every launch path of the real
//! `ah` (`specs/Outbound-Secret-Shielding.md` § "Launches that are refused").
//!
//! One test per place `strict` can come from, and one per launch that would lose
//! the shield; each with the control that starts the stand-in agent, or that is
//! not refused for the shield. The layers of the server's database are covered
//! where they are resolved (`config-core/tests/unavailable_shield_mode.rs`,
//! `ah-rest-server/src/shield_refusal_tests.rs`).
//!
//! # Mocks
//!
//! The agents are a shell script that records that it was started. A real agent
//! would add a provider and an account, and what is asserted is that no agent
//! starts. The server a remote launch names is a local listener that counts the
//! connections it gets.
#![cfg(unix)]

use std::io::{Read as _, Write as _};
use std::path::PathBuf;
use std::process::Output;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

#[path = "common/stand_in_launch.rs"]
mod stand_in_launch;
#[path = "common/user_profile.rs"]
mod user_profile;

use stand_in_launch::{Machine, PATHS, stderr};

const REFUSED: &str = "refusing to launch";
const UNAVAILABLE: &str = "mode `strict` is not available";
const STRICT: &str = "[secret-shielding]\nmode = \"strict\"\n";
const ON: &str = "[secret-shielding]\nmode = \"on\"\n";
const OFF: &str = "[secret-shielding]\nmode = \"off\"\n";

/// A launch of the start path that needs no terminal and no sandbox.
const START: &[&str] = &[
    "agent",
    "start",
    "--agent",
    "claude",
    "--non-interactive",
    "--no-sandbox",
    "--working-copy",
    "in-place",
];

/// Assert that `output` is a refusal that says `say`, and that nothing was
/// started or left.
fn assert_refused(machine: &Machine, before: &[PathBuf], output: &Output, say: &str, path: &str) {
    let stderr = stderr(output);
    assert!(
        stderr.contains(REFUSED) && stderr.contains(say),
        "{path}: not refused with {say:?}\n{stderr}"
    );
    assert!(!output.status.success(), "{path}: launched\n{stderr}");
    assert_eq!(
        machine.files(),
        before,
        "{path}: the refused launch left files"
    );
}

/// `args` with `flags` after the words that name the command.
fn with_flags<'a>(args: &[&'a str], flags: &[&'a str]) -> Vec<&'a str> {
    let words = if matches!(args[0], "session" | "acp") {
        2
    } else {
        1
    };
    let mut args = args.to_vec();
    args.splice(words..words, flags.iter().copied());
    args
}

/// `START` with `flags`, and the prompt `say-hello`.
fn start_with<'a>(flags: &[&'a str]) -> Vec<&'a str> {
    [START, flags, &["--prompt", "say-hello"]].concat()
}

/// Whether the stand-in agent started with the prompt `say-hello`; the record is
/// removed.
fn started(machine: &Machine) -> bool {
    let record = machine.path("started");
    let said = std::fs::read_to_string(&record).is_ok_and(|text| text.contains("say-hello"));
    let _ = std::fs::remove_file(record);
    said
}

/// Assert that every path refuses `strict` and names `place`.
fn assert_every_path_refuses_strict(machine: &Machine, env: &[(&str, &str)], place: &str) {
    let before = machine.files();
    for (path, _, args) in PATHS {
        let output = machine.ah_with(args, env);
        assert_refused(machine, &before, &output, UNAVAILABLE, path);
        let said = stderr(&output);
        assert!(said.contains(place), "{path}: the place\n{said}");
    }
}

/// Somebody who has configured nothing about shielding notices nothing: with no
/// configuration file and no variable of the shield, no launch path speaks of it,
/// and the launches that need nothing but the stand-in start it.
///
/// Not shown here: that the recorded, detached, sandboxed, ACP, VM, devcontainer
/// and server launches start their agent, which takes a terminal, a sandbox, a
/// guest or a server. The supervised launch ends at the Manager's grant, before a
/// daemon is started. Resumes and the access point: `src/shield_refusal_tests.rs`
/// and `src/agent/access_point.rs`.
#[test]
fn a_user_who_configured_nothing_notices_nothing() {
    let machine = Machine::new();
    std::fs::remove_file(machine.path("ah-home/config.toml")).expect("no configuration file");
    let says_nothing = |path: &str, said: &str| {
        for word in [REFUSED, "secret shielding", "AH_SECRET_SHIELD_MODE"] {
            assert!(!said.contains(word), "{path}: speaks of {word:?}\n{said}");
        }
    };
    let unsandboxed = ["claude", "--no-record", "--no-sandbox", "say-hello"];
    let starting = [
        ("agent start", start_with(&[])),
        ("agent start, unmonitored", start_with(&["--no-monitoring"])),
        ("unrecorded", unsandboxed.to_vec()),
    ];
    for (path, args) in &starting {
        let said = stderr(&machine.ah(args));
        says_nothing(path, &said);
        assert!(started(&machine), "{path}: no agent\n{said}");
    }

    let agent = machine.path("bin/claude").display().to_string();
    let only_the_stand_ins = machine.path("bin").display().to_string();
    let out = machine.path("rec.ahr").display().to_string();
    let record: [&str; 8] = [
        "agent",
        "record",
        "--headless",
        "--out-file",
        &out,
        "--",
        &agent,
        "say-hello",
    ];
    let no_server = "http://127.0.0.1:9";
    let others: [(&str, &[&str]); 5] = [
        ("agent record", &record),
        ("ask", &["ask", "--only-agents", "say-hello"]),
        (
            "cloud send",
            &["cloud", "send", "session_0000", "say-hello"],
        ),
        ("a server", &["claude", "--server", no_server, "say-hello"]),
        (
            "a task",
            &[
                "task",
                "create",
                "--remote-server",
                no_server,
                "--prompt",
                "say-hello",
            ],
        ),
    ];
    let env = [
        ("AH_AUTO_ANSWER", "questions"),
        ("PATH", only_the_stand_ins.as_str()),
    ];
    let paths = PATHS.iter().map(|(path, _, args)| (*path, *args));
    for (path, args) in paths.chain(others) {
        let env = match path {
            "supervised" => &env[..1],
            "ask" => &env[1..],
            _ => &[],
        };
        says_nothing(
            path,
            &machine.said_within(args, env, Duration::from_secs(20)),
        );
    }
}

#[test]
fn strict_from_the_flag_is_refused() {
    let machine = Machine::new();
    machine.configure(OFF);
    let before = machine.files();
    for (path, _, args) in PATHS.iter().filter(|(_, takes_the_flag, _)| *takes_the_flag) {
        let output = machine.ah(&with_flags(args, &["--secret-shield", "strict"]));
        assert_refused(&machine, &before, &output, UNAVAILABLE, path);
        assert!(
            stderr(&output).contains("--secret-shield"),
            "{path}: the place"
        );
    }
}

#[test]
fn strict_from_the_variable_is_refused() {
    let machine = Machine::new();
    machine.configure(OFF);
    let strict = [("AH_SECRET_SHIELD_MODE", "strict")];
    assert_every_path_refuses_strict(&machine, &strict, "AH_SECRET_SHIELD_MODE");
}

#[test]
fn strict_from_the_users_file_is_refused() {
    let machine = Machine::new();
    machine.configure(STRICT);
    assert_every_path_refuses_strict(&machine, &[], "the user's configuration file");
}

/// A lower value beside it changes nothing: neither the user's file, nor the
/// flag, nor the variable.
#[test]
fn strict_from_the_repositorys_file_is_refused_beside_every_lower_value() {
    let machine = Machine::new();
    machine.configure(OFF);
    std::fs::create_dir_all(machine.path("repo/.agents")).expect("mkdir");
    std::fs::write(machine.path("repo/.agents/config.toml"), STRICT).expect("write");
    let place = "the repository's configuration file";
    assert_every_path_refuses_strict(&machine, &[], place);
    assert_every_path_refuses_strict(&machine, &[("AH_SECRET_SHIELD_MODE", "off")], place);
    let before = machine.files();
    for (path, _, args) in PATHS.iter().filter(|(_, takes_the_flag, _)| *takes_the_flag) {
        let output = machine.ah(&with_flags(args, &["--secret-shield", "off"]));
        assert_refused(&machine, &before, &output, UNAVAILABLE, path);
    }
}

#[test]
fn strict_from_the_repositorys_file_for_this_user_is_refused() {
    let machine = Machine::new();
    machine.configure(OFF);
    std::fs::create_dir_all(machine.path("repo/.agents")).expect("mkdir");
    std::fs::write(machine.path("repo/.agents/config.user.toml"), STRICT).expect("write");
    let place = "the repository's configuration file for this user";
    assert_every_path_refuses_strict(&machine, &[], place);
}

/// The administrator's file, also below the user's own lower value.
#[test]
fn strict_from_the_administrators_file_is_refused() {
    let machine = Machine::new();
    machine.configure(OFF);
    let managed = machine.path("managed.toml");
    std::fs::write(&managed, STRICT).expect("the managed file");
    let managed = managed.display().to_string();
    let env = [("AH_MANAGED_CONFIG", managed.as_str())];
    assert_every_path_refuses_strict(&machine, &env, "the administrator's configuration file");
}

/// `--config` names a file that only this invocation reads. Shielding it asks for
/// is refused with every mode, since a launch does not take its shield from it.
#[test]
fn strict_or_on_from_the_file_of_the_config_flag_is_refused() {
    let machine = Machine::new();
    machine.configure("");
    let named = machine.path("named.toml");
    let named_text = named.to_string_lossy().into_owned();
    for asks in [STRICT, ON] {
        std::fs::write(&named, asks).expect("write");
        let before = machine.files();
        for (path, _, args) in PATHS {
            let args = [&["--config", named_text.as_str()][..], *args].concat();
            let output = machine.ah(&args);
            assert_refused(&machine, &before, &output, "`--config`", path);
        }
    }
    // Also below a pin of the administrator, which hides the file's value.
    std::fs::write(&named, STRICT).expect("write");
    let managed = machine.path("managed.toml");
    let pinned = format!("enforced = [\"secret-shielding.mode\"]\n{OFF}");
    std::fs::write(&managed, pinned).expect("write");
    let managed = managed.display().to_string();
    let before = machine.files();
    let start = start_with(&["--no-monitoring"]);
    let args = [&["--config", named_text.as_str()][..], &start[..]].concat();
    let output = machine.ah_with(&args, &[("AH_MANAGED_CONFIG", managed.as_str())]);
    assert_refused(&machine, &before, &output, "`--config`", "below a pin");
    // The control: a file that asks for nothing.
    std::fs::write(&named, OFF).expect("write");
    let output = machine.ah(&args);
    assert!(started(&machine), "the control:\n{}", stderr(&output));
}

/// The database's organization, as a server hands its layers to the launch of a
/// task. Without it the same task starts.
#[test]
fn strict_from_the_organization_of_a_servers_task_is_refused() {
    let machine = Machine::new();
    machine.configure(OFF);
    let task = machine.path("task.json");
    let write = |mode: &str| {
        let layer = ah_rest_server::task_config::TaskDbLayer {
            scope: ah_rest_server::task_config::TaskDbScope::Org,
            document: serde_json::json!({ "secret-shielding": { "mode": mode } }),
            fragment: None,
        };
        let inputs = ah_rest_server::task_config::TaskConfigInputs {
            workspace_root: Some(machine.path("repo")),
            repo_root: Some(machine.path("repo")),
            db_layers: vec![layer],
            ..ah_rest_server::task_config::TaskConfigInputs::empty()
        };
        std::fs::write(&task, serde_json::to_string(&inputs).expect("inputs")).expect("write");
    };
    let named = task.display().to_string();
    let env = [("AH_TASK_CONFIG", named.as_str())];
    let start = start_with(&["--no-monitoring"]);
    write("strict");
    let before = machine.files();
    let output = machine.ah_with(&start, &env);
    assert_refused(&machine, &before, &output, UNAVAILABLE, "a server's task");
    assert!(stderr(&output).contains("the organization's settings"));
    // What cannot be read may ask for it.
    std::fs::write(&task, "{").expect("write");
    let output = machine.ah_with(&start, &env);
    assert!(!started(&machine) && !output.status.success(), "unreadable");
    write("off");
    let output = machine.ah_with(&start, &env);
    assert!(started(&machine), "the control:\n{}", stderr(&output));
}

/// The controls of the tests above: without the shield, and with `off` anywhere,
/// the agent starts; with `on` no path is refused for `strict`.
#[test]
fn off_starts_the_agent_and_on_is_not_refused_as_strict() {
    let machine = Machine::new();
    for text in ["", OFF] {
        machine.configure(text);
        let output = machine.ah_with(&start_with(&[]), &[("AH_SECRET_SHIELD_MODE", "off")]);
        assert!(started(&machine), "{text:?}:\n{}", stderr(&output));
    }
    machine.configure(ON);
    let said = stderr(&machine.ah(&start_with(&["--no-monitoring"])));
    assert!(
        said.contains(REFUSED) && !said.contains(UNAVAILABLE),
        "{said}"
    );
}

/// A person's `on` reaches the proxy of a local launch.
#[test]
fn on_starts_the_agent_where_the_proxy_masks() {
    let machine = Machine::new();
    machine.configure(ON);
    let output = machine.ah(&start_with(&[]));
    assert!(started(&machine), "\n{}", stderr(&output));
}

/// A mode nobody knows, and a file that names the shield and does not load.
#[test]
fn a_mode_or_a_file_that_cannot_be_read_ends_the_launch() {
    let machine = Machine::new();
    machine.configure("");
    let before = machine.files();
    let misspelled = [("AH_SECRET_SHIELD_MODE", "strcit")];
    let output = machine.ah_with(&start_with(&[]), &misspelled);
    let place = "AH_SECRET_SHIELD_MODE";
    assert_refused(&machine, &before, &output, place, "variable");
    assert!(!stderr(&output).contains("strcit"), "the value is repeated");
    machine.configure("[secret-shielding]\nmode = \"on\"\n[unclosed\n");
    for (path, _, args) in PATHS {
        let output = machine.ah(args);
        assert_refused(&machine, &before, &output, "cannot be", path);
    }
}

/// Each launch whose agent runs without the proxy: refused while shielding is on,
/// from a file as from the variable, and started without it.
#[test]
fn shielding_that_is_on_is_refused_without_monitoring() {
    assert_refused_where_nothing_masks(&["--no-monitoring"], &[], "`--no-monitoring`");
}

#[test]
fn shielding_that_is_on_is_refused_with_request_capture_off() {
    let off = [("AH_REQUEST_CAPTURE", "off")];
    assert_refused_where_nothing_masks(&[], &off, "request capture");
}

#[test]
fn shielding_that_is_on_is_refused_with_a_proxy_of_the_launchs_own() {
    let proxy = std::net::TcpListener::bind("127.0.0.1:0").expect("listen");
    let url = format!("http://{}", proxy.local_addr().expect("address"));
    let asked = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&asked);
    std::thread::spawn(move || {
        for connection in proxy.incoming() {
            count.fetch_add(1, Ordering::SeqCst);
            answer_an_empty_object(connection.expect("a connection"));
        }
    });
    let own = ["--llm-api-proxy-url", url.as_str()];
    let machine = Machine::new();
    let output = machine.ah(&start_with(&own));
    assert!(started(&machine), "the control:\n{}", stderr(&output));
    // The proxy gets the login before the agent starts, so it must not be asked.
    let before = asked.swap(0, Ordering::SeqCst);
    assert!(before > 0, "the control asked the proxy");
    machine.configure(ON);
    let said = stderr(&machine.ah(&start_with(&own)));
    let sent = asked.load(Ordering::SeqCst);
    assert_eq!(sent, 0, "the proxy of its own was asked:\n{said}");
    assert_refused_where_nothing_masks(&own, &[], "request capture");
}

/// Read a request and answer it with an empty JSON object.
fn answer_an_empty_object(mut connection: std::net::TcpStream) {
    let wait = Some(Duration::from_millis(500));
    connection.set_read_timeout(wait).expect("a read timeout");
    let mut request = [0_u8; 16 * 1024];
    // Until the client has nothing more to say and waits for the answer.
    while matches!(connection.read(&mut request), Ok(read) if read > 0) {}
    let answer = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                  Content-Length: 2\r\nConnection: close\r\n\r\n{}";
    // A client that has gone away needs no answer.
    let _ = connection.write_all(answer.as_bytes());
}

/// The session's own proxy masks for its own agent and its own folder.
#[test]
fn shielding_that_is_on_is_refused_inside_a_captured_session() {
    let inside = [("AH_REQUEST_CAPTURE_ACTIVE", "1")];
    assert_refused_where_nothing_masks(&[], &inside, "request capture");
}

#[test]
fn shielding_that_is_on_is_refused_without_a_capture_wrapper() {
    let none = [("AH_LLM_API_PROXY_BIN", "/nonexistent/llm-api-proxy")];
    assert_refused_where_nothing_masks(&[], &none, NO_WRAPPER);
}

/// What a launch says that finds no capture wrapper.
const NO_WRAPPER: &str = "no capture wrapper";

fn assert_refused_where_nothing_masks(flags: &[&str], env: &[(&str, &str)], say: &str) {
    let machine = Machine::new();
    let launch = start_with(flags);
    machine.configure("");
    let output = machine.ah_with(&launch, env);
    assert!(started(&machine), "the control:\n{}", stderr(&output));
    // `ah agent start` has no flag that lifts the shield, so none is named.
    let in_the_file = format!(
        "write `mode = \"off\"` under `[secret-shielding]` in the user's configuration file ({})",
        machine.path("ah-home/config.toml").display()
    );
    let in_the_variable = "unset AH_SECRET_SHIELD_MODE for this launch".to_string();
    // That there is no wrapper is known last, when the launch has handed the mode
    // of its configuration on in the variable.
    let of_the_configuration = if say == NO_WRAPPER {
        &in_the_variable
    } else {
        &in_the_file
    };
    let from_the_variable = [env, &[("AH_SECRET_SHIELD_MODE", "on")]].concat();
    for (text, env, switch) in [
        (ON, env, of_the_configuration),
        ("", &from_the_variable[..], &in_the_variable),
    ] {
        machine.configure(text);
        let output = machine.ah_with(&launch, env);
        let said = stderr(&output);
        for what in [REFUSED, "secret shielding is on", say, switch.as_str()] {
            assert!(said.contains(what), "not refused with {what:?}\n{said}");
        }
        assert!(!started(&machine), "the agent started:\n{said}");
        assert!(!output.status.success(), "launched:\n{said}");
    }
}

/// `--secret-shield off` lifts the shield of the configuration for one launch.
#[test]
fn the_flag_off_lifts_the_shield_of_the_configuration() {
    let machine = Machine::new();
    machine.configure(ON);
    let launch = ["claude", "--no-record", "--no-monitoring", "--no-sandbox"];
    let refused = stderr(&machine.ah(&[&launch[..], &["say-hello"]].concat()));
    assert!(!started(&machine), "\n{refused}");
    assert!(
        refused.contains("for this launch only: add `--secret-shield off`"),
        "the switch is not named:\n{refused}"
    );
    let output = machine.ah(&[&launch[..], &["--secret-shield", "off", "say-hello"]].concat());
    assert!(started(&machine), "\n{}", stderr(&output));
}

/// Each flag alone, on the launches that carry none of them: the refusal names
/// the flag and no value. Without the flag the launch starts.
#[test]
fn each_flag_is_refused_where_it_would_be_lost() {
    let machine = Machine::new();
    let value = "stand-in-value-3f9a";
    let launches: [(&str, &str, &[&str]); 3] = [
        ("without recording", ON, &["claude", "--no-record"]),
        (
            "without monitoring",
            OFF,
            &["claude", "--no-record", "--no-monitoring"],
        ),
        ("without a mode", OFF, &["claude", "--non-interactive"]),
    ];
    for (launch, configured, args) in launches {
        machine.configure(configured);
        let args = [args, &["--no-sandbox"]].concat();
        let said = stderr(&machine.ah(&[&args[..], &["say-hello"]].concat()));
        assert!(!said.contains(REFUSED), "{launch}:\n{said}");
        for flags in [
            ["--shield-secret", value],
            ["--shield-from", "stand-in-value-3f9a/.env"],
            ["--shield-patterns", "on"],
        ] {
            let before = machine.files();
            let output = machine.ah(&[&args[..], &flags[..], &["say-hello"]].concat());
            let path = format!("{launch}, {}", flags[0]);
            assert_refused(&machine, &before, &output, flags[0], &path);
            assert!(!stderr(&output).contains(value), "{path}: the value");
        }
    }
    // The mode's own flag, where the configuration does not hold the same.
    machine.configure(OFF);
    let before = machine.files();
    let output = machine.ah(&[
        "claude",
        "--no-record",
        "--secret-shield",
        "on",
        "say-hello",
    ]);
    assert_refused(&machine, &before, &output, "--secret-shield", "the mode");
}

/// A launch sent to a server: its address, the configuration, the flags and the
/// environment.
type SentLaunch<'a> = (&'a str, &'a str, &'a [&'a str], &'a [(&'a str, &'a str)]);

/// A launch sent to a server is refused here, before the server hears of it.
#[test]
fn a_launch_on_a_server_is_refused_before_it_is_sent() {
    let machine = Machine::new();
    let server = std::net::TcpListener::bind("127.0.0.1:0").expect("listen");
    server.set_nonblocking(true).expect("nonblocking");
    let port = server.local_addr().expect("address").port();
    let here = format!("http://127.0.0.1:{port}");
    // The launches ask before they resolve the name, which nothing answers.
    let away = "http://hub.invalid:1".to_string();
    let cases: [SentLaunch<'_>; 5] = [
        (&here, STRICT, &[], &[]),
        (&here, "", &["--secret-shield", "on"], &[]),
        (&here, "", &[], &[("AH_SECRET_SHIELD_MODE", "on")]),
        (&away, ON, &[], &[]),
        (&away, STRICT, &[], &[]),
    ];
    for (url, configured, flags, env) in cases {
        machine.configure(configured);
        let before = machine.files();
        let direct = [&["claude", "--server", url][..], flags, &["say-hello"]].concat();
        let task = [
            "agent",
            "start",
            "--agent",
            "claude",
            "--prompt",
            "say-hello",
        ];
        let mut env = env.to_vec();
        let output = machine.ah_with(&direct, &env);
        assert_refused(&machine, &before, &output, REFUSED, "a direct launcher");
        if flags.is_empty() {
            env.push(("AH_API_BASE_URL", url));
            let output = machine.ah_with(&task, &env);
            assert_refused(&machine, &before, &output, REFUSED, "agent start");
        }
        assert!(server.accept().is_err(), "the server was contacted");
    }
    // Connections and workflows whose sessions would run there.
    machine.configure(ON);
    let before = machine.files();
    for (path, args) in [
        (
            "ACP over REST",
            ["acp", "server", "--remote-server", away.as_str()],
        ),
        (
            "ACP over a socket",
            ["acp", "server", "--endpoint", "ws://hub.invalid:1/"],
        ),
    ] {
        let output = machine.ah(&args);
        let say = "the session runs on a server";
        assert_refused(&machine, &before, &output, say, path);
    }
    // The control: without the shield the launch is sent, where nobody answers
    // any more.
    drop(server);
    machine.configure("");
    let output = machine.ah(&["claude", "--server", &here, "say-hello"]);
    assert!(
        !stderr(&output).contains(REFUSED),
        "the control:\n{}",
        stderr(&output)
    );
}

/// A supervised launch is made by the daemon, which does not get the variable. The
/// Manager's grant, which such a launch refuses next, ends the control before it
/// reaches a daemon.
#[test]
fn a_supervised_launch_does_not_lose_the_variable() {
    let machine = Machine::new();
    machine.configure("[manager]\nauto-answer = [\"questions\"]\n");
    let before = machine.files();
    let launch = ["claude", "--supervised", "say-hello"];
    let output = machine.ah_with(&launch, &[("AH_SECRET_SHIELD_MODE", "on")]);
    let say = "does not carry it to the daemon";
    assert_refused(&machine, &before, &output, say, "supervised");
    let said = stderr(&machine.ah_with(&launch, &[("AH_SECRET_SHIELD_MODE", "off")]));
    assert!(!said.contains(REFUSED), "the control:\n{said}");
    assert!(said.contains("auto-answer grant"), "the control:\n{said}");
}

/// A recorder starts an agent's own program without the proxy. Another program
/// is recorded with shielding on too.
#[test]
fn a_recorded_agent_is_refused_and_another_program_is_not() {
    let machine = Machine::new();
    machine.configure(ON);
    let agent = machine.path("bin/claude").display().to_string();
    let out = machine.path("rec.ahr").display().to_string();
    let record = |program: &str| {
        machine.ah(&[
            "agent",
            "record",
            "--headless",
            "--out-file",
            &out,
            "--",
            program,
            "say-hello",
        ])
    };
    let before = machine.files();
    let output = record(&agent);
    assert_refused(&machine, &before, &output, "ah agent record", "an agent");
    let said = stderr(&record("/bin/echo"));
    assert!(!said.contains(REFUSED), "another program: {said}");
    machine.configure("");
    let output = record(&agent);
    assert!(started(&machine), "the control:\n{}", stderr(&output));
}

/// A prompt for a cloud session is not sent while shielding is on; a command that
/// sends none goes on.
#[test]
fn a_cloud_session_is_refused() {
    let machine = Machine::new();
    machine.configure(ON);
    let before = machine.files();
    let output = machine.ah(&["cloud", "send", "session_0000", "say-hello"]);
    assert_refused(&machine, &before, &output, "a cloud session", "cloud send");
    let said = stderr(&machine.ah(&["cloud", "list", "--registry"]));
    assert!(!said.contains(REFUSED), "the control: {said}");
}
