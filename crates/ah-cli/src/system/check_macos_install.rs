// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah system check-macos-install`: the command around
//! [`ah_macos_install_check`], which holds the checks and documents them.
//!
//! This file turns the report into output and an exit status, and, on macOS
//! only, provides the real [`InstallHost`] (`codesign`, `spctl`, `launchctl`,
//! `security`, and agentharborfs's FSKit enablement readers) and the
//! AgentHarborFS provider in FSKit mode for the mount round trip.
//!
//! Output (specs/Packaging.md PKG-AREQ8 items 6, 7 and 12):
//! - one human line per component (`agent-harbor: ok: …`,
//!   `agent-harbor: DEPLOY CHECK FAILED: …`, `agent-harbor: DEPLOY CHECK WARNING: …`,
//!   `agent-harbor: pending consent: …`) and a summary line, on stdout, or on
//!   stderr with `--json`;
//! - the JSON report (`agent-harbor.check-macos-install.v1`) on stdout with
//!   `--json`, and always in the report file
//!   (`~/.local/state/agent-harbor/check-macos-install.json` by default);
//! - exit status 1 when any component failed, 0 otherwise (warnings and
//!   pending consents included); clap's usage errors exit 2.

use ah_macos_install_check::Report;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// The report file's name, beside the deploy's `deploy-check.json`.
pub const REPORT_FILE: &str = "check-macos-install.json";

/// The default report path: `~/.local/state/agent-harbor/check-macos-install.json`,
/// the directory PKG-AREQ8 item 6 names for `deploy-check.json`.
pub fn default_report_path(home: &Path) -> PathBuf {
    home.join(".local/state/agent-harbor").join(REPORT_FILE)
}

/// Write the report atomically (a temporary file renamed over it).
pub fn write_report(report: &Report, path: &Path) -> Result<()> {
    let dir = path.parent().context("the report path has no directory")?;
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let tmp = dir.join(format!(".{}.{}", REPORT_FILE, std::process::id()));
    std::fs::write(&tmp, report.to_json() + "\n")
        .with_context(|| format!("write {}", tmp.display()))?;
    std::fs::rename(&tmp, path)
        .with_context(|| format!("rename {} to {}", tmp.display(), path.display()))?;
    Ok(())
}

/// Print the report and write the report file; returns the exit status.
pub fn emit(report: &Report, json: bool, report_path: &Path) -> i32 {
    let lines = report.human_lines();
    if let Err(e) = write_report(report, report_path) {
        // The check's result stands; a report that could not be written is
        // said loudly but does not turn a pass into a failure.
        eprintln!(
            "agent-harbor: DEPLOY CHECK WARNING: report: cannot write {}: {e:#}",
            report_path.display()
        );
    }
    if json {
        for line in &lines {
            eprintln!("{line}");
        }
        println!("{}", report.to_json());
    } else {
        for line in &lines {
            println!("{line}");
        }
    }
    report.exit_code()
}

/// The command's arguments.
pub struct Args {
    pub app: PathBuf,
    pub team_id: Option<String>,
    pub json: bool,
    pub report: Option<PathBuf>,
    pub textfile_dir: PathBuf,
}

/// Run the check on this Mac and exit with its status.
#[cfg(target_os = "macos")]
pub async fn run(args: Args) -> Result<()> {
    use ah_macos_install_check::{CheckInputs, run_check};

    let home = dirs::home_dir().context("cannot determine the home directory")?;
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    let mut inputs = CheckInputs::system(uid, home.clone(), chrono::Utc::now());
    inputs.app = args.app;
    inputs.expected_team = args.team_id;
    inputs.textfile_dir = args.textfile_dir;
    let report_path = args.report.unwrap_or_else(|| default_report_path(&home));

    // The FSKit provider blocks (mounts, polls), and parts of it drive their
    // own runtime, so the whole check runs off the async executor.
    let report = tokio::task::spawn_blocking(move || {
        let mut host = macos::MacosHost::new()?;
        let provider = ah_fs_snapshots::AgentHarborFsProvider::with_mode(
            ah_fs_snapshots::AgentHarborFsMode::FSKit,
        );
        anyhow::Ok(run_check(&mut host, &provider, &inputs))
    })
    .await
    .context("the check did not complete")??;
    std::process::exit(emit(&report, args.json, &report_path));
}

/// Not a Mac: nothing to check.
#[cfg(not(target_os = "macos"))]
pub async fn run(_args: Args) -> Result<()> {
    anyhow::bail!("check-macos-install checks an installed macOS app and runs only on macOS")
}

#[cfg(target_os = "macos")]
mod macos {
    //! The real tools. Each runs with an absolute path, so `PATH` cannot
    //! substitute another `codesign`.

    use agentharborfs::modes::fskit_enablement::{
        FSKIT_EXTENSION_ID, FskitHost, ModuleState, SystemFskitHost, pluginkit_module_state,
    };
    use ah_macos_install_check::{
        CodeTarget, CommandOutput, FskitModuleState, FskitObservation, InstallHost,
    };
    use ah_process_output::ReliableOutput;
    use std::io;
    use std::path::Path;
    use std::process::Command;

    pub struct MacosHost {
        fskit: SystemFskitHost,
    }

    impl MacosHost {
        pub fn new() -> io::Result<Self> {
            Ok(Self {
                fskit: SystemFskitHost::for_current_user()?,
            })
        }
    }

    fn run(program: &str, args: &[&std::ffi::OsStr]) -> io::Result<CommandOutput> {
        let out = Command::new(program).args(args).reliable_output()?;
        Ok(CommandOutput {
            status: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }

    impl InstallHost for MacosHost {
        fn codesign_verify(&mut self, path: &Path) -> io::Result<CommandOutput> {
            run(
                "/usr/bin/codesign",
                &[
                    "--verify".as_ref(),
                    "--deep".as_ref(),
                    "--strict".as_ref(),
                    "--verbose=2".as_ref(),
                    path.as_os_str(),
                ],
            )
        }

        fn codesign_describe(&mut self, target: CodeTarget<'_>) -> io::Result<CommandOutput> {
            // `codesign -d` takes a pid in place of a path for a running
            // process and describes the code it runs (`man codesign`).
            let pid;
            let arg: &std::ffi::OsStr = match target {
                CodeTarget::Path(p) => p.as_os_str(),
                CodeTarget::Pid(p) => {
                    pid = p.to_string();
                    pid.as_ref()
                }
            };
            run("/usr/bin/codesign", &["-dvvv".as_ref(), arg])
        }

        fn spctl_assess(&mut self, app: &Path) -> io::Result<CommandOutput> {
            run(
                "/usr/sbin/spctl",
                &[
                    "--assess".as_ref(),
                    "--type".as_ref(),
                    "execute".as_ref(),
                    "-vv".as_ref(),
                    app.as_os_str(),
                ],
            )
        }

        fn fskit_extension(&mut self) -> io::Result<FskitObservation> {
            let setting = self
                .fskit
                .read_enabled_modules()?
                .map(|modules| modules.iter().any(|m| m == FSKIT_EXTENSION_ID));
            let listing = self.fskit.list_fskit_modules()?;
            let module = match pluginkit_module_state(&listing, FSKIT_EXTENSION_ID) {
                ModuleState::NotListed => FskitModuleState::NotListed,
                ModuleState::Ignored => FskitModuleState::Ignored,
                ModuleState::Listed { elected } => FskitModuleState::Listed { elected },
            };
            Ok(FskitObservation {
                setting_lists_module: setting,
                module,
            })
        }

        fn launchctl_print(&mut self, target: &str) -> io::Result<CommandOutput> {
            run("/bin/launchctl", &["print".as_ref(), target.as_ref()])
        }

        fn launchctl_print_disabled(&mut self, domain: &str) -> io::Result<CommandOutput> {
            run(
                "/bin/launchctl",
                &["print-disabled".as_ref(), domain.as_ref()],
            )
        }

        fn decode_profile(&mut self, path: &Path) -> io::Result<CommandOutput> {
            run(
                "/usr/bin/security",
                &[
                    "cms".as_ref(),
                    "-D".as_ref(),
                    "-i".as_ref(),
                    path.as_os_str(),
                ],
            )
        }
    }
}

#[cfg(test)]
mod tests {
    //! No mocks: the report is built from real results and written to a real
    //! temporary directory. The checks themselves are tested in
    //! crates/ah-macos-install-check.

    use super::*;
    use ah_macos_install_check::{ComponentResult, Status};

    fn report(status: Status) -> Report {
        let mut r = Report::new(chrono::Utc::now(), "/Applications/Agent Harbor.app".into());
        r.push(ComponentResult::new(status, "privileged daemon", "x"));
        r
    }

    #[test]
    fn the_exit_status_is_one_only_for_a_failure_and_the_report_file_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = default_report_path(dir.path());
        assert!(path.ends_with(".local/state/agent-harbor/check-macos-install.json"));
        assert_eq!(emit(&report(Status::PendingConsent), false, &path), 0);
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written["result"], "pending consent");
        assert_eq!(emit(&report(Status::Warning), true, &path), 0);
        assert_eq!(emit(&report(Status::Failed), false, &path), 1);
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written["result"], "failed");
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1
        );
    }

    #[test]
    fn an_unwritable_report_does_not_change_the_result() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("file");
        std::fs::write(&blocker, "").unwrap();
        // A path below a regular file cannot be created.
        let path = blocker.join("check-macos-install.json");
        assert_eq!(emit(&report(Status::Ok), false, &path), 0);
        assert_eq!(emit(&report(Status::Failed), false, &path), 1);
    }
}
