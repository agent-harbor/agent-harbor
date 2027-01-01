// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Without a credential, the standalone `ah-rest-server` binary's REST listener
//! serves on a loopback address only, by the rule the daemon applies
//! (`ah_rest_server::auth::bind_policy`), and the binary's ACP listener does not
//! serve at all (`ah_rest_server::acp`). The mock server serves on loopback only.
//!
//! No mocks: the real binary runs with a private HOME, `AH_HOME` and XDG
//! directories and an otherwise empty environment, so no credential of the
//! host can let it pass. Every case binds `192.0.2.1` (TEST-NET-1, not an
//! address of this host) or a loopback address, IPv4-mapped or not, so none can
//! listen on an address another machine reaches.

// cspell:ignore EADDRINUSE EADDRNOTAVAIL WSAEADDRINUSE WSAEADDRNOTAVAIL

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use ah_rest_server::ServerConfig;
use ah_rest_server::auth::listener_auth::rest_requests_must_authenticate;

/// How long a start that ends by itself may take. A start that keeps serving
/// is killed after this and the case fails.
const EXIT_BOUND: Duration = Duration::from_secs(60);

/// The start of the refusal's message, whatever the address.
const REFUSAL: &str = "refusing to bind unauthenticated REST server to non-loopback host";

/// What binding an address this host does not have reports: "Cannot assign
/// requested address" on Linux, "Can't assign requested address" on macOS
/// (`EADDRNOTAVAIL`), "The requested address is not valid in its context" on
/// Windows (`WSAEADDRNOTAVAIL`).
const BIND_FAILED: [&str; 2] = ["assign requested address", "requested address is not valid"];

/// A per-test log in Cargo's temporary directory, named on failure.
fn log_path(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.log"))
}

/// How a run of the binary ended.
#[derive(Debug)]
struct Run {
    status: ExitStatus,
    stderr: String,
}

/// The arguments and the environment of one start.
type Case<'a> = (&'a [&'a str], &'a [(&'a str, &'a str)]);

/// Run the binary at `binary` with `args` in `home`, `env` and an otherwise
/// empty environment; how it ended, or `None` when it was still running after
/// [`EXIT_BOUND`] (then killed). Its output goes to files in `home`, so no
/// pipe can fill while it runs.
fn run_binary_in(binary: &str, home: &Path, args: &[&str], env: &[(&str, &str)]) -> Option<Run> {
    let stdout = home.join("stdout.log");
    let stderr = home.join("stderr.log");
    let mut child = Command::new(binary)
        .args(args)
        .env_clear()
        .envs(env.iter().copied())
        .env("HOME", home)
        .env("AH_HOME", home.join("ah"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(&stdout).expect("create the stdout file"))
        .stderr(std::fs::File::create(&stderr).expect("create the stderr file"))
        .spawn()
        .expect("start ah-rest-server");
    let started = Instant::now();
    while started.elapsed() < EXIT_BOUND {
        if let Some(status) = child.try_wait().expect("poll ah-rest-server") {
            let stderr = std::fs::read(&stderr).expect("read the stderr file");
            return Some(Run {
                status,
                stderr: String::from_utf8_lossy(&stderr).into_owned(),
            });
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

/// Run `args` with `env` in a fresh home, logged under `name`; panics when it
/// is still running after [`EXIT_BOUND`].
fn run_case(
    name: &str,
    log: &mut std::fs::File,
    home: &Path,
    args: &[&str],
    env: &[(&str, &str)],
) -> Run {
    run_binary_case(
        env!("CARGO_BIN_EXE_ah-rest-server"),
        name,
        log,
        home,
        args,
        env,
    )
}

/// [`run_case`] for the binary at `binary`.
fn run_binary_case(
    binary: &str,
    name: &str,
    log: &mut std::fs::File,
    home: &Path,
    args: &[&str],
    env: &[(&str, &str)],
) -> Run {
    let run = run_binary_in(binary, home, args, env);
    let _ = writeln!(log, "== {args:?} {env:?}\n{run:#?}");
    run.unwrap_or_else(|| {
        panic!(
            "{args:?} {env:?}: still running after {EXIT_BOUND:?}; log {}",
            log_path(name).display()
        )
    })
}

/// Without a credential, a non-loopback `--bind` is refused before the server
/// starts, and the message names what to set: a routable address and an
/// IPv4-mapped loopback, and the routable address again with `AH_API_KEY` and
/// `AH_JWT_SECRET` set but empty, or only white space, which are no credential
/// (anyone can sign a token with such a JWT secret).
///
/// The unspecified addresses (`0.0.0.0`, `::`) are refused by the same rule
/// and tested in `bind_policy`'s unit tests, not here: a build in which the
/// binary skipped the check would then listen on every interface while this
/// test waited. `192.0.2.1` is not an address of this host, so such a build
/// fails to bind it instead, and the mapped loopback reaches only this host.
#[test]
fn a_non_loopback_bind_without_a_credential_is_refused() {
    let name = "a_non_loopback_bind_without_a_credential_is_refused";
    let mut log = std::fs::File::create(log_path(name)).expect("create the log");
    let empty_credentials: &[(&str, &str)] = &[("AH_API_KEY", ""), ("AH_JWT_SECRET", "")];
    let blank_credentials: &[(&str, &str)] = &[("AH_API_KEY", " "), ("AH_JWT_SECRET", " \t")];
    for (bind, host, env) in [
        ("192.0.2.1:0", "192.0.2.1", &[][..]),
        ("[::ffff:127.0.0.1]:0", "::ffff:127.0.0.1", &[][..]),
        ("192.0.2.1:0", "192.0.2.1", empty_credentials),
        ("192.0.2.1:0", "192.0.2.1", blank_credentials),
    ] {
        let home = tempfile::tempdir().expect("tempdir");
        let run = run_case(name, &mut log, home.path(), &["--bind", bind], env);
        assert!(
            !run.status.success(),
            "{bind} {env:?}: exited successfully: {}",
            run.stderr
        );
        let expected = format!(
            "{REFUSAL} {host}; set AH_API_KEY or AH_JWT_SECRET, or [auth.api_keys] in the \
             --config file (none counts with [platform] local_identity_fixtures_enabled), or bind \
             REST to 127.0.0.1/::1"
        );
        assert!(
            run.stderr.contains(&expected),
            "{bind} {env:?}: {}",
            run.stderr
        );
    }
}

/// Negative control: with a credential the same non-loopback bind is not
/// refused, whether the credential is `AH_API_KEY`, `AH_JWT_SECRET` or an
/// `[auth.api_keys]` table in the `--config` file. The binary then goes on to
/// bind `192.0.2.1`, which is not an address of this host, so it ends with
/// the bind's own error ([`BIND_FAILED`]): that it reached the bind is
/// checked, so a start that failed earlier for another reason does not pass.
/// A Linux host that lets a process bind addresses it does not have
/// (`net.ipv4.ip_nonlocal_bind = 1`) cannot run the case, and is named.
#[test]
fn a_non_loopback_bind_with_a_credential_is_not_refused() {
    let name = "a_non_loopback_bind_with_a_credential_is_not_refused";
    assert_no_nonlocal_bind();
    let mut log = std::fs::File::create(log_path(name)).expect("create the log");
    let home = tempfile::tempdir().expect("tempdir");
    let config = home.path().join("with-key.toml");
    std::fs::write(
        &config,
        "[auth.api_keys]\n\"made-up-test-key\" = \"tester\"\n",
    )
    .expect("write the configuration");
    let config = config.to_str().expect("a UTF-8 path");
    let cases: [Case<'_>; 3] = [
        (
            &["--bind", "192.0.2.1:0"],
            &[("AH_API_KEY", "made-up-test-key")],
        ),
        (
            &["--bind", "192.0.2.1:0"],
            &[("AH_JWT_SECRET", "made-up-test-secret")],
        ),
        (&["--bind", "192.0.2.1:0", "--config", config], &[]),
    ];
    for (args, env) in cases {
        let case_home = tempfile::tempdir().expect("tempdir");
        let run = run_case(name, &mut log, case_home.path(), args, env);
        assert!(
            !run.stderr.contains(REFUSAL),
            "{args:?} {env:?} was refused with a credential: {}",
            run.stderr
        );
        assert!(
            !run.status.success(),
            "{args:?} {env:?}: bound an address this host does not have: {}",
            run.stderr
        );
        assert!(
            BIND_FAILED.iter().any(|text| run.stderr.contains(text)),
            "{args:?} {env:?}: did not reach the bind: {}",
            run.stderr
        );
    }
}

/// Load a configuration file of `contents` the way `--config` does.
fn load(dir: &Path, name: &str, contents: &str) -> ServerConfig {
    let path = dir.join(name);
    std::fs::write(&path, contents).expect("write the configuration");
    ServerConfig::default()
        .load_toml_file(path.to_str().expect("a UTF-8 path"))
        .expect("load the configuration")
}

/// An `[auth.api_keys]` table in the `--config` file is a credential to the
/// rule, as a key in the environment is. Negative control: a single-user file
/// without keys is not.
#[test]
fn an_api_key_table_in_the_config_file_counts_as_a_credential() {
    let dir = tempfile::tempdir().expect("tempdir");
    assert!(rest_requests_must_authenticate(&load(
        dir.path(),
        "with-key.toml",
        "[auth.api_keys]\n\"made-up-test-key\" = \"tester\"\n",
    )));
    assert!(!rest_requests_must_authenticate(&load(
        dir.path(),
        "without.toml",
        "[auth]\n"
    )));
}

/// A multi-tenant server, which resolves every request to the caller's own
/// organization or refuses it, is never an unauthenticated one, even with an
/// empty `[auth]`.
#[test]
fn a_multi_tenant_server_counts_as_authenticated() {
    let dir = tempfile::tempdir().expect("tempdir");
    assert!(rest_requests_must_authenticate(&load(
        dir.path(),
        "multi-tenant.toml",
        "[server]\ndeployment_mode = \"multi-tenant\"\n",
    )));
}

/// Fail unless `run` ended with the bind's own error ([`BIND_FAILED`]) and
/// without the refusal `refusal`: it got past the rule and reached the bind.
fn assert_reached_the_bind(run: &Run, refusal: &str, what: &str) {
    assert!(
        !run.stderr.contains(refusal),
        "{what} was refused with a credential: {}",
        run.stderr
    );
    assert!(
        !run.status.success(),
        "{what}: bound an address this host does not have: {}",
        run.stderr
    );
    assert!(
        BIND_FAILED.iter().any(|text| run.stderr.contains(text)),
        "{what}: did not reach the bind: {}",
        run.stderr
    );
}

/// Fail when this host lets a process bind an address it does not have, so
/// that `192.0.2.1` would bind and a case could not tell the rule from no rule.
fn assert_no_nonlocal_bind() {
    #[cfg(target_os = "linux")]
    {
        let nonlocal =
            std::fs::read_to_string("/proc/sys/net/ipv4/ip_nonlocal_bind").unwrap_or_default();
        assert_ne!(
            nonlocal.trim(),
            "1",
            "net.ipv4.ip_nonlocal_bind is 1 on this host: 192.0.2.1 would bind, so the case \
             cannot tell a credential from no check"
        );
    }
}

/// The start of the ACP listener's refusal.
const ACP_REFUSAL: &str = "refusing to start the ACP gateway without a login";

/// The ACP listener the `--config` file enables at `192.0.2.1` is refused
/// without a credential, before it binds, and the message names what to set;
/// a blank `AH_JWT_SECRET` is none. With `AH_API_KEY` (the negative control) it
/// is not refused and reaches the bind. The REST listener stays on loopback, so
/// only the ACP rule can refuse.
///
/// A build without the ACP check would fail to bind `192.0.2.1` instead, so no
/// case can listen on an address another machine reaches.
#[test]
fn the_acp_listener_off_loopback_is_refused_without_a_credential() {
    let name = "the_acp_listener_off_loopback_is_refused_without_a_credential";
    assert_no_nonlocal_bind();
    let mut log = std::fs::File::create(log_path(name)).expect("create the log");
    let home = tempfile::tempdir().expect("tempdir");
    let config = home.path().join("acp.toml");
    std::fs::write(
        &config,
        "[acp]\nenabled = true\nbind_addr = \"192.0.2.1:0\"\n",
    )
    .expect("write the configuration");
    let config = config.to_str().expect("a UTF-8 path");
    let args = ["--bind", "127.0.0.1:0", "--config", config];

    let expected = format!(
        "{ACP_REFUSAL} on its WebSocket 192.0.2.1:0; set AH_API_KEY or AH_JWT_SECRET, or \
         [auth.api_keys] in the --config file"
    );
    for env in [&[][..], &[("AH_JWT_SECRET", " ")][..]] {
        let case_home = tempfile::tempdir().expect("tempdir");
        let run = run_case(name, &mut log, case_home.path(), &args, env);
        assert!(!run.status.success(), "exited successfully: {}", run.stderr);
        assert!(run.stderr.contains(&expected), "{env:?}: {}", run.stderr);
    }

    let case_home = tempfile::tempdir().expect("tempdir");
    let run = run_case(
        name,
        &mut log,
        case_home.path(),
        &args,
        &[("AH_API_KEY", "made-up-test-key")],
    );
    assert_reached_the_bind(&run, ACP_REFUSAL, "ACP with AH_API_KEY");
    // The bind that failed is the ACP listener's: the REST listener binds later.
    assert!(run.stderr.contains("ACP transport error"), "{}", run.stderr);
}

/// The start of the mock server's refusal.
const MOCK_REFUSAL: &str = "refusing to bind unauthenticated mock server to non-loopback host";

/// What binding a taken port reports: "Address already in use" on Unix
/// (`EADDRINUSE`), "Only one usage of each socket address" on Windows
/// (`WSAEADDRINUSE`).
const PORT_TAKEN: &str = if cfg!(windows) {
    "Only one usage of each socket address"
} else {
    "ddress already in use"
};

/// The mock server is refused on `192.0.2.1`, with `--named-api-keys-file` too:
/// its `/__mock__/*` test controls ask for no key. The message says where to
/// bind it. Negative control: on a loopback address whose port is taken it is not
/// refused and reaches the bind.
#[test]
fn the_mock_server_is_refused_off_loopback() {
    let name = "the_mock_server_is_refused_off_loopback";
    let mut log = std::fs::File::create(log_path(name)).expect("create the log");
    let mock = env!("CARGO_BIN_EXE_mock_server");
    let args = ["--bind", "192.0.2.1:0", "--no-default-scenarios"];

    let home = tempfile::tempdir().expect("tempdir");
    let keys = home.path().join("keys.json");
    std::fs::write(&keys, "{\"tester\": \"made-up-test-key\"}\n").expect("write the keys");
    let keys = keys.to_str().expect("a UTF-8 path");
    let mut with_keys = args.to_vec();
    with_keys.extend(["--named-api-keys-file", keys]);
    let expected = format!("{MOCK_REFUSAL} 192.0.2.1; bind it to 127.0.0.1/::1");
    for args in [&args[..], &with_keys[..]] {
        let case_home = tempfile::tempdir().expect("tempdir");
        let run = run_binary_case(mock, name, &mut log, case_home.path(), args, &[]);
        assert!(!run.status.success(), "exited successfully: {}", run.stderr);
        assert!(run.stderr.contains(&expected), "{args:?}: {}", run.stderr);
    }

    let taken = std::net::TcpListener::bind("127.0.0.1:0").expect("take a port");
    let bind = taken.local_addr().expect("the taken address").to_string();
    let args = ["--bind", bind.as_str(), "--no-default-scenarios"];
    let case_home = tempfile::tempdir().expect("tempdir");
    let run = run_binary_case(mock, name, &mut log, case_home.path(), &args, &[]);
    assert!(!run.status.success(), "bound a taken port: {}", run.stderr);
    assert!(!run.stderr.contains(MOCK_REFUSAL), "{}", run.stderr);
    assert!(run.stderr.contains(PORT_TAKEN), "{}", run.stderr);
}

/// An `[auth.api_keys]` entry whose key is empty, or only white space, is
/// refused when the file is loaded, and the error names the file and the
/// table: an empty key is no credential. Negative control: the same table with a key loads.
#[test]
fn an_empty_key_in_the_api_keys_table_is_refused_when_the_file_is_loaded() {
    let dir = tempfile::tempdir().expect("tempdir");
    for (name, contents) in [
        ("empty.toml", "[auth.api_keys]\n\"\" = \"tester\"\n"),
        ("blank.toml", "[auth.api_keys]\n\"  \" = \"tester\"\n"),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, contents).expect("write the configuration");
        let error = ServerConfig::default()
            .load_toml_file(path.to_str().expect("a UTF-8 path"))
            .expect_err("an empty key is refused");
        let message = error.to_string();
        assert!(
            message.contains("auth.api_keys") && message.contains(name),
            "{name}: {message}"
        );
        assert!(message.contains("is empty"), "{name}: {message}");
    }
    let config = load(
        dir.path(),
        "with-key.toml",
        "[auth.api_keys]\n\"made-up-test-key\" = \"tester\"\n",
    );
    assert!(config.api_keys.is_some_and(|keys| keys.len() == 1));
}
