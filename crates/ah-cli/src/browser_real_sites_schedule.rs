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
//!   enabled with `systemctl --user enable --now`.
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
        Ok(Some((output.status.success(), text.trim().to_string())))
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

/// Write the units and load them. A replaced schedule is unloaded first; a
/// load that fails removes what was written, so nothing half-installed stays.
pub fn install(platform: Platform, paths: &SchedulePaths, job: &Job, tool: &Tool) -> Result<()> {
    if euid() == 0 && *tool != Tool::Skip {
        bail!("run `schedule install` as your own user, not root: the schedule is per-user");
    }
    let files = paths.unit_files(platform);
    match platform {
        Platform::Launchd => {
            if files[0].exists() {
                // Replacing: an unload of what is not loaded fails harmlessly.
                let _ = tool.run(&args(&[
                    "bootout",
                    &format!("{}/{LAUNCHD_LABEL}", gui_domain()),
                ]));
            }
            write_unit(&files[0], &render_launchd(job))?;
            let plist = files[0].to_string_lossy().into_owned();
            if let Some((false, output)) = tool.run(&args(&["bootstrap", &gui_domain(), &plist]))? {
                let _ = fs::remove_file(&files[0]);
                bail!("launchctl bootstrap failed: {output}");
            }
        }
        Platform::SystemdUser => {
            let (timer, service) = render_systemd(job);
            write_unit(&files[1], &service)?;
            write_unit(&files[0], &timer)?;
            let timer_name = format!("{SYSTEMD_UNIT}.timer");
            let loaded = tool.run(&args(&["--user", "daemon-reload"])).and_then(|r| match r {
                Some((false, output)) => {
                    Err(anyhow!("systemctl --user daemon-reload failed: {output}"))
                }
                _ => tool.run(&args(&["--user", "enable", "--now", &timer_name])),
            });
            let failure = match loaded {
                Ok(Some((false, output))) => {
                    Some(anyhow!("systemctl --user enable failed: {output}"))
                }
                Ok(_) => None,
                Err(err) => Some(err),
            };
            if let Some(err) = failure {
                for file in &files {
                    let _ = fs::remove_file(file);
                }
                let _ = tool.run(&args(&["--user", "daemon-reload"]));
                return Err(err);
            }
        }
    }
    Ok(())
}

/// Unload and delete the schedule; removing one that is not there is not an
/// error.
pub fn remove(platform: Platform, paths: &SchedulePaths, tool: &Tool) -> Result<()> {
    let files = paths.unit_files(platform);
    match platform {
        Platform::Launchd => {
            let _ = tool.run(&args(&[
                "bootout",
                &format!("{}/{LAUNCHD_LABEL}", gui_domain()),
            ]))?;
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
        Platform::Launchd => args(&["print", &format!("{}/{LAUNCHD_LABEL}", gui_domain())]),
        Platform::SystemdUser => args(&["--user", "is-active", &format!("{SYSTEMD_UNIT}.timer")]),
    };
    let loaded = tool.run(&probe)?.map(|(ok, _)| ok);
    Ok(ScheduleState {
        platform,
        installed,
        every_secs: text.as_deref().and_then(|t| installed_every(platform, t)),
        files: files.into_iter().filter(|f| f.exists()).collect(),
        loaded,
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
        let state = status(platform, &paths, &tool)?;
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
