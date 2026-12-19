// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The person's confirmation on Linux: polkit, asking for the user's own
//! password (`auth_self`) in the authentication agent of their graphical
//! session.
//!
//! The daemon calls `org.freedesktop.PolicyKit1.Authority.CheckAuthorization`
//! on the system bus with the action [`APPROVAL_ACTION_ID`] and the flag
//! `AllowUserInteraction`
//! (<https://www.freedesktop.org/software/polkit/docs/latest/eggdbus-interface-org.freedesktop.PolicyKit1.Authority.html#eggdbus-method-org.freedesktop.PolicyKit1.Authority.CheckAuthorization>).
//! The action's policy (`packaging/linux/polkit/org.agentharbor.approval.policy`)
//! says `auth_self` and never `_keep`, so polkit asks every time, through the
//! authentication agent registered for the session, and verifies the password
//! with PAM in its own setuid helper; the daemon never sees the password.
//!
//! The subject is the user's graphical logind session: the daemon's own session
//! when it runs in one, otherwise the user's display session (`Display` of
//! `org.freedesktop.login1.User`,
//! <https://www.freedesktop.org/software/systemd/man/latest/org.freedesktop.login1.html>),
//! since a daemon started by the user's service manager belongs to no session
//! and polkit finds the agent by session. Without a session the daemon's own
//! process is the subject.
//!
//! A prompt the daemon stops waiting for (it timed out, or the request that
//! asked went away) is withdrawn with `CancelCheckAuthorization` on the same
//! bus connection that asked, as polkit requires, so no dialog is left on the
//! person's screen whose answer nobody reads ([`PolkitUserPresence`]).
//!
//! Strength. The polkit agent's dialog belongs to the session's compositor. On
//! Wayland another client cannot read or type into it. On X11 another
//! same-user process could in principle drive it, the weaker evidence
//! `specs/Sensitive-Store-Key-Custody.md` § Tier 1 records for Linux. An agent
//! in its sandbox reaches neither the session bus nor the display. The dialog
//! shows the action's fixed message, not the request: the request is named in
//! the WebUI or desktop app that asked.
//!
//! The action must be installed (`/usr/share/polkit-1/actions/`); until it is,
//! [`PolkitPresence::availability`] reports the host unavailable, and a
//! deployment that cannot confirm the person does not meet APR-AREQ6.
//!
//! Every D-Bus call is zbus's async API on tokio (the crate enables zbus's
//! `tokio` feature, as the daemon's dependency graph already does). zbus's
//! blocking API is not used: with that feature it runs one shared
//! current-thread runtime of its own, so a blocking call on an async worker
//! panics ("Cannot start a runtime from within a runtime"), and a prompt held
//! open on one thread stalls every other thread's blocking call behind it.
//! The prompt runs on the caller's runtime; the availability check, which the
//! [`UserPresence`] trait makes synchronous, runs on a thread and runtime of
//! its own.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use zbus::Connection;
use zbus::zvariant::{OwnedObjectPath, Value};

use super::{Availability, PROMPT_TIMEOUT, PresenceError, PresenceOutcome, UserPresence};

/// The polkit action an approval request's person credential is confirmed
/// with.
pub const APPROVAL_ACTION_ID: &str = "org.agentharbor.approval.confirm-person";

const POLKIT: &str = "org.freedesktop.PolicyKit1";
const POLKIT_PATH: &str = "/org/freedesktop/PolicyKit1/Authority";
const POLKIT_AUTHORITY: &str = "org.freedesktop.PolicyKit1.Authority";
const LOGIN1: &str = "org.freedesktop.login1";
const LOGIN1_PATH: &str = "/org/freedesktop/login1";
const LOGIN1_MANAGER: &str = "org.freedesktop.login1.Manager";

/// `CheckAuthorizationFlags.AllowUserInteraction`.
const ALLOW_USER_INTERACTION: u32 = 1;

/// How long an availability answer is reused: the trait promises a check cheap
/// enough to make per request, and each one is a handful of system-bus calls.
const AVAILABILITY_TTL: Duration = Duration::from_secs(10);

/// The subject polkit authorizes.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Subject {
    Session(String),
    Process { pid: u32, start_time: u64, uid: u32 },
}

/// polkit's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Answer {
    authorized: bool,
    challenge: bool,
}

/// Where polkit and logind are reached.
#[derive(Debug, Clone)]
enum Bus {
    /// The system bus, as in every deployment.
    System,
    /// The address of a private bus a unit test serves a stand-in polkit on.
    #[cfg(test)]
    Given(String),
}

/// polkit as the person's confirmation (see the module documentation).
#[derive(Debug, Clone)]
pub struct PolkitPresence {
    action_id: String,
    bus: Bus,
}

impl Default for PolkitPresence {
    fn default() -> Self {
        Self::new()
    }
}

impl PolkitPresence {
    /// Confirm with [`APPROVAL_ACTION_ID`].
    pub fn new() -> Self {
        Self::with_action(APPROVAL_ACTION_ID)
    }

    /// Confirm with another action (a test names one that is not installed).
    pub fn with_action(action_id: &str) -> Self {
        Self {
            action_id: action_id.to_string(),
            bus: Bus::System,
        }
    }

    /// A new connection to the bus: polkit tells callers apart by connection,
    /// so a check and its cancellation share one.
    async fn connect(&self) -> Result<Connection, String> {
        match &self.bus {
            Bus::System => Connection::system()
                .await
                .map_err(|error| format!("the system bus is unreachable: {error}")),
            #[cfg(test)]
            Bus::Given(address) => match zbus::ConnectionBuilder::address(address.as_str()) {
                Ok(builder) => builder
                    .build()
                    .await
                    .map_err(|error| format!("the test bus is unreachable: {error}")),
                Err(error) => Err(format!("the test bus address is invalid: {error}")),
            },
        }
    }

    /// Whether the system bus, polkit and the action are there: a check
    /// without interaction must answer (authorized or with a challenge), not
    /// fail with "not registered".
    pub async fn availability(&self) -> Availability {
        let answer = match self.connect().await {
            Ok(bus) => self.check_on(&bus, false, "").await,
            Err(why) => Err(why),
        };
        match answer {
            Ok(Answer {
                authorized: true, ..
            }) => Availability::Unavailable(format!(
                "the polkit action {} is granted without asking; its policy must say auth_self",
                self.action_id
            )),
            Ok(Answer {
                challenge: true, ..
            }) => Availability::Available,
            Ok(_) => Availability::Unavailable(format!(
                "polkit refuses the action {} for this user; its policy must say auth_self",
                self.action_id
            )),
            Err(why) => Availability::Unavailable(why),
        }
    }

    /// Ask polkit, letting its agent prompt for the user's password, and wait
    /// for the answer (polkit's own timeout applies). [`PolkitUserPresence`]
    /// is the form a server uses: bounded, and withdrawn when abandoned.
    pub async fn confirm(&self, _reason: &str) -> Result<PresenceOutcome, PresenceError> {
        let bus = self.connect().await.map_err(PresenceError::Unavailable)?;
        self.confirm_on(&bus, "").await
    }

    /// Ask polkit to authenticate the person for this action with process
    /// `pid` (started at `start_time`, polkit's clock-tick count, running as
    /// `uid`) as the subject, letting its agent prompt, and wait for the
    /// answer. The key-custody broker asks this about the approval
    /// front-end whose decision it signs (`specs/Interactive-Login-Requests.md`
    /// APR-AREQ14); polkit finds that process's session agent, or its text
    /// agent on its terminal.
    pub async fn confirm_process(
        &self,
        pid: u32,
        start_time: u64,
        uid: u32,
    ) -> Result<PresenceOutcome, PresenceError> {
        let bus = self.connect().await.map_err(PresenceError::Unavailable)?;
        let subject = Subject::Process {
            pid,
            start_time,
            uid,
        };
        match self.check_subject_on(&bus, &subject, true, "").await {
            Ok(Answer {
                authorized: true, ..
            }) => Ok(PresenceOutcome::Confirmed),
            Ok(_) => Ok(PresenceOutcome::Declined(
                "polkit did not authenticate the person (cancelled, wrong password or no agent)"
                    .to_string(),
            )),
            Err(why) => Err(PresenceError::Unavailable(why)),
        }
    }

    /// [`Self::confirm`] over `bus`, under `cancellation_id` (empty: not
    /// cancellable), so that [`cancel`] on the same connection withdraws it.
    async fn confirm_on(
        &self,
        bus: &Connection,
        cancellation_id: &str,
    ) -> Result<PresenceOutcome, PresenceError> {
        // polkit shows the action's own message: `polkit.message` in the
        // details is honoured only for callers polkit trusts to set it, and a
        // message the daemon set would be no more trustworthy to the person
        // than the action's. The request is named in the WebUI that asked.
        match self.check_on(bus, true, cancellation_id).await {
            Ok(Answer {
                authorized: true, ..
            }) => Ok(PresenceOutcome::Confirmed),
            Ok(_) => Ok(PresenceOutcome::Declined(
                "polkit did not confirm the user (cancelled, wrong password or no agent)"
                    .to_string(),
            )),
            Err(why) => Err(PresenceError::Unavailable(why)),
        }
    }

    async fn check_on(
        &self,
        bus: &Connection,
        interactive: bool,
        cancellation_id: &str,
    ) -> Result<Answer, String> {
        let subject = subject(bus).await?;
        self.check_subject_on(bus, &subject, interactive, cancellation_id).await
    }

    async fn check_subject_on(
        &self,
        bus: &Connection,
        subject: &Subject,
        interactive: bool,
        cancellation_id: &str,
    ) -> Result<Answer, String> {
        let (kind, details) = subject_dbus(subject);
        let empty: HashMap<&str, &str> = HashMap::new();
        let reply = bus
            .call_method(
                Some(POLKIT),
                POLKIT_PATH,
                Some(POLKIT_AUTHORITY),
                "CheckAuthorization",
                &(
                    (kind, details),
                    self.action_id.as_str(),
                    empty,
                    if interactive {
                        ALLOW_USER_INTERACTION
                    } else {
                        0
                    },
                    cancellation_id,
                ),
            )
            .await
            .map_err(|error| format!("polkit: {error}"))?;
        let (authorized, challenge, _details): (bool, bool, HashMap<String, String>) =
            reply.body().map_err(|error| format!("polkit's answer is malformed: {error}"))?;
        Ok(Answer {
            authorized,
            challenge,
        })
    }
}

/// Withdraw the check made under `cancellation_id` on `bus` (polkit accepts the
/// cancellation only from the connection that made the check). Best effort:
/// a check that already ended answers an error, which says nothing new.
async fn cancel(bus: &Connection, cancellation_id: &str) {
    let _ = bus
        .call_method(
            Some(POLKIT),
            POLKIT_PATH,
            Some(POLKIT_AUTHORITY),
            "CancelCheckAuthorization",
            &(cancellation_id,),
        )
        .await;
}

/// A cancellation id unique within this process, as polkit requires of one
/// caller's concurrent checks.
fn next_cancellation_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!(
        "ah-approval-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// Withdraws a pending polkit check when dropped while armed: the daemon
/// stopped waiting (timeout, or the future that asked was dropped). The
/// cancellation is sent from a task on the runtime the connection lives on.
struct CancelOnDrop {
    pending: Option<(Connection, String)>,
}

impl CancelOnDrop {
    fn disarm(&mut self) {
        self.pending = None;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some((bus, cancellation_id)) = self.pending.take() {
            // The guard lives inside `PolkitUserPresence::confirm`, a future
            // polled (and so dropped) on a tokio runtime. Outside one the
            // connection's tasks no longer run (the runtime it lived on is
            // gone), so nothing can be sent; polkit drops the check when the
            // connection closes.
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move { cancel(&bus, &cancellation_id).await });
            }
        }
    }
}

/// polkit as a [`UserPresence`], one prompt at a time, bounded by
/// [`PROMPT_TIMEOUT`], and withdrawn when the daemon stops waiting for it (see
/// the module documentation).
#[derive(Debug)]
pub struct PolkitUserPresence {
    polkit: PolkitPresence,
    prompt: tokio::sync::Mutex<()>,
    timeout: Duration,
    availability: Mutex<Option<(Instant, Availability)>>,
}

impl Default for PolkitUserPresence {
    fn default() -> Self {
        Self::new(PolkitPresence::new())
    }
}

impl PolkitUserPresence {
    /// Confirm through `polkit`, waiting at most [`PROMPT_TIMEOUT`] for the
    /// person.
    pub fn new(polkit: PolkitPresence) -> Self {
        Self::with_timeout(polkit, PROMPT_TIMEOUT)
    }

    fn with_timeout(polkit: PolkitPresence, timeout: Duration) -> Self {
        Self {
            polkit,
            prompt: tokio::sync::Mutex::new(()),
            timeout,
            availability: Mutex::new(None),
        }
    }
}

/// Run `polkit`'s availability check on a thread and a runtime of its own:
/// the caller is usually an async handler, which may not block on a runtime.
fn availability_on_own_thread(polkit: PolkitPresence) -> Availability {
    std::thread::Builder::new()
        .name("polkit-availability".to_string())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| format!("cannot start the polkit check: {error}"))?;
            Ok(runtime.block_on(polkit.availability()))
        })
        .map_err(|error| format!("cannot start the polkit check: {error}"))
        .and_then(|handle| {
            handle.join().unwrap_or_else(|_| Err("the polkit check panicked".to_string()))
        })
        .unwrap_or_else(Availability::Unavailable)
}

#[async_trait::async_trait]
impl UserPresence for PolkitUserPresence {
    fn availability(&self) -> Availability {
        if let Ok(cached) = self.availability.lock() {
            if let Some((at, answer)) = cached.as_ref() {
                if at.elapsed() < AVAILABILITY_TTL {
                    return answer.clone();
                }
            }
        }
        let answer = availability_on_own_thread(self.polkit.clone());
        if let Ok(mut cached) = self.availability.lock() {
            *cached = Some((Instant::now(), answer.clone()));
        }
        answer
    }

    async fn confirm(&self, _reason: &str) -> Result<PresenceOutcome, PresenceError> {
        let _one_prompt_at_a_time = self.prompt.lock().await;
        let bus = self.polkit.connect().await.map_err(PresenceError::Unavailable)?;
        let cancellation_id = next_cancellation_id();
        // Armed until polkit answers: a timeout below, or this future being
        // dropped (the HTTP request that asked went away), withdraws the
        // dialog instead of leaving it on the person's screen.
        let mut withdraw = CancelOnDrop {
            pending: Some((bus.clone(), cancellation_id.clone())),
        };
        match tokio::time::timeout(self.timeout, self.polkit.confirm_on(&bus, &cancellation_id))
            .await
        {
            Ok(answer) => {
                withdraw.disarm();
                answer
            }
            Err(_) => Ok(PresenceOutcome::Declined(
                "the prompt was not answered in time".to_string(),
            )),
        }
    }
}

fn subject_dbus(subject: &Subject) -> (&'static str, HashMap<&'static str, Value<'_>>) {
    let mut details = HashMap::new();
    match subject {
        Subject::Session(id) => {
            details.insert("session-id", Value::from(id.as_str()));
            ("unix-session", details)
        }
        Subject::Process {
            pid,
            start_time,
            uid,
        } => {
            details.insert("pid", Value::from(*pid));
            details.insert("start-time", Value::from(*start_time));
            // polkit's unix-process subject takes the uid as int32.
            details.insert("uid", Value::from(*uid as i32));
            ("unix-process", details)
        }
    }
}

/// The user's graphical session, else this process.
async fn subject(bus: &Connection) -> Result<Subject, String> {
    let session = match own_session(bus).await {
        Some(id) => Some(id),
        None => display_session(bus).await,
    };
    if let Some(id) = session {
        return Ok(Subject::Session(id));
    }
    let stat = std::fs::read_to_string("/proc/self/stat")
        .map_err(|error| format!("cannot read this process's start time: {error}"))?;
    let start_time = start_time_from_stat(&stat)
        .ok_or_else(|| "this process's start time is unreadable".to_string())?;
    Ok(Subject::Process {
        pid: std::process::id(),
        start_time,
        uid: current_uid(),
    })
}

#[allow(unsafe_code)]
fn current_uid() -> u32 {
    // SAFETY: `getuid(2)` has no preconditions and always succeeds.
    unsafe { libc::getuid() }
}

async fn session_id(bus: &Connection, path: &OwnedObjectPath) -> Option<String> {
    let reply = bus
        .call_method(
            Some(LOGIN1),
            path.as_str(),
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.freedesktop.login1.Session", "Id"),
        )
        .await
        .ok()?;
    let value: zbus::zvariant::OwnedValue = reply.body().ok()?;
    String::try_from(value).ok().filter(|id| !id.is_empty())
}

async fn own_session(bus: &Connection) -> Option<String> {
    let reply = bus
        .call_method(
            Some(LOGIN1),
            LOGIN1_PATH,
            Some(LOGIN1_MANAGER),
            "GetSessionByPID",
            &(std::process::id(),),
        )
        .await
        .ok()?;
    let path: OwnedObjectPath = reply.body().ok()?;
    session_id(bus, &path).await
}

async fn display_session(bus: &Connection) -> Option<String> {
    let reply = bus
        .call_method(
            Some(LOGIN1),
            LOGIN1_PATH,
            Some(LOGIN1_MANAGER),
            "GetUser",
            &(current_uid(),),
        )
        .await
        .ok()?;
    let user: OwnedObjectPath = reply.body().ok()?;
    let reply = bus
        .call_method(
            Some(LOGIN1),
            user.as_str(),
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.freedesktop.login1.User", "Display"),
        )
        .await
        .ok()?;
    let value: zbus::zvariant::OwnedValue = reply.body().ok()?;
    let (id, _path): (String, OwnedObjectPath) = value.try_into().ok()?;
    Some(id).filter(|id| !id.is_empty())
}

/// Field 22 of `/proc/<pid>/stat` (`starttime`, in clock ticks since boot),
/// read after the closing parenthesis of the command name, which may itself
/// hold spaces and parentheses (proc(5)).
fn start_time_from_stat(stat: &str) -> Option<u64> {
    let after_name = &stat[stat.rfind(')')? + 1..];
    // Fields after the name start at field 3 (state); starttime is field 22.
    after_name.split_whitespace().nth(22 - 3)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_start_time_is_read_past_a_name_with_spaces_and_parentheses() {
        let stat = "4242 (ah (a b)) S 1 4242 4242 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 3 0 987654 \
                    1000 10 18446744073709551615";
        assert_eq!(start_time_from_stat(stat), Some(987654));
        assert_eq!(start_time_from_stat("4242 (short) S 1"), None);
        let own = std::fs::read_to_string("/proc/self/stat").unwrap();
        assert!(start_time_from_stat(&own).is_some_and(|ticks| ticks > 0));
    }

    #[test]
    fn a_process_subject_carries_pid_start_time_and_uid() {
        let (kind, details) = subject_dbus(&Subject::Process {
            pid: 7,
            start_time: 9,
            uid: 1000,
        });
        assert_eq!(kind, "unix-process");
        assert_eq!(details.get("pid"), Some(&Value::from(7u32)));
        assert_eq!(details.get("start-time"), Some(&Value::from(9u64)));
        assert_eq!(details.get("uid"), Some(&Value::from(1000i32)));
        let session = Subject::Session("c2".into());
        let (kind, details) = subject_dbus(&session);
        assert_eq!(kind, "unix-session");
        assert_eq!(details.get("session-id"), Some(&Value::from("c2")));
    }

    /// The policy the Linux packages install declares exactly the action this
    /// module asks for, and asks for the user's own password every time
    /// (`auth_self`, never a `_keep` variant that would let a later check pass
    /// without the person).
    #[test]
    fn the_packaged_policy_declares_the_action_and_always_asks() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../packaging/linux/polkit/org.agentharbor.approval.policy"
        );
        let policy = std::fs::read_to_string(path).expect("the packaged polkit policy");
        assert!(
            policy.contains(&format!(r#"<action id="{APPROVAL_ACTION_ID}">"#)),
            "{policy}"
        );
        for kind in ["allow_any", "allow_inactive", "allow_active"] {
            assert!(
                policy.contains(&format!("<{kind}>auth_self</{kind}>")),
                "{kind} must be auth_self: {policy}"
            );
        }
        assert!(!policy.contains("_keep<"), "{policy}");
    }

    /// Against the host's real system bus: an action nobody installed is never
    /// available and never confirms. (Without a system bus or polkit the answer
    /// is the same, for that reason.)
    #[tokio::test]
    async fn an_action_that_is_not_installed_is_unavailable_and_never_confirms() {
        let presence = PolkitPresence::with_action("org.agentharbor.test.not-installed-7f3a9c");
        let availability = presence.availability().await;
        assert!(!availability.is_available(), "{availability:?}");
        // Interaction would show nothing for an unregistered action: polkit
        // refuses before asking an agent.
        let outcome = presence.confirm("test").await;
        assert!(
            !matches!(outcome, Ok(PresenceOutcome::Confirmed)),
            "{outcome:?}"
        );
    }

    // -----------------------------------------------------------------------
    // A stand-in polkit on a private bus

    /// One call the stand-in polkit received, with the unique bus name of the
    /// connection that made it.
    #[derive(Debug, Clone, PartialEq)]
    enum Call {
        Check {
            sender: String,
            subject_kind: String,
            pid: Option<u32>,
            action: String,
            flags: u32,
            cancellation_id: String,
        },
        Cancel {
            sender: String,
            cancellation_id: String,
        },
    }

    /// How the stand-in answers `CheckAuthorization`.
    #[derive(Debug, Clone, Copy)]
    enum Reply {
        /// `(authorized, challenge)` at once.
        Answer(bool, bool),
        /// An interactive check is held until it is cancelled (a prompt
        /// nobody answers); a check without interaction answers that it would
        /// ask.
        Hang,
    }

    /// A private `dbus-daemon` (the Linux dev shell provides it through
    /// `pkgs.dbus`) on which a stand-in owns `org.freedesktop.PolicyKit1`, and
    /// nothing owns logind, so the subject is this process: the real wire
    /// format and the real bus semantics (each connection its own unique name,
    /// by which polkit tells callers apart), without the host's polkit. The
    /// stand-in runs on a thread and runtime of its own, as polkitd is a
    /// process of its own.
    struct FakePolkit {
        address: String,
        calls: std::sync::Arc<Mutex<Vec<Call>>>,
        daemon: std::process::Child,
        _dir: tempfile::TempDir,
    }

    impl Drop for FakePolkit {
        fn drop(&mut self) {
            let _ = self.daemon.kill();
            let _ = self.daemon.wait();
        }
    }

    impl FakePolkit {
        fn start(reply: Reply) -> Self {
            use std::io::BufRead;
            let dir = tempfile::tempdir().expect("a directory for the private bus");
            let config = dir.path().join("bus.conf");
            // No <servicedir>: nothing is activated, so logind calls fail at
            // once. The second `allow` admits receiving (a policy that only
            // allows sending drops even the bus's replies).
            std::fs::write(
                &config,
                format!(
                    r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:path={}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#,
                    dir.path().join("bus").display()
                ),
            )
            .expect("the private bus's configuration");
            let mut daemon = std::process::Command::new("dbus-daemon")
                .arg(format!("--config-file={}", config.display()))
                .args(["--nofork", "--nopidfile", "--print-address=1"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("dbus-daemon (the Linux dev shell provides it through pkgs.dbus)");
            let mut address = String::new();
            std::io::BufReader::new(daemon.stdout.take().expect("dbus-daemon's output"))
                .read_line(&mut address)
                .expect("the private bus's address");
            let address = address.trim().to_string();
            assert!(!address.is_empty(), "dbus-daemon printed no address");

            let calls = std::sync::Arc::new(Mutex::new(Vec::new()));
            let seen = calls.clone();
            let bus = address.clone();
            let (ready, owned) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("the stand-in polkit's runtime");
                runtime.block_on(async move {
                    let server = zbus::ConnectionBuilder::address(bus.as_str())
                        .expect("the private bus's address")
                        .name(POLKIT)
                        .expect("polkit's name")
                        .build()
                        .await
                        .expect("the stand-in polkit owns its name");
                    let _ = ready.send(());
                    serve(&server, reply, &seen).await;
                });
            });
            owned.recv().expect("the stand-in polkit started");
            Self {
                address,
                calls,
                daemon,
                _dir: dir,
            }
        }

        fn presence(&self) -> PolkitPresence {
            PolkitPresence {
                action_id: APPROVAL_ACTION_ID.to_string(),
                bus: Bus::Given(self.address.clone()),
            }
        }

        fn calls(&self) -> Vec<Call> {
            self.calls.lock().unwrap().clone()
        }

        /// Wait (up to five seconds) until a call satisfies `wanted`.
        async fn wait_for(&self, wanted: impl Fn(&Call) -> bool) -> Option<Call> {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(call) = self.calls().into_iter().find(|call| wanted(call)) {
                    return Some(call);
                }
                if Instant::now() >= deadline {
                    return None;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }

    /// The stand-in's message loop: `CheckAuthorization` answered as `reply`
    /// says, or held until `CancelCheckAuthorization` names its id from the
    /// connection that asked (polkit's rule), then answered with polkit's
    /// `Cancelled` error.
    async fn serve(server: &Connection, reply: Reply, seen: &Mutex<Vec<Call>>) {
        use futures::StreamExt;
        type Pending = (std::sync::Arc<zbus::Message>, String, String);
        let mut pending: Option<Pending> = None;
        let mut messages = zbus::MessageStream::from(server);
        while let Some(Ok(message)) = messages.next().await {
            if message.message_type() != zbus::MessageType::MethodCall {
                continue;
            }
            let sender = message
                .header()
                .ok()
                .and_then(|header| header.sender().ok().flatten().map(|name| name.to_string()))
                .unwrap_or_default();
            let member = message.member().map(|m| m.to_string()).unwrap_or_default();
            match member.as_str() {
                "CheckAuthorization" => {
                    type Body = (
                        (String, HashMap<String, zbus::zvariant::OwnedValue>),
                        String,
                        HashMap<String, String>,
                        u32,
                        String,
                    );
                    let ((kind, details), action, _details, flags, id): Body =
                        message.body().expect("CheckAuthorization's arguments");
                    let pid =
                        details.get("pid").and_then(|value| u32::try_from(value.clone()).ok());
                    seen.lock().unwrap().push(Call::Check {
                        sender: sender.clone(),
                        subject_kind: kind,
                        pid,
                        action,
                        flags,
                        cancellation_id: id.clone(),
                    });
                    let empty: HashMap<String, String> = HashMap::new();
                    match reply {
                        Reply::Answer(authorized, challenge) => {
                            let _ = server.reply(&message, &(authorized, challenge, empty)).await;
                        }
                        Reply::Hang if flags == 0 => {
                            let _ = server.reply(&message, &(false, true, empty)).await;
                        }
                        Reply::Hang => pending = Some((message.clone(), sender, id)),
                    }
                }
                "CancelCheckAuthorization" => {
                    let (id,): (String,) = message.body().expect("the cancellation id");
                    seen.lock().unwrap().push(Call::Cancel {
                        sender: sender.clone(),
                        cancellation_id: id.clone(),
                    });
                    let ours =
                        |(_, asker, pending_id): &Pending| *asker == sender && *pending_id == id;
                    if let Some((check, _, _)) = pending.take_if(|entry| ours(entry)) {
                        let _ = server
                            .reply_error(
                                &check,
                                "org.freedesktop.PolicyKit1.Error.Cancelled",
                                &("the check was cancelled",),
                            )
                            .await;
                        let _ = server.reply(&message, &()).await;
                    } else {
                        let _ = server
                            .reply_error(
                                &message,
                                "org.freedesktop.PolicyKit1.Error.Failed",
                                &("no such check for this caller",),
                            )
                            .await;
                    }
                }
                _ => {
                    let _ = server
                        .reply_error(
                            &message,
                            "org.freedesktop.DBus.Error.UnknownMethod",
                            &("not polkit",),
                        )
                        .await;
                }
            }
        }
    }

    /// The check polkit receives: the approval action, user interaction only
    /// when confirming, and this process as the subject when there is no
    /// logind session; and each of polkit's answers read as the person's.
    #[tokio::test]
    async fn the_check_names_the_action_asks_interactively_and_reads_polkits_answer() {
        let granted = FakePolkit::start(Reply::Answer(true, false));
        assert_eq!(
            granted.presence().confirm("why").await,
            Ok(PresenceOutcome::Confirmed)
        );
        match granted.calls().as_slice() {
            [
                Call::Check {
                    subject_kind,
                    pid,
                    action,
                    flags,
                    ..
                },
            ] => {
                assert_eq!(subject_kind, "unix-process");
                assert_eq!(*pid, Some(std::process::id()));
                assert_eq!(action, APPROVAL_ACTION_ID);
                assert_eq!(*flags, ALLOW_USER_INTERACTION);
            }
            calls => panic!("one check: {calls:?}"),
        }
        // Granted without a prompt: the policy is wrong, and nothing is
        // confirmed by it.
        assert!(!granted.presence().availability().await.is_available());

        let asks = FakePolkit::start(Reply::Answer(false, true));
        assert_eq!(
            asks.presence().availability().await,
            Availability::Available
        );
        assert!(
            matches!(asks.calls().as_slice(), [Call::Check { flags: 0, .. }]),
            "the availability check never prompts: {:?}",
            asks.calls()
        );
        assert!(matches!(
            asks.presence().confirm("why").await,
            Ok(PresenceOutcome::Declined(_))
        ));

        let refuses = FakePolkit::start(Reply::Answer(false, false));
        assert!(!refuses.presence().availability().await.is_available());
    }

    /// A decision check (APR-AREQ14) names the front-end process as the
    /// subject, not this process or a session, with the decide action and
    /// user interaction, and reads polkit's answer as the person's.
    #[tokio::test]
    async fn a_process_check_names_that_process_and_reads_polkits_answer() {
        const DECIDE: &str = "dev.agentharbor.approvals.decide";
        let granted = FakePolkit::start(Reply::Answer(true, false));
        let presence = PolkitPresence {
            action_id: DECIDE.to_string(),
            bus: granted.presence().bus,
        };
        assert_eq!(
            presence.confirm_process(4242, 99, 1000).await,
            Ok(PresenceOutcome::Confirmed)
        );
        match granted.calls().as_slice() {
            [
                Call::Check {
                    subject_kind,
                    pid,
                    action,
                    flags,
                    ..
                },
            ] => {
                assert_eq!(subject_kind, "unix-process");
                assert_eq!(*pid, Some(4242), "the front-end process, not this one");
                assert_eq!(action, DECIDE);
                assert_eq!(*flags, ALLOW_USER_INTERACTION);
            }
            calls => panic!("one check: {calls:?}"),
        }

        let declines = FakePolkit::start(Reply::Answer(false, true));
        let presence = PolkitPresence {
            action_id: DECIDE.to_string(),
            bus: declines.presence().bus,
        };
        assert!(matches!(
            presence.confirm_process(4242, 99, 1000).await,
            Ok(PresenceOutcome::Declined(_))
        ));
    }

    /// The server asks for availability from async handlers, on whatever
    /// runtime flavour it runs (a current-thread one in its tests), and while
    /// a prompt is open: the check runs on a thread and runtime of its own,
    /// so it neither panics there nor waits behind the prompt.
    #[tokio::test]
    async fn availability_answers_from_async_code_even_while_a_prompt_is_open() {
        let polkit = FakePolkit::start(Reply::Hang);
        let presence = std::sync::Arc::new(PolkitUserPresence::new(polkit.presence()));
        let prompting = presence.clone();
        let prompt = tokio::spawn(async move { prompting.confirm("why").await });
        let open = polkit.wait_for(|call| matches!(call, Call::Check { flags: 1, .. })).await;
        assert!(open.is_some(), "the prompt is open: {:?}", polkit.calls());

        assert_eq!(presence.availability(), Availability::Available);
        // Reused for a while rather than asked again per request.
        assert_eq!(presence.availability(), Availability::Available);
        let availability_checks = polkit
            .calls()
            .iter()
            .filter(|call| matches!(call, Call::Check { flags: 0, .. }))
            .count();
        assert_eq!(availability_checks, 1, "{:?}", polkit.calls());
        prompt.abort();
    }

    /// A prompt the daemon stops waiting for, because it timed out or because
    /// the request that asked went away, is withdrawn at polkit, under the
    /// cancellation id it was asked with and from the connection that asked
    /// (polkit accepts nothing else), so no dialog is left on the person's
    /// screen whose answer nobody reads.
    #[tokio::test]
    async fn a_prompt_nobody_waits_for_any_more_is_withdrawn() {
        async fn withdrawn(polkit: &FakePolkit) {
            let Some(Call::Check {
                sender,
                cancellation_id,
                ..
            }) = polkit.wait_for(|call| matches!(call, Call::Check { .. })).await
            else {
                panic!("no check reached polkit: {:?}", polkit.calls());
            };
            assert!(!cancellation_id.is_empty(), "the check must be cancellable");
            let cancel = polkit.wait_for(|call| matches!(call, Call::Cancel { .. })).await;
            assert_eq!(
                cancel,
                Some(Call::Cancel {
                    sender,
                    cancellation_id
                }),
                "the prompt was left on the screen: {:?}",
                polkit.calls()
            );
        }

        // Timed out.
        let polkit = FakePolkit::start(Reply::Hang);
        let presence =
            PolkitUserPresence::with_timeout(polkit.presence(), Duration::from_millis(300));
        let outcome = presence.confirm("why").await;
        assert!(
            matches!(outcome, Ok(PresenceOutcome::Declined(ref why)) if why.contains("in time")),
            "{outcome:?}"
        );
        withdrawn(&polkit).await;

        // The caller went away (the future was dropped mid-prompt).
        let polkit = FakePolkit::start(Reply::Hang);
        let presence = PolkitUserPresence::with_timeout(polkit.presence(), PROMPT_TIMEOUT);
        let dropped =
            tokio::time::timeout(Duration::from_millis(300), presence.confirm("why")).await;
        assert!(dropped.is_err(), "the prompt cannot have been answered");
        withdrawn(&polkit).await;
    }
}
