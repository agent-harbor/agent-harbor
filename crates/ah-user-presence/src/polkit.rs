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
//! Strength. The polkit agent's dialog belongs to the session's compositor. On
//! Wayland another client cannot read or type into it. On X11 another
//! same-user process could in principle drive it, the weaker evidence
//! `specs/Sensitive-Store-Key-Custody.md` § Tier 1 records for Linux. An agent
//! in its sandbox reaches neither the session bus nor the display.
//!
//! The action must be installed (`/usr/share/polkit-1/actions/`); until it is,
//! [`PolkitPresence::availability`] reports the host unavailable, and a
//! deployment that cannot confirm the person does not meet APR-AREQ6.

use std::collections::HashMap;

use zbus::blocking::Connection;
use zbus::zvariant::{OwnedObjectPath, Value};

use super::{Availability, PresenceError, PresenceOutcome};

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

/// polkit as the person's confirmation (see the module documentation).
#[derive(Debug, Clone)]
pub struct PolkitPresence {
    action_id: String,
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
        }
    }

    /// Whether the system bus, polkit and the action are there: a check
    /// without interaction must answer (authorized or with a challenge), not
    /// fail with "not registered".
    pub fn availability(&self) -> Availability {
        match self.check(false) {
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

    /// Ask polkit, letting its agent prompt for the user's password. Blocks
    /// until the user answers (polkit's own timeout applies).
    pub fn confirm(&self, _reason: &str) -> Result<PresenceOutcome, PresenceError> {
        // polkit shows the action's own message: `polkit.message` in the
        // details is honoured only for callers polkit trusts to set it, and a
        // message the daemon set would be no more trustworthy to the person
        // than the action's. The request is named in the WebUI that asked.
        match self.check(true) {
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

    fn check(&self, interactive: bool) -> Result<Answer, String> {
        let bus = Connection::system()
            .map_err(|error| format!("the system bus is unreachable: {error}"))?;
        let subject = subject(&bus)?;
        let (kind, details) = subject_dbus(&subject);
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
                    "",
                ),
            )
            .map_err(|error| format!("polkit: {error}"))?;
        let (authorized, challenge, _details): (bool, bool, HashMap<String, String>) =
            reply.body().map_err(|error| format!("polkit's answer is malformed: {error}"))?;
        Ok(Answer {
            authorized,
            challenge,
        })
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
fn subject(bus: &Connection) -> Result<Subject, String> {
    if let Some(id) = own_session(bus).or_else(|| display_session(bus)) {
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

fn session_id(bus: &Connection, path: &OwnedObjectPath) -> Option<String> {
    let reply = bus
        .call_method(
            Some(LOGIN1),
            path.as_str(),
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.freedesktop.login1.Session", "Id"),
        )
        .ok()?;
    let value: zbus::zvariant::OwnedValue = reply.body().ok()?;
    String::try_from(value).ok().filter(|id| !id.is_empty())
}

fn own_session(bus: &Connection) -> Option<String> {
    let reply = bus
        .call_method(
            Some(LOGIN1),
            LOGIN1_PATH,
            Some(LOGIN1_MANAGER),
            "GetSessionByPID",
            &(std::process::id(),),
        )
        .ok()?;
    let path: OwnedObjectPath = reply.body().ok()?;
    session_id(bus, &path)
}

fn display_session(bus: &Connection) -> Option<String> {
    let reply = bus
        .call_method(
            Some(LOGIN1),
            LOGIN1_PATH,
            Some(LOGIN1_MANAGER),
            "GetUser",
            &(current_uid(),),
        )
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
    #[test]
    fn an_action_that_is_not_installed_is_unavailable_and_never_confirms() {
        let presence = PolkitPresence::with_action("org.agentharbor.test.not-installed-7f3a9c");
        let availability = presence.availability();
        assert!(!availability.is_available(), "{availability:?}");
        // Interaction would show nothing for an unregistered action: polkit
        // refuses before asking an agent.
        let outcome = presence.confirm("test");
        assert!(
            !matches!(outcome, Ok(PresenceOutcome::Confirmed)),
            "{outcome:?}"
        );
    }
}
