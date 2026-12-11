// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The operations of the control socket's `Dashboard` request (M11,
//! AUL-AREQ2): the per-user registry of TUI dashboards and the choice of the
//! primary one (`specs/Handling-AH-URL-Scheme.md` § "The primary dashboard").
//!
//! The SSZ envelope is [`crate::control_plane_wire::DashboardRequest`]; the
//! operation travels in it as JSON, as the desktop operations do.
//!
//! What the client does **not** say is part of the contract. The daemon
//! chooses the dashboard's id, takes its pid and uid from the connection's
//! kernel peer credentials and reads its start time from the process table,
//! so no client can register a process other than itself, or an id another
//! dashboard holds. Only the connection that registered a dashboard may renew
//! it or claim primary for it, and closing that connection removes it.

use serde::{Deserialize, Serialize};

/// Refused: the peer is not an attested, unsandboxed Agent Harbor client of
/// the daemon's user.
pub const CODE_NOT_AUTHORIZED: &str = "not-authorized";
/// Refused: the dashboard's process could not be identified in the process
/// table (or the platform has none the daemon can read).
pub const CODE_PROCESS_UNKNOWN: &str = "process-unknown";
/// Refused: no dashboard with that id is registered on this connection.
pub const CODE_NOT_REGISTERED: &str = "not-registered";
/// Refused: the dashboard is registered but its lease or process is gone.
pub const CODE_NOT_LIVE: &str = "not-live";
/// Refused: the operation does not decode.
pub const CODE_BAD_REQUEST: &str = "bad-request";
/// Refused: this daemon keeps no dashboard registry.
pub const CODE_UNCONFIGURED: &str = "unconfigured";

/// Whether a dashboard has a window on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DashboardSessionKind {
    /// It runs in a terminal on this machine's desktop.
    LocalGui,
    /// It runs over SSH or without a desktop: a link is delivered to it, but no
    /// window is focused.
    Remote,
}

/// One operation on the registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum DashboardOp {
    /// Register the connecting process as a dashboard. The reply is a
    /// [`Registered`].
    Register { session_kind: DashboardSessionKind },
    /// Renew the lease of a dashboard this connection registered. A
    /// dashboard renews well inside [`LEASE_RENEW_INTERVAL_MS`].
    Renew { id: String },
    /// Make a dashboard this connection registered primary (`ah tui
    /// --primary`), until it exits or another dashboard claims.
    Claim { id: String },
    /// Which dashboard is primary. The reply is an `Option<PrimaryDashboard>`.
    Primary,
    /// Deliver `target` to the primary dashboard (the link handler, `ah tui
    /// open`). The reply is an [`OpenOutcome`]. The daemon validates the
    /// target ([`OpenTarget::validate`]) before it reaches any dashboard.
    Open { target: OpenTarget },
    /// Register the connecting process as a session viewer that shows
    /// `session_id` (M9e; `specs/Handling-AH-URL-Scheme.md`, "Intent delivery
    /// to session viewers"). The reply is a [`Registered`]. The daemon takes
    /// the pid and uid from the connection, as for a dashboard.
    ViewerRegister { session_id: String },
    /// Renew the lease of a viewer this connection registered.
    ViewerRenew { id: String },
    /// Record the session a viewer shows now, when it switches session.
    ViewerShow { id: String, session_id: String },
    /// Record that a viewer's window has the focus. Focus orders the viewers
    /// of a session when an intent is delivered to them.
    ViewerFocus { id: String },
    /// Deliver a decided intent for `session_id` to its live viewers, the most
    /// recently focused first, until one takes it. The reply is a
    /// [`DeliverOutcome`].
    Deliver {
        session_id: String,
        intent: ViewerIntent,
    },
    /// The launcher of a sandbox tells the daemon the profile permission its
    /// processes run under and how to recognize them
    /// (`specs/Sandbox-Profiles.md` SBP-AREQ7). Only an attested,
    /// unsandboxed client of the daemon's user may claim; the claim lasts
    /// until this connection closes. The reply is a [`Claimed`].
    ClaimSandbox { claim: SandboxClaim },
}

/// What a launcher claims about a sandbox it started (SBP-AREQ7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxClaim {
    /// The session the sandbox runs.
    pub session_id: String,
    /// The resolved profile's `agent-harbor-ui`: `allowed` lets the
    /// sandbox's processes register as session viewers and dashboards.
    pub agent_harbor_ui: ClaimedUi,
    /// How the daemon recognizes the sandbox's processes.
    pub identity: SandboxIdentity,
}

/// The resolved `agent-harbor-ui` of a claimed sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClaimedUi {
    /// Its processes may register.
    Allowed,
    /// Its processes are refused, as an unclaimed sandbox's are.
    Refused,
}

/// How the daemon recognizes the processes of a claimed sandbox, per
/// platform (SBP-AREQ7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum SandboxIdentity {
    /// Linux: the sandbox's PID namespace, by the inode of
    /// `/proc/<pid>/ns/pid`. A process can never leave its PID namespace.
    LinuxPidNamespace { inode: u64 },
    /// macOS: the sandbox's first process and its start time (microseconds
    /// since the epoch); its descendants are the sandbox's.
    MacosProcessTree { root_pid: u32, root_start_time: u64 },
    /// Windows: the job object the launcher created for the sandbox, named
    /// `ah-sandbox-<session>`.
    WindowsJob { name: String },
}

/// The prefix of a sandbox's job object name on Windows.
pub const SANDBOX_JOB_PREFIX: &str = "ah-sandbox-";

impl SandboxClaim {
    /// Checks the session id against its alphabet and a job name against
    /// `ah-sandbox-<id>`, so a claim cannot name an arbitrary kernel object.
    pub fn validate(&self) -> Result<(), String> {
        if !valid_id(&self.session_id) {
            return Err("the session id is not a valid id".to_string());
        }
        match &self.identity {
            SandboxIdentity::LinuxPidNamespace { inode } if *inode == 0 => {
                Err("a PID namespace inode is never 0".to_string())
            }
            SandboxIdentity::MacosProcessTree { root_pid, .. } if *root_pid <= 1 => {
                Err("the sandbox's root process cannot be launchd or the kernel".to_string())
            }
            SandboxIdentity::WindowsJob { name } => match name.strip_prefix(SANDBOX_JOB_PREFIX) {
                Some(rest) if valid_id(rest) => Ok(()),
                _ => Err(format!("a sandbox job is named {SANDBOX_JOB_PREFIX}<id>")),
            },
            _ => Ok(()),
        }
    }
}

/// The reply to [`DashboardOp::ClaimSandbox`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claimed {
    /// The id the daemon gave the claim.
    pub id: String,
}

/// Refused: the target does not validate.
pub const CODE_BAD_TARGET: &str = "bad-target";
/// Refused: the primary dashboard has not read the targets already sent to it.
pub const CODE_BUSY: &str = "busy";
/// Refused: the intent does not validate (an unknown popup, or an account id
/// outside its alphabet).
pub const CODE_BAD_INTENT: &str = "bad-intent";

/// What a dashboard is asked to show (`specs/Handling-AH-URL-Scheme.md`,
/// "Allow-list per surface", the TUI column). Every field comes from a link,
/// so each is checked against a closed alphabet before the daemon forwards
/// it, and the dashboard never passes one to a shell.
///
/// `Debug` is manual and never renders a share token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum OpenTarget {
    /// `task/<id>`: the task's window in the dashboard's multiplexer.
    Task { task_id: String },
    /// `shared/<id>?st=…[&host=…]`: `ah session join` in the dashboard's
    /// terminal.
    Shared {
        session_id: String,
        share_token: String,
        /// The origin of the server that holds the share (`host=`), when the
        /// link names one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },
    /// `portal/<page>`: a page the TUI has (the `tui` column of
    /// [`ah_link_surface::PORTAL_PAGES`]).
    Portal { page: String },
}

impl std::fmt::Debug for OpenTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpenTarget::Task { task_id } => {
                f.debug_struct("Task").field("task_id", task_id).finish()
            }
            OpenTarget::Shared {
                session_id, host, ..
            } => f
                .debug_struct("Shared")
                .field("session_id", session_id)
                .field("share_token", &"[REDACTED]")
                .field("host", host)
                .finish(),
            OpenTarget::Portal { page } => f.debug_struct("Portal").field("page", page).finish(),
        }
    }
}

/// The longest id a target may carry.
const MAX_ID_LEN: usize = 128;
/// The longest share token a target may carry.
const MAX_TOKEN_LEN: usize = 1024;

/// An id: ASCII letters, digits, `.`, `_`, `-` and `:`, starting with a letter
/// or digit, at most [`MAX_ID_LEN`] long. Covers task, session and share ids
/// (uuids, ulids, prefixed ids) and nothing a shell or a tmux target treats
/// specially.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID_LEN
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':'))
}

/// A share token: the URL-safe base64 and JWT alphabet (letters, digits, `-`,
/// `_`, `.`, `~`), at most [`MAX_TOKEN_LEN`] long.
fn valid_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= MAX_TOKEN_LEN
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~'))
}

/// An origin: `http` or `https`, a host, an optional port, and nothing else
/// (no credentials, path, query or fragment).
fn valid_origin(origin: &str) -> bool {
    let Ok(url) = url::Url::parse(origin) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
        && !origin.ends_with('/')
}

impl OpenTarget {
    /// Checks every field against its alphabet, and a portal page against the
    /// TUI column of the page table.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            OpenTarget::Task { task_id } => {
                if !valid_id(task_id) {
                    return Err("the task id is not a valid id".to_string());
                }
            }
            OpenTarget::Shared {
                session_id,
                share_token,
                host,
            } => {
                if !valid_id(session_id) {
                    return Err("the shared session id is not a valid id".to_string());
                }
                if !valid_token(share_token) {
                    return Err("the share token is not a valid token".to_string());
                }
                if host.as_deref().is_some_and(|host| !valid_origin(host)) {
                    return Err("the share host is not an http(s) origin".to_string());
                }
            }
            OpenTarget::Portal { page } => match ah_link_surface::portal_page(page) {
                Some(entry) if entry.tui => {}
                Some(_) => return Err(format!("the TUI has no {page} page")),
                None => return Err("the portal page is not in the page table".to_string()),
            },
        }
        Ok(())
    }

    /// The `agent-harbor://shared/…` link `ah session join` takes for a
    /// shared target, built from the validated fields (never from link text),
    /// with each query value percent-encoded. `None` for other targets.
    pub fn joiner_link(&self) -> Option<String> {
        let OpenTarget::Shared {
            session_id,
            share_token,
            host,
        } = self
        else {
            return None;
        };
        let mut link = url::Url::parse("agent-harbor://shared/").ok()?;
        link.set_path(&format!("/{session_id}"));
        {
            let mut query = link.query_pairs_mut();
            query.append_pair("st", share_token);
            if let Some(host) = host {
                query.append_pair("host", host);
            }
        }
        Some(link.to_string())
    }
}

/// The reply to [`DashboardOp::Open`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "kebab-case")]
pub enum OpenOutcome {
    /// The primary dashboard was sent the target. Focusing its window is a
    /// separate, best-effort step.
    Delivered { dashboard: PrimaryDashboard },
    /// No dashboard is live: nothing was sent.
    NoPrimary,
}

/// A status-row popup a session viewer opens (`specs/Intents.md`, "Open a
/// session popup"). The four popups of the status row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ViewerPopup {
    Cost,
    Context,
    Account,
    Version,
}

/// What a session viewer is asked to show when an intent is delivered to it.
/// It travels in a `DashboardPush` to the viewer that registered, as JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ViewerIntent {
    /// Open a status-row popup of the session the viewer shows.
    Popup { popup: ViewerPopup },
    /// Ask first, then open the popup: a popup link from the operating system
    /// while `intents.from-links.session-popup` is `ask` (`specs/Intents.md`
    /// § Deciding, "Asking"). The viewer shows Agent Harbor's own
    /// confirmation and opens the popup only when it is confirmed. It is a
    /// variant of its own, not a flag on [`ViewerIntent::Popup`], so a viewer
    /// that predates it cannot read it and opens nothing, rather than opening
    /// the popup without asking.
    AskFirst { popup: ViewerPopup },
    /// Open Switch Account's confirmation, with `to` preselected when given
    /// (`specs/Intents.md`, "Switch a session's account").
    SwitchAccount {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to: Option<String>,
    },
}

/// The longest account id an intent may name.
const MAX_ACCOUNT_ID_LEN: usize = 128;

/// An account id: 1 to 128 ASCII letters, digits and `_ . : @ -`. An
/// agent-qualified id such as `claude:work` is one.
fn valid_account_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ACCOUNT_ID_LEN
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'@' | b'-'))
}

impl ViewerIntent {
    /// Checks the fields a viewer will show. A popup is one of a closed set
    /// already; an account id is checked against its alphabet.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            ViewerIntent::Popup { .. } | ViewerIntent::AskFirst { .. } => Ok(()),
            ViewerIntent::SwitchAccount { to: Some(to) } if !valid_account_id(to) => {
                Err("the account id is not a valid account id".to_string())
            }
            ViewerIntent::SwitchAccount { .. } => Ok(()),
        }
    }
}

/// The reply to [`DashboardOp::Deliver`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "kebab-case")]
pub enum DeliverOutcome {
    /// A live viewer of the session was sent the intent.
    Delivered { viewer_id: String },
    /// No live viewer shows the session: nothing was sent, and the caller
    /// opens the session's task page instead.
    NoViewer,
}

/// How often a dashboard renews its lease, in milliseconds: a third of the
/// ten-second lease, so two lost renewals do not end it.
pub const LEASE_RENEW_INTERVAL_MS: u64 = 3_000;

/// The reply to [`DashboardOp::Register`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Registered {
    /// The id the daemon gave the dashboard.
    pub id: String,
    /// The text the dashboard puts in its terminal title (`ah:<id>`), so its
    /// window can be recognised by name.
    pub title_beacon: String,
}

/// The reply to [`DashboardOp::Primary`] when a dashboard is primary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrimaryDashboard {
    pub id: String,
    pub pid: u32,
    pub session_kind: DashboardSessionKind,
    pub title_beacon: String,
}

impl DashboardOp {
    /// The JSON the request's `op_json` carries.
    pub fn to_json(&self) -> Vec<u8> {
        // A value of this enum always encodes: it holds only strings.
        serde_json::to_vec(self).unwrap_or_default()
    }

    /// Decodes a request's `op_json`.
    pub fn from_json(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_operations_have_a_stable_json_shape() {
        assert_eq!(
            String::from_utf8(
                DashboardOp::Register {
                    session_kind: DashboardSessionKind::LocalGui
                }
                .to_json()
            )
            .unwrap(),
            r#"{"op":"register","session_kind":"local-gui"}"#
        );
        assert_eq!(
            DashboardOp::from_json(br#"{"op":"claim","id":"d1"}"#).unwrap(),
            DashboardOp::Claim { id: "d1".into() }
        );
        assert_eq!(
            DashboardOp::from_json(br#"{"op":"primary"}"#).unwrap(),
            DashboardOp::Primary
        );
    }

    #[test]
    fn the_viewer_operations_have_a_stable_json_shape() {
        let deliver = DashboardOp::Deliver {
            session_id: "s1".into(),
            intent: ViewerIntent::Popup {
                popup: ViewerPopup::Cost,
            },
        };
        assert_eq!(
            String::from_utf8(deliver.to_json()).unwrap(),
            r#"{"op":"deliver","session_id":"s1","intent":{"kind":"popup","popup":"cost"}}"#
        );
        assert_eq!(
            String::from_utf8(
                DashboardOp::Deliver {
                    session_id: "s1".into(),
                    intent: ViewerIntent::SwitchAccount { to: None },
                }
                .to_json()
            )
            .unwrap(),
            r#"{"op":"deliver","session_id":"s1","intent":{"kind":"switch-account"}}"#
        );
        assert_eq!(
            serde_json::to_string(&DeliverOutcome::Delivered {
                viewer_id: "v1".into()
            })
            .unwrap(),
            r#"{"outcome":"delivered","viewer_id":"v1"}"#
        );
        assert_eq!(
            serde_json::to_string(&DeliverOutcome::NoViewer).unwrap(),
            r#"{"outcome":"no-viewer"}"#
        );
    }

    #[test]
    fn an_account_id_is_held_to_its_alphabet() {
        let switch = |to: &str| ViewerIntent::SwitchAccount {
            to: Some(to.to_string()),
        };
        assert!(switch("claude:work").validate().is_ok());
        assert!(switch("team.a_b@x-1").validate().is_ok());
        for bad in ["", "a b", "a;b", "é", "a/b", &"x".repeat(129)] {
            assert!(switch(bad).validate().is_err(), "{bad:?} was accepted");
        }
    }

    #[test]
    fn targets_have_a_stable_json_shape() {
        let open = DashboardOp::Open {
            target: OpenTarget::Task {
                task_id: "t-1".into(),
            },
        };
        assert_eq!(
            String::from_utf8(open.to_json()).unwrap(),
            r#"{"op":"open","target":{"kind":"task","task_id":"t-1"}}"#
        );
        assert_eq!(
            serde_json::to_string(&OpenOutcome::NoPrimary).unwrap(),
            r#"{"outcome":"no-primary"}"#
        );
    }

    #[test]
    fn ids_tokens_and_hosts_are_held_to_their_alphabets() {
        let task = |id: &str| OpenTarget::Task {
            task_id: id.to_string(),
        };
        assert!(task("01JABCDEF").validate().is_ok());
        assert!(task("sess:abc-1_2.3").validate().is_ok());
        for bad in [
            "",
            "-leading-dash",
            "a b",
            "a;rm -rf",
            "a$(x)",
            "a/b",
            "a\\b",
            "\u{202e}x",
            "é",
            &"x".repeat(129),
        ] {
            assert!(task(bad).validate().is_err(), "{bad:?} was accepted");
        }
        let shared = |token: &str, host: Option<&str>| OpenTarget::Shared {
            session_id: "s1".into(),
            share_token: token.into(),
            host: host.map(str::to_string),
        };
        assert!(shared("eyJ.abc-_~", None).validate().is_ok());
        assert!(shared("tok", Some("https://ah.example.com")).validate().is_ok());
        assert!(shared("tok", Some("http://127.0.0.1:8081")).validate().is_ok());
        for bad_token in ["", "a b", "a&host=x", "a\nb", "a%20"] {
            assert!(shared(bad_token, None).validate().is_err(), "{bad_token:?}");
        }
        for bad_host in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "https://user:pw@ah.example.com",
            "https://ah.example.com/path",
            "https://ah.example.com/",
            "https://ah.example.com?x=1",
            "ah.example.com",
        ] {
            assert!(
                shared("tok", Some(bad_host)).validate().is_err(),
                "{bad_host:?}"
            );
        }
    }

    #[test]
    fn only_pages_the_tui_has_are_targets() {
        let page = |name: &str| OpenTarget::Portal {
            page: name.to_string(),
        };
        assert!(page("account-limits").validate().is_ok());
        assert!(page("calendar").validate().is_err());
        assert!(page("ACCOUNT-LIMITS").validate().is_err());
    }

    #[test]
    fn debug_never_renders_a_share_token() {
        let target = OpenTarget::Shared {
            session_id: "s".into(),
            share_token: "very-secret".into(),
            host: None,
        };
        let rendered = format!(
            "{target:?} {:?}",
            DashboardOp::Open {
                target: target.clone()
            }
        );
        assert!(!rendered.contains("very-secret"), "{rendered}");
    }

    #[test]
    fn the_joiner_link_is_rebuilt_from_validated_fields() {
        let target = OpenTarget::Shared {
            session_id: "s-1".into(),
            share_token: "abc.def".into(),
            host: Some("https://ah.example.com:8443".into()),
        };
        assert_eq!(
            target.joiner_link().as_deref(),
            Some("agent-harbor://shared/s-1?st=abc.def&host=https%3A%2F%2Fah.example.com%3A8443")
        );
        assert_eq!(
            OpenTarget::Task {
                task_id: "t".into()
            }
            .joiner_link(),
            None
        );
    }

    #[test]
    fn a_client_cannot_name_its_own_pid_or_id_at_registration() {
        // Unknown fields are ignored, never honoured: the pid and id come from
        // the daemon. Decoding succeeds and the fields are simply absent.
        let op = DashboardOp::from_json(
            br#"{"op":"register","session_kind":"remote","pid":1,"id":"other"}"#,
        )
        .unwrap();
        assert_eq!(
            op,
            DashboardOp::Register {
                session_kind: DashboardSessionKind::Remote
            }
        );
    }
}
