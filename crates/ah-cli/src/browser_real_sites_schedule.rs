// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(clippy::disallowed_methods)] // CLI command: prints its result for the operator.

//! `ah browser real-sites schedule install|remove|status`: the real-site
//! suite on a schedule (BRW-AREQ1 "runs on a schedule";
//! `specs/Browser-Automation/Browser-Command.md` § The real-site suite).
//!
//! Agent Harbor's own scheduled tasks (`specs/Scheduled-Tasks.md`) fire an
//! agent task or a delegated agent's inbound message; neither runs a local
//! command, and the suite refuses to run inside an agent session. So the
//! schedule is the platform's per-user supervisor:
//!
//! - macOS: a `launchd` LaunchAgent,
//!   `~/Library/LaunchAgents/com.agent-harbor.browser-real-sites.plist`, with
//!   `StartInterval` (launchd.plist(5),
//!   <https://www.manpagez.com/man/5/launchd.plist/>), loaded with
//!   `launchctl bootstrap gui/<uid>`;
//! - Linux: a `systemd --user` service and timer,
//!   `~/.config/systemd/user/agent-harbor-browser-real-sites.{service,timer}`,
//!   with `OnUnitActiveSec` (systemd.timer(5),
//!   <https://www.freedesktop.org/software/systemd/man/latest/systemd.timer.html>),
//!   enabled with `systemctl --user enable --now` (and restarted when it
//!   replaces a schedule, so the timer re-arms with the new interval).
//!
//! Replacing a schedule never leaves the operator without one: a load that
//! fails puts the previous units back and loads them again ([`install`]).
//!
//! It is opt-in: nothing installs it but `install`, which refuses under CI
//! and inside an agent session, as the suite does. The user's suite file is
//! never touched. The job runs `ah browser real-sites` from the directory
//! `install` ran in (where a development checkout's Electron host is found)
//! with the user-configuration variables of that shell carried over.
//!
//! Tests point the real home at a temporary one with `_AH_TEST_HOME`; with it
//! set, the supervisor tool is never run unless [`TOOL_ENV`] names a stand-in,
//! so a test can never load anything into the real launchd or systemd.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, Subcommand};
use serde::Serialize;

/// The LaunchAgent's label (and its plist's stem).
pub const LAUNCHD_LABEL: &str = "com.agent-harbor.browser-real-sites";

/// The systemd user units' stem.
pub const SYSTEMD_UNIT: &str = "agent-harbor-browser-real-sites";

/// Names the program run in place of `launchctl` / `systemctl` (tests).
pub const TOOL_ENV: &str = "AH_REAL_SITES_SCHEDULER_TOOL";

/// The shortest interval: the suite paces itself like a person, and a site
/// visited every few minutes would not see one.
pub const MIN_EVERY: Duration = Duration::from_secs(60 * 60);

/// The longest interval.
pub const MAX_EVERY: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// The variables of the installing shell the job carries over, when set:
/// where the suite file, profiles and Electron host are found.
const CARRIED_ENV: &[&str] = &[
    "AH_HOME",
    "AH_USER_CONFIG_LOCATION",
    "XDG_CONFIG_HOME",
    "AGENT_BROWSER_PROFILES_DIR",
    "AH_ELECTRON_PATH",
    // Where a site pack's health check finds the daemon's database (its
    // approval requests and repair-task drafts) when it is not under AH_HOME.
    "AH_DAEMON_DB_PATH",
    "PATH",
];

/// The supervisor the schedule is installed into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Platform {
    Launchd,
    SystemdUser,
}

impl Platform {
    /// The supervisor of this build's platform.
    pub fn current() -> Result<Self> {
        if cfg!(target_os = "macos") {
            Ok(Platform::Launchd)
        } else if cfg!(target_os = "linux") {
            Ok(Platform::SystemdUser)
        } else {
            bail!("ah browser real-sites schedule supports launchd (macOS) and systemd (Linux)")
        }
    }

    fn tool_name(self) -> &'static str {
        match self {
            Platform::Launchd => "launchctl",
            Platform::SystemdUser => "systemctl",
        }
    }
}

/// Where the unit files go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchedulePaths {
    /// The real user home (the supervisor's, not a sandbox `$HOME`).
    pub home: PathBuf,
    pub xdg_config_home: Option<PathBuf>,
}

impl SchedulePaths {
    /// The real home and, unless a test redirected it, `XDG_CONFIG_HOME`.
    pub fn from_env() -> Result<Self> {
        let home = ah_core::resolve_real_user_home()
            .ok_or_else(|| anyhow!("could not resolve the real user home directory"))?;
        let xdg_config_home = if test_home_set() {
            None
        } else {
            std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map(PathBuf::from)
        };
        Ok(Self {
            home,
            xdg_config_home,
        })
    }

    /// The unit files of `platform`, the first being the one that holds the
    /// interval.
    pub fn unit_files(&self, platform: Platform) -> Vec<PathBuf> {
        match platform {
            Platform::Launchd => {
                vec![self.home.join("Library/LaunchAgents").join(format!("{LAUNCHD_LABEL}.plist"))]
            }
            Platform::SystemdUser => {
                let dir = self
                    .xdg_config_home
                    .clone()
                    .unwrap_or_else(|| self.home.join(".config"))
                    .join("systemd/user");
                vec![
                    dir.join(format!("{SYSTEMD_UNIT}.timer")),
                    dir.join(format!("{SYSTEMD_UNIT}.service")),
                ]
            }
        }
    }
}

fn test_home_set() -> bool {
    std::env::var_os(ah_core::user_home::AH_TEST_HOME_ENV).is_some_and(|v| !v.is_empty())
}

/// The recurring job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub working_dir: PathBuf,
    pub env: Vec<(String, String)>,
    pub every: Duration,
    /// Where the job's output goes (the summary and the report path).
    pub log: PathBuf,
}

/// Parse an interval: a whole number and a unit, `m`, `h` or `d`
/// (`90m`, `6h`, `1d`), between [`MIN_EVERY`] and [`MAX_EVERY`].
pub fn parse_every(raw: &str) -> Result<Duration> {
    let raw = raw.trim();
    let split = raw.find(|c: char| !c.is_ascii_digit()).unwrap_or(raw.len());
    let (number, unit) = raw.split_at(split);
    let number: u64 = number.parse().map_err(|_| {
        anyhow!("--every {raw:?}: expected a number and a unit, e.g. 6h, 90m or 1d")
    })?;
    let unit_secs = match unit {
        "m" | "min" => 60,
        "h" => 60 * 60,
        "d" => 24 * 60 * 60,
        _ => bail!("--every {raw:?}: the unit must be m, h or d"),
    };
    let every = Duration::from_secs(number.saturating_mul(unit_secs));
    if every < MIN_EVERY || every > MAX_EVERY {
        bail!("--every {raw:?}: the interval must be between 1h and 30d");
    }
    Ok(every)
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// The LaunchAgent plist. `RunAtLoad` is false: installing schedules the
/// suite, it does not run it.
pub fn render_launchd(job: &Job) -> String {
    let string = |s: &str| format!("<string>{}</string>", xml_escape(s));
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!-- Generated by `ah browser real-sites schedule install`; removed by `... schedule remove`. -->\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n",
    );
    out.push_str(&format!(
        "    <key>Label</key>\n    {}\n",
        string(LAUNCHD_LABEL)
    ));
    out.push_str("    <key>ProgramArguments</key>\n    <array>\n");
    out.push_str(&format!(
        "        {}\n",
        string(&job.program.to_string_lossy())
    ));
    for arg in &job.args {
        out.push_str(&format!("        {}\n", string(arg)));
    }
    out.push_str("    </array>\n");
    out.push_str(&format!(
        "    <key>WorkingDirectory</key>\n    {}\n",
        string(&job.working_dir.to_string_lossy())
    ));
    if !job.env.is_empty() {
        out.push_str("    <key>EnvironmentVariables</key>\n    <dict>\n");
        for (name, value) in &job.env {
            out.push_str(&format!(
                "        <key>{}</key>\n        {}\n",
                xml_escape(name),
                string(value)
            ));
        }
        out.push_str("    </dict>\n");
    }
    out.push_str(&format!(
        "    <key>StartInterval</key>\n    <integer>{}</integer>\n",
        job.every.as_secs()
    ));
    out.push_str("    <key>RunAtLoad</key>\n    <false/>\n");
    out.push_str("    <key>ProcessType</key>\n    <string>Background</string>\n");
    let log = job.log.to_string_lossy();
    out.push_str(&format!(
        "    <key>StandardOutPath</key>\n    {}\n    <key>StandardErrorPath</key>\n    {}\n",
        string(&log),
        string(&log)
    ));
    out.push_str("</dict>\n</plist>\n");
    out
}

/// A value quoted for a systemd unit line: `"..."` with `\` and `"`
/// escaped, and `%` doubled so no specifier expands
/// (systemd.syntax(7), systemd.unit(5) "Specifiers").
fn systemd_quote(s: &str) -> String {
    format!(
        "\"{}\"",
        s.replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%")
    )
}

/// The systemd user `(timer, service)` units. `OnActiveSec` puts the first
/// run one interval after the timer starts (installing does not run the
/// suite); `OnUnitActiveSec` repeats it; up to ten minutes of jitter.
pub fn render_systemd(job: &Job) -> (String, String) {
    let secs = job.every.as_secs();
    let timer = format!(
        "# Generated by `ah browser real-sites schedule install`; removed by `... schedule remove`.\n\
         [Unit]\nDescription=Agent Harbor real-site suite (ah browser real-sites)\n\n\
         [Timer]\nOnActiveSec={secs}s\nOnUnitActiveSec={secs}s\nRandomizedDelaySec=600s\n\
         Unit={SYSTEMD_UNIT}.service\n\n[Install]\nWantedBy=timers.target\n"
    );
    let mut exec = systemd_quote(&job.program.to_string_lossy());
    for arg in &job.args {
        exec.push(' ');
        exec.push_str(&systemd_quote(arg));
    }
    let mut service = format!(
        "# Generated by `ah browser real-sites schedule install`; removed by `... schedule remove`.\n\
         [Unit]\nDescription=Agent Harbor real-site suite (ah browser real-sites)\n\n\
         [Service]\nType=oneshot\nExecStart={exec}\nWorkingDirectory={}\n",
        systemd_quote(&job.working_dir.to_string_lossy())
    );
    for (name, value) in &job.env {
        service.push_str(&format!(
            "Environment={}\n",
            systemd_quote(&format!("{name}={value}"))
        ));
    }
    let log = job.log.to_string_lossy().replace('%', "%%");
    service.push_str(&format!(
        "StandardOutput=append:{log}\nStandardError=append:{log}\n"
    ));
    (timer, service)
}

/// The interval an installed unit file holds, if it is one of ours.
pub fn installed_every(platform: Platform, text: &str) -> Option<u64> {
    match platform {
        Platform::Launchd => {
            let rest = text.split("<key>StartInterval</key>").nth(1)?;
            let rest = rest.split("<integer>").nth(1)?;
            rest.split("</integer>").next()?.trim().parse().ok()
        }
        Platform::SystemdUser => text
            .lines()
            .find_map(|line| line.strip_prefix("OnUnitActiveSec="))
            .and_then(|v| v.trim().trim_end_matches('s').parse().ok()),
    }
}

/// How the supervisor is driven.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tool {
    /// Run this program (`launchctl`, `systemctl`, or a test's stand-in).
    Program(PathBuf),
    /// Run nothing: the home is a test's and no stand-in was named.
    Skip,
}

impl Tool {
    /// [`TOOL_ENV`] when set; else nothing under `_AH_TEST_HOME`; else the
    /// platform's tool, by name on `PATH`.
    pub fn from_env(platform: Platform) -> Self {
        if let Some(path) = std::env::var_os(TOOL_ENV).filter(|v| !v.is_empty()) {
            return Tool::Program(PathBuf::from(path));
        }
        if test_home_set() {
            return Tool::Skip;
        }
        Tool::Program(PathBuf::from(platform.tool_name()))
    }

    /// Run the tool; `None` when skipped, else whether it succeeded and its
    /// combined output.
    fn run(&self, args: &[String]) -> Result<Option<(bool, String)>> {
        Ok(self.run_coded(args)?.map(|(code, output)| (code == Some(0), output)))
    }

    /// [`Self::run`] with the exit code (`None` when a signal ended it).
    fn run_coded(&self, args: &[String]) -> Result<Option<(Option<i32>, String)>> {
        let Tool::Program(program) = self else {
            return Ok(None);
        };
        let output = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .with_context(|| format!("running {}", program.display()))?;
        let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&output.stderr));
        Ok(Some((output.status.code(), text.trim().to_string())))
    }

    /// Run the tool and turn a failure into an error naming `what`.
    fn run_ok(&self, args: &[String], what: &str) -> Result<()> {
        match self.run(args)? {
            Some((false, output)) => Err(anyhow!("{what} failed: {output}")),
            _ => Ok(()),
        }
    }
}

fn euid() -> u32 {
    #[cfg(unix)]
    {
        // SAFETY: `geteuid` takes no arguments, mutates nothing and cannot fail.
        unsafe { libc::geteuid() }
    }
    #[cfg(not(unix))]
    {
        0
    }
}

fn gui_domain() -> String {
    format!("gui/{}", euid())
}

/// What `install`, `remove` and `status` report.
#[derive(Debug, Clone, Serialize)]
pub struct ScheduleState {
    pub platform: Platform,
    pub installed: bool,
    /// The interval of the installed schedule, in seconds.
    pub every_secs: Option<u64>,
    pub files: Vec<PathBuf>,
    /// Whether the supervisor has it loaded (`None`: not asked, the tool was
    /// skipped).
    pub loaded: Option<bool>,
    /// What the scheduled run covers now: the suite file's site ids...
    pub sites: Vec<String>,
    /// ...and every installed site pack's health check
    /// (`<extension>/<pack>`, SITE-AREQ5), which a run picks up without the
    /// schedule being touched: installing a pack schedules its check.
    pub pack_checks: Vec<String>,
    /// Whether [`Self::pack_checks`] are scheduled: true only while the
    /// schedule is installed. Without it the checks are listed but run only
    /// when someone runs `ah browser real-sites` by hand.
    pub pack_checks_scheduled: bool,
}

fn write_unit(path: &Path, text: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    fs::write(path, text).with_context(|| format!("writing {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("restricting {}", path.display()))?;
    }
    Ok(())
}

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

/// How long `install` waits before each retry of a `launchctl bootstrap`
/// that failed with [`LAUNCHD_BOOTSTRAP_BUSY`] right after the `bootout` of
/// the schedule it replaces: about 6 s in all, then it gives up.
const BOOTSTRAP_RETRY_DELAYS: [Duration; 5] = [
    Duration::from_millis(200),
    Duration::from_millis(400),
    Duration::from_millis(800),
    Duration::from_millis(1600),
    Duration::from_millis(3200),
];

/// The exit status (`EIO`) and message of a `launchctl bootstrap` that runs
/// before launchd has finished removing the job a `bootout` of the same
/// label asked it to remove: `bootout` returns before the job is gone, and
/// a bootstrap in that time fails with "Bootstrap failed: 5: Input/output
/// error" though the same call succeeds a moment later (launchctl(1),
/// "bootstrap" and "bootout",
/// <https://keith.github.io/xcode-man-pages/launchctl.1.html>; the error
/// codes are errno values, intro(2)).
const LAUNCHD_BOOTSTRAP_BUSY: (i32, &str) = (5, "Input/output error");

/// Write the units and load them. A failed load never leaves the operator
/// with a broken or missing schedule: a new schedule's units are removed,
/// and a replaced schedule's previous units are written back and loaded
/// again, the error saying whether that worked.
pub fn install(platform: Platform, paths: &SchedulePaths, job: &Job, tool: &Tool) -> Result<()> {
    install_with(platform, paths, job, tool, &BOOTSTRAP_RETRY_DELAYS)
}

/// [`install`] with the waits between bootstrap retries (the tests pass
/// none, so they do not sleep).
fn install_with(
    platform: Platform,
    paths: &SchedulePaths,
    job: &Job,
    tool: &Tool,
    retry_delays: &[Duration],
) -> Result<()> {
    if euid() == 0 && *tool != Tool::Skip {
        bail!("run `schedule install` as your own user, not root: the schedule is per-user");
    }
    let files = paths.unit_files(platform);
    // The schedule being replaced, if any: what to put back on failure.
    let previous: Option<Vec<String>> = files
        .iter()
        .map(|file| fs::read_to_string(file).ok())
        .collect::<Option<Vec<_>>>();
    let texts: Vec<String> = match platform {
        Platform::Launchd => vec![render_launchd(job)],
        Platform::SystemdUser => {
            let (timer, service) = render_systemd(job);
            vec![timer, service]
        }
    };
    let replacing = previous.is_some();
    if platform == Platform::Launchd && replacing {
        // launchd reads a plist only when it is bootstrapped, so the
        // previous job goes first; an unload of what is not loaded fails
        // harmlessly.
        let _ = tool.run(&args(&["bootout", &launchd_service()]))?;
    }
    let loaded = write_units(&files, &texts).and_then(|()| match platform {
        Platform::Launchd => bootstrap_launchd(&files[0], tool, retry_delays),
        Platform::SystemdUser => load_systemd(tool, replacing),
    });
    let Err(error) = loaded else {
        return Ok(());
    };
    match previous {
        None => {
            for file in &files {
                let _ = fs::remove_file(file);
            }
            if platform == Platform::SystemdUser {
                let _ = tool.run(&args(&["--user", "daemon-reload"]));
            }
            Err(error)
        }
        Some(previous) => {
            // Put the previous schedule back as it was, and load it again
            // (launchd: it was booted out above; systemd: daemon-reload
            // may already have read the new units).
            let restored = write_units(&files, &previous).and_then(|()| match platform {
                Platform::Launchd => bootstrap_launchd(&files[0], tool, retry_delays),
                Platform::SystemdUser => load_systemd(tool, true),
            });
            match restored {
                Ok(()) => Err(error.context(
                    "the new schedule could not be loaded; the previous schedule is restored \
                     and loaded",
                )),
                Err(restore) => Err(error.context(format!(
                    "the new schedule could not be loaded, and loading the restored previous \
                     schedule failed too ({restore:#}); its files are back in place: run \
                     `ah browser real-sites schedule install` again"
                ))),
            }
        }
    }
}

/// The schedule's launchd service target (launchctl(1) "service-target").
fn launchd_service() -> String {
    format!("{}/{LAUNCHD_LABEL}", gui_domain())
}

/// Write `texts` to `files`, pairwise.
fn write_units(files: &[PathBuf], texts: &[String]) -> Result<()> {
    for (file, text) in files.iter().zip(texts) {
        write_unit(file, text)?;
    }
    Ok(())
}

/// `launchctl bootstrap gui/<uid> <plist>`, retried after each of
/// `retry_delays` while it fails with [`LAUNCHD_BOOTSTRAP_BUSY`] (a
/// `bootout` of the same label still finishing); any other failure, or the
/// last busy one, is the error.
fn bootstrap_launchd(plist: &Path, tool: &Tool, retry_delays: &[Duration]) -> Result<()> {
    let call = args(&["bootstrap", &gui_domain(), &plist.to_string_lossy()]);
    let mut delays = retry_delays.iter();
    loop {
        let output = match tool.run_coded(&call)? {
            None | Some((Some(0), _)) => return Ok(()),
            Some((code, output)) => (code, output),
        };
        let busy = output.0 == Some(LAUNCHD_BOOTSTRAP_BUSY.0)
            || output.1.contains(LAUNCHD_BOOTSTRAP_BUSY.1);
        match delays.next() {
            Some(delay) if busy => std::thread::sleep(*delay),
            _ => bail!("launchctl bootstrap failed: {}", output.1),
        }
    }
}

/// Load the systemd user units just written: `daemon-reload` (systemd
/// reads changed unit files only then), `enable --now` the timer, and when
/// `replacing` an already loaded timer, `restart` it. A timer that is
/// already active keeps the elapse time it computed from its old settings
/// across a `daemon-reload`, and `enable --now` does not start a unit that
/// is running; `restart` stops and starts it so it re-arms with the new
/// interval (and starts it if it was not running). systemctl(1)
/// "daemon-reload", "enable", "restart",
/// <https://www.freedesktop.org/software/systemd/man/latest/systemctl.html>;
/// systemd.timer(5) `OnUnitActiveSec`.
fn load_systemd(tool: &Tool, replacing: bool) -> Result<()> {
    let timer = format!("{SYSTEMD_UNIT}.timer");
    tool.run_ok(
        &args(&["--user", "daemon-reload"]),
        "systemctl --user daemon-reload",
    )?;
    tool.run_ok(
        &args(&["--user", "enable", "--now", &timer]),
        "systemctl --user enable",
    )?;
    if replacing {
        tool.run_ok(
            &args(&["--user", "restart", &timer]),
            "systemctl --user restart",
        )?;
    }
    Ok(())
}

/// Unload and delete the schedule; removing one that is not there is not an
/// error.
pub fn remove(platform: Platform, paths: &SchedulePaths, tool: &Tool) -> Result<()> {
    let files = paths.unit_files(platform);
    match platform {
        Platform::Launchd => {
            let _ = tool.run(&args(&["bootout", &launchd_service()]))?;
        }
        Platform::SystemdUser => {
            let _ = tool.run(&args(&[
                "--user",
                "disable",
                "--now",
                &format!("{SYSTEMD_UNIT}.timer"),
            ]))?;
        }
    }
    let mut removed = false;
    for file in &files {
        match fs::remove_file(file) {
            Ok(()) => removed = true,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err).with_context(|| format!("removing {}", file.display())),
        }
    }
    if removed && platform == Platform::SystemdUser {
        let _ = tool.run(&args(&["--user", "daemon-reload"]))?;
    }
    Ok(())
}

/// Whether the schedule is installed, its interval, and whether it is loaded.
pub fn status(platform: Platform, paths: &SchedulePaths, tool: &Tool) -> Result<ScheduleState> {
    let files = paths.unit_files(platform);
    let text = fs::read_to_string(&files[0]).ok();
    let installed = text.is_some();
    let probe = match platform {
        Platform::Launchd => args(&["print", &launchd_service()]),
        Platform::SystemdUser => args(&["--user", "is-active", &format!("{SYSTEMD_UNIT}.timer")]),
    };
    let loaded = tool.run(&probe)?.map(|(ok, _)| ok);
    Ok(ScheduleState {
        platform,
        installed,
        every_secs: text.as_deref().and_then(|t| installed_every(platform, t)),
        files: files.into_iter().filter(|f| f.exists()).collect(),
        loaded,
        sites: Vec::new(),
        pack_checks: Vec::new(),
        pack_checks_scheduled: installed,
    })
}

// ---------------------------------------------------------------------------
// The command
// ---------------------------------------------------------------------------

/// `ah browser real-sites schedule`.
#[derive(Debug, Clone, Args)]
pub struct ScheduleArgs {
    #[command(subcommand)]
    pub action: ScheduleAction,

    /// Print the schedule's state as JSON
    #[arg(long, global = true)]
    pub json: bool,
}

#[derive(Debug, Clone, Subcommand)]
pub enum ScheduleAction {
    /// Install (or replace) the per-user recurring run of the suite
    Install {
        /// The interval: a number and m, h or d (1h to 30d), e.g. 6h or 1d
        #[arg(long, value_name = "DUR")]
        every: String,

        /// The `ah` binary the job runs (default: this one)
        #[arg(long, value_name = "PATH")]
        ah_bin: Option<PathBuf>,

        /// The directory the job runs in (default: the current one; a
        /// development checkout's Electron host is found from it)
        #[arg(long, value_name = "DIR")]
        working_dir: Option<PathBuf>,
    },
    /// Unload and delete the schedule
    Remove,
    /// Show whether the schedule is installed and loaded
    Status,
}

impl ScheduleArgs {
    pub fn run(self, json: bool) -> Result<()> {
        let json = json || self.json;
        let platform = Platform::current()?;
        let paths = SchedulePaths::from_env()?;
        let tool = Tool::from_env(platform);
        let verb = match self.action {
            ScheduleAction::Install {
                every,
                ah_bin,
                working_dir,
            } => {
                crate::browser_real_sites::refuse_environment()?;
                let every = parse_every(&every)?;
                let job = build_job(every, ah_bin, working_dir)?;
                install(platform, &paths, &job, &tool)?;
                "installed"
            }
            ScheduleAction::Remove => {
                remove(platform, &paths, &tool)?;
                "removed"
            }
            ScheduleAction::Status => "status",
        };
        let mut state = status(platform, &paths, &tool)?;
        let (sites, pack_checks) = crate::browser_real_sites::scheduled_checks();
        state.sites = sites;
        state.pack_checks = pack_checks;
        if json {
            println!("{}", serde_json::to_string_pretty(&state)?);
        } else {
            let loaded = match state.loaded {
                Some(true) => "loaded",
                Some(false) => "not loaded",
                None => "load state not checked",
            };
            match (state.installed, state.every_secs) {
                (true, Some(secs)) => println!(
                    "real-site suite schedule ({verb}): installed, every {secs}s, {loaded}"
                ),
                (true, None) => println!("real-site suite schedule ({verb}): installed, {loaded}"),
                (false, _) => println!("real-site suite schedule ({verb}): not installed"),
            }
            for file in &state.files {
                println!("  {}", file.display());
            }
            let packs = if state.pack_checks.is_empty() {
                String::new()
            } else {
                format!(": {}", state.pack_checks.join(", "))
            };
            if state.installed {
                println!(
                    "  covers {} site(s) of the suite file and {} site pack health check(s){packs}",
                    state.sites.len(),
                    state.pack_checks.len(),
                );
            } else if !state.pack_checks.is_empty() {
                println!(
                    "  {} installed site pack health check(s) not scheduled (no schedule is \
                     installed){packs}",
                    state.pack_checks.len(),
                );
            }
        }
        Ok(())
    }
}

fn build_job(
    every: Duration,
    ah_bin: Option<PathBuf>,
    working_dir: Option<PathBuf>,
) -> Result<Job> {
    let program = match ah_bin {
        Some(path) => path,
        None => std::env::current_exe().context("locating the ah binary")?,
    };
    let program = program
        .canonicalize()
        .with_context(|| format!("the ah binary {} does not exist", program.display()))?;
    let working_dir = match working_dir {
        Some(dir) => dir,
        None => std::env::current_dir().context("reading the current directory")?,
    };
    let working_dir = working_dir.canonicalize().with_context(|| {
        format!(
            "the working directory {} does not exist",
            working_dir.display()
        )
    })?;
    let data_dir = crate::browser_real_sites::suite_data_dir()?;
    crate::browser_real_sites::refuse_inside_work_tree(&data_dir, "report")?;
    crate::browser_real_sites::create_private_dir(&data_dir)?;
    let env = CARRIED_ENV
        .iter()
        .filter_map(|name| {
            std::env::var(name)
                .ok()
                .filter(|v| !v.is_empty())
                .map(|v| ((*name).to_string(), v))
        })
        .collect();
    Ok(Job {
        program,
        args: vec!["browser".into(), "real-sites".into()],
        working_dir,
        env,
        every,
        log: data_dir.join("schedule.log"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(dir: &Path) -> Job {
        Job {
            program: dir.join("bin dir/ah"),
            args: vec!["browser".into(), "real-sites".into()],
            working_dir: dir.join("work & play"),
            env: vec![(
                "AH_HOME".into(),
                dir.join("home 100%").display().to_string(),
            )],
            every: Duration::from_secs(6 * 3600),
            log: dir.join("log/schedule.log"),
        }
    }

    #[test]
    fn an_interval_is_a_number_and_a_unit_within_bounds() {
        assert_eq!(parse_every("6h").unwrap(), Duration::from_secs(21_600));
        assert_eq!(parse_every("90m").unwrap(), Duration::from_secs(5_400));
        assert_eq!(parse_every("1d").unwrap(), Duration::from_secs(86_400));
        for bad in ["", "6", "h", "5m", "59m", "31d", "6 hours", "-1h", "1.5h"] {
            assert!(parse_every(bad).is_err(), "{bad:?} should be refused");
        }
    }

    #[test]
    fn the_launchd_plist_escapes_and_holds_the_interval() {
        let tmp = tempfile::tempdir().unwrap();
        let text = render_launchd(&job(tmp.path()));
        assert!(text.contains("<key>StartInterval</key>\n    <integer>21600</integer>"));
        assert!(text.contains("<key>RunAtLoad</key>\n    <false/>"));
        assert!(text.contains("work &amp; play"));
        assert!(!text.contains("work & play"));
        assert_eq!(installed_every(Platform::Launchd, &text), Some(21_600));
    }

    #[test]
    fn the_systemd_units_quote_and_hold_the_interval() {
        let tmp = tempfile::tempdir().unwrap();
        let (timer, service) = render_systemd(&job(tmp.path()));
        assert!(timer.contains("OnUnitActiveSec=21600s"));
        assert!(timer.contains(&format!("Unit={SYSTEMD_UNIT}.service")));
        assert!(service.contains("Type=oneshot"));
        assert!(service.contains("\"browser\" \"real-sites\""));
        assert!(
            service.contains("home 100%%"),
            "a % must not expand: {service}"
        );
        assert_eq!(installed_every(Platform::SystemdUser, &timer), Some(21_600));
    }

    /// Install and remove on both platforms into a temporary home, with the
    /// supervisor tool skipped: nothing reaches a real launchd or systemd.
    #[test]
    fn install_and_remove_write_and_delete_only_the_units() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = SchedulePaths {
            home: tmp.path().join("home"),
            xdg_config_home: None,
        };
        for platform in [Platform::Launchd, Platform::SystemdUser] {
            let before = status(platform, &paths, &Tool::Skip).unwrap();
            assert!(!before.installed && before.files.is_empty());
            install(platform, &paths, &job(tmp.path()), &Tool::Skip).unwrap();
            let after = status(platform, &paths, &Tool::Skip).unwrap();
            assert!(after.installed, "{platform:?}");
            assert_eq!(after.every_secs, Some(21_600));
            assert_eq!(after.loaded, None);
            assert_eq!(after.files.len(), paths.unit_files(platform).len());
            remove(platform, &paths, &Tool::Skip).unwrap();
            let gone = status(platform, &paths, &Tool::Skip).unwrap();
            assert!(!gone.installed && gone.files.is_empty());
            // Removing again is not an error.
            remove(platform, &paths, &Tool::Skip).unwrap();
        }
    }

    /// A stand-in for `launchctl` / `systemctl` in its own directory: it
    /// appends each call's arguments to `calls.log` there, and fails the next
    /// N calls of a verb (`bootstrap`, `enable`, `restart`) when `fail-<verb>`
    /// holds N, exiting with `code-<verb>` (default 1) and printing
    /// `msg-<verb>` (default "failed").
    #[cfg(unix)]
    fn stand_in(dir: &Path) -> Tool {
        use std::os::unix::fs::PermissionsExt;
        let tool_dir = dir.join("tool");
        fs::create_dir_all(&tool_dir).unwrap();
        let script = tool_dir.join("supervisor");
        fs::write(
            &script,
            r#"#!/bin/sh
dir=$(dirname "$0")
echo "$*" >> "$dir/calls.log"
case " $* " in
  *" bootstrap "*) verb=bootstrap ;;
  *" enable "*) verb=enable ;;
  *" restart "*) verb=restart ;;
  *) exit 0 ;;
esac
if [ -f "$dir/fail-$verb" ]; then
  n=$(cat "$dir/fail-$verb")
  if [ "$n" -gt 0 ]; then
    echo $((n - 1)) > "$dir/fail-$verb"
    cat "$dir/msg-$verb" 2>/dev/null || echo failed
    exit "$(cat "$dir/code-$verb" 2>/dev/null || echo 1)"
  fi
fi
exit 0
"#,
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        Tool::Program(script)
    }

    /// The stand-in's calls so far, one per line, and forget them.
    #[cfg(unix)]
    fn take_calls(dir: &Path) -> Vec<String> {
        let log = dir.join("tool/calls.log");
        let calls = fs::read_to_string(&log).unwrap_or_default();
        let _ = fs::remove_file(&log);
        calls.lines().map(str::to_string).collect()
    }

    /// Make the stand-in fail the next `times` calls of `verb`.
    #[cfg(unix)]
    fn fail_next(dir: &Path, verb: &str, times: u32, code: i32, message: &str) {
        let tool_dir = dir.join("tool");
        fs::write(tool_dir.join(format!("fail-{verb}")), times.to_string()).unwrap();
        fs::write(tool_dir.join(format!("code-{verb}")), code.to_string()).unwrap();
        fs::write(tool_dir.join(format!("msg-{verb}")), message).unwrap();
    }

    // This and `installed_secs` serve the Unix-only replacement cases.
    #[cfg(unix)]
    fn every(job: Job, secs: u64) -> Job {
        Job {
            every: Duration::from_secs(secs),
            ..job
        }
    }

    #[cfg(unix)]
    fn installed_secs(paths: &SchedulePaths, platform: Platform) -> Option<u64> {
        status(platform, paths, &Tool::Skip).unwrap().every_secs
    }

    /// Replacing a systemd schedule re-arms its timer with the new interval:
    /// an active timer keeps the elapse time it computed from the old one
    /// across a `daemon-reload`, and `enable --now` does not start a running
    /// unit, so the replacement restarts the timer. A first install does not.
    #[cfg(unix)]
    #[test]
    fn replacing_a_systemd_schedule_restarts_its_timer() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = SchedulePaths {
            home: tmp.path().join("home"),
            xdg_config_home: None,
        };
        let tool = stand_in(tmp.path());
        let timer = format!("{SYSTEMD_UNIT}.timer");
        install_with(Platform::SystemdUser, &paths, &job(tmp.path()), &tool, &[]).unwrap();
        assert_eq!(
            take_calls(tmp.path()),
            [
                "--user daemon-reload".to_string(),
                format!("--user enable --now {timer}"),
            ]
        );
        install_with(
            Platform::SystemdUser,
            &paths,
            &every(job(tmp.path()), 12 * 3600),
            &tool,
            &[],
        )
        .unwrap();
        assert_eq!(
            take_calls(tmp.path()),
            [
                "--user daemon-reload".to_string(),
                format!("--user enable --now {timer}"),
                format!("--user restart {timer}"),
            ]
        );
        assert_eq!(
            installed_secs(&paths, Platform::SystemdUser),
            Some(12 * 3600)
        );
    }

    /// A systemd replacement whose load fails puts the previous units back
    /// and loads them again, re-armed; the error says so.
    #[cfg(unix)]
    #[test]
    fn a_failed_systemd_replacement_restores_the_previous_schedule() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = SchedulePaths {
            home: tmp.path().join("home"),
            xdg_config_home: None,
        };
        let tool = stand_in(tmp.path());
        let timer = format!("{SYSTEMD_UNIT}.timer");
        install_with(Platform::SystemdUser, &paths, &job(tmp.path()), &tool, &[]).unwrap();
        let before: Vec<String> = paths
            .unit_files(Platform::SystemdUser)
            .iter()
            .map(|f| fs::read_to_string(f).unwrap())
            .collect();
        take_calls(tmp.path());
        fail_next(tmp.path(), "restart", 1, 1, "Job failed");
        let error = install_with(
            Platform::SystemdUser,
            &paths,
            &every(job(tmp.path()), 12 * 3600),
            &tool,
            &[],
        )
        .unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("previous schedule is restored"),
            "{message}"
        );
        assert!(message.contains("Job failed"), "{message}");
        let after: Vec<String> = paths
            .unit_files(Platform::SystemdUser)
            .iter()
            .map(|f| fs::read_to_string(f).unwrap())
            .collect();
        assert_eq!(before, after, "the previous units are back byte for byte");
        let calls = take_calls(tmp.path());
        let restore = &calls[calls.len() - 3..];
        assert_eq!(
            restore,
            [
                "--user daemon-reload".to_string(),
                format!("--user enable --now {timer}"),
                format!("--user restart {timer}"),
            ],
            "{calls:?}"
        );
    }

    /// A `launchctl bootstrap` that fails busy (EIO) right after the
    /// `bootout` of the schedule it replaces is retried, and the new
    /// schedule loads; any other failure is not retried.
    #[cfg(unix)]
    #[test]
    fn a_busy_launchd_bootstrap_after_bootout_is_retried() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = SchedulePaths {
            home: tmp.path().join("home"),
            xdg_config_home: None,
        };
        let tool = stand_in(tmp.path());
        let delays = [Duration::ZERO; 3];
        install_with(Platform::Launchd, &paths, &job(tmp.path()), &tool, &delays).unwrap();
        take_calls(tmp.path());
        fail_next(
            tmp.path(),
            "bootstrap",
            2,
            5,
            "Bootstrap failed: 5: Input/output error",
        );
        install_with(
            Platform::Launchd,
            &paths,
            &every(job(tmp.path()), 12 * 3600),
            &tool,
            &delays,
        )
        .unwrap();
        let calls = take_calls(tmp.path());
        assert!(calls[0].starts_with("bootout gui/"), "{calls:?}");
        assert_eq!(
            calls[1..].iter().filter(|c| c.starts_with("bootstrap gui/")).count(),
            3,
            "{calls:?}"
        );
        assert_eq!(calls.len(), 4, "{calls:?}");
        assert_eq!(installed_secs(&paths, Platform::Launchd), Some(12 * 3600));

        // A failure other than the busy one is not retried (the second
        // bootstrap is the previous schedule's, restored).
        fail_next(
            tmp.path(),
            "bootstrap",
            1,
            1,
            "Bootstrap failed: 1: Not permitted",
        );
        assert!(
            install_with(
                Platform::Launchd,
                &paths,
                &every(job(tmp.path()), 24 * 3600),
                &tool,
                &delays,
            )
            .is_err()
        );
        let calls = take_calls(tmp.path());
        assert_eq!(
            calls.iter().filter(|c| c.starts_with("bootstrap gui/")).count(),
            2,
            "{calls:?}"
        );
        assert_eq!(installed_secs(&paths, Platform::Launchd), Some(12 * 3600));
    }

    /// A launchd replacement whose bootstrap still fails after the retries
    /// does not leave the operator without a schedule: the previous plist
    /// is written back and bootstrapped, and the error says so. When even
    /// that fails, the previous plist stays in place and the error says to
    /// install again.
    #[cfg(unix)]
    #[test]
    fn a_failed_launchd_replacement_restores_the_previous_schedule() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = SchedulePaths {
            home: tmp.path().join("home"),
            xdg_config_home: None,
        };
        let tool = stand_in(tmp.path());
        let delays = [Duration::ZERO; 2];
        install_with(Platform::Launchd, &paths, &job(tmp.path()), &tool, &delays).unwrap();
        let plist = paths.unit_files(Platform::Launchd)[0].clone();
        let before = fs::read_to_string(&plist).unwrap();
        take_calls(tmp.path());
        // Busy on every attempt of the new plist (1 + 2 retries); the
        // previous one then loads.
        fail_next(
            tmp.path(),
            "bootstrap",
            3,
            5,
            "Bootstrap failed: 5: Input/output error",
        );
        let error = install_with(
            Platform::Launchd,
            &paths,
            &every(job(tmp.path()), 12 * 3600),
            &tool,
            &delays,
        )
        .unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("previous schedule is restored"),
            "{message}"
        );
        assert!(message.contains("Input/output error"), "{message}");
        assert_eq!(fs::read_to_string(&plist).unwrap(), before);
        let calls = take_calls(tmp.path());
        assert_eq!(
            calls.iter().filter(|c| c.starts_with("bootstrap gui/")).count(),
            4,
            "{calls:?}"
        );
        assert!(
            calls.last().unwrap().ends_with(&*plist.to_string_lossy()),
            "{calls:?}"
        );

        // Nothing loads: the previous plist is still back in place.
        fail_next(
            tmp.path(),
            "bootstrap",
            100,
            1,
            "Bootstrap failed: 1: Not permitted",
        );
        let error = install_with(
            Platform::Launchd,
            &paths,
            &every(job(tmp.path()), 12 * 3600),
            &tool,
            &delays,
        )
        .unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("failed too"), "{message}");
        assert_eq!(fs::read_to_string(&plist).unwrap(), before);
    }

    /// A tool that fails the load leaves nothing installed.
    #[cfg(unix)]
    #[test]
    fn a_failed_load_leaves_nothing_installed() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = SchedulePaths {
            home: tmp.path().join("home"),
            xdg_config_home: Some(tmp.path().join("xdg")),
        };
        let failing = Tool::Program(PathBuf::from("/usr/bin/false"));
        for platform in [Platform::Launchd, Platform::SystemdUser] {
            assert!(install(platform, &paths, &job(tmp.path()), &failing).is_err());
            for file in paths.unit_files(platform) {
                assert!(!file.exists(), "{} was left behind", file.display());
            }
        }
        assert!(
            paths.unit_files(Platform::SystemdUser)[0].starts_with(tmp.path().join("xdg")),
            "the units follow XDG_CONFIG_HOME"
        );
    }
}
