// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The board's install footprint (`specs/Voice-Apps.md` § Device classes,
//! small boards): one folder under the board user's home and one service
//! unit that runs as that user, with CPU and memory limits. Nothing else is
//! installed system-wide. Uninstalling disables the unit and removes the unit
//! and the folder, which leaves the board as it was.
//!
//! - The folder is [`crate::default_state_dir`]: the pairing record and key
//!   that `pair` wrote, the binary (`bin/ah-voice-board`) and a marker
//!   ([`MARKER`]) saying what `install` created outside it.
//! - The unit is a systemd **user** unit, `~/.config/systemd/user/`
//!   [`UNIT_NAME`]. A user unit starts at boot only when the user manager
//!   does, that is with lingering enabled for the user; whether to enable
//!   lingering, or to run a system unit as the user instead, is the
//!   operator's choice and is not made here.
//! - `uninstall` removes only what `install` and `pair` wrote: a unit it did
//!   not write, or a folder without the marker or a pairing record, is left
//!   alone and reported.

use std::fs;
use std::path::{Path, PathBuf};

use thiserror::Error;

use ah_voice_endpoint::key::KEY_FILE;

use crate::link::STATE_FILE;

pub const UNIT_NAME: &str = "ah-voice-board.service";
/// The folder's marker: written by `install`, read by `uninstall`.
pub const MARKER: &str = ".installed-by-ah-voice-board";
/// The unit's first line, which marks it as this service's own.
pub const UNIT_HEADER: &str =
    "# Written by `ah-voice-board install`; `ah-voice-board uninstall` removes it.";
/// Printed, never run: lingering is a system-wide flag, set by the operator.
pub const LINGER_HINT: &str = "the unit starts at boot only when lingering is enabled for this user; to enable it, the operator runs once, as root:";
pub const LINGER_COMMAND: &str = "loginctl enable-linger \"$USER\"";
pub const DEFAULT_CPU_QUOTA_PCT: u32 = 50;
pub const DEFAULT_MEMORY_MAX_MIB: u32 = 64;

#[derive(Debug, Error)]
pub enum InstallError {
    #[error("{0}")]
    Refused(String),
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("systemctl --user {args}: {reason}")]
    Systemd { args: String, reason: String },
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> InstallError + '_ {
    move |source| InstallError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Where the footprint goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub folder: PathBuf,
    pub unit_dir: PathBuf,
}

impl Layout {
    pub fn for_home(home: &Path) -> Self {
        Self {
            folder: crate::default_state_dir(home),
            unit_dir: home.join(".config/systemd/user"),
        }
    }

    pub fn unit_path(&self) -> PathBuf {
        self.unit_dir.join(UNIT_NAME)
    }

    pub fn binary(&self) -> PathBuf {
        self.folder.join("bin/ah-voice-board")
    }
}

/// The user's systemd manager.
pub trait Systemd {
    fn systemctl(&mut self, args: &[&str]) -> Result<(), String>;
}

/// `systemctl --user`, as a child process.
#[derive(Debug, Default)]
pub struct UserSystemctl;

impl Systemd for UserSystemctl {
    fn systemctl(&mut self, args: &[&str]) -> Result<(), String> {
        let status = std::process::Command::new("systemctl")
            .arg("--user")
            .args(args)
            .stdin(std::process::Stdio::null())
            .status()
            .map_err(|e| e.to_string())?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("exited with {status}"))
        }
    }
}

fn run(systemd: &mut dyn Systemd, args: &[&str]) -> Result<(), InstallError> {
    systemd.systemctl(args).map_err(|reason| InstallError::Systemd {
        args: args.join(" "),
        reason,
    })
}

#[derive(Debug, Clone)]
pub struct InstallOptions {
    /// The binary to copy into the folder (the running one).
    pub binary: PathBuf,
    /// `run --capture`'s value, for example `arecord:plughw:Device`.
    pub capture: String,
    pub cpu_quota_pct: u32,
    pub memory_max_mib: u32,
    /// Enable and start the unit (false writes the files only).
    pub start: bool,
}

/// What `install` or `uninstall` did, and what it left for the operator.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub done: Vec<String>,
    pub warnings: Vec<String>,
}

/// A value that goes into the unit's `ExecStart=` unquoted: no whitespace,
/// quotes, backslashes, `%` specifiers, `$` expansions or control characters.
fn unit_safe(what: &str, v: &str) -> Result<(), InstallError> {
    let bad = |c: char| {
        c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '\\' | '%' | '$' | ';')
    };
    if v.is_empty() || v.chars().any(bad) {
        return Err(InstallError::Refused(format!(
            "{what} {v:?} cannot go into a unit file: no spaces, quotes, backslashes, `%`, `$` or `;`"
        )));
    }
    Ok(())
}

/// The unit file's text.
pub fn unit_text(layout: &Layout, opts: &InstallOptions) -> String {
    format!(
        "{UNIT_HEADER}\n\
         [Unit]\n\
         Description=Agent Harbor voice endpoint (VAD-forward)\n\
         StartLimitIntervalSec=0\n\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart={bin} --state-dir {folder} run --capture {capture}\n\
         Restart=always\n\
         RestartSec=10\n\
         CPUQuota={cpu}%\n\
         MemoryMax={mem}M\n\
         NoNewPrivileges=yes\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        bin = layout.binary().display(),
        folder = layout.folder.display(),
        capture = opts.capture,
        cpu = opts.cpu_quota_pct,
        mem = opts.memory_max_mib,
    )
}

fn is_ours(unit: &Path) -> bool {
    fs::read_to_string(unit).is_ok_and(|t| t.lines().next() == Some(UNIT_HEADER))
}

/// Missing directories from `dir` up, outermost first.
fn missing_dirs(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut d = Some(dir);
    while let Some(p) = d {
        if p.exists() {
            break;
        }
        out.push(p.to_path_buf());
        d = p.parent();
    }
    out.reverse();
    out
}

/// Install the footprint. The board must be paired first (`pair` wrote the
/// folder and its pairing record).
pub fn install(
    layout: &Layout,
    opts: &InstallOptions,
    systemd: &mut dyn Systemd,
) -> Result<Report, InstallError> {
    unit_safe("the folder", &layout.folder.to_string_lossy())?;
    unit_safe("--capture", &opts.capture)?;
    if !(1..=400).contains(&opts.cpu_quota_pct) || !(16..=4096).contains(&opts.memory_max_mib) {
        return Err(InstallError::Refused(
            "the CPU quota is 1-400 % and the memory limit 16-4096 MiB".into(),
        ));
    }
    let meta = fs::symlink_metadata(&layout.folder).map_err(|_| {
        InstallError::Refused(format!(
            "{} does not exist: pair the board first",
            layout.folder.display()
        ))
    })?;
    if !meta.is_dir() {
        return Err(InstallError::Refused(format!(
            "{} is not a folder",
            layout.folder.display()
        )));
    }
    if !layout.folder.join(STATE_FILE).is_file() {
        return Err(InstallError::Refused(
            "the board is not paired: run `ah-voice-board pair` first".into(),
        ));
    }
    let unit = layout.unit_path();
    if unit.exists() && !is_ours(&unit) {
        return Err(InstallError::Refused(format!(
            "{} exists and was not written by this service; it is left as it is",
            unit.display()
        )));
    }
    let mut report = Report::default();
    // The marker records the unit directories this install creates, so that
    // uninstall removes them again and nothing else.
    let created = missing_dirs(&layout.unit_dir);
    let marker = layout.folder.join(MARKER);
    let previous = fs::read_to_string(&marker).unwrap_or_default();
    let mut lines: Vec<String> = previous.lines().map(str::to_string).collect();
    for d in &created {
        lines.push(format!("created-dir {}", d.display()));
    }
    fs::write(&marker, lines.join("\n") + "\n").map_err(io(&marker))?;
    fs::create_dir_all(&layout.unit_dir).map_err(io(&layout.unit_dir))?;

    let bin = layout.binary();
    fs::create_dir_all(bin.parent().expect("bin/ has a parent")).map_err(io(&bin))?;
    if fs::canonicalize(&opts.binary).ok() != fs::canonicalize(&bin).ok() {
        let tmp = bin.with_extension("new");
        fs::copy(&opts.binary, &tmp).map_err(io(&opts.binary))?;
        set_executable(&tmp)?;
        fs::rename(&tmp, &bin).map_err(io(&bin))?;
    }
    report.done.push(format!("copied the binary to {}", bin.display()));
    fs::write(&unit, unit_text(layout, opts)).map_err(io(&unit))?;
    report.done.push(format!("wrote {}", unit.display()));
    if opts.start {
        run(systemd, &["daemon-reload"])?;
        run(systemd, &["enable", "--now", UNIT_NAME])?;
        report.done.push(format!("enabled and started {UNIT_NAME}"));
    }
    report.warnings.push(format!("{LINGER_HINT} {LINGER_COMMAND}"));
    Ok(report)
}

#[cfg(unix)]
fn set_executable(p: &Path) -> Result<(), InstallError> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(p, fs::Permissions::from_mode(0o755)).map_err(io(p))
}

#[cfg(not(unix))]
fn set_executable(_: &Path) -> Result<(), InstallError> {
    Ok(())
}

/// Whether the user manager under `cgroup_root` (`/sys/fs/cgroup` on the
/// board) has the `cpu` and `memory` controllers, without which `CPUQuota=`
/// and `MemoryMax=` have no effect on a user unit.
pub fn limit_warnings(cgroup_root: &Path, uid: u32) -> Vec<String> {
    let path = cgroup_root.join(format!(
        "user.slice/user-{uid}.slice/user@{uid}.service/cgroup.controllers"
    ));
    let Ok(text) = fs::read_to_string(&path) else {
        return vec![format!(
            "cannot read {}: the unit's CPU and memory limits are unchecked",
            path.display()
        )];
    };
    let have: Vec<&str> = text.split_whitespace().collect();
    ["cpu", "memory"]
        .into_iter()
        .filter(|c| !have.contains(c))
        .map(|c| {
            format!("the `{c}` controller is not delegated to this user's systemd manager, so the unit's {} limit has no effect", if c == "cpu" { "CPU" } else { "memory" })
        })
        .collect()
}

/// The files `pair` and `install` write in the folder, relative to it.
fn own_files() -> [PathBuf; 5] {
    [
        PathBuf::from(MARKER),
        PathBuf::from(STATE_FILE),
        PathBuf::from(KEY_FILE),
        PathBuf::from("bin/ah-voice-board"),
        PathBuf::from("bin/ah-voice-board.new"),
    ]
}

/// Remove what this service wrote in the folder, then `bin/` and the folder
/// if nothing else is left in them: a file the user put there stays, and so
/// does the folder holding it.
fn remove_own_files(layout: &Layout, report: &mut Report) -> Result<(), InstallError> {
    for f in own_files() {
        let p = layout.folder.join(f);
        match fs::remove_file(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io(&p)(e)),
        }
    }
    for d in [layout.folder.join("bin"), layout.folder.clone()] {
        match fs::remove_dir(&d) {
            Ok(()) => report.done.push(format!("removed {}", d.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => report.warnings.push(format!(
                "{} holds files this service did not write; left as it is",
                d.display()
            )),
        }
    }
    Ok(())
}

/// Remove the footprint: disable and remove the unit, remove what this
/// service wrote in the folder, and remove the unit directories install
/// created if they are empty.
pub fn uninstall(layout: &Layout, systemd: &mut dyn Systemd) -> Result<Report, InstallError> {
    let mut report = Report::default();
    let unit = layout.unit_path();
    if unit.exists() {
        if is_ours(&unit) {
            if let Err(e) = run(systemd, &["disable", "--now", UNIT_NAME]) {
                report.warnings.push(e.to_string());
            }
            fs::remove_file(&unit).map_err(io(&unit))?;
            if let Err(e) = run(systemd, &["daemon-reload"]) {
                report.warnings.push(e.to_string());
            }
            report.done.push(format!("disabled and removed {}", unit.display()));
        } else {
            report.warnings.push(format!(
                "{} was not written by this service; left as it is",
                unit.display()
            ));
        }
    }
    let mut created = Vec::new();
    match fs::symlink_metadata(&layout.folder) {
        Err(_) => {}
        Ok(m) if !m.is_dir() => {
            report.warnings.push(format!(
                "{} is not a folder; left as it is",
                layout.folder.display()
            ));
        }
        Ok(_) => {
            let marker = layout.folder.join(MARKER);
            let ours = marker.is_file() || layout.folder.join(STATE_FILE).is_file();
            if ours {
                created = fs::read_to_string(&marker)
                    .unwrap_or_default()
                    .lines()
                    .filter_map(|l| l.strip_prefix("created-dir ").map(PathBuf::from))
                    .collect();
                remove_own_files(layout, &mut report)?;
            } else {
                report.warnings.push(format!(
                    "{} holds no pairing record or install marker; left as it is",
                    layout.folder.display()
                ));
            }
        }
    }
    // Innermost first; only empty ones (another unit may have moved in).
    for d in created.iter().rev() {
        if fs::remove_dir(d).is_ok() {
            report.done.push(format!("removed {}", d.display()));
        }
    }
    Ok(report)
}

// Unix only: the tests install into a temporary root with `/` paths, as on a board.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fake {
        calls: Vec<String>,
        fail: bool,
    }
    impl Systemd for Fake {
        fn systemctl(&mut self, args: &[&str]) -> Result<(), String> {
            self.calls.push(args.join(" "));
            if self.fail {
                Err("unit not loaded".into())
            } else {
                Ok(())
            }
        }
    }

    /// Every path under `root`, relative, with each file's bytes.
    fn tree(root: &Path) -> Vec<(String, Option<Vec<u8>>)> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in fs::read_dir(&d).unwrap().flatten() {
                let p = e.path();
                let rel = p.strip_prefix(root).unwrap().display().to_string();
                if p.is_dir() {
                    out.push((rel, None));
                    stack.push(p);
                } else {
                    out.push((rel, Some(fs::read(&p).unwrap())));
                }
            }
        }
        out.sort();
        out
    }

    fn setup() -> (tempfile::TempDir, Layout, InstallOptions) {
        let home = tempfile::tempdir().unwrap();
        let home_path = home.path().join("home");
        fs::create_dir_all(home_path.join(".config")).unwrap();
        fs::write(home_path.join(".config/other.conf"), "kept").unwrap();
        let binary = home.path().join("build/ah-voice-board");
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        fs::write(&binary, b"\x7fELF board binary").unwrap();
        let layout = Layout::for_home(&home_path);
        let opts = InstallOptions {
            binary,
            capture: "arecord:plughw:CARD=Device,DEV=0".into(),
            cpu_quota_pct: DEFAULT_CPU_QUOTA_PCT,
            memory_max_mib: DEFAULT_MEMORY_MAX_MIB,
            start: true,
        };
        (home, layout, opts)
    }

    fn pair_record(layout: &Layout) {
        fs::create_dir_all(&layout.folder).unwrap();
        fs::write(layout.folder.join(STATE_FILE), "{}").unwrap();
    }

    #[test]
    fn install_writes_one_folder_and_one_unit_and_uninstall_leaves_the_board_as_it_was() {
        let (tmp, layout, opts) = setup();
        let home = tmp.path().join("home");
        let before = tree(&home);
        let mut sd = Fake::default();
        assert!(
            matches!(
                install(&layout, &opts, &mut sd),
                Err(InstallError::Refused(_))
            ),
            "not paired"
        );
        assert_eq!(tree(&home), before, "a refused install writes nothing");
        pair_record(&layout);
        let report = install(&layout, &opts, &mut sd).unwrap();
        assert_eq!(
            sd.calls,
            [
                "daemon-reload",
                format!("enable --now {UNIT_NAME}").as_str()
            ]
        );
        assert_eq!(report.warnings.len(), 1);
        // Lingering is printed for the operator, and never set: the only
        // commands are systemctl's own.
        assert!(report.warnings[0].ends_with(LINGER_COMMAND));
        assert!(sd.calls.iter().all(|c| !c.contains("linger")));
        let after: Vec<String> = tree(&home).into_iter().map(|(p, _)| p).collect();
        assert_eq!(
            after,
            [
                ".config",
                ".config/other.conf",
                ".config/systemd",
                ".config/systemd/user",
                ".config/systemd/user/ah-voice-board.service",
                "ah-voice-board",
                "ah-voice-board/.installed-by-ah-voice-board",
                "ah-voice-board/bin",
                "ah-voice-board/bin/ah-voice-board",
                "ah-voice-board/endpoint.json",
            ]
        );
        assert_eq!(fs::read(layout.binary()).unwrap(), b"\x7fELF board binary");
        let unit = fs::read_to_string(layout.unit_path()).unwrap();
        assert!(unit.starts_with(UNIT_HEADER));
        assert!(unit.contains("\nCPUQuota=50%\n") && unit.contains("\nMemoryMax=64M\n"));
        assert!(unit.contains(&format!(
            "\nExecStart={} --state-dir {} run --capture arecord:plughw:CARD=Device,DEV=0\n",
            layout.binary().display(),
            layout.folder.display()
        )));
        // Installing again replaces its own unit.
        install(&layout, &opts, &mut sd).unwrap();
        let mut sd = Fake::default();
        uninstall(&layout, &mut sd).unwrap();
        assert_eq!(
            sd.calls,
            [
                format!("disable --now {UNIT_NAME}").as_str(),
                "daemon-reload"
            ]
        );
        assert_eq!(tree(&home), before, "the board is as it was before pairing");
    }

    #[test]
    fn what_this_service_did_not_write_is_left_alone() {
        let (tmp, layout, opts) = setup();
        let home = tmp.path().join("home");
        fs::create_dir_all(&layout.unit_dir).unwrap();
        fs::write(layout.unit_path(), "[Service]\nExecStart=/usr/bin/true\n").unwrap();
        pair_record(&layout);
        let mut sd = Fake::default();
        assert!(matches!(
            install(&layout, &opts, &mut sd),
            Err(InstallError::Refused(_))
        ));
        assert!(sd.calls.is_empty());
        // A folder of the same name with neither a pairing record nor the
        // marker is somebody else's.
        fs::remove_file(layout.folder.join(STATE_FILE)).unwrap();
        fs::write(layout.folder.join("notes.txt"), "mine").unwrap();
        let before = tree(&home);
        let report = uninstall(&layout, &mut sd).unwrap();
        assert_eq!(tree(&home), before);
        assert_eq!(report.warnings.len(), 2);
        assert!(sd.calls.is_empty());
        // With a pairing record the folder is the board's, but the user's
        // file in it stays, and so does the folder; what pair wrote goes.
        fs::write(layout.folder.join(STATE_FILE), "{}").unwrap();
        fs::write(layout.folder.join(KEY_FILE), "key").unwrap();
        let report = uninstall(&layout, &mut sd).unwrap();
        assert_eq!(
            fs::read_to_string(layout.folder.join("notes.txt")).unwrap(),
            "mine"
        );
        assert!(!layout.folder.join(STATE_FILE).exists());
        assert!(!layout.folder.join(KEY_FILE).exists());
        assert!(report.warnings.iter().any(|w| w.contains("did not write")));
        assert!(layout.unit_path().exists(), "the foreign unit stays");
        // Negative control: once the user's file is gone, the folder goes.
        fs::remove_file(layout.folder.join("notes.txt")).unwrap();
        fs::write(layout.folder.join(STATE_FILE), "{}").unwrap();
        uninstall(&layout, &mut sd).unwrap();
        assert!(!layout.folder.exists());
    }

    #[test]
    fn a_failing_systemctl_on_uninstall_still_removes_the_files() {
        let (_tmp, layout, opts) = setup();
        pair_record(&layout);
        install(
            &layout,
            &InstallOptions {
                start: false,
                ..opts
            },
            &mut Fake::default(),
        )
        .unwrap();
        let mut sd = Fake {
            fail: true,
            ..Fake::default()
        };
        let report = uninstall(&layout, &mut sd).unwrap();
        assert_eq!(report.warnings.len(), 2);
        assert!(!layout.unit_path().exists() && !layout.folder.exists());
    }

    #[test]
    fn values_that_cannot_go_into_a_unit_are_refused() {
        let (_tmp, layout, opts) = setup();
        pair_record(&layout);
        for capture in [
            "arecord:my mic",
            "arecord:%h",
            "arecord:$X",
            "arecord:a;b",
            "",
        ] {
            let o = InstallOptions {
                capture: capture.into(),
                ..opts.clone()
            };
            assert!(
                matches!(
                    install(&layout, &o, &mut Fake::default()),
                    Err(InstallError::Refused(_))
                ),
                "{capture:?}"
            );
        }
        let o = InstallOptions {
            cpu_quota_pct: 0,
            ..opts.clone()
        };
        assert!(install(&layout, &o, &mut Fake::default()).is_err());
        assert!(!layout.unit_path().exists());
    }

    #[test]
    fn missing_controllers_are_warned_about() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("user.slice/user-1000.slice/user@1000.service");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("cgroup.controllers"), "memory pids\n").unwrap();
        let w = limit_warnings(root.path(), 1000);
        assert_eq!(w.len(), 1);
        assert!(w[0].contains("`cpu`"));
        fs::write(
            dir.join("cgroup.controllers"),
            "cpuset cpu io memory pids\n",
        )
        .unwrap();
        assert!(limit_warnings(root.path(), 1000).is_empty());
        assert_eq!(
            limit_warnings(root.path(), 1001).len(),
            1,
            "unreadable is said, not assumed"
        );
    }
}
