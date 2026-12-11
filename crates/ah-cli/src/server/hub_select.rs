// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah server hub-select` (hidden): the argument handling of the OSS Hub
//! appliance's runtime selection of TLS mode and database
//! (`specs/One-Click-Cloud-Launchers.md` § "Runtime Selection of TLS Mode and
//! Database (Appliance Image)"; `specs/CLI/server.md` § `ah server
//! hub-select`). The decisions are in [`super::hub_selection`]; this file only
//! turns arguments into [`SelectOptions`], prints the outcome and turns a
//! refusal into the non-zero exit the unit's failure semantics rest on.

use std::io::Write;
use std::path::PathBuf;

use anyhow::{Context as _, Result};
use clap::Args;

use ah_rest_server::bootstrap_token::{DEFAULT_STATE_DIR, STATE_DIR_ENV};

use super::hub_selection::{
    LAUNCHER_ENV_DEFAULT, MEMINFO_DEFAULT, MOUNTINFO_DEFAULT, Outcome,
    POSTGRES_MIN_MEMORY_MIB_DEFAULT, RUNTIME_DIR_DEFAULT, Refusal, ResetOptions, ResetOutcome,
    SelectOptions, TLS_ENV_DEFAULT, reset_selection, run_selection, write_refusal_marker,
};

/// Arguments of `ah server hub-select`. Every path is injectable so the
/// command is testable without root; the appliance's unit passes none of them
/// except `--owner` and `--postgres-url`.
#[derive(Args, Debug, Clone)]
pub struct HubSelectArgs {
    /// The selection input written by the launcher document.
    #[arg(long, value_name = "PATH", default_value = LAUNCHER_ENV_DEFAULT)]
    pub launcher_env: PathBuf,

    /// The file carrying `AH_TLS_SANS`, checked for its characters only.
    #[arg(long, value_name = "PATH", default_value = TLS_ENV_DEFAULT)]
    pub tls_env: PathBuf,

    /// The hub state directory (the persistent data volume); the record is
    /// `<state-dir>/config/hub-selection.toml`.
    #[arg(
        long,
        value_name = "PATH",
        env = STATE_DIR_ENV,
        default_value = DEFAULT_STATE_DIR
    )]
    pub state_dir: PathBuf,

    /// The tmpfs directory the outputs go under (`<dir>/selection/`).
    #[arg(long, value_name = "PATH", default_value = RUNTIME_DIR_DEFAULT)]
    pub runtime_dir: PathBuf,

    /// The mount table the volume check reads. PID 1's by default: the
    /// selection unit's own sandbox mounts make any directory look mounted.
    #[arg(long, value_name = "PATH", default_value = MOUNTINFO_DEFAULT)]
    pub mountinfo: PathBuf,

    /// The kernel's memory report, read for the PostgreSQL memory minimum.
    #[arg(long, value_name = "PATH", default_value = MEMINFO_DEFAULT, conflicts_with = "reset")]
    pub meminfo: PathBuf,

    /// The least `MemTotal`, in MiB, at which a new selection accepts
    /// PostgreSQL (default 7168: the 8 GiB instance class reports 7.4 to
    /// 7.9 GiB). 0 turns the check off.
    #[arg(
        long,
        value_name = "MIB",
        default_value_t = POSTGRES_MIN_MEMORY_MIB_DEFAULT,
        conflicts_with = "reset"
    )]
    pub postgres_min_memory_mib: u64,

    /// The account that owns the record (the hub's), by name.
    #[arg(long, value_name = "USER", conflicts_with = "reset")]
    pub owner: Option<String>,

    /// The `AH_HUB_POSTGRES_URL` the hub gets when PostgreSQL is selected.
    #[arg(long, value_name = "URL", conflicts_with = "reset")]
    pub postgres_url: Option<String>,

    /// Change the recorded choice on purpose (spec § Runtime Selection,
    /// section 5): remove the record, so that the next boot, or a restart of
    /// `ah-hub-selection.service`, selects again from the launcher file under
    /// the selection rules. Only for a stopped hub: it refuses while the hub
    /// runs. It removes nothing else and never migrates a database.
    #[arg(long)]
    pub reset: bool,

    /// The hub's PID file, which `--reset` reads to see whether the hub runs
    /// (default `<state-dir>/server.pid`, where the appliance's unit writes it).
    #[arg(long, value_name = "PATH", requires = "reset")]
    pub pid_file: Option<PathBuf>,
}

impl HubSelectArgs {
    /// Run the command: print the outcome, or fail with the refusal (a
    /// non-zero exit; `main` prints the error on stderr, which the unit sends
    /// to the journal and the serial console).
    pub async fn run(self) -> Result<()> {
        if self.reset {
            let outcome = tokio::task::spawn_blocking(move || self.execute_reset())
                .await
                .context("join the hub-select --reset task")?
                .map_err(anyhow::Error::new)?;
            Self::report_reset(
                &outcome,
                &mut std::io::stdout().lock(),
                &mut std::io::stderr().lock(),
            )
            .context("print the reset")?;
            return Ok(());
        }
        let outcome = tokio::task::spawn_blocking(move || self.execute())
            .await
            .context("join the hub-select task")?
            .map_err(anyhow::Error::new)?;
        Self::report(
            &outcome,
            &mut std::io::stdout().lock(),
            &mut std::io::stderr().lock(),
        )
        .context("print the selection")?;
        Ok(())
    }

    /// The command without its printing, so it is usable (and testable) as a
    /// library call. A refusal of the arguments themselves (an unknown owner)
    /// also replaces the outputs with the refusal marker, so no marker of an
    /// earlier selection in this boot survives it.
    pub fn execute(&self) -> Result<Outcome, Refusal> {
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        match self.options(&now) {
            Ok(options) => run_selection(&options),
            Err(refusal) => {
                let _ = write_refusal_marker(&self.runtime_dir, &refusal);
                Err(refusal)
            }
        }
    }

    /// `--reset` without its printing (see [`reset_selection`]). It writes no
    /// tmpfs output and no refusal marker: it neither selects nor changes what
    /// this boot selected.
    pub fn execute_reset(&self) -> Result<ResetOutcome, Refusal> {
        reset_selection(&ResetOptions {
            state_dir: self.state_dir.clone(),
            mountinfo: self.mountinfo.clone(),
            pid_file: self.pid_file.clone().unwrap_or_else(|| self.state_dir.join("server.pid")),
        })
    }

    /// Print what `--reset` did on `out` (and nothing on `err`: the command
    /// has no warnings, a refusal is the error).
    pub fn report_reset(
        outcome: &ResetOutcome,
        out: &mut dyn Write,
        _err: &mut dyn Write,
    ) -> std::io::Result<()> {
        if !outcome.removed {
            return writeln!(
                out,
                "ah-hub-selection: no record at {}; nothing to remove",
                outcome.path.display()
            );
        }
        let was = match &outcome.previous {
            Some(record) => format!(
                "tls {}, database {}, recorded {}",
                record.tls_mode.as_str(),
                record.database.as_str(),
                record.recorded_at
            ),
            None => "an unreadable record".to_string(),
        };
        writeln!(
            out,
            "ah-hub-selection: removed {} ({was}); the next boot, or `systemctl restart \
             ah-hub-selection.service` followed by the hub, selects again from the launcher \
             file. Data of another database than the one selected refuses the choice; no \
             database is migrated",
            outcome.path.display()
        )
    }

    /// Print what was decided on `out` and every warning (ignored parameters,
    /// drift) on `err`, one `warning:` line each.
    pub fn report(
        outcome: &Outcome,
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> std::io::Result<()> {
        let record = &outcome.record;
        let how = if outcome.recorded_now {
            "recorded now".to_string()
        } else {
            format!("from the record of {}", record.recorded_at)
        };
        writeln!(
            out,
            "ah-hub-selection: tls {}, database {}, {how}",
            record.tls_mode.as_str(),
            record.database.as_str()
        )?;
        for warning in &outcome.warnings {
            writeln!(err, "warning: {warning}")?;
        }
        Ok(())
    }

    /// The library options for these arguments at time `now` (RFC 3339).
    pub fn options(&self, now: &str) -> Result<SelectOptions, Refusal> {
        let owner = match &self.owner {
            None => None,
            Some(name) => {
                let user = nix::unistd::User::from_name(name).map_err(|error| {
                    Refusal::new(
                        "--owner",
                        format!("cannot look up {name:?}: {error}"),
                        "name an existing account",
                    )
                })?;
                let user = user.ok_or_else(|| {
                    Refusal::new(
                        "--owner",
                        format!("no account named {name:?}"),
                        "name the hub's account",
                    )
                })?;
                Some((user.uid.as_raw(), user.gid.as_raw()))
            }
        };
        Ok(SelectOptions {
            launcher_env: self.launcher_env.clone(),
            tls_env: self.tls_env.clone(),
            state_dir: self.state_dir.clone(),
            runtime_dir: self.runtime_dir.clone(),
            mountinfo: self.mountinfo.clone(),
            meminfo: self.meminfo.clone(),
            postgres_min_memory_mib: self.postgres_min_memory_mib,
            owner,
            postgres_url: self.postgres_url.clone(),
            // G7: the server's own selector of replica coordination, read
            // the way the server reads it.
            coordination_db_claimed: ah_domain_types::replica_ids::is_db_claimed(|name| {
                std::env::var(name).ok()
            }),
            now: now.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use clap::{CommandFactory as _, Parser as _, Subcommand as _};

    use super::*;
    use crate::server::ServerCommands;

    #[derive(clap::Parser, Debug)]
    struct Wrapper {
        #[command(flatten)]
        args: HubSelectArgs,
    }

    fn parse(args: &[&str]) -> HubSelectArgs {
        let mut argv = vec!["hub-select"];
        argv.extend_from_slice(args);
        Wrapper::try_parse_from(argv).unwrap().args
    }

    /// A temporary hub whose state directory is named as a mount point in a
    /// real mountinfo-format file (nothing is mocked: the command reads it).
    struct Hub {
        _tmp: tempfile::TempDir,
        root: PathBuf,
    }

    impl Hub {
        fn new(env: Option<&str>) -> Hub {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            fs::create_dir(root.join("state")).unwrap();
            fs::write(
                root.join("mountinfo"),
                format!(
                    "100 1 8:16 / {} rw - ext4 /dev/vdb rw\n",
                    root.join("state").display()
                ),
            )
            .unwrap();
            if let Some(text) = env {
                fs::write(root.join("hub-launcher.env"), text).unwrap();
            }
            Hub { _tmp: tmp, root }
        }

        fn args(&self, extra: &[&str]) -> HubSelectArgs {
            let p = |name: &str| self.root.join(name).display().to_string();
            let mut argv = vec![
                "--launcher-env".to_string(),
                p("hub-launcher.env"),
                "--tls-env".to_string(),
                p("hub-tls.env"),
                "--state-dir".to_string(),
                p("state"),
                "--runtime-dir".to_string(),
                p("run"),
                "--mountinfo".to_string(),
                p("mountinfo"),
            ];
            if !extra.contains(&"--reset") {
                // These tests are about the command, not the host's memory.
                argv.extend(["--postgres-min-memory-mib".to_string(), "0".to_string()]);
            }
            argv.extend(extra.iter().map(|s| s.to_string()));
            let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
            parse(&refs)
        }
    }

    #[test]
    fn the_defaults_are_the_appliances_paths() {
        let args = parse(&["--state-dir", "/var/lib/ah"]);
        assert_eq!(args.launcher_env, Path::new("/etc/ah/hub-launcher.env"));
        assert_eq!(args.tls_env, Path::new("/etc/ah/hub-tls.env"));
        assert_eq!(args.runtime_dir, Path::new("/run/ah-hub"));
        assert_eq!(args.mountinfo, Path::new("/proc/1/mountinfo"));
        assert_eq!(args.owner, None);
    }

    #[test]
    fn a_selection_succeeds_and_reports_the_choice() {
        let hub = Hub::new(Some("AH_DATABASE_BACKEND=postgresql\n"));
        let args = hub.args(&["--postgres-url", "postgresql:///ah?host=/run/postgresql"]);
        let outcome = args.execute().unwrap();
        assert!(outcome.recorded_now);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        HubSelectArgs::report(&outcome, &mut out, &mut err).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(
            out.contains("tls internal-ca") && out.contains("database postgresql"),
            "{out}"
        );
        assert!(out.contains("recorded"), "{out}");
        assert!(hub.root.join("run/selection/db-postgresql").exists());
        assert!(hub.root.join("state/config/hub-selection.toml").exists());
    }

    #[test]
    fn warnings_go_to_stderr_and_a_recorded_boot_says_so() {
        let hub = Hub::new(Some(""));
        hub.args(&[]).execute().unwrap();
        fs::write(
            hub.root.join("hub-launcher.env"),
            "AH_PUBLIC_DOMAIN=x.example.com\n",
        )
        .unwrap();
        let outcome = hub.args(&[]).execute().unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        HubSelectArgs::report(&outcome, &mut out, &mut err).unwrap();
        let (out, err) = (
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        );
        assert!(out.contains("from the record"), "{out}");
        assert!(
            err.starts_with("warning: ") && err.contains("AH_PUBLIC_DOMAIN"),
            "{err}"
        );
    }

    #[test]
    fn a_refusal_is_a_non_zero_result_naming_the_key() {
        let hub = Hub::new(Some("AH_TLS_MODE=acme\n"));
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let error = runtime.block_on(hub.args(&[]).run()).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("AH_PUBLIC_DOMAIN"), "{message}");
        assert!(hub.root.join("run/selection/refusal").exists());
        assert!(!hub.root.join("state/config").exists());
    }

    #[test]
    fn an_absent_launcher_file_is_a_refusal() {
        let hub = Hub::new(None);
        let refusal = hub.args(&[]).execute().unwrap_err();
        assert!(
            refusal.to_string().contains("hub-launcher.env"),
            "{refusal}"
        );
    }

    #[test]
    fn an_unknown_owner_is_refused_before_anything_is_written() {
        let hub = Hub::new(Some(""));
        let refusal = hub.args(&["--owner", "no-such-account-xyz"]).execute().unwrap_err();
        assert!(refusal.to_string().contains("--owner"), "{refusal}");
        assert!(!hub.root.join("state/config").exists());
    }

    #[test]
    fn the_record_is_handed_to_the_named_owner() {
        use std::os::unix::fs::MetadataExt as _;
        let hub = Hub::new(Some(""));
        let me = nix::unistd::User::from_uid(nix::unistd::getuid()).unwrap().unwrap();
        hub.args(&["--owner", &me.name]).execute().unwrap();
        let meta = fs::metadata(hub.root.join("state/config/hub-selection.toml")).unwrap();
        assert_eq!(meta.uid(), me.uid.as_raw());
    }

    /// A hub whose selection has been recorded, for the `--reset` tests.
    fn recorded_hub(env: &str) -> Hub {
        let hub = Hub::new(Some(env));
        hub.args(&[]).execute().unwrap();
        assert!(hub.root.join("state/config/hub-selection.toml").exists());
        hub
    }

    #[test]
    fn reset_removes_the_record_and_reports_what_was_removed() {
        let hub = recorded_hub("");
        let args = hub.args(&["--reset"]);
        assert!(args.reset);
        let outcome = args.execute_reset().unwrap();
        assert!(outcome.removed);
        assert!(!hub.root.join("state/config/hub-selection.toml").exists());
        let (mut out, mut err) = (Vec::new(), Vec::new());
        HubSelectArgs::report_reset(&outcome, &mut out, &mut err).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(
            out.contains("removed")
                && out.contains("tls internal-ca")
                && out.contains("database sqlite"),
            "{out}"
        );
        assert!(
            out.contains("ah-hub-selection.service") && out.contains("next boot"),
            "it says how to select again: {out}"
        );
        assert!(err.is_empty());
    }

    #[test]
    fn reset_without_a_record_says_so() {
        let hub = Hub::new(Some(""));
        let outcome = hub.args(&["--reset"]).execute_reset().unwrap();
        assert!(!outcome.removed);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        HubSelectArgs::report_reset(&outcome, &mut out, &mut err).unwrap();
        assert!(String::from_utf8(out).unwrap().contains("nothing to remove"));
    }

    #[test]
    fn reset_refuses_while_the_hub_runs() {
        let hub = recorded_hub("");
        fs::write(
            hub.root.join("state/server.pid"),
            format!(
                r#"{{"pid":{},"version":"0","started_at":"x","control_sock":"/tmp/x"}}"#,
                std::process::id()
            ),
        )
        .unwrap();
        let refusal = hub.args(&["--reset"]).execute_reset().unwrap_err();
        assert!(refusal.to_string().contains("running"), "{refusal}");
        assert!(hub.root.join("state/config/hub-selection.toml").exists());
    }

    #[test]
    fn the_pid_file_can_be_named() {
        let hub = recorded_hub("");
        let pid = hub.root.join("elsewhere.pid");
        fs::write(&pid, "garbage").unwrap();
        let refusal = hub
            .args(&["--reset", "--pid-file", &pid.display().to_string()])
            .execute_reset()
            .unwrap_err();
        assert!(refusal.to_string().contains("elsewhere.pid"), "{refusal}");
    }

    #[test]
    fn reset_does_not_combine_with_the_selection_only_arguments() {
        for extra in [["--owner", "root"], ["--postgres-url", "postgresql:///ah"]] {
            let mut argv = vec!["hub-select", "--reset"];
            argv.extend(extra);
            assert!(Wrapper::try_parse_from(argv).is_err(), "{extra:?}");
        }
    }

    #[test]
    fn without_reset_the_pid_file_is_unused_and_the_flag_is_off() {
        let args = parse(&["--state-dir", "/var/lib/ah"]);
        assert!(!args.reset);
        assert_eq!(args.pid_file, None);
    }

    #[test]
    fn the_subcommand_is_hidden() {
        let command = ServerCommands::augment_subcommands(clap::Command::new("server"));
        let sub = command.find_subcommand("hub-select").expect("hub-select is registered");
        assert!(sub.is_hide_set());
        let _ = Wrapper::command();
    }
}
