// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Ending the open connections a list names (`disconnect` entries,
//! `ah keys authority block --disconnect`).
//!
//! `sshd` logs every login with a certificate as
//!
//! ```text
//! Accepted publickey for <user> from <address> port <port> ssh2: <TYPE>-CERT SHA256:<key> ID <key ID> (serial <n>) CA <TYPE> SHA256:<CA>
//! ```
//!
//! from the process that serves the connection, the connection's privileged
//! monitor (with more than one method, the certificate's line reads
//! `Partial publickey for …`). A login whose CA and serial a `disconnect`
//! entry names is ended by ending that process, which closes the connection.
//!
//! Anybody can write a line tagged `sshd` to the journal, and the message
//! proves nothing. So only the journal's own fields count, which the sender
//! cannot set: a line that a process of root's (`_UID`) sent over syslog
//! (`_TRANSPORT`), in this boot (`_BOOT_ID`), from the program `sshd` or
//! `sshd-session` (`_EXE`, one of the configured ones when they are named).
//! For such a line the journal takes `_PID` from the kernel's credentials of
//! the sender. A line through a stream (`systemd-cat`, or `sshd -e`) is never
//! one: its `_PID` is the stream's. A line of another account's belongs to no
//! connection of `sshd`'s: it is only counted, so that no account can keep a
//! round failing by writing one. Root's lines that do not count are reported.
//!
//! The process is taken by a pidfd first, and everything is checked on that
//! process before the signal goes through the pidfd: the logged program, of
//! root's, with the title the monitor gives itself for the logged user
//! (`… <user> [priv]`), started within the login window before the line was
//! logged (both on the boot clock, so a clock set since changes nothing; on a
//! computer that has been suspended since it started the two clocks part,
//! and nothing is confirmed), and not the main process of a listener's unit
//! (`_SYSTEMD_UNIT`;
//! with socket activation the unit of one connection, an `@` instance, is
//! that connection's own). A process that started after the line is another
//! one with a reused pid: that connection is gone. Anything else that does
//! not match leaves the connection open, and is reported as not confirmed
//! closed: no connection is ended on a guess.
//!
//! A login whose line is gone from the journal (rotated out, or never
//! stored) cannot be named either way. So while a `disconnect` entry is in
//! force, every connection's monitor that is running (root's `sshd` or
//! `sshd-session` titled `… <user> [priv]`, with its child of the logged-in
//! user, `… <user>@<tty>`) and has no line of root's for it is reported as
//! one whether a disconnect entry names it cannot be told; it is never
//! ended. Ending a monitor closes its connection, not the login session: a
//! process started over it, such as a terminal multiplexer that serves other
//! sessions too, stays, and the round names the login session and how many
//! processes it still has. Ending them is the person's decision.

use std::fs;
use std::os::fd::OwnedFd;
#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd as _, FromRawFd as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// The `journalctl` used when the configuration names none.
pub const DEFAULT_JOURNALCTL: &str = "/usr/bin/journalctl";

/// The `systemctl` used when the configuration names none.
pub const DEFAULT_SYSTEMCTL: &str = "/usr/bin/systemctl";

/// How long before its `Accepted` line a connection's monitor may have
/// started: well above `sshd`'s default `LoginGraceTime` of two minutes.
pub const LOGIN_WINDOW_USEC: u64 = 600_000_000;

/// The slack after it: a start time is a whole number of clock ticks.
const START_SLACK_USEC: u64 = 50_000;

/// How long `journalctl` may take to answer.
const JOURNALCTL_TIMEOUT: Duration = Duration::from_secs(60);

/// How long `systemctl` may take to answer.
const SYSTEMCTL_TIMEOUT: Duration = Duration::from_secs(10);

/// The newest lines read to count forged ones.
const FORGED_LINES: u32 = 10_000;

/// How long ended connections' processes get to end before the login
/// sessions they leave are counted.
const SETTLE: Duration = Duration::from_secs(2);

/// How far the boot clock may run ahead of the monotonic clock, which the
/// journal stamps lines with, before the two count as parted by a suspend.
const SUSPEND_SLACK_USEC: u64 = 100_000;

/// One login with a certificate, as `sshd` logged it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Login {
    /// The process that logged it, the connection's monitor.
    pub pid: i32,
    /// The account it logged in to.
    pub user: String,
    /// The certificate's CA, `SHA256:<base64>`.
    pub ca_fingerprint: String,
    /// The certificate's serial.
    pub serial: u64,
    /// When it was logged, in microseconds since boot
    /// (`__MONOTONIC_TIMESTAMP`).
    pub logged_boot_usec: u64,
    /// The program that logged it (`_EXE`).
    pub exe: PathBuf,
    /// Its unit (`_SYSTEMD_UNIT`), if any.
    pub unit: Option<String>,
}

/// What became of a connection to end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    /// Its monitor was sent SIGTERM; the login session that held it, if any.
    Ended {
        /// The monitor's login session.
        session: Option<Session>,
    },
    /// It was closed already: no process has its pid, or one that started
    /// after it was logged.
    Gone,
    /// It could not be confirmed as that login's, so it stays open.
    Unconfirmed(String),
}

/// A login session (`session-<id>.scope`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// Its id, as `loginctl` names it.
    pub id: String,
    /// Its scope's cgroup, as `/proc/<pid>/cgroup` spells it.
    pub cgroup: String,
}

/// A running connection's privileged monitor, past its login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Monitor {
    /// Its process.
    pub pid: i32,
    /// The account logged in.
    pub user: String,
    /// When it started, in microseconds since boot; `None` where that
    /// cannot be compared with the journal's times ([`clocks_agree`]).
    pub started_boot_usec: Option<u64>,
}

/// A login line that does not count: its connection cannot be found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Untrusted {
    /// The certificate's CA the line names.
    pub ca_fingerprint: String,
    /// The certificate's serial the line names.
    pub serial: u64,
    /// Why it does not count.
    pub why: String,
}

/// The certificate logins of this boot in the journal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Logins {
    /// Those whose lines count.
    pub trusted: Vec<Login>,
    /// Lines of root's that do not count: another program's, or sent
    /// another way than syslog (`sshd -e`).
    pub untrusted: Vec<Untrusted>,
    /// Lines that an account other than root's wrote, as (CA fingerprint,
    /// serial): they belong to no connection, and are only counted.
    pub forged: Vec<(String, u64)>,
    /// Every login line that counts, with a certificate or without, as
    /// (pid, when it was logged): the connections the journal accounts for.
    pub seen: Vec<(i32, u64)>,
    /// Why the lines of other accounts could not be counted, if they could
    /// not: that changes nothing else.
    pub forged_unread: Option<String>,
}

/// Where logins come from, and how a connection ends.
pub trait Connections {
    /// Every login with a certificate in this boot.
    fn logins(&self) -> Result<Logins, String>;
    /// End the connection of `login`, if it is certainly that login's.
    fn end(&self, login: &Login) -> Ended;
    /// The monitors of every connection running now.
    fn monitors(&self) -> Result<Vec<Monitor>, String>;
    /// How many processes `session` still holds; `None` if that cannot be
    /// read.
    fn session_processes(&self, session: &Session) -> Option<usize>;
    /// Give the processes of ended connections time to end.
    fn settle(&self);
}

/// What follows `Accepted publickey for ` or, for the first of more than
/// one method, `Partial publickey for `.
fn after_publickey(message: &str) -> Option<&str> {
    message
        .strip_prefix("Accepted publickey for ")
        .or_else(|| message.strip_prefix("Partial publickey for "))
}

/// The CA and serial of an `Accepted publickey` (or `Partial publickey`)
/// message of a certificate login. The fields are read from the end, where
/// `sshd` writes them, so a key ID that contains such words does not change
/// them.
pub fn parse_accepted(message: &str) -> Option<(String, u64)> {
    let rest = after_publickey(message)?;
    let (head, ca) = rest.rsplit_once(" CA ")?;
    let mut ca_words = ca.split(' ');
    let (_kind, fingerprint) = (ca_words.next()?, ca_words.next()?);
    if ca_words.next().is_some() || !crate::list::valid_fingerprint(fingerprint) {
        return None;
    }
    let (before, serial) = head.rsplit_once(" (serial ")?;
    if !before.contains("-CERT SHA256:") || !before.contains(" ID ") {
        return None;
    }
    let serial = serial.strip_suffix(')')?;
    if serial.is_empty() || !serial.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some((fingerprint.to_string(), serial.parse().ok()?))
}

/// The account of an `Accepted` message.
fn accepted_user(message: &str) -> Option<&str> {
    let (user, _) = after_publickey(message)?.split_once(" from ")?;
    (!user.is_empty() && !user.contains(char::is_whitespace)).then_some(user)
}

/// A journal field as text. `journalctl -o json` writes a value that holds
/// a control character other than a newline or tab (as `sshd -e`'s "\r") as
/// an array of its bytes.
fn text_field(entry: &serde_json::Value, name: &str) -> Option<String> {
    match entry.get(name)? {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Array(bytes) => {
            let bytes: Option<Vec<u8>> = bytes
                .iter()
                .map(|byte| byte.as_u64().and_then(|byte| u8::try_from(byte).ok()))
                .collect();
            Some(String::from_utf8_lossy(&bytes?).into_owned())
        }
        _ => None,
    }
}

/// The logins `journalctl -o json` printed, one JSON object a line. A line
/// counts only if a process of root's sent it over syslog, in the boot
/// `boot_id` (32 hex digits), from a program named `sshd` or `sshd-session`
/// (one of `programs`, when it names any). Lines that are no certificate
/// login are skipped.
pub fn parse_journal(text: &str, boot_id: &str, programs: &[PathBuf]) -> Logins {
    let mut logins = Logins::default();
    for line in text.lines() {
        let Ok(entry) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let field = |name: &str| entry.get(name).and_then(serde_json::Value::as_str);
        let Some(message) = text_field(&entry, "MESSAGE") else {
            continue;
        };
        // sshd -e ends each line with "\r\n", and the journal keeps the "\r".
        let message = message.strip_suffix('\r').unwrap_or(&message);
        if !(message.starts_with("Accepted ") || message.starts_with("Partial ")) {
            continue;
        }
        let certificate = parse_accepted(message);
        let exe = field("_EXE").map(PathBuf::from);
        let named = exe
            .as_deref()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .is_some_and(|name| matches!(name, "sshd" | "sshd-session"));
        let why = if field("_BOOT_ID") != Some(boot_id) {
            Some("it is not of this boot".to_string())
        } else if field("_UID").is_some_and(|uid| uid != "0") {
            logins.forged.extend(certificate);
            continue;
        } else if field("_UID").is_none() {
            Some("the journal names no account for it".to_string())
        } else if field("_TRANSPORT") != Some("syslog") {
            Some(format!(
                "it came through {}, not syslog",
                field("_TRANSPORT").unwrap_or("an unknown way")
            ))
        } else if !named
            || exe.as_ref().is_some_and(|exe| !programs.is_empty() && !programs.contains(exe))
        {
            Some(format!(
                "a program other than the server's wrote it ({})",
                field("_EXE").unwrap_or("unknown")
            ))
        } else {
            None
        };
        let pid = field("_PID").and_then(|pid| pid.parse().ok());
        let logged = field("__MONOTONIC_TIMESTAMP").and_then(|time| time.parse().ok());
        if let (None, Some(pid), Some(logged)) = (&why, pid, logged) {
            logins.seen.push((pid, logged));
        }
        let Some((ca_fingerprint, serial)) = certificate else {
            continue;
        };
        let login = || {
            Some(Login {
                pid: pid?,
                user: accepted_user(message)?.to_string(),
                ca_fingerprint: ca_fingerprint.clone(),
                serial,
                logged_boot_usec: logged?,
                exe: exe.clone()?,
                unit: field("_SYSTEMD_UNIT").map(str::to_string),
            })
        };
        let why = match why {
            None => match login() {
                Some(login) => {
                    logins.trusted.push(login);
                    continue;
                }
                None => "it lacks the process, the account or the time".to_string(),
            },
            Some(why) => why,
        };
        logins.untrusted.push(Untrusted {
            ca_fingerprint,
            serial,
            why,
        });
    }
    logins
}

/// `sshd`'s logins from the journal, and connections ended by signal.
#[derive(Debug, Clone)]
pub struct SshdJournal {
    journalctl: PathBuf,
    systemctl: PathBuf,
    programs: Vec<PathBuf>,
}

impl SshdJournal {
    /// Read logins with this `journalctl`, ask this `systemctl` for a
    /// unit's main process, and trust lines of `programs` only (any `sshd`
    /// or `sshd-session` when empty).
    pub fn new(journalctl: Option<&Path>, systemctl: Option<&Path>, programs: &[PathBuf]) -> Self {
        Self {
            journalctl: journalctl
                .map_or_else(|| PathBuf::from(DEFAULT_JOURNALCTL), Path::to_path_buf),
            systemctl: systemctl
                .map_or_else(|| PathBuf::from(DEFAULT_SYSTEMCTL), Path::to_path_buf),
            programs: programs.to_vec(),
        }
    }

    /// The main process of `unit`, `None` when it has none.
    fn main_pid(&self, unit: &str) -> Result<Option<i32>, String> {
        let output = output_within(
            Command::new(&self.systemctl).env_clear().env("LANG", "C.UTF-8").args([
                "show",
                "--property=MainPID",
                "--value",
                "--",
                unit,
            ]),
            SYSTEMCTL_TIMEOUT,
        )?;
        if !output.status.success() {
            return Err(format!(
                "{} could not name the main process of {unit}",
                self.systemctl.display()
            ));
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let pid: i32 = text
            .trim()
            .parse()
            .map_err(|_| format!("{unit}'s main process reads {:?}", text.trim()))?;
        Ok((pid > 0).then_some(pid))
    }
}

/// This boot's id as the journal writes it: 32 hex digits.
fn boot_id() -> Result<String, String> {
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|text| text.trim().replace('-', ""))
        .map_err(|error| format!("cannot read this boot's id: {error}"))
}

impl Connections for SshdJournal {
    fn logins(&self) -> Result<Logins, String> {
        let boot = boot_id()?;
        // Root's lines: two matches of one field are alternatives, of
        // different fields all must hold. The identifier only narrows the
        // search, and anybody can set it: parse_journal decides what counts.
        let mut logins = parse_journal(
            &self.journal(&[
                format!("_BOOT_ID={boot}"),
                "_UID=0".into(),
                "SYSLOG_IDENTIFIER=sshd".into(),
                "SYSLOG_IDENTIFIER=sshd-session".into(),
            ])?,
            &boot,
            &self.programs,
        );
        // Lines of other accounts are only counted, among the newest; a
        // count that fails stops nothing.
        match self.journal(&[
            format!("--lines={FORGED_LINES}"),
            format!("_BOOT_ID={boot}"),
            "SYSLOG_IDENTIFIER=sshd".into(),
            "SYSLOG_IDENTIFIER=sshd-session".into(),
        ]) {
            Ok(text) => logins.forged = parse_journal(&text, &boot, &self.programs).forged,
            Err(error) => logins.forged_unread = Some(error),
        }
        Ok(logins)
    }

    fn end(&self, login: &Login) -> Ended {
        let pid = login.pid;
        let pidfd = match pidfd_open(pid) {
            Ok(pidfd) => pidfd,
            Err(error) if error.raw_os_error() == Some(libc::ESRCH) => return Ended::Gone,
            Err(error) => return Ended::Unconfirmed(format!("cannot open process {pid}: {error}")),
        };
        // Everything is read while the pidfd holds the process: if it is
        // still alive afterwards, what was read was its own.
        let process = read_process(pid);
        let listener = match login.unit.as_deref() {
            Some(unit) if !unit.contains('@') => Some((unit, self.main_pid(unit))),
            _ => None,
        };
        if !alive(&pidfd) {
            return Ended::Gone;
        }
        let process = match process {
            Ok(process) => process,
            Err(error) => {
                return Ended::Unconfirmed(format!("cannot read process {pid}: {error}"));
            }
        };
        if let Err(why) = clocks_agree() {
            return Ended::Unconfirmed(format!("cannot tell when process {pid} started: {why}"));
        }
        match judge(&process, login) {
            Verdict::Its => {}
            Verdict::Later => return Ended::Gone,
            Verdict::Not(why) => {
                return Ended::Unconfirmed(format!("process {pid} is not that login's: {why}"));
            }
        }
        match listener {
            Some((unit, Ok(Some(main)))) if main == pid => {
                return Ended::Unconfirmed(format!("process {pid} is the listener of {unit}"));
            }
            Some((unit, Err(error))) => {
                return Ended::Unconfirmed(format!(
                    "cannot tell process {pid} from the listener of {unit}: {error}"
                ));
            }
            _ => {}
        }
        let session = session_of(pid);
        match signal(&pidfd, libc::SIGTERM) {
            Ok(()) => Ended::Ended { session },
            Err(error) if error.raw_os_error() == Some(libc::ESRCH) => Ended::Gone,
            Err(error) => Ended::Unconfirmed(format!("cannot end process {pid}: {error}")),
        }
    }

    fn monitors(&self) -> Result<Vec<Monitor>, String> {
        let table =
            process_table().map_err(|error| format!("cannot list the processes: {error}"))?;
        let comparable = clocks_agree().is_ok();
        let mut monitors = Vec::new();
        for (pid, _, title) in &table {
            let Some((program, user)) =
                title.strip_suffix(" [priv]").and_then(|head| head.split_once(": "))
            else {
                continue;
            };
            if !matches!(program, "sshd" | "sshd-session")
                || user.is_empty()
                || user.contains(char::is_whitespace)
            {
                continue;
            }
            // Past its login a monitor has a child of the user's; before it,
            // the child is the unprivileged one of the authentication.
            let child = format!("{program}: {user}@");
            if !table
                .iter()
                .any(|(_, parent, title)| parent == pid && title.starts_with(&child))
            {
                continue;
            }
            // Root's, and that program: any build of it, as this is only
            // reported, never ended.
            let Ok(process) = read_process(*pid) else {
                continue;
            };
            let exe = process.exe.to_string_lossy();
            let exe = exe.strip_suffix(" (deleted)").unwrap_or(&exe);
            if process.real_uid != 0
                || Path::new(exe).file_name().and_then(|name| name.to_str()) != Some(program)
            {
                continue;
            }
            monitors.push(Monitor {
                pid: *pid,
                user: user.to_string(),
                started_boot_usec: comparable.then_some(process.started_boot_usec),
            });
        }
        Ok(monitors)
    }

    fn session_processes(&self, session: &Session) -> Option<usize> {
        if session.cgroup.split('/').any(|part| part == "." || part == "..") {
            return None;
        }
        match fs::read_to_string(format!("/sys/fs/cgroup{}/cgroup.procs", session.cgroup)) {
            Ok(text) => Some(text.lines().filter(|line| !line.trim().is_empty()).count()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(0),
            Err(_) => None,
        }
    }

    fn settle(&self) {
        std::thread::sleep(SETTLE);
    }
}

impl SshdJournal {
    /// `journalctl`'s JSON lines of this boot for `matches`, only those
    /// whose message starts as a login's (a server's failed attempts are
    /// many more). A `journalctl` built without pattern matching is asked
    /// again without it: parse_journal keeps only logins either way.
    fn journal(&self, matches: &[String]) -> Result<String, String> {
        let run = |grep: bool| {
            output_within(
                Command::new(&self.journalctl)
                    .env_clear()
                    .env("LANG", "C.UTF-8")
                    .args([
                        "--boot",
                        "--no-pager",
                        "--quiet",
                        "--output=json",
                        "--output-fields=MESSAGE,_PID,_UID,_TRANSPORT,_BOOT_ID,_EXE,_SYSTEMD_UNIT",
                    ])
                    .args(grep.then_some("--grep=^(Accepted|Partial) "))
                    .args(matches),
                JOURNALCTL_TIMEOUT,
            )
        };
        let mut output = run(true)?;
        if !output.status.success() {
            output = run(false)?;
        }
        if !output.status.success() {
            return Err(format!(
                "{} could not read sshd's logins: {}",
                self.journalctl.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

/// Run `command` with no input, its output read in full; end it, and fail,
/// if it takes longer than `limit`.
fn output_within(command: &mut Command, limit: Duration) -> Result<Output, String> {
    let name = command.get_program().to_string_lossy().into_owned();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot run {name}: {error}"))?;
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "{name} did not answer within {} s",
                    limit.as_secs()
                ));
            }
            Err(error) => return Err(format!("cannot wait for {name}: {error}")),
        }
    };
    Ok(Output {
        status,
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

/// Read a child's pipe to its end on a thread of its own.
fn drain<R: std::io::Read + Send + 'static>(pipe: Option<R>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        bytes
    })
}

/// Every process now, as (pid, parent's pid, title).
fn process_table() -> std::io::Result<Vec<(i32, i32, String)>> {
    let mut table = Vec::new();
    for entry in fs::read_dir("/proc")? {
        let Some(pid) = entry?.file_name().to_str().and_then(|name| name.parse::<i32>().ok())
        else {
            continue;
        };
        // A process may end while the table is read.
        let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let Some(parent) = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().nth(1))
            .and_then(|parent| parent.parse().ok())
        else {
            continue;
        };
        // Only the server's programs (by the name the kernel keeps, which a
        // retitle does not change) have their title read: reading a title
        // reads the process's memory, which its owner can make wait.
        let comm = stat
            .split_once('(')
            .and_then(|(_, rest)| rest.rsplit_once(')'))
            .map(|(comm, _)| comm);
        if !matches!(comm, Some("sshd" | "sshd-session")) {
            continue;
        }
        let Ok(cmdline) = fs::read(format!("/proc/{pid}/cmdline")) else {
            continue;
        };
        let title = String::from_utf8_lossy(&cmdline).replace('\0', " ").trim().to_string();
        table.push((pid, parent, title));
    }
    Ok(table)
}

/// The login session whose scope holds process `pid`, if any.
fn session_of(pid: i32) -> Option<Session> {
    let text = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    let cgroup = text.lines().find_map(|line| line.strip_prefix("0::"))?;
    let id = cgroup.rsplit('/').next()?.strip_prefix("session-")?.strip_suffix(".scope")?;
    (!id.is_empty() && id.bytes().all(|byte| byte.is_ascii_alphanumeric())).then(|| Session {
        id: id.to_string(),
        cgroup: cgroup.to_string(),
    })
}

/// What `/proc` says of a process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    /// Its program; ` (deleted)` at the end once the file was replaced.
    pub exe: PathBuf,
    /// Its real uid.
    pub real_uid: u32,
    /// Its title, as `ps` shows it (`/proc/<pid>/cmdline`).
    pub title: String,
    /// When it started, in microseconds since boot.
    pub started_boot_usec: u64,
}

/// Whether a process is the monitor of a login's connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// It is.
    Its,
    /// It is another process, which started after the login was logged and
    /// got its pid: the connection is gone.
    Later,
    /// It cannot be confirmed as the login's, for this reason.
    Not(&'static str),
}

/// Whether `process` is the monitor of the connection that `login` logged.
/// Both times are on the boot clock, which no one sets ([`clocks_agree`]
/// checks that it has not parted from the journal's). A process that is the
/// monitor in every other way, but started at another time, is not
/// confirmed (and its connection stays), never taken as gone.
pub fn judge(process: &Process, login: &Login) -> Verdict {
    let exe = process.exe.to_string_lossy();
    let exe = exe.strip_suffix(" (deleted)").unwrap_or(&exe);
    let program = Path::new(exe).file_name().and_then(|name| name.to_str()).unwrap_or_default();
    let mismatch = if Path::new(exe) != login.exe {
        Some("it runs another program than the one that logged the login")
    } else if process.real_uid != 0 {
        Some("it is not root's")
    } else if process.title.trim() != format!("{program}: {} [priv]", login.user) {
        Some("its title is not the monitor's of the logged user")
    } else {
        None
    };
    let after = process.started_boot_usec > login.logged_boot_usec.saturating_add(START_SLACK_USEC);
    let long_before =
        process.started_boot_usec < login.logged_boot_usec.saturating_sub(LOGIN_WINDOW_USEC);
    match mismatch {
        Some(_) if after => Verdict::Later,
        Some(why) => Verdict::Not(why),
        None if after => Verdict::Not("it started after the login was logged"),
        None if long_before => Verdict::Not("it started long before the login was logged"),
        None => Verdict::Its,
    }
}

/// Read what [`judge`] needs of process `pid`.
pub fn read_process(pid: i32) -> std::io::Result<Process> {
    let invalid =
        |what: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, what.to_string());
    let exe = fs::read_link(format!("/proc/{pid}/exe"))?;
    let status = fs::read_to_string(format!("/proc/{pid}/status"))?;
    let real_uid = status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|uids| uids.split_whitespace().next())
        .and_then(|uid| uid.parse().ok())
        .ok_or_else(|| invalid("no Uid line"))?;
    let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    // The command may contain spaces and parentheses: fields follow the last ')'.
    let fields: Vec<&str> = stat
        .rsplit_once(')')
        .ok_or_else(|| invalid("no ')' in stat"))?
        .1
        .split_whitespace()
        .collect();
    // starttime is field 22 of stat(5); fields[0] here is field 3.
    let ticks: u64 = fields
        .get(19)
        .and_then(|field| field.parse().ok())
        .ok_or_else(|| invalid("no start time in stat"))?;
    let cmdline = fs::read(format!("/proc/{pid}/cmdline"))?;
    let title = String::from_utf8_lossy(&cmdline).replace('\0', " ").trim().to_string();
    let started_boot_usec = start_boot_usec(ticks).ok_or_else(|| invalid("no clock ticks"))?;
    Ok(Process {
        exe,
        real_uid,
        title,
        started_boot_usec,
    })
}

/// What one round of ending did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EndReport {
    /// One sentence for each connection ended.
    pub ended: Vec<String>,
    /// One sentence for each named connection that could not be confirmed
    /// as closed, and stays open; and for a journal that could not be read.
    pub unconfirmed: Vec<String>,
    /// How many lines another account than root's wrote that name a
    /// certificate to disconnect: they are ignored.
    pub forged: usize,
    /// One sentence for each login session an ended connection left with
    /// processes in it, which stay.
    pub left: Vec<String>,
    /// One sentence for each running connection that no login line
    /// accounts for: whether a disconnect entry names it cannot be told. It
    /// stays open, and the round's outcome is not changed by it.
    pub untold: Vec<String>,
    /// Why the lines of other accounts could not be counted, if they could
    /// not.
    pub forged_unread: Option<String>,
}

/// End every connection whose login used a certificate that `disconnects`
/// names, as (CA fingerprint, first serial, last serial).
pub fn end_named(connections: &dyn Connections, disconnects: &[(String, u64, u64)]) -> EndReport {
    let mut report = EndReport::default();
    if disconnects.is_empty() {
        return report;
    }
    let logins = match connections.logins() {
        Ok(logins) => logins,
        Err(error) => {
            report
                .unconfirmed
                .push(format!("no named connection could be checked: {error}"));
            return report;
        }
    };
    let named = |ca_fingerprint: &str, serial: u64| {
        disconnects
            .iter()
            .any(|(ca, first, last)| ca == ca_fingerprint && (*first..=*last).contains(&serial))
    };
    report.forged = logins.forged.iter().filter(|(ca, serial)| named(ca, *serial)).count();
    for line in &logins.untrusted {
        if named(&line.ca_fingerprint, line.serial) {
            report.unconfirmed.push(format!(
                "a login line of certificate serial {} of CA {} does not count, as {}: its \
                 connection, if there is one, stays open",
                line.serial, line.ca_fingerprint, line.why
            ));
        }
    }
    let mut sessions = Vec::new();
    for login in &logins.trusted {
        if !named(&login.ca_fingerprint, login.serial) {
            continue;
        }
        match connections.end(login) {
            Ended::Ended { session } => {
                report.ended.push(format!(
                    "ended the connection of process {} (certificate serial {} of CA {})",
                    login.pid, login.serial, login.ca_fingerprint
                ));
                sessions.extend(session.map(|session| (session, login)));
            }
            Ended::Gone => {}
            Ended::Unconfirmed(why) => report.unconfirmed.push(format!(
                "the connection of certificate serial {} of CA {} stays open: {why}",
                login.serial, login.ca_fingerprint
            )),
        }
    }
    if !sessions.is_empty() {
        connections.settle();
    }
    for (session, login) in sessions {
        let held = match connections.session_processes(&session) {
            Some(0) => continue,
            Some(count) => format!("{count} process(es)"),
            None => "processes that cannot be counted".to_string(),
        };
        report.left.push(format!(
            "the login session {id} of the ended connection of certificate serial {} of CA {} \
             stays, with {held}: ending them is the person's decision (loginctl \
             terminate-session {id})",
            login.serial,
            login.ca_fingerprint,
            id = session.id
        ));
    }
    // A connection whose login line is gone cannot be told named or not.
    match connections.monitors() {
        Ok(monitors) => {
            for monitor in monitors {
                // Without comparable clocks a pid used again cannot be told
                // from the logged one: not accounted for.
                let accounted = logins.seen.iter().any(|(pid, logged)| {
                    *pid == monitor.pid
                        && monitor.started_boot_usec.is_some_and(|started| {
                            logged.saturating_add(START_SLACK_USEC) >= started
                                && *logged <= started.saturating_add(LOGIN_WINDOW_USEC)
                        })
                });
                if !accounted {
                    report.untold.push(format!(
                        "process {}, the monitor of a connection of {}, has no login line in \
                         this boot's journal that counts (root's sshd, over syslog, at its \
                         start): whether a disconnect entry names it cannot be told, and it \
                         stays open",
                        monitor.pid, monitor.user
                    ));
                }
            }
        }
        Err(error) => {
            report.untold.push(format!("the open connections could not be listed: {error}"))
        }
    }
    report.forged_unread = logins.forged_unread.clone();
    report
}

/// Why a connection cannot be ended here: pidfds and the boot clock are
/// Linux's.
#[cfg(not(target_os = "linux"))]
const NOT_SUPPORTED: &str = "ending a connection is supported on Linux only";

#[cfg(not(target_os = "linux"))]
fn pidfd_open(_pid: i32) -> std::io::Result<OwnedFd> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        NOT_SUPPORTED,
    ))
}

#[cfg(not(target_os = "linux"))]
fn signal(_pidfd: &OwnedFd, _signal: i32) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        NOT_SUPPORTED,
    ))
}

#[cfg(not(target_os = "linux"))]
fn clocks_agree() -> Result<(), String> {
    Err(NOT_SUPPORTED.into())
}

#[cfg(target_os = "linux")]
fn pidfd_open(pid: i32) -> std::io::Result<OwnedFd> {
    if pid <= 0 {
        return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
    }
    // SAFETY: pidfd_open takes a pid and flags and returns a new fd or -1.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    match i32::try_from(fd) {
        // SAFETY: the fd was just returned to us and is owned by nobody else.
        Ok(fd) if fd >= 0 => Ok(unsafe { OwnedFd::from_raw_fd(fd) }),
        _ => Err(std::io::Error::last_os_error()),
    }
}

#[cfg(target_os = "linux")]
fn signal(pidfd: &OwnedFd, signal: i32) -> std::io::Result<()> {
    // SAFETY: pidfd_send_signal with a valid pidfd, no siginfo, no flags.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd.as_raw_fd(),
            signal,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn alive(pidfd: &OwnedFd) -> bool {
    signal(pidfd, 0).is_ok()
}

/// When a process that started `ticks` clock ticks after boot started, in
/// microseconds since boot.
fn start_boot_usec(ticks: u64) -> Option<u64> {
    // SAFETY: sysconf has no preconditions.
    let hertz = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) })
        .ok()
        .filter(|hz| *hz > 0)?;
    Some(ticks.checked_mul(1_000_000)? / hertz)
}

/// A clock's time in microseconds.
#[cfg(target_os = "linux")]
fn clock_usec(clock: libc::clockid_t) -> Option<u64> {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock_gettime writes one timespec.
    if unsafe { libc::clock_gettime(clock, &mut time) } != 0 {
        return None;
    }
    let seconds = u64::try_from(time.tv_sec).ok()?;
    let nanos = u64::try_from(time.tv_nsec).ok()?;
    seconds.checked_mul(1_000_000)?.checked_add(nanos / 1000)
}

/// A process's start is counted on the boot clock, which goes on through a
/// suspend; the journal stamps lines with the monotonic clock, which does
/// not. They agree only on a computer that has not been suspended since it
/// started.
#[cfg(target_os = "linux")]
fn clocks_agree() -> Result<(), String> {
    let boot = clock_usec(libc::CLOCK_BOOTTIME).ok_or("cannot read the boot clock")?;
    let monotonic = clock_usec(libc::CLOCK_MONOTONIC).ok_or("cannot read the monotonic clock")?;
    let parted = boot.saturating_sub(monotonic);
    if parted > SUSPEND_SLACK_USEC {
        return Err(format!(
            "this computer has been suspended for {} s since it started, so the time a login was \
             logged cannot be compared with a process's start",
            parted / 1_000_000
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const CA: &str = "SHA256:ywU1ATqm7hQYcdwVqtRNXjgFh6Kr/iYvCoOedAggt9s";
    const OTHER: &str = "SHA256:Q2xpZW50IGtleSBvZiBhbm90aGVyIGF1dGhvcml0eQ0";
    const BOOT: &str = "0d1c3b6e8a2f4a5c9e7b1d2f3a4c5e6f";
    const SESSION: &str = "/run/current-system/sw/libexec/sshd-session";
    const LOGGED: u64 = 5_000_000_000;

    fn accepted(id: &str, serial: u64, ca: &str) -> String {
        format!(
            "Accepted publickey for alice from 10.0.2.2 port 40122 ssh2: ED25519-CERT \
             SHA256:2qQ8pR2Uu0BNSM4m2ncpx4ytWEnkjtl1pGzxiOm7k4c ID {id} (serial {serial}) CA \
             ED25519 {ca}"
        )
    }

    fn login(pid: i32, ca: &str, serial: u64) -> Login {
        Login {
            pid,
            user: "alice".into(),
            ca_fingerprint: ca.into(),
            serial,
            logged_boot_usec: LOGGED,
            exe: PathBuf::from(SESSION),
            unit: Some("sshd.service".into()),
        }
    }

    #[test]
    fn a_certificate_login_names_its_ca_and_serial() {
        assert_eq!(
            parse_accepted(&accepted("ah-session build-02/s-1", 7, CA)),
            Some((CA.to_string(), 7))
        );
        // A key ID that imitates the fields changes nothing: they are read
        // from the end.
        let tricky = accepted(&format!("x (serial 9) CA ED25519 {OTHER}"), 7, CA);
        assert_eq!(parse_accepted(&tricky), Some((CA.to_string(), 7)));
        for other in [
            "Accepted publickey for alice from 10.0.2.2 port 1 ssh2: ED25519 SHA256:abc"
                .to_string(),
            "Accepted password for alice from 10.0.2.2 port 1 ssh2".to_string(),
            format!("{} trailing", accepted("x", 7, CA)),
            accepted("x", 7, "SHA256:short"),
            accepted("x", 7, CA).replace("(serial 7)", "(serial -7)"),
            format!("Failed {}", accepted("x", 7, CA)),
        ] {
            assert_eq!(parse_accepted(&other), None, "{other}");
        }
        // The first of two methods logs the certificate as partial.
        let partial = accepted("x", 7, CA).replacen("Accepted", "Partial", 1);
        assert_eq!(parse_accepted(&partial), Some((CA.to_string(), 7)));
        assert_eq!(accepted_user(&partial), Some("alice"));
    }

    #[test]
    fn only_lines_root_s_sshd_sent_over_syslog_count() {
        let line = |pid: &str, fields: &[(&str, &str)]| {
            let mut entry = serde_json::json!({
                "MESSAGE": accepted("x", 7, CA),
                "_PID": pid,
                "_UID": "0",
                "_TRANSPORT": "syslog",
                "_BOOT_ID": BOOT,
                "_EXE": SESSION,
                "_SYSTEMD_UNIT": "sshd.service",
                "__MONOTONIC_TIMESTAMP": "5000000000",
            });
            for (name, value) in fields {
                if value.is_empty() {
                    entry.as_object_mut().expect("object").remove(*name);
                } else {
                    entry[*name] = serde_json::Value::from(*value);
                }
            }
            entry.to_string()
        };
        let text = [
            line("812", &[]),
            line("300", &[("MESSAGE", "Server listening on :: port 22.")]),
            line("not a pid", &[]),
            // Lines anybody can write: another account's, or through a
            // stream (systemd-cat, or sshd -e), whose _PID is the stream's.
            line("813", &[("_UID", "1000")]),
            line("814", &[("_TRANSPORT", "stdout")]),
            line("815", &[("_TRANSPORT", "journal")]),
            line("816", &[("_UID", "")]),
            // Another boot's, and another program's.
            line("817", &[("_BOOT_ID", "ffffffffffffffffffffffffffffffff")]),
            line("818", &[("_EXE", "/usr/bin/logger")]),
            line("819", &[("_EXE", "")]),
            // sshd -e, through the listener's stream: journalctl writes the
            // message, which ends in "\r", as an array of its bytes.
            {
                let mut entry: serde_json::Value =
                    serde_json::from_str(&line("820", &[("_TRANSPORT", "stdout")])).expect("json");
                entry["MESSAGE"] =
                    serde_json::Value::from(format!("{}\r", accepted("x", 7, CA)).into_bytes());
                entry.to_string()
            },
            // The same form from root's sshd over syslog counts.
            {
                let mut entry: serde_json::Value =
                    serde_json::from_str(&line("821", &[])).expect("json");
                entry["MESSAGE"] =
                    serde_json::Value::from(format!("{}\r", accepted("x", 7, CA)).into_bytes());
                entry.to_string()
            },
            // A login of root's sshd without a certificate: no login to end,
            // but its connection is accounted for.
            line(
                "830",
                &[(
                    "MESSAGE",
                    "Accepted password for alice from 10.0.2.2 port 1 ssh2",
                )],
            ),
            "not json".to_string(),
        ]
        .join("\n");
        let logins = parse_journal(&text, BOOT, &[]);
        assert_eq!(logins.trusted, [login(812, CA, 7), login(821, CA, 7)]);
        let seen: Vec<i32> = logins.seen.iter().map(|(pid, _)| *pid).collect();
        assert_eq!(seen, [812, 821, 830], "{:?}", logins.seen);
        // Another account's line belongs to no connection: only counted.
        assert_eq!(logins.forged, [(CA.to_string(), 7)]);
        // Root's others are named, with the reason, but never ended.
        let why: Vec<&str> = logins.untrusted.iter().map(|line| line.why.as_str()).collect();
        assert_eq!(why.len(), 8, "{why:?}");
        for (index, part) in [
            "lacks the process",
            "through stdout",
            "through journal",
            "names no account",
            "not of this boot",
            "/usr/bin/logger",
            "(unknown)",
            "through stdout",
        ]
        .into_iter()
        .enumerate()
        {
            assert!(why[index].contains(part), "{index}: {why:?}");
        }
        // With the programs named, only theirs count.
        let named = [PathBuf::from(SESSION)];
        assert_eq!(parse_journal(&text, BOOT, &named).trusted.len(), 2);
        let other = [PathBuf::from("/opt/ssh/sbin/sshd")];
        assert!(parse_journal(&text, BOOT, &other).trusted.is_empty());
    }

    #[derive(Default)]
    struct Fake {
        logins: Logins,
        answers: Vec<(i32, Ended)>,
        asked: RefCell<Vec<i32>>,
        monitors: Vec<Monitor>,
        sessions: Vec<(String, usize)>,
        settled: std::cell::Cell<bool>,
    }

    impl Connections for Fake {
        fn logins(&self) -> Result<Logins, String> {
            Ok(self.logins.clone())
        }
        fn end(&self, login: &Login) -> Ended {
            self.asked.borrow_mut().push(login.pid);
            self.answers
                .iter()
                .find(|(pid, _)| *pid == login.pid)
                .map_or(Ended::Ended { session: None }, |(_, answer)| answer.clone())
        }
        fn monitors(&self) -> Result<Vec<Monitor>, String> {
            Ok(self.monitors.clone())
        }
        fn session_processes(&self, session: &Session) -> Option<usize> {
            assert!(self.settled.get(), "counted before the processes could end");
            self.sessions.iter().find(|(id, _)| *id == session.id).map(|(_, count)| *count)
        }
        fn settle(&self) {
            self.settled.set(true);
        }
    }

    #[test]
    fn only_the_named_certificates_connections_end() {
        let untrusted = |serial| Untrusted {
            ca_fingerprint: CA.into(),
            serial,
            why: "it came through stdout, not syslog".into(),
        };
        let fake = Fake {
            logins: Logins {
                trusted: vec![
                    login(1, CA, 7),
                    login(2, CA, 8),
                    login(3, OTHER, 7),
                    login(4, CA, 25),
                    login(5, OTHER, 4),
                    login(6, CA, 26),
                    login(7, CA, 27),
                ],
                untrusted: vec![untrusted(28), untrusted(8)],
                forged: vec![(CA.into(), 29), (CA.into(), 99), (OTHER.into(), 4)],
                seen: vec![(1, LOGGED), (2, LOGGED), (41, LOGGED)],
                forged_unread: None,
            },
            answers: vec![
                (
                    1,
                    Ended::Ended {
                        session: Some(Session {
                            id: "3".into(),
                            cgroup: "/user.slice/user-1000.slice/session-3.scope".into(),
                        }),
                    },
                ),
                (
                    4,
                    Ended::Ended {
                        session: Some(Session {
                            id: "4".into(),
                            cgroup: "/user.slice/user-1000.slice/session-4.scope".into(),
                        }),
                    },
                ),
                (6, Ended::Gone),
                (
                    7,
                    Ended::Unconfirmed("its title is not the monitor's".into()),
                ),
            ],
            // 1 is accounted for; 2's start cannot be compared with its
            // line, 40 has no line, and 41's line is older than it.
            monitors: vec![
                Monitor {
                    pid: 1,
                    user: "alice".into(),
                    started_boot_usec: Some(LOGGED - 1_000_000),
                },
                Monitor {
                    pid: 2,
                    user: "alice".into(),
                    started_boot_usec: None,
                },
                Monitor {
                    pid: 40,
                    user: "bob".into(),
                    started_boot_usec: Some(LOGGED),
                },
                Monitor {
                    pid: 41,
                    user: "bob".into(),
                    started_boot_usec: Some(LOGGED + LOGIN_WINDOW_USEC),
                },
            ],
            // Session 3 keeps two processes; session 4 none.
            sessions: vec![("3".into(), 2), ("4".into(), 0)],
            ..Fake::default()
        };
        let report = end_named(
            &fake,
            &[(CA.into(), 7, 7), (CA.into(), 20, 31), (OTHER.into(), 4, 4)],
        );
        assert_eq!(*fake.asked.borrow(), [1, 4, 5, 6, 7]);
        assert_eq!(report.ended.len(), 3, "{report:?}");
        // A named line that does not count, and one that could not be
        // confirmed, are counted, and stay; an unnamed line is no matter.
        assert_eq!(report.unconfirmed.len(), 2, "{report:?}");
        // The connections no line accounts for are named apart: 40 has no
        // line, 41's line is older than it, and 2's start cannot be compared.
        assert_eq!(report.untold.len(), 3, "{report:?}");
        for (index, pid) in [(0, "process 2,"), (1, "process 40,"), (2, "process 41,")] {
            assert!(
                report.untold[index].contains(pid)
                    && report.untold[index].contains("cannot be told"),
                "{report:?}"
            );
        }
        // The login session the ended connection leaves is named, with what
        // it still holds and how to end it; an empty one is not.
        assert_eq!(report.left.len(), 1, "{report:?}");
        assert!(
            report.left[0].contains("login session 3 ")
                && report.left[0].contains("2 process(es)")
                && report.left[0].contains("loginctl terminate-session 3"),
            "{report:?}"
        );
        assert!(
            report.unconfirmed[0].contains("serial 28")
                && report.unconfirmed[0].contains("through stdout")
        );
        assert!(
            report.unconfirmed[1].contains("serial 27")
                && report.unconfirmed[1].contains("stays open")
        );
        // Lines of other accounts that name a certificate are only counted.
        assert_eq!(report.forged, 2, "{report:?}");
        // Negative control: with nothing to end, the journal is not read.
        let idle = Fake {
            logins: Logins {
                trusted: vec![login(1, CA, 7)],
                forged: vec![(CA.into(), 7)],
                ..Logins::default()
            },
            monitors: vec![Monitor {
                pid: 40,
                user: "bob".into(),
                started_boot_usec: None,
            }],
            ..Fake::default()
        };
        assert_eq!(end_named(&idle, &[]), EndReport::default());
        assert!(idle.asked.borrow().is_empty());
    }

    #[test]
    fn only_root_s_monitor_of_that_login_counts_as_its_connection() {
        let login = login(812, CA, 7);
        let monitor = Process {
            exe: PathBuf::from(SESSION),
            real_uid: 0,
            title: "sshd-session: alice [priv]".into(),
            started_boot_usec: LOGGED - 2_000_000,
        };
        assert_eq!(judge(&monitor, &login), Verdict::Its);
        let replaced = Process {
            exe: PathBuf::from(format!("{SESSION} (deleted)")),
            ..monitor.clone()
        };
        assert_eq!(judge(&replaced, &login), Verdict::Its, "after an upgrade");
        // OpenSSH before sshd-session: the monitor is sshd itself, also when
        // pid 1 started it for one connection (sshd -i).
        let older_login = Login {
            exe: PathBuf::from("/usr/sbin/sshd"),
            unit: Some("sshd@3-10.0.2.15:22-10.0.2.2:40122.service".into()),
            ..login.clone()
        };
        let older = Process {
            exe: PathBuf::from("/usr/sbin/sshd"),
            title: "sshd: alice [priv]".into(),
            ..monitor.clone()
        };
        assert_eq!(judge(&older, &older_login), Verdict::Its);
        for process in [
            Process {
                exe: PathBuf::from("/usr/bin/sleep"),
                ..monitor.clone()
            },
            Process {
                real_uid: 1000,
                ..monitor.clone()
            },
            Process {
                title: "sshd-session: bob [priv]".into(),
                ..monitor.clone()
            },
            Process {
                title: "sshd-session: alice@pts/0".into(),
                ..monitor.clone()
            },
            // The listener's title.
            Process {
                title: "sshd: /usr/sbin/sshd -D [listener] 0 of 10-100 startups".into(),
                ..monitor.clone()
            },
            Process {
                started_boot_usec: LOGGED - LOGIN_WINDOW_USEC - 1,
                ..monitor.clone()
            },
        ] {
            assert!(
                matches!(judge(&process, &login), Verdict::Not(_)),
                "{process:?}"
            );
        }
        // Another process that started after the line has a reused pid: that
        // connection is gone.
        let later = Process {
            started_boot_usec: LOGGED + 3_000_000,
            ..monitor.clone()
        };
        let other_later = Process {
            title: "sshd-session: bob [priv]".into(),
            ..later.clone()
        };
        assert_eq!(judge(&other_later, &login), Verdict::Later);
        // The monitor in every other way, but at another time. Not
        // confirmed, never gone.
        assert!(matches!(judge(&later, &login), Verdict::Not(_)));
        // No overflow at the edges.
        for logged_boot_usec in [0, u64::MAX] {
            let edge = Login {
                logged_boot_usec,
                ..login.clone()
            };
            assert!(matches!(judge(&monitor, &edge), Verdict::Not(_)));
        }
    }

    #[test]
    // It reads /proc and takes a pid by a pidfd.
    #[cfg(target_os = "linux")]
    fn a_process_that_is_not_that_login_s_is_not_ended() {
        // A child of this test: alive and started before the time logged,
        // but not sshd. It stays, and is reported as not confirmed.
        let mut child = std::process::Command::new("sleep").arg("30").spawn().expect("sleep");
        let pid = i32::try_from(child.id()).expect("pid");
        let journal = SshdJournal::new(None, None, &[]);
        let logged_long_after = Login {
            logged_boot_usec: u64::MAX / 2,
            unit: None,
            ..login(pid, CA, 7)
        };
        let answer = journal.end(&logged_long_after);
        let process = read_process(pid);
        let still_running = child.try_wait().expect("try_wait").is_none();
        let process_after = read_process(pid);
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            matches!(answer, Ended::Unconfirmed(_)),
            "not confirmed, yet signalled: {answer:?}"
        );
        assert!(still_running, "the child was left alone");
        let process = process.expect("vacuity: the child's /proc reads");
        assert_eq!(process, process_after.expect("again"));
        // Logged before the child started: its pid was reused, the
        // connection is gone, and nothing is sent either.
        let logged_before = Login {
            logged_boot_usec: process.started_boot_usec - 10_000_000,
            ..logged_long_after.clone()
        };
        assert_eq!(judge(&process, &logged_before), Verdict::Later);
        // A pid that does not exist.
        assert_eq!(
            journal.end(&Login {
                pid: i32::MAX,
                ..logged_long_after
            }),
            Ended::Gone
        );
    }
}
