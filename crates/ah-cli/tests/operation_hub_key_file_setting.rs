// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An operation of a sandboxed task does not start on a server whose settings
//! sign it in to a hub by itself with a key file: for one `[servers.<name>]`,
//! any layer the server loads says `enroll = true` or `join_vault = true` and
//! any layer names `api-key-file`. Nor does it start on one whose settings do
//! not load (`specs/Graph-Workflows.md` §"Operation executions").
//!
//! Each test takes an operation the way the executor does
//! (`ExecutionSession`'s run in `executor.rs`): `operation_execution::sandbox_for`
//! first, and only when it answers `Ok`, `start_run`. The program is a shell
//! script that writes its result, so a run that started leaves a result and
//! a run folder, and a refused one leaves neither. The controls are hosts
//! whose settings name a key file without `enroll` or `join_vault`, or name
//! nothing: their run starts, in a real sandbox (`AH_BIN` is this build's
//! `ah`), and writes its result.
//!
//! The server's settings are the test's own: `HOME`, the `XDG_*` folders,
//! `AH_HOME` (whose `config.toml` is the user layer) and `AH_MANAGED_CONFIG`
//! (a missing file unless a test writes it) point into its folder, and
//! `AH_TEST_HARNESS` withholds the machine's own system file. The files the
//! server read its settings from are noted as the `ah` that runs a server notes
//! them (`hub_key_file_setting::note_server_config_paths`), `--config` among them.
//!
//! **Mocks, and why.** The session is the REST server's fleet fixture
//! (`mock_fleet::fleet_session`), as in `operation_sandbox_alignment.rs`: what
//! is measured is the executor's decision and the run, not the dispatch.

#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use ah_rest_server::operation_execution::hub_key_file_setting::note_server_config_paths;
use ah_rest_server::operation_execution::{
    ExecutionPlan, RunIdentity, ScriptFile, sandbox_for, start_run,
};
use ah_rest_server::task_operations::ExecutionOutcome;

/// The script: it ran, as its result.
const PROBE: &str = r#"printf '{"ran":"yes"}' > "$AH_OPERATION_OUTPUT""#;

/// The key file every entry names; made up and never read.
const KEY_FILE: &str = "/nonexistent/hub-key";

/// A `[servers.hub]` entry with `fields` (TOML lines) below its URL.
fn hub(fields: &str) -> String {
    format!("[servers.hub]\nurl = \"https://hub.example\"\n{fields}")
}

/// An entry that names a key file, without `enroll` or `join_vault`.
fn naming_a_key_file() -> String {
    hub(&format!(
        "auth_mode = \"api_key\"\napi-key-file = \"{KEY_FILE}\"\n"
    ))
}

/// An entry that enrolls with a key file.
fn enrolling() -> String {
    format!("{}enroll = true\n", naming_a_key_file())
}

/// A host of the test's own, set in this process's environment.
struct Host {
    dir: tempfile::TempDir,
}

impl Host {
    /// A host whose user layer is `user` and whose `--config` file, when
    /// given, is `cli_config`.
    fn new(user: &str, cli_config: Option<&str>) -> Self {
        let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("the host's folder");
        let host = Self { dir };
        for folder in [
            "home",
            "ah",
            "home/.config",
            "xdg/data",
            "xdg/state",
            "xdg/cache",
            "xdg/run",
        ] {
            std::fs::create_dir_all(host.path(folder)).expect("a folder");
        }
        std::fs::write(host.path("ah/config.toml"), user).expect("the user layer");
        host.reach_the_users_bus();
        // SAFETY: the tests of this file are serial and set the environment
        // before any thread of theirs starts.
        unsafe {
            std::env::set_var("AH_BIN", env!("CARGO_BIN_EXE_ah"));
            std::env::set_var("AH_TEST_HARNESS", "1");
            std::env::set_var("HOME", host.path("home"));
            std::env::set_var("AH_HOME", host.path("ah"));
            std::env::set_var("XDG_CONFIG_HOME", host.path("home/.config"));
            std::env::set_var("XDG_DATA_HOME", host.path("xdg/data"));
            std::env::set_var("XDG_STATE_HOME", host.path("xdg/state"));
            std::env::set_var("XDG_CACHE_HOME", host.path("xdg/cache"));
            std::env::set_var("XDG_RUNTIME_DIR", host.path("xdg/run"));
            std::env::set_var("AH_MANAGED_CONFIG", host.path("managed.toml"));
            std::env::remove_var("AH_USER_CONFIG_LOCATION");
        }
        let mut paths = config_core::paths::discover_paths(None);
        assert_eq!(
            paths.user,
            host.path("ah/config.toml"),
            "the user layer is the test's own"
        );
        paths.cli_config = cli_config.map(|text| {
            let file = host.path("cli.toml");
            std::fs::write(&file, text).expect("the --config file");
            file
        });
        note_server_config_paths(&paths);
        host
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.dir.path().join(relative)
    }

    /// Give the host's own runtime folder the two sockets the sandbox's
    /// launcher needs from the account's real one (`systemd-run --user
    /// --scope`: the user bus and the user manager's private socket), as links,
    /// and nothing else of it: no other socket of the account, its daemon's
    /// among them, is found there. `DBUS_SESSION_BUS_ADDRESS` stays as the run
    /// gives it.
    fn reach_the_users_bus(&self) {
        let real = real_runtime_folder();
        let run = self.path("xdg/run");
        std::fs::create_dir_all(run.join("systemd")).expect("the runtime folder");
        for socket in ["bus", "systemd/private"] {
            std::os::unix::fs::symlink(real.join(socket), run.join(socket))
                .expect("a link to the user's socket");
        }
    }

    /// Write the managed layer, which `AH_MANAGED_CONFIG` names.
    fn managed(&self, text: &str) {
        std::fs::write(self.path("managed.toml"), text).expect("the managed layer");
    }

    /// Take an operation of a sandboxed task as the executor does.
    fn take_operation(&self) -> Taken {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("a runtime");
        runtime.block_on(self.take(&self.path("runs")))
    }

    async fn take(&self, run_root: &Path) -> Taken {
        ah_domain_types::private_dir::ensure_private_dir(run_root).expect("the run root");
        let workspace = self.path("workspace");
        std::fs::create_dir_all(&workspace).expect("the workspace");
        let wrap = match sandbox_for(&sandboxed_session(), None) {
            Ok(wrap) => wrap,
            Err(reason) => {
                return Taken::Refused {
                    reason,
                    left: std::fs::read_dir(run_root).expect("the run root").count(),
                };
            }
        };
        assert!(
            wrap.is_some(),
            "a task with no sandbox request runs sandboxed"
        );
        let plan = ExecutionPlan {
            operation_key: "probe/1".into(),
            path: std::env::var("PATH").expect("PATH"),
            program: "sh".into(),
            args: vec!["{script}".into()],
            script: Some(ScriptFile {
                file_name: "probe.sh".into(),
                content: PROBE.into(),
            }),
            input: serde_json::json!({}),
            timeout: Some(Duration::from_secs(120)),
        };
        let identity = RunIdentity {
            operation_id: "op_0123456789abcdef0123456789abcdef".into(),
            attempt: 1,
            task_id: "t-op-hub-key-file".into(),
        };
        let env = [("AH_FS_SNAPSHOTS".to_string(), "disable".to_string())];
        let (_handle, finished) =
            start_run(&plan, run_root, &identity, &workspace, wrap.as_ref(), &env)
                .expect("the run starts");
        let finished = finished.await.expect("the run finishes");
        Taken::Ran(
            format!(
                "{:?}\nstdout: {:?}\nstderr: {:?}",
                finished.outcome, finished.stdout_tail, finished.stderr_tail
            ),
            finished.outcome,
        )
    }
}

/// The account's real runtime folder, as the test run found it before any
/// test set its own: remembered once, since the tests replace the variable.
/// A run without one fails here, saying so: the sandbox cannot start without
/// the user's bus.
fn real_runtime_folder() -> &'static Path {
    static REAL: OnceLock<PathBuf> = OnceLock::new();
    REAL.get_or_init(|| {
        let real = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .expect(
                "XDG_RUNTIME_DIR is not set at the start of the test run: the sandbox needs the \
                 user's bus and manager, so run the tests with it set",
            );
        assert!(
            real.is_absolute(),
            "XDG_RUNTIME_DIR is not absolute: {}",
            real.display()
        );
        real
    })
}

/// What became of an operation.
enum Taken {
    /// Refused, with the reason, and how many entries the run root holds.
    Refused { reason: String, left: usize },
    /// It ran: how it ended, shown, and its outcome.
    Ran(String, Option<ExecutionOutcome>),
}

impl Taken {
    /// It was refused, saying each of `says` and none of `not_shown` (the key
    /// file's path always among them), and nothing was prepared or run.
    fn refused(self, says: &[&str], not_shown: &[&str]) {
        match self {
            Taken::Refused { reason, left } => {
                for said in says {
                    assert!(
                        reason.contains(said),
                        "the refusal must say {said:?}: {reason}"
                    );
                }
                for hidden in not_shown.iter().chain([&KEY_FILE]) {
                    assert!(
                        !reason.contains(hidden),
                        "the refusal must not show {hidden:?}: {reason}"
                    );
                }
                assert_eq!(left, 0, "a refused operation prepares no run folder");
            }
            Taken::Ran(shown, _) => panic!("the operation must be refused, but it ran: {shown}"),
        }
    }

    /// It ran and wrote its result.
    fn ran(self) {
        match self {
            Taken::Ran(
                _,
                Some(ExecutionOutcome::Exited {
                    result: Some(result),
                }),
            ) => {
                assert_eq!(result["ran"], "yes", "the program's result: {result}");
            }
            Taken::Ran(shown, _) => panic!("the operation did not write its result: {shown}"),
            Taken::Refused { reason, .. } => panic!("the operation must run, but: {reason}"),
        }
    }
}

fn sandboxed_session() -> ah_rest_api_contract::Session {
    let fleet: ah_scenario_format::FleetSession =
        serde_json::from_value(serde_json::json!({ "id": "op-hub-key-file" }))
            .expect("fleet session");
    let agent = ah_rest_server::mock_fleet::fleet_agent(&fleet).expect("agent");
    ah_rest_server::mock_fleet::fleet_session(&fleet, agent)
}

/// What a refusal for `[servers.hub]` names: `declaring` in `declared_in`
/// and the key file in `key_file_in` (files under the host's folder).
fn naming(declaring: &str, declared_in: &str, key_file_in: &str) -> [String; 2] {
    [
        format!("`servers.hub.{declaring}` (in {declared_in})"),
        format!("`servers.hub.api-key-file` (in {key_file_in})"),
    ]
}

impl Host {
    fn user_file(&self) -> String {
        self.path("ah/config.toml").display().to_string()
    }

    fn managed_file(&self) -> String {
        self.path("managed.toml").display().to_string()
    }
}

#[test]
#[serial_test::serial(env)]
fn an_operation_is_refused_where_the_user_layer_enrolls_with_a_key_file() {
    let host = Host::new(&enrolling(), None);
    let named = naming("enroll", &host.user_file(), &host.user_file());
    host.take_operation().refused(&[&named[0], &named[1]], &[]);
}

#[test]
#[serial_test::serial(env)]
fn an_operation_runs_where_a_key_file_is_named_without_enroll_or_join_vault() {
    let host = Host::new(&naming_a_key_file(), Some(naming_a_key_file().as_str()));
    host.managed(&naming_a_key_file());
    host.take_operation().ran();
}

#[test]
#[serial_test::serial(env)]
fn an_operation_runs_where_no_server_is_named() {
    Host::new("", None).take_operation().ran();
}

#[test]
#[serial_test::serial(env)]
fn an_operation_is_refused_where_join_vault_alone_declares_the_server() {
    let host = Host::new(&format!("{}join_vault = true\n", naming_a_key_file()), None);
    let named = naming("join_vault", &host.user_file(), &host.user_file());
    host.take_operation().refused(&[&named[0], &named[1]], &[]);
}

#[test]
#[serial_test::serial(env)]
fn an_operation_is_refused_where_enroll_and_the_key_file_stand_in_two_layers() {
    let host = Host::new(&naming_a_key_file(), None);
    host.managed(&hub("enroll = true\n"));
    let named = naming("enroll", &host.managed_file(), &host.user_file());
    host.take_operation().refused(&[&named[0], &named[1]], &[]);
}

#[test]
#[serial_test::serial(env)]
fn an_operation_is_refused_where_only_the_managed_layer_enrolls_with_a_key_file() {
    let host = Host::new("", None);
    host.managed(&enrolling());
    let named = naming("enroll", &host.managed_file(), &host.managed_file());
    host.take_operation().refused(&[&named[0], &named[1]], &[]);
}

/// `enroll` and `join_vault` are read from the host's own files only
/// (`ah_config_types::key_scopes`): the server's `--config` file cannot sign it
/// in, its `enroll` is taken out when the file is loaded, and the operation
/// runs.
#[test]
#[serial_test::serial(env)]
fn an_operation_runs_where_only_the_servers_config_file_enrolls_with_a_key_file() {
    Host::new("", Some(enrolling().as_str())).take_operation().ran();
}

/// The `--config` file counts: the key file it names, with the user layer's
/// `enroll`, refuses the operation, and the refusal names both files.
#[test]
#[serial_test::serial(env)]
fn an_operation_is_refused_where_the_config_file_names_the_key_file_and_the_user_layer_enrolls() {
    let host = Host::new(&hub("enroll = true\n"), Some(naming_a_key_file().as_str()));
    let cli = host.path("cli.toml").display().to_string();
    let named = naming("enroll", &host.user_file(), &cli);
    host.take_operation().refused(&[&named[0], &named[1]], &[]);
}

#[test]
#[serial_test::serial(env)]
fn an_operation_is_refused_where_the_enrolling_entry_is_disabled() {
    let host = Host::new(&format!("{}enabled = false\n", enrolling()), None);
    host.take_operation().refused(
        &[
            "take `servers.hub.enroll` and `servers.hub.join_vault`, or \
             `servers.hub.api-key-file`, out of this entry in every file that has them",
            "`enabled = false` is not enough",
        ],
        &[],
    );
}

#[test]
#[serial_test::serial(env)]
fn an_operation_is_refused_where_enroll_is_not_a_boolean() {
    let host = Host::new(&hub("enroll = \"yes\"\n"), None);
    host.take_operation().refused(
        &["`servers.hub.enroll` (in", "is not `true` or `false`"],
        &[],
    );
}

#[test]
#[serial_test::serial(env)]
fn an_operation_is_refused_where_the_settings_do_not_load_and_the_broken_line_is_not_shown() {
    // Made up, and joined here so that no file holds it whole.
    let made_up = ["not", "a", "real", "key", "4c1d9e"].join("-");
    let host = Host::new(&hub(&format!("api_key = \"{made_up}\" ]\n")), None);
    host.take_operation().refused(&["config.toml"], &[made_up.as_str()]);
}
