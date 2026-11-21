// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah server set-password`: the password the hub's WebUI signs in with
//! (`specs/Self-Hosted-Fleet.md` §3.9, step 2a; `specs/CLI/server.md`
//! SETPW-AREQ1 and SETPW-AREQ2).
//!
//! The password is read from the first line of `--password-file`, from the
//! terminal with echo off (asked twice), or from standard input when that is
//! not a terminal. It is never read from an argument or an environment
//! variable, so it cannot reach the process list, a shell history or a
//! child process's environment. Only its Argon2id hash is written
//! ([`ah_rest_server::webui_password`]).
//!
//! The command names the server it sets the password for, before and after,
//! because a hash written where no WebUI reads it locks the operator out with
//! no sign of why (SETPW-AREQ1, the operator's report of 2026-11-05). In order:
//!
//! 1. `--server <NAME|URL>`: the hub's admin API
//!    (`PUT /api/v1/auth/webui-password`), with the catalog entry's credential.
//!    The hub then ends every WebUI session.
//! 2. `--db-path <PATH>`: the file beside that database.
//! 3. The server running on this computer for this environment (its pid file
//!    is alive): the file beside its database. When that server asks for no
//!    sign-in (no REST authentication), the command warns that its WebUI
//!    never reads the password.
//! 4. `AH_DAEMON_DB_PATH` or `AH_HOME` set: the database they name.
//! 5. Otherwise it refuses, and says how to reach the hub.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use clap::Args;

use crate::data_access_cmd::read_passphrase;

/// Arguments of `ah server set-password`.
#[derive(Args, Debug, Clone)]
pub struct SetPasswordArgs {
    /// Read the password from the first line of this file instead of the terminal
    /// or standard input.
    #[arg(long, value_name = "PATH")]
    pub password_file: Option<PathBuf>,

    /// Set the password on this hub, over its admin API, as `[servers.<name>]`
    /// names it (or a URL), with that entry's credential. The hub then ends
    /// every WebUI session signed in with the old password.
    #[arg(long, value_name = "NAME|URL", conflicts_with = "db_path")]
    pub server: Option<String>,

    /// Store the hash beside this daemon database.
    #[arg(long, value_name = "PATH")]
    pub db_path: Option<PathBuf>,
}

/// Where a locally written hash goes, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalTarget {
    /// `--db-path`.
    Named(PathBuf),
    /// The database of the server running here: the one its pid file names,
    /// or, from a server that predates that field (`reported: false`), the
    /// one this environment resolves.
    RunningServer {
        database: PathBuf,
        pid: u32,
        rest_url: Option<String>,
        reported: bool,
    },
    /// `AH_DAEMON_DB_PATH` or `AH_HOME` (`variable`).
    Environment {
        database: PathBuf,
        variable: &'static str,
    },
}

impl LocalTarget {
    fn database(&self) -> &Path {
        match self {
            Self::Named(database)
            | Self::RunningServer { database, .. }
            | Self::Environment { database, .. } => database,
        }
    }

    fn describe(&self) -> String {
        match self {
            Self::Named(database) => format!("the database {}", database.display()),
            Self::RunningServer {
                database,
                pid,
                rest_url,
                reported,
            } => format!(
                "the Agent Harbor server running on this computer (pid {pid}{}, database {}{})",
                rest_url.as_deref().map(|url| format!(", {url}")).unwrap_or_default(),
                database.display(),
                if *reported {
                    ""
                } else {
                    "; its pid file names no database, so this is the one this shell resolves"
                }
            ),
            Self::Environment { database, variable } => {
                format!("the database {} (named by {variable})", database.display())
            }
        }
    }
}

/// What this computer offers to aim a local write at.
#[derive(Debug, Clone, Default)]
pub struct LocalFacts {
    pub db_path_flag: Option<PathBuf>,
    /// The live server of this environment, as its pid file describes it.
    pub running_server: Option<RunningServer>,
    /// The first of `AH_DAEMON_DB_PATH`, `AH_HOME` that is set.
    pub named_by_environment: Option<&'static str>,
    /// The database this environment resolves to.
    pub default_database: PathBuf,
}

/// A live server of this environment, from its pid file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningServer {
    pub pid: u32,
    pub rest_url: Option<String>,
    /// The daemon database it opened (`DaemonPidFile::database`); `None` from a
    /// server that predates the field.
    pub database: Option<PathBuf>,
}

/// Choose the local target from `facts`, or refuse with how to reach the hub.
pub fn local_target(facts: &LocalFacts) -> Result<LocalTarget> {
    if let Some(database) = &facts.db_path_flag {
        return Ok(LocalTarget::Named(database.clone()));
    }
    if let Some(server) = &facts.running_server {
        return Ok(LocalTarget::RunningServer {
            database: server.database.clone().unwrap_or_else(|| facts.default_database.clone()),
            pid: server.pid,
            rest_url: server.rest_url.clone(),
            reported: server.database.is_some(),
        });
    }
    if let Some(variable) = facts.named_by_environment {
        return Ok(LocalTarget::Environment {
            database: facts.default_database.clone(),
            variable,
        });
    }
    bail!(
        "no Agent Harbor server runs on this computer and no database was named, so a password \
         set here would be read by nothing; the WebUI password was not changed.\n\
         To set your hub's password, either:\n  \
         - run this on the hub's computer, as the user the hub runs as; or\n  \
         - from here: ah server set-password --server <name>  (your [servers.<name>] entry for the hub); or\n  \
         - name the hub's database: ah server set-password --db-path <path to its daemon.sqlite>"
    )
}

impl SetPasswordArgs {
    /// Read the password, check it, and set it where the target says.
    #[allow(clippy::disallowed_methods)] // user-facing prompts and results (specs/Logging-Guidelines.md)
    pub async fn run(self, config: &crate::config::ConfigResult) -> Result<()> {
        if let Some(server) = self.server.clone() {
            return self.run_over_the_api(&server, config).await;
        }
        let facts = gather_local_facts(self.db_path.clone());
        let target = local_target(&facts)?;
        // A database named by a pid file is trusted only in a directory this
        // user owns and no one else can write: any process that can write the
        // pid file could otherwise send the hash wherever it likes.
        if let LocalTarget::RunningServer {
            database,
            reported: true,
            ..
        } = &target
        {
            if let Err(why) = private_directory_of(database) {
                bail!(
                    "the running server's pid file names the database {}, but {why}; the WebUI \
                     password was not changed. If that is the hub's database, name it: \
                     ah server set-password --db-path {}",
                    database.display(),
                    database.display()
                );
            }
        }
        println!("Setting the WebUI password of {}.", target.describe());
        if let LocalTarget::RunningServer {
            rest_url: Some(url),
            ..
        } = &target
        {
            if sign_in_required(url).await == Some(false) {
                eprintln!(
                    "warning: this server has no REST authentication, so its WebUI never asks for \
                     this password. If you meant your hub, run: ah server set-password --server <name>"
                );
            }
        }

        let password = self.read_new_password()?;
        let path = ah_rest_server::webui_password::password_file_beside(target.database());
        ah_rest_server::webui_password::WebuiPasswordStore::new(Some(path.clone()))
            .set(&password)
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        println!(
            "The WebUI password of {} is set. Its hash is in {}.",
            target.describe(),
            path.display()
        );
        println!(
            "Browsers already signed in stay signed in; `ah server set-password --server <name>` \
             sets it through the hub, which ends them."
        );
        Ok(())
    }

    #[allow(clippy::disallowed_methods)] // user-facing prompts and results (specs/Logging-Guidelines.md)
    async fn run_over_the_api(
        &self,
        server: &str,
        config: &crate::config::ConfigResult,
    ) -> Result<()> {
        let target = crate::rest_cli::RestTargetArgs::default()
            .client_for_server(server, &config.config)
            .with_context(|| format!("connect to server '{server}'"))?;
        let url = target.base_url().clone();
        println!("Setting the WebUI password of the hub '{server}' ({url}).");
        if plain_http_to_another_host(&url) {
            eprintln!(
                "warning: {url} is plain HTTP to another computer: the new password crosses the \
                 network unencrypted. Reach the hub over https:// when you can."
            );
        }
        let password = self.read_new_password()?;
        let body = serde_json::json!({"password": password.as_str()});
        let answer: serde_json::Value = target
            .put_json(ah_rest_server::webui_password::ADMIN_PASSWORD_PATH, &body)
            .await
            .with_context(|| format!("setting the WebUI password on '{server}'"))?;
        let ended = answer.get("sessionsEnded").and_then(serde_json::Value::as_u64).unwrap_or(0);
        println!(
            "The WebUI password of the hub '{server}' is set. {ended} WebUI session(s) signed in \
             with the old password were ended."
        );
        Ok(())
    }

    fn read_new_password(&self) -> Result<zeroize::Zeroizing<String>> {
        let password = read_passphrase(self.password_file.as_deref(), "New WebUI password")?;
        if self.password_file.is_none() && std::io::IsTerminal::is_terminal(&std::io::stdin()) {
            let repeated = read_passphrase(None, "Repeat the new WebUI password")?;
            if *password != *repeated {
                bail!("the two passwords do not match; the WebUI password was not changed");
            }
        }
        ah_rest_server::webui_password::validate_password(&password)
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        Ok(password)
    }
}

/// What this process's environment says about where a local write would go.
fn gather_local_facts(db_path_flag: Option<PathBuf>) -> LocalFacts {
    let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    let named_by_environment = if set("AH_DAEMON_DB_PATH") {
        Some("AH_DAEMON_DB_PATH")
    } else if set("AH_HOME") {
        Some("AH_HOME")
    } else {
        None
    };
    let pid_file = crate::daemon::resolve_active_pid_file_path();
    let running_server = match ah_server::pidfile::read_pid_file_opt(&pid_file) {
        Ok(Some(record)) if ah_server::pidfile::is_pid_alive(record.pid) => {
            let rest_url = record.rest.as_ref().and_then(|rest| {
                crate::daemon::local_rest_base_url_from_pid_endpoint(&pid_file, rest).ok()
            });
            Some(RunningServer {
                pid: record.pid,
                rest_url,
                database: record.database,
            })
        }
        _ => None,
    };
    LocalFacts {
        db_path_flag,
        running_server,
        named_by_environment,
        default_database: ah_server::recorder::default_daemon_db_path(),
    }
}

/// `Ok` when `database`'s directory is owned by this user and writable by no
/// one else; otherwise why not.
#[cfg(unix)]
pub fn private_directory_of(database: &Path) -> std::result::Result<(), String> {
    use std::os::unix::fs::MetadataExt as _;
    let directory = database
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| "it names no directory".to_string())?;
    let metadata = std::fs::metadata(directory).map_err(|error| {
        format!(
            "its directory {} cannot be read ({error})",
            directory.display()
        )
    })?;
    let own = nix::unistd::geteuid().as_raw();
    if metadata.uid() != own {
        return Err(format!(
            "its directory {} belongs to uid {}, not to this user (uid {own})",
            directory.display(),
            metadata.uid()
        ));
    }
    if metadata.mode() & 0o022 != 0 {
        return Err(format!(
            "its directory {} is writable by other users",
            directory.display()
        ));
    }
    Ok(())
}

/// Off Unix the pid file lives in the user's own profile; no further check.
#[cfg(not(unix))]
pub fn private_directory_of(_database: &Path) -> std::result::Result<(), String> {
    Ok(())
}

/// Whether the server at `base_url` asks for a WebUI sign-in, or `None` when it
/// does not answer (an older server, or one that is starting).
pub(crate) async fn sign_in_required(base_url: &str) -> Option<bool> {
    let url = format!(
        "{}{}",
        base_url.trim_end_matches('/'),
        ah_rest_server::webui_passkey::SIGN_IN_METHODS_PATH
    );
    let client = ah_rest_client::trust::client_builder(base_url)
        .timeout(Duration::from_secs(3))
        .build()
        .ok()?;
    let body: serde_json::Value = client.get(url).send().await.ok()?.json().await.ok()?;
    body.get("required").and_then(serde_json::Value::as_bool)
}

/// Whether `url` sends the password unencrypted to another computer.
fn plain_http_to_another_host(url: &url::Url) -> bool {
    if url.scheme() != "http" {
        return false;
    }
    match url.host() {
        Some(url::Host::Ipv4(ip)) => !ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => !ip.is_loopback(),
        Some(url::Host::Domain(name)) => !name.eq_ignore_ascii_case("localhost"),
        None => true,
    }
}

#[cfg(test)]
mod tests {
    //! Pure tests of where a local write is aimed. No file or process is read:
    //! the facts are passed in.

    use super::*;

    fn facts() -> LocalFacts {
        LocalFacts {
            default_database: PathBuf::from("/home/u/.local/share/agent-harbor/daemon.sqlite"),
            ..LocalFacts::default()
        }
    }

    #[test]
    fn the_flag_wins_then_the_running_server_then_the_environment() {
        let mut all = facts();
        all.db_path_flag = Some(PathBuf::from("/srv/ah/daemon.sqlite"));
        all.running_server = Some(RunningServer {
            pid: 42,
            rest_url: Some("http://127.0.0.1:39030".to_string()),
            database: Some(PathBuf::from("/var/lib/agent-harbor/hub.sqlite")),
        });
        all.named_by_environment = Some("AH_HOME");
        assert_eq!(
            local_target(&all).unwrap(),
            LocalTarget::Named("/srv/ah/daemon.sqlite".into())
        );

        all.db_path_flag = None;
        let running = local_target(&all).unwrap();
        assert!(
            matches!(running, LocalTarget::RunningServer { pid: 42, .. }),
            "{running:?}"
        );
        assert!(running.describe().contains("pid 42, http://127.0.0.1:39030"));
        assert_eq!(
            running.database(),
            Path::new("/var/lib/agent-harbor/hub.sqlite"),
            "the database the server reports, not the one this shell resolves"
        );

        // A pid file from a server that predates the field: this shell's
        // database, and the command says so.
        if let Some(server) = all.running_server.as_mut() {
            server.database = None;
        }
        let older = local_target(&all).unwrap();
        assert_eq!(older.database(), facts().default_database.as_path());
        assert!(
            older.describe().contains("names no database"),
            "{}",
            older.describe()
        );

        all.running_server = None;
        assert!(matches!(
            local_target(&all).unwrap(),
            LocalTarget::Environment {
                variable: "AH_HOME",
                ..
            }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_reported_database_must_sit_in_a_private_directory() {
        use std::os::unix::fs::PermissionsExt as _;
        let temp = tempfile::tempdir().expect("tempdir");
        let own = temp.path().join("own");
        std::fs::create_dir(&own).expect("create");
        std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        assert_eq!(private_directory_of(&own.join("daemon.sqlite")), Ok(()));

        std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o777)).expect("chmod");
        let shared = private_directory_of(&own.join("daemon.sqlite")).unwrap_err();
        assert!(shared.contains("writable by other users"), "{shared}");

        let missing = private_directory_of(&temp.path().join("absent/daemon.sqlite")).unwrap_err();
        assert!(missing.contains("cannot be read"), "{missing}");
        assert!(
            private_directory_of(Path::new("daemon.sqlite")).is_err(),
            "no directory"
        );
        // `/` belongs to root: another user's directory, unless the test runs as root.
        if nix::unistd::geteuid().as_raw() != 0 {
            let foreign = private_directory_of(Path::new("/daemon.sqlite")).unwrap_err();
            assert!(foreign.contains("belongs to uid 0"), "{foreign}");
        }
    }

    #[test]
    fn nothing_to_read_the_hash_is_a_refusal_that_names_the_ways() {
        let error = local_target(&facts()).unwrap_err().to_string();
        assert!(error.contains("would be read by nothing"), "{error}");
        assert!(error.contains("--server <name>"), "{error}");
        assert!(error.contains("--db-path"), "{error}");
    }

    #[test]
    fn plain_http_is_flagged_only_off_this_computer() {
        let flagged = |text: &str| plain_http_to_another_host(&url::Url::parse(text).unwrap());
        assert!(flagged("http://hub.home.arpa:39030/"));
        assert!(flagged("http://10.0.0.5:39030/"));
        assert!(!flagged("http://127.0.0.1:39030/"));
        assert!(!flagged("http://localhost:39030/"));
        assert!(!flagged("https://hub.home.arpa/"));
    }
}
