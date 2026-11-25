// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Enabling the AgentHarborFS FSKit extension for the current user, and
//! checking that it took.
//!
//! `ah system enable-extensions` is the activation step a fleet deploy and an
//! end user's first launch run for the FSKit extension (specs/Packaging.md
//! PKG-AREQ8 item 2, as corrected by P8-2 on 2026-11-23): it writes the
//! extension's bundle ID into the per-user enabled-modules setting
//! (`~/Library/Group Containers/group.com.apple.fskit.settings/enabledModules.plist`),
//! has `fskit_agent` reload it, and checks the result with `pluginkit`. The
//! deploy's check relies on it failing loudly (PKG-AREQ8 items 4 and 6;
//! BPP-M4 (i)), so every step here either succeeds or names itself in an
//! [`EnableError`]:
//!
//! - the setting is read back after the write, not assumed;
//! - every `fskit_agent` of the current user is signalled (`pgrep -U <uid>
//!   -x fskit_agent`, each line), a failed signal is an error, and no running
//!   agent is reported (it reads the setting when it starts);
//! - the check waits a bounded time for `pluginkit -m` to list the module
//!   with an election mark other than `-` (the user ignored it): a module
//!   that is not listed, or listed as ignored, is a failure.
//!
//! Which signal FSKit honours for enablement — the plist, the pluginkit
//! election, or both — is still to be measured on a Mac (WA3i (a) to (c) in
//! milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org).
//! Until then the check requires both: the plist lists the module and
//! pluginkit does not mark it ignored.
//!
//! The decisions are plain functions over the commands' output, driven
//! through the [`FskitHost`] trait, so they are unit-tested on every
//! platform. Only [`SystemFskitHost`] runs the real commands, on macOS.
//!
//! `pluginkit -m` output: one line per plug-in, `<mark> <identifier>(<version>)`,
//! where the mark is `+` (elected to use), `-` (elected to ignore), `!`
//! (debugging), `=` (superseded by another copy) or a space (no election).
//! See `man pluginkit` on macOS.

use std::fmt;
use std::io;
use std::time::Duration;

/// The FSKit extension's bundle identifier.
pub const FSKIT_EXTENSION_ID: &str = "com.agentharbor.AgentHarbor.AgentHarborFS";

/// The NSExtension point FSKit modules register under.
pub const FSKIT_MODULE_PROTOCOL: &str = "com.apple.fskit.fsmodule";

/// How long [`enable_and_verify`] waits for pluginkit to show the module.
pub const DEFAULT_ACTIVATION_WAIT: Duration = Duration::from_secs(10);

/// How often it asks while it waits.
pub const DEFAULT_ACTIVATION_POLL: Duration = Duration::from_millis(500);

/// What `pluginkit -m` says about one module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleState {
    /// Not listed at all: not registered (Launch Services, `fskitd`).
    NotListed,
    /// Listed only with the `-` election: the user (or `pluginkit -e
    /// ignore`) disabled it.
    Ignored,
    /// Listed with any other mark. `elected` is true for `+`.
    Listed { elected: bool },
}

impl ModuleState {
    /// Whether the module is registered and not disabled.
    pub fn is_usable(self) -> bool {
        matches!(self, ModuleState::Listed { .. })
    }
}

/// The state of `bundle_id` in `pluginkit -m` output.
///
/// A module may be listed more than once (one line per copy on disk); it is
/// usable when any copy is, and ignored only when every copy is.
pub fn pluginkit_module_state(output: &str, bundle_id: &str) -> ModuleState {
    let mut state = ModuleState::NotListed;
    for line in output.lines() {
        let line = line.trim_end();
        let (mark, rest) = match line.chars().next() {
            Some(c @ ('+' | '-' | '!' | '=')) => (Some(c), &line[1..]),
            _ => (None, line),
        };
        let identifier = rest
            .trim_start()
            .split(|c: char| c == '(' || c.is_whitespace())
            .next()
            .unwrap_or("");
        if identifier != bundle_id {
            continue;
        }
        let this = match mark {
            Some('-') => ModuleState::Ignored,
            Some('+') => ModuleState::Listed { elected: true },
            _ => ModuleState::Listed { elected: false },
        };
        state = match (state, this) {
            (ModuleState::Listed { elected: true }, _)
            | (_, ModuleState::Listed { elected: true }) => ModuleState::Listed { elected: true },
            (ModuleState::Listed { .. }, _) | (_, ModuleState::Listed { .. }) => {
                ModuleState::Listed { elected: false }
            }
            _ => ModuleState::Ignored,
        };
    }
    state
}

/// The PIDs in `pgrep` output, one per line; anything else is an error.
pub fn parse_pgrep_pids(output: &str) -> Result<Vec<i32>, String> {
    output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            line.parse::<i32>()
                .ok()
                .filter(|pid| *pid > 0)
                .ok_or_else(|| format!("pgrep printed {line:?}, which is not a PID"))
        })
        .collect()
}

/// The commands enablement needs. [`SystemFskitHost`] runs them on macOS;
/// tests drive a scripted host.
pub trait FskitHost {
    /// The modules `enabledModules.plist` lists, or `None` when it does not exist.
    fn read_enabled_modules(&mut self) -> io::Result<Option<Vec<String>>>;
    /// Add `bundle_id` to the setting, creating the file when `create`.
    fn add_enabled_module(&mut self, bundle_id: &str, create: bool) -> io::Result<()>;
    /// The current user's numeric ID, for `pgrep -U` and the messages.
    fn user_id(&self) -> u32;
    /// Every `fskit_agent` process of the current user.
    fn fskit_agent_pids(&mut self) -> io::Result<Vec<i32>>;
    /// Ask one `fskit_agent` to reload its configuration (SIGHUP).
    fn signal_reload(&mut self, pid: i32) -> io::Result<()>;
    /// `pluginkit -m -p com.apple.fskit.fsmodule` output.
    fn list_fskit_modules(&mut self) -> io::Result<String>;
    /// Wait between checks.
    fn sleep(&mut self, duration: Duration);
}

/// What [`enable_and_verify`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnableReport {
    /// True when the setting did not list the module before.
    pub newly_enabled: bool,
    /// The `fskit_agent` processes that were asked to reload; empty when none ran.
    pub signalled: Vec<i32>,
    /// The module's pluginkit state once it was usable.
    pub state: ModuleState,
}

/// The step that did not take. Every message starts with
/// "FSKit extension not enabled", so a deploy check can print it after its
/// `agent-harbor: DEPLOY CHECK FAILED:` prefix (PKG-AREQ8 item 6).
#[derive(Debug)]
pub enum EnableError {
    /// Reading or writing `enabledModules.plist` failed.
    Setting {
        action: &'static str,
        source: io::Error,
    },
    /// The setting, read back after the write, does not list the module.
    SettingNotPersisted { bundle_id: String },
    /// Listing the user's `fskit_agent` processes failed.
    FindAgents(io::Error),
    /// Signalling one of them failed.
    Signal { pid: i32, source: io::Error },
    /// Running `pluginkit` failed.
    Probe(io::Error),
    /// After the wait, pluginkit does not list the module, or lists it ignored.
    NotActive {
        bundle_id: String,
        state: ModuleState,
        waited: Duration,
    },
}

impl fmt::Display for EnableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "FSKit extension not enabled: ")?;
        match self {
            EnableError::Setting { action, source } => {
                write!(
                    f,
                    "could not {action} the enabled-modules setting (enabledModules.plist): {source}"
                )
            }
            EnableError::SettingNotPersisted { bundle_id } => write!(
                f,
                "enabledModules.plist does not list {bundle_id} after it was written"
            ),
            EnableError::FindAgents(source) => {
                write!(
                    f,
                    "could not list this user's fskit_agent processes (pgrep): {source}"
                )
            }
            EnableError::Signal { pid, source } => {
                write!(
                    f,
                    "could not signal fskit_agent (pid {pid}) to reload: {source}"
                )
            }
            EnableError::Probe(source) => write!(f, "could not run pluginkit: {source}"),
            EnableError::NotActive {
                bundle_id,
                state,
                waited,
            } => match state {
                ModuleState::Ignored => write!(
                    f,
                    "pluginkit lists {bundle_id} as disabled (election '-') after {}s; \
                     re-enable it with `pluginkit -e use -i {bundle_id}`",
                    waited.as_secs()
                ),
                _ => write!(
                    f,
                    "pluginkit does not list {bundle_id} after {}s, so the extension is not \
                     registered: install the signed app in /Applications, run `lsregister -f` \
                     on it and restart fskitd",
                    waited.as_secs()
                ),
            },
        }
    }
}

impl std::error::Error for EnableError {}

/// Steps 1 and 2 of [`enable_and_verify`]: write the setting (and read it
/// back), then have every `fskit_agent` of the user reload it. Returns whether
/// the setting was newly written and the PIDs signalled. Used alone by the
/// onboarding API, which reports activation separately.
pub fn write_setting_and_reload<H: FskitHost>(
    host: &mut H,
    bundle_id: &str,
    progress: &mut dyn FnMut(String),
) -> Result<(bool, Vec<i32>), EnableError> {
    // 1. The per-user setting, read back after any write.
    let before = host.read_enabled_modules().map_err(|source| EnableError::Setting {
        action: "read",
        source,
    })?;
    let newly_enabled =
        !before.as_ref().is_some_and(|modules| modules.iter().any(|m| m == bundle_id));
    if newly_enabled {
        host.add_enabled_module(bundle_id, before.is_none()).map_err(|source| {
            EnableError::Setting {
                action: "write",
                source,
            }
        })?;
        progress(format!("Wrote {bundle_id} to enabledModules.plist."));
    } else {
        progress(format!("enabledModules.plist already lists {bundle_id}."));
    }
    let after = host.read_enabled_modules().map_err(|source| EnableError::Setting {
        action: "read back",
        source,
    })?;
    if !after.is_some_and(|modules| modules.iter().any(|m| m == bundle_id)) {
        return Err(EnableError::SettingNotPersisted {
            bundle_id: bundle_id.to_string(),
        });
    }

    // 2. Every fskit_agent of this user reloads. Always, so that an earlier
    //    write that was never picked up is picked up now.
    let pids = host.fskit_agent_pids().map_err(EnableError::FindAgents)?;
    if pids.is_empty() {
        progress(format!(
            "No fskit_agent runs for user {}; it reads enabledModules.plist when it starts.",
            host.user_id()
        ));
    }
    let mut signalled = Vec::with_capacity(pids.len());
    for pid in pids {
        host.signal_reload(pid).map_err(|source| EnableError::Signal { pid, source })?;
        signalled.push(pid);
    }
    if !signalled.is_empty() {
        progress(format!(
            "Asked fskit_agent to reload (pid {}).",
            join_pids(&signalled)
        ));
    }
    Ok((newly_enabled, signalled))
}

/// Enable `bundle_id` for the current user and check that it took.
///
/// `progress` receives one line per step for the caller to print. On error
/// nothing is retried: the caller exits non-zero with the message.
pub fn enable_and_verify<H: FskitHost>(
    host: &mut H,
    bundle_id: &str,
    wait: Duration,
    poll: Duration,
    progress: &mut dyn FnMut(String),
) -> Result<EnableReport, EnableError> {
    let (newly_enabled, signalled) = write_setting_and_reload(host, bundle_id, progress)?;

    // 3. A bounded wait for pluginkit to show the module usable.
    let mut waited = Duration::ZERO;
    loop {
        let output = host.list_fskit_modules().map_err(EnableError::Probe)?;
        let state = pluginkit_module_state(&output, bundle_id);
        if state.is_usable() {
            progress(format!("pluginkit lists {bundle_id} as enabled."));
            return Ok(EnableReport {
                newly_enabled,
                signalled,
                state,
            });
        }
        if waited >= wait {
            return Err(EnableError::NotActive {
                bundle_id: bundle_id.to_string(),
                state,
                waited,
            });
        }
        host.sleep(poll);
        waited += poll;
    }
}

fn join_pids(pids: &[i32]) -> String {
    pids.iter().map(i32::to_string).collect::<Vec<_>>().join(", ")
}

/// The real commands, on macOS.
#[cfg(target_os = "macos")]
pub struct SystemFskitHost {
    plist_path: std::path::PathBuf,
}

#[cfg(target_os = "macos")]
impl SystemFskitHost {
    /// The host for the current user's `enabledModules.plist`.
    pub fn for_current_user() -> io::Result<Self> {
        let home = dirs::home_dir().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "cannot determine home directory")
        })?;
        Ok(Self {
            plist_path: home.join(
                "Library/Group Containers/group.com.apple.fskit.settings/enabledModules.plist",
            ),
        })
    }
}

#[cfg(target_os = "macos")]
impl FskitHost for SystemFskitHost {
    fn read_enabled_modules(&mut self) -> io::Result<Option<Vec<String>>> {
        use ah_process_output::ReliableOutput;
        if !self.plist_path.exists() {
            return Ok(None);
        }
        let output = std::process::Command::new("/usr/bin/plutil")
            .args(["-convert", "json", "-o", "-"])
            .arg(&self.plist_path)
            .reliable_output()?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "plutil -convert json {} failed: {}",
                self.plist_path.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        serde_json::from_slice::<Vec<String>>(&output.stdout).map(Some).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{} is not an array of strings: {e}",
                    self.plist_path.display()
                ),
            )
        })
    }

    fn add_enabled_module(&mut self, bundle_id: &str, create: bool) -> io::Result<()> {
        if let Some(parent) = self.plist_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if create {
            run_status("/usr/bin/plutil", &["-create", "array"], &self.plist_path)?;
        }
        run_status(
            "/usr/bin/plutil",
            &["-insert", "0", "-string", bundle_id],
            &self.plist_path,
        )
    }

    fn user_id(&self) -> u32 {
        // SAFETY: getuid has no preconditions and cannot fail.
        unsafe { libc::getuid() }
    }

    fn fskit_agent_pids(&mut self) -> io::Result<Vec<i32>> {
        use ah_process_output::ReliableOutput;
        let uid = self.user_id().to_string();
        let output = std::process::Command::new("/usr/bin/pgrep")
            .args(["-U", &uid, "-x", "fskit_agent"])
            .reliable_output()?;
        // pgrep exits 1 when nothing matched, 2 and above on an error.
        match output.status.code() {
            Some(0) | Some(1) => parse_pgrep_pids(&String::from_utf8_lossy(&output.stdout))
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
            code => Err(io::Error::other(format!(
                "pgrep exited {code:?}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ))),
        }
    }

    fn signal_reload(&mut self, pid: i32) -> io::Result<()> {
        // SAFETY: kill(2) with a PID pgrep reported and a standard signal has
        // no memory-safety preconditions; its result is checked below.
        if unsafe { libc::kill(pid, libc::SIGHUP) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn list_fskit_modules(&mut self) -> io::Result<String> {
        use ah_process_output::ReliableOutput;
        let output = std::process::Command::new("/usr/bin/pluginkit")
            .args(["-m", "-p", FSKIT_MODULE_PROTOCOL])
            .reliable_output()?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "pluginkit -m exited {:?}: {}",
                output.status.code(),
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn sleep(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

#[cfg(target_os = "macos")]
fn run_status(program: &str, args: &[&str], path: &std::path::Path) -> io::Result<()> {
    let status = std::process::Command::new(program).args(args).arg(path).status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "{program} {} {} failed ({status})",
            args.join(" "),
            path.display()
        )))
    }
}

#[cfg(test)]
mod tests {
    //! The enablement decisions over recorded command output.
    //!
    //! Why a scripted host instead of the real commands (each mock must be
    //! justified): `plutil`, `pgrep -U`, `kill -HUP fskit_agent` and
    //! `pluginkit` exist only on macOS and change the user's FSKit state, and
    //! what is under test is the decision over their results — which step
    //! failed, whom to signal, when to stop waiting. The host records every
    //! call and returns the outputs the real tools print (the `pluginkit -m`
    //! format of `man pluginkit`). The real run is the post-deploy check on a
    //! fleet Mac (BPP-M4 Verification, "post-deploy check after home-switch
    //! on m4 first").
    use super::*;
    use std::collections::VecDeque;

    const ID: &str = FSKIT_EXTENSION_ID;

    #[derive(Default)]
    struct ScriptedHost {
        modules: Option<Vec<String>>,
        /// When true, a write is accepted but does not persist.
        write_lost: bool,
        pids: Vec<i32>,
        /// PIDs whose signal fails with EPERM.
        refuse_signal: Vec<i32>,
        /// Successive `pluginkit -m` outputs; the last one repeats.
        pluginkit: VecDeque<String>,
        signalled: Vec<i32>,
        sleeps: Vec<Duration>,
        writes: Vec<(String, bool)>,
    }

    impl FskitHost for ScriptedHost {
        fn read_enabled_modules(&mut self) -> io::Result<Option<Vec<String>>> {
            Ok(self.modules.clone())
        }
        fn add_enabled_module(&mut self, bundle_id: &str, create: bool) -> io::Result<()> {
            self.writes.push((bundle_id.to_string(), create));
            if !self.write_lost {
                self.modules.get_or_insert_with(Vec::new).insert(0, bundle_id.to_string());
            }
            Ok(())
        }
        fn user_id(&self) -> u32 {
            501
        }
        fn fskit_agent_pids(&mut self) -> io::Result<Vec<i32>> {
            Ok(self.pids.clone())
        }
        fn signal_reload(&mut self, pid: i32) -> io::Result<()> {
            if self.refuse_signal.contains(&pid) {
                return Err(io::Error::from_raw_os_error(libc::EPERM));
            }
            self.signalled.push(pid);
            Ok(())
        }
        fn list_fskit_modules(&mut self) -> io::Result<String> {
            Ok(if self.pluginkit.len() > 1 {
                self.pluginkit.pop_front().unwrap_or_default()
            } else {
                self.pluginkit.front().cloned().unwrap_or_default()
            })
        }
        fn sleep(&mut self, duration: Duration) {
            self.sleeps.push(duration);
        }
    }

    fn line(mark: char, id: &str) -> String {
        format!("{mark}    {id}(1.0)\n")
    }

    fn run(host: &mut ScriptedHost) -> (Result<EnableReport, EnableError>, Vec<String>) {
        let mut lines = Vec::new();
        let result = enable_and_verify(
            host,
            ID,
            Duration::from_secs(2),
            Duration::from_millis(500),
            &mut |l| lines.push(l),
        );
        (result, lines)
    }

    #[test]
    fn pluginkit_states() {
        assert_eq!(pluginkit_module_state("", ID), ModuleState::NotListed);
        assert_eq!(
            pluginkit_module_state(&line(' ', "com.other.fs"), ID),
            ModuleState::NotListed
        );
        assert_eq!(
            pluginkit_module_state(&line('+', ID), ID),
            ModuleState::Listed { elected: true }
        );
        assert_eq!(
            pluginkit_module_state(&line(' ', ID), ID),
            ModuleState::Listed { elected: false }
        );
        assert_eq!(
            pluginkit_module_state(&line('-', ID), ID),
            ModuleState::Ignored
        );
        // An identifier that only starts with ours is not ours.
        assert_eq!(
            pluginkit_module_state(&line('+', &format!("{ID}Helper")), ID),
            ModuleState::NotListed
        );
        // Two copies: usable when either is.
        let two = line('-', ID) + &line('+', ID);
        assert_eq!(
            pluginkit_module_state(&two, ID),
            ModuleState::Listed { elected: true }
        );
        let both_ignored = line('-', ID) + &line('-', ID);
        assert_eq!(
            pluginkit_module_state(&both_ignored, ID),
            ModuleState::Ignored
        );
        // `pluginkit -mv` adds columns after the identifier.
        assert_eq!(
            pluginkit_module_state(
                &format!("+    {ID}(1.0)\tUUID\t/Applications/x.appex\n"),
                ID
            ),
            ModuleState::Listed { elected: true }
        );
    }

    #[test]
    fn pgrep_output_is_every_pid() {
        assert_eq!(parse_pgrep_pids(""), Ok(vec![]));
        assert_eq!(parse_pgrep_pids("412\n9031\n"), Ok(vec![412, 9031]));
        assert!(parse_pgrep_pids("412\nfskit_agent\n").is_err());
        assert!(parse_pgrep_pids("0\n").is_err());
    }

    /// Today's code reports success for a module pluginkit lists as disabled;
    /// that is a failure naming the step.
    #[test]
    fn enable_extensions_reports_a_module_that_is_not_enabled() {
        for (output, expect) in [
            (String::new(), "does not list"),
            (line('-', ID), "as disabled"),
            (line(' ', "com.other.fs"), "does not list"),
        ] {
            let mut host = ScriptedHost {
                pids: vec![412],
                pluginkit: VecDeque::from([output]),
                ..Default::default()
            };
            let (result, _) = run(&mut host);
            let error = result.expect_err("a module that is not usable must fail");
            let message = error.to_string();
            assert!(
                message.starts_with("FSKit extension not enabled: "),
                "{message}"
            );
            assert!(message.contains(expect), "{message}");
            assert!(matches!(error, EnableError::NotActive { .. }));
            // It waited the bounded time, in poll steps, and no longer.
            assert_eq!(host.sleeps, vec![Duration::from_millis(500); 4]);
        }
    }

    /// Today's code parses pgrep output as one PID, so with two agents it
    /// signals none; every agent of the user is signalled.
    #[test]
    fn enable_extensions_signals_every_fskit_agent_of_the_user() {
        let mut host = ScriptedHost {
            pids: vec![412, 9031],
            pluginkit: VecDeque::from([line('+', ID)]),
            ..Default::default()
        };
        let (result, lines) = run(&mut host);
        let report = result.expect("an elected module is enabled");
        assert_eq!(host.signalled, vec![412, 9031]);
        assert_eq!(report.signalled, vec![412, 9031]);
        assert!(report.newly_enabled);
        assert_eq!(
            host.writes,
            vec![(ID.to_string(), true)],
            "a missing setting is created"
        );
        assert!(
            lines.iter().any(|l| l.contains("pid 412, 9031")),
            "{lines:?}"
        );
    }

    #[test]
    fn no_running_agent_is_reported_and_the_check_still_decides() {
        let mut host = ScriptedHost {
            modules: Some(vec![ID.to_string()]),
            pluginkit: VecDeque::from([line(' ', ID)]),
            ..Default::default()
        };
        let (result, lines) = run(&mut host);
        let report = result.expect("listed and not ignored is enabled");
        assert!(!report.newly_enabled);
        assert!(
            host.writes.is_empty(),
            "an enabled module is not written again"
        );
        assert!(report.signalled.is_empty());
        assert!(
            lines.iter().any(|l| l.contains("No fskit_agent runs for user 501")),
            "{lines:?}"
        );

        let mut host = ScriptedHost {
            modules: Some(vec![ID.to_string()]),
            pluginkit: VecDeque::from([String::new()]),
            ..Default::default()
        };
        assert!(
            run(&mut host).0.is_err(),
            "no agent and no module is still a failure"
        );
    }

    #[test]
    fn a_failed_signal_is_an_error_naming_the_pid() {
        let mut host = ScriptedHost {
            pids: vec![412, 9031],
            refuse_signal: vec![9031],
            pluginkit: VecDeque::from([line('+', ID)]),
            ..Default::default()
        };
        let error = run(&mut host).0.expect_err("an unsignalled agent is a failure");
        assert!(matches!(error, EnableError::Signal { pid: 9031, .. }));
        assert!(error.to_string().contains("pid 9031"));
    }

    #[test]
    fn the_setting_is_read_back() {
        let mut host = ScriptedHost {
            modules: Some(vec!["com.other.fs".to_string()]),
            write_lost: true,
            pluginkit: VecDeque::from([line('+', ID)]),
            ..Default::default()
        };
        let error = run(&mut host).0.expect_err("a write that did not persist is a failure");
        assert!(matches!(error, EnableError::SettingNotPersisted { .. }));
        assert_eq!(
            host.writes,
            vec![(ID.to_string(), false)],
            "an existing file is not recreated"
        );
        assert!(
            host.signalled.is_empty(),
            "nothing is reloaded before the setting holds"
        );
    }

    #[test]
    fn a_module_that_appears_within_the_wait_is_enabled() {
        let mut host = ScriptedHost {
            pids: vec![412],
            pluginkit: VecDeque::from([String::new(), line('-', ID), line('+', ID)]),
            ..Default::default()
        };
        let report = run(&mut host).0.expect("the module became usable within the wait");
        assert_eq!(report.state, ModuleState::Listed { elected: true });
        assert_eq!(host.sleeps.len(), 2);
    }
}
