// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `server.deployment_mode` setting (`specs/Proposed-Database-Schema.md`
//! § "Deployment Modes"): its two values are read in both spellings, the
//! server does not start on any other, and without one the database decides.
//! No mocks: real configuration files, and the shipped `ah-rest-server`
//! binary. No test needs a PostgreSQL server: the binary logs the mode of the
//! configuration it accepted before it opens the database.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use ah_rest_server::server::PORT_ANNOUNCEMENT_PREFIX;
use ah_rest_server::{DeploymentMode, ServerConfig};
use tempfile::TempDir;

/// A PostgreSQL URL nothing listens on, with a password no output may show.
const POSTGRES: &str = "postgres://hub:not-for-the-log@127.0.0.1:1/hub";
const PASSWORD: &str = "not-for-the-log";

/// What the server logs once it has accepted its whole configuration, before
/// it opens the database.
const ACCEPTED: &str = "Server configuration loaded";

/// Below nextest's limit for one test, so that a server that does not do what
/// the test waits for is reported with its output.
const PATIENCE: Duration = Duration::from_secs(40);

/// Write a configuration file whose `[server]` section holds `settings`.
fn config_file(dir: &Path, settings: &str) -> PathBuf {
    let file = dir.join("server.toml");
    std::fs::write(&file, format!("[server]\n{settings}\n")).expect("write the config file");
    file
}

fn stating(mode: &str) -> String {
    format!("deployment_mode = \"{mode}\"")
}

/// A running `ah-rest-server` with a home of its own, stopped when dropped.
struct Running {
    process: Child,
    output: PathBuf,
    home: TempDir,
}

impl Running {
    /// Start it with `args` and, unless `settings` is `None`, a configuration
    /// file with those `[server]` settings.
    fn start(settings: Option<&str>, args: &[&str]) -> Self {
        let home = tempfile::tempdir().expect("home");
        let output = home.path().join("output.log");
        let log = std::fs::File::create(&output).expect("create the log");
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah-rest-server"));
        command.args(["--bind", "127.0.0.1:0"]).args(args);
        if let Some(settings) = settings {
            command.arg("--config").arg(config_file(home.path(), settings));
        }
        let process = command
            .env("HOME", home.path())
            .env("AH_HOME", home.path().join("ah"))
            .env("XDG_CONFIG_HOME", home.path().join("config"))
            .env("XDG_DATA_HOME", home.path().join("data"))
            .env("XDG_STATE_HOME", home.path().join("state"))
            .env("AH_JWT_SECRET", "a-secret-of-this-test-and-no-other")
            .env_remove("RUST_LOG")
            .stdin(Stdio::null())
            .stdout(log.try_clone().expect("share the log"))
            .stderr(log)
            .spawn()
            .expect("start ah-rest-server");
        Self {
            process,
            output,
            home,
        }
    }

    fn output(&self) -> String {
        std::fs::read_to_string(&self.output).expect("read the log")
    }

    fn ended(&mut self) -> Option<ExitStatus> {
        self.process.try_wait().expect("wait for ah-rest-server")
    }

    /// Wait until it has accepted its configuration, in `mode`.
    fn accepts(&mut self, mode: DeploymentMode) {
        self.writes(ACCEPTED);
        let output = self.output();
        let line = output.lines().find(|line| line.contains(ACCEPTED)).unwrap_or_default();
        assert!(
            line.contains(&format!("{mode:?}")),
            "not {mode:?}: {output}"
        );
    }

    /// Wait until it writes `text`.
    fn writes(&mut self, text: &str) {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let ended = self.ended();
            let output = self.output();
            if output.contains(text) {
                return;
            }
            assert!(ended.is_none(), "it ended ({ended:?}): {output}");
            assert!(Instant::now() < deadline, "no {text:?} in: {output}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Wait until it ends by itself, with an error and before it accepted its
    /// configuration, and return what it wrote.
    fn refuses(mut self) -> String {
        let deadline = Instant::now() + PATIENCE;
        let status = loop {
            if let Some(status) = self.ended() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "it did not refuse: {}",
                self.output()
            );
            std::thread::sleep(Duration::from_millis(50));
        };
        let output = self.output();
        assert!(!status.success(), "{status}: {output}");
        assert!(!output.contains(ACCEPTED), "{output}");
        output
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // Both fail only on a process that has ended already.
        let _ = self.process.kill();
        let _ = self.process.wait();
        // Its home goes after it.
        let _ = &self.home;
    }
}

#[test]
fn both_modes_are_read_in_both_spellings() {
    let dir = tempfile::tempdir().expect("config dir");
    for (setting, mode) in [
        ("single_user", DeploymentMode::SingleUser),
        ("single-user", DeploymentMode::SingleUser),
        ("multi_tenant", DeploymentMode::MultiTenant),
        ("multi-tenant", DeploymentMode::MultiTenant),
    ] {
        let file = config_file(dir.path(), &stating(setting));
        // From the other mode, so that a setting that is not read shows.
        let other = match mode {
            DeploymentMode::SingleUser => DeploymentMode::MultiTenant,
            DeploymentMode::MultiTenant => DeploymentMode::SingleUser,
        };
        let config = ServerConfig {
            deployment_mode: other,
            ..ServerConfig::default()
        }
        .load_toml_file(file.to_str().expect("a UTF-8 path"))
        .expect("the config file loads");
        assert_eq!(config.deployment_mode, mode, "{setting}");
    }
}

#[test]
fn an_unknown_mode_is_refused_and_named() {
    let dir = tempfile::tempdir().expect("config dir");
    for setting in [
        "team",
        "multi_user",
        "multitenant",
        "MULTI_TENANT",
        " multi_tenant",
        "",
    ] {
        let file = config_file(dir.path(), &stating(setting));
        let error = ServerConfig::default()
            .load_toml_file(file.to_str().expect("a UTF-8 path"))
            .err()
            .unwrap_or_else(|| panic!("{setting:?} was accepted"));
        let error = error.to_string();
        assert!(
            error.contains(&format!("unknown deployment mode `{setting}`")),
            "{setting:?}: {error}"
        );
    }
}

#[test]
fn the_server_does_not_start_on_an_unknown_mode() {
    let output = Running::start(Some(&stating("team")), &[]).refuses();
    assert!(
        output.contains("unknown deployment mode `team`"),
        "{output}"
    );
}

/// PostgreSQL without a stated mode is multi-tenant, wherever the database is
/// named.
#[test]
fn postgres_without_a_mode_is_multi_tenant() {
    let in_file = format!("database_path = \"{POSTGRES}\"");
    let servers = [
        Running::start(Some(&in_file), &[]),
        Running::start(None, &["--database", POSTGRES]),
        Running::start(Some("cors = false"), &["--database", POSTGRES]),
    ];
    for mut server in servers {
        server.accepts(DeploymentMode::MultiTenant);
    }
}

/// Any other database settles no mode, wherever it is named.
#[test]
fn another_database_without_a_mode_is_refused() {
    let other = POSTGRES.replace("postgres:", "mysql:");
    let in_file = format!("database_path = \"{other}\"");
    let servers = [
        Running::start(Some(&in_file), &[]),
        Running::start(None, &["--database", &other]),
    ];
    for server in servers {
        let output = server.refuses();
        for part in [
            "server.deployment_mode",
            "`mysql`",
            "`single_user`",
            "`multi_tenant`",
        ] {
            assert!(output.contains(part), "no {part} in: {output}");
        }
        assert!(!output.contains(PASSWORD), "the password is in the output");
    }
}

/// A stated mode is the server's, whatever the database stands for.
#[test]
fn a_stated_mode_decides_on_postgres() {
    let servers = [
        ("single_user", DeploymentMode::SingleUser),
        ("multi_tenant", DeploymentMode::MultiTenant),
    ]
    .map(|(setting, mode)| {
        let in_file = format!("{}\ndatabase_path = \"{POSTGRES}\"", stating(setting));
        [
            (Running::start(Some(&in_file), &[]), mode),
            (
                Running::start(Some(&stating(setting)), &["--database", POSTGRES]),
                mode,
            ),
        ]
    });
    for (mut server, mode) in servers.into_iter().flatten() {
        server.accepts(mode);
    }
}

/// SQLite needs no stated mode, and takes either.
#[test]
fn the_server_starts_on_sqlite_in_every_valid_mode() {
    let single = stating("single_user");
    let multi = stating("multi_tenant");
    let servers = [None, Some(single.as_str()), Some(multi.as_str())]
        .map(|settings| Running::start(settings, &[]));
    for mut server in servers {
        server.writes(PORT_ANNOUNCEMENT_PREFIX);
    }
}

/// A key the server does not know is named in a warning, and only such a key;
/// the server starts all the same.
#[test]
fn unknown_server_keys_are_named_in_a_warning() {
    const WARNING: &str = "unknown keys in the [server] section, ignored: ";
    let known = "port = 0\nbind_addr = \"127.0.0.1:0\"\ndatabase_path = \":memory:\"\n\
                 cors = false\ndeployment_mode = \"single_user\"\n\
                 event_storage_policy = \"sqlite_indexed\"";
    let mut server = Running::start(Some(known), &[]);
    server.writes(PORT_ANNOUNCEMENT_PREFIX);
    assert!(!server.output().contains(WARNING), "{}", server.output());

    let misspelled = "prot = 1\ncors = false\ndeployment-mode = \"multi_tenant\"";
    let mut server = Running::start(Some(misspelled), &[]);
    server.writes(PORT_ANNOUNCEMENT_PREFIX);
    let output = server.output();
    assert!(
        output.contains(&format!("{WARNING}deployment-mode, prot")),
        "{output}"
    );
}
