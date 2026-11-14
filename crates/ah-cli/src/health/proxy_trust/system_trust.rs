// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The system trust settings (RLP-AREQ2): read, and changed only by the
//! repair command, through an authorization macOS itself presents to the
//! user at the Mac's screen.
//!
//! On macOS a proxy CA is trusted as a root for SSL only, in the **admin**
//! trust domain, with the certificate in the user's **login keychain**, by
//! `security` run as the user `ah` runs as (decision Q107):
//!
//! ```text
//! security add-trusted-cert -d -r trustRoot -p ssl -k <login keychain> ca.pem
//! ```
//!
//! Removing the trust of a stale CA is `security remove-trusted-cert -d
//! ca.pem`, and then, when the login keychain holds it, `security
//! delete-certificate -Z <SHA-1> <login keychain>` (`man security`,
//! "add-trusted-cert", "remove-trusted-cert", "delete-certificate"). Nothing
//! runs as root, and nothing goes through a shell: each command is one argv
//! ([`CommandRunner`]). This module never reads, stores or passes a password.
//!
//! **Why this works where `osascript … with administrator privileges` did
//! not** (decision Q102 recorded the failure, Q107 the replacement):
//!
//! - `security add-trusted-cert` adds the certificate to the keychain named
//!   by `-k` (and to none without it), then calls
//!   `SecTrustSettingsSetTrustSettings`
//!   (`SecurityTool/macOS/trusted_cert_add.c`,
//!   <https://github.com/apple-oss-distributions/Security/blob/main/SecurityTool/macOS/trusted_cert_add.c>).
//! - That call asks for the right `com.apple.trust-settings.admin` (the user
//!   domain: `com.apple.trust-settings.user`) with
//!   `kAuthorizationFlagInteractionAllowed`, *in the calling process*, "so
//!   prompt occurs in caller's UI context"; root is exempt only while SIP is
//!   disabled (`TrustSettings::flushToDisk` and `canAddTrustSettingsAsRoot`,
//!   <https://github.com/apple-oss-distributions/Security/blob/main/OSX/libsecurity_keychain/lib/TrustSettings.cpp>).
//!   The admin right's rule is `authenticate-admin` (an administrator's name
//!   and password); the user right's is the session owner's own password
//!   (<https://github.com/apple-oss-distributions/Security/blob/main/OSX/authd/authorization.plist>).
//!   Running as root therefore buys nothing for the trust settings since
//!   macOS 11 ("Running as the root user alone is no longer sufficient to
//!   modify certificate trust", macOS Big Sur 11.0.1 release notes, quoted in
//!   <https://github.com/FiloSottile/mkcert/issues/415>).
//! - A process of the user's graphical (Aqua) login session, such as a shell
//!   in Terminal or iTerm2 at the Mac's screen, gets the authorization dialog
//!   from macOS. The root context of `do shell script … with administrator
//!   privileges` did not: on a fleet Mac it failed with "The authorization
//!   was denied since no user interaction was possible" with the operator at
//!   the screen, as reported elsewhere for AppleScript-launched scripts
//!   (<https://github.com/arduino/arduino-create-agent/issues/637>,
//!   <https://developer.apple.com/forums/thread/671582>). A process outside
//!   that session (an SSH login) cannot get the dialog either
//!   (<https://developer.apple.com/forums/thread/686068>).
//! - Root *is* needed to write `/Library/Keychains/System.keychain`
//!   (`errSecWrPerm`, "Write permissions error",
//!   <https://developer.apple.com/forums/thread/769573>). The certificate
//!   therefore goes into the user's login keychain; the admin trust
//!   setting, looked up by the certificate's hash, is what makes it a
//!   trusted root. That this holds for the user's processes is inferred
//!   from Apple's source, not documented: trustd searches the user's
//!   keychains for issuers and accepts one whose hash has an admin or user
//!   trust setting (`SecLegacyAnchorSourceContains`,
//!   <https://github.com/apple-oss-distributions/Security/blob/main/trust/trustd/SecCertificateSource.c>),
//!   and both proxies send their CA after the leaf anyway. `security
//!   dump-trust-settings -d` does not list such a CA: it enumerates the
//!   admin domain only from the System keychain. A copy an earlier
//!   version put into the System keychain is left there once its trust is
//!   removed: without a trust setting it confers nothing, and deleting it
//!   would be the one step that needs root.
//!
//! Before a change the repair reads [`SessionSignals`] and refuses up front,
//! with a message naming the Mac's own screen, when nobody can answer
//! ([`PromptReach::Unreachable`]); after a failed change it explains the
//! failure from `security`'s message ([`diagnose`]), using the session to
//! choose wording that is true for what is known.
//!
//! 🚧 Not yet run on a Mac (decision Q107): the command lines, the session
//! assessment and the diagnosis are pure functions, and [`SecurityCli`] runs
//! against a recording [`CommandRunner`], tested on every host; only
//! [`macos::MacSystemTrust`] runs the real `security` and probes the session.

use ah_process_output::ReliableOutput;
use serde::Serialize;
use sha1::Digest as _;

use ah_proxy_ca_custody::FIX_PROXY_TRUST_COMMAND;

/// The System keychain, where earlier versions put the trusted proxy CAs
/// (named only in the message about such a leftover copy; nothing writes it).
pub const SYSTEM_KEYCHAIN: &str = "/Library/Keychains/System.keychain";

/// The `security` tool.
pub const SECURITY_TOOL: &str = "/usr/bin/security";

/// A certificate's SSL trust in the system trust settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustState {
    /// Trusted as a root for SSL (admin or user domain).
    Trusted,
    /// No SSL trust setting.
    NotTrusted,
    /// Explicitly distrusted.
    Denied,
}

/// The system trust settings.
pub trait SystemTrust: Send + Sync {
    /// The SSL trust of the DER certificate `cert_der`.
    fn state(&self, cert_der: &[u8]) -> Result<TrustState, String>;

    /// Trust the PEM certificate `cert_pem` (fingerprint `sha256`) for SSL,
    /// through the authorization macOS presents to the user at the screen.
    fn trust(&self, cert_pem: &str, sha256: &str) -> Result<(), TrustCallError>;

    /// Remove the trust of `cert_pem`, through the same authorization, and
    /// the certificate itself from the login keychain.
    fn untrust(&self, cert_pem: &str, sha256: &str) -> Result<(), TrustCallError>;

    /// What this process's session offers for answering the authorization
    /// prompt a change needs.
    fn session(&self) -> SessionSignals;
}

// ---- The session --------------------------------------------------------

/// What is known about the session `ah` runs in, for deciding whether the
/// macOS authorization prompt can be answered. `None` is "could not be
/// determined", which never blocks a change on its own.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionSignals {
    /// `SSH_CONNECTION`, `SSH_CLIENT` or `SSH_TTY` is set: the terminal is
    /// an SSH session (`man ssh`, "ENVIRONMENT").
    pub ssh_env: bool,
    /// Inside tmux, and the tmux session was last attached from an SSH
    /// session: tmux copies `SSH_CONNECTION` into the session environment at
    /// every attach (`update-environment`, `man tmux`), while a pane's shell
    /// keeps the environment it started with.
    pub tmux_attached_over_ssh: bool,
    /// Whether the process belongs to a graphical (Aqua) login session:
    /// `launchctl managername` answers `Aqua` there and `Background` in an
    /// SSH session (`man launchctl`).
    pub gui_session: Option<bool>,
    /// The user at the Mac's screen: the owner of `/dev/console`, as
    /// `SCDynamicStoreCopyConsoleUser` reports it
    /// (<https://developer.apple.com/documentation/systemconfiguration/1517123-scdynamicstorecopyconsoleuser>);
    /// `0` (root) while the login window is shown.
    pub console_uid: Option<u32>,
    /// The user this command acts for: the real uid, or `SUDO_UID` when it
    /// runs as root through `sudo` ([`acting_uid`]).
    pub user_uid: Option<u32>,
}

/// Whether the authorization prompt can be answered in a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptReach {
    /// It appears where the operator is (as far as can be told).
    Here,
    /// It appears on the Mac's own screen, but this session looks remote;
    /// the change is attempted, and the operator is told where to answer.
    OnTheMacsScreen {
        /// Why the session looks remote, as a clause.
        why: String,
    },
    /// Nobody can answer it: the change is not attempted.
    Unreachable {
        /// Why, as a clause.
        why: String,
    },
}

impl SessionSignals {
    /// Assess the session.
    ///
    /// A change is refused up front only on a definite signal: the process
    /// is outside every graphical login session (then macOS shows no prompt
    /// at all), the login window is on the screen, or another user is at
    /// it. A remote-looking session whose own user is at the screen (an SSH
    /// session or a tmux session last attached over SSH, still in the Aqua
    /// session) may have someone there, so the change is attempted.
    pub fn reach(&self) -> PromptReach {
        let remote_why = if self.ssh_env {
            Some("this terminal is an SSH session")
        } else if self.tmux_attached_over_ssh {
            Some("this tmux session was last attached over SSH")
        } else {
            None
        };
        if self.gui_session == Some(false) {
            return PromptReach::Unreachable {
                why: match remote_why {
                    Some(remote) => format!(
                        "{remote}, outside the Mac's graphical login session, where macOS cannot \
                         show the prompt"
                    ),
                    None => "this process runs outside the Mac's graphical login session, where \
                             macOS cannot show the prompt"
                        .to_string(),
                },
            };
        }
        match (self.console_uid, self.user_uid) {
            (Some(0), _) => {
                return PromptReach::Unreachable {
                    why: "nobody is logged in at the Mac's screen (it shows the login window)"
                        .to_string(),
                };
            }
            (Some(console), Some(user)) if console != user => {
                return PromptReach::Unreachable {
                    why: format!(
                        "another user (uid {console}) is at the Mac's screen, not this user (uid \
                         {user})"
                    ),
                };
            }
            _ => {}
        }
        match remote_why {
            Some(why) => PromptReach::OnTheMacsScreen {
                why: why.to_string(),
            },
            None => PromptReach::Here,
        }
    }
}

/// The user a command acts for: `uid`, or the `SUDO_UID` of a command run
/// as root through `sudo` (`man sudo`, "ENVIRONMENT").
pub fn acting_uid(uid: u32, sudo_uid: Option<&str>) -> u32 {
    match sudo_uid.and_then(|value| value.trim().parse().ok()) {
        Some(sudo_uid) if uid == 0 => sudo_uid,
        _ => uid,
    }
}

/// Whether `tmux show-environment SSH_CONNECTION` printed a value: the
/// session's latest attach came from an SSH session. A variable tmux removed
/// at a local attach prints as `-SSH_CONNECTION`.
pub fn tmux_environment_has_ssh(output: &str) -> bool {
    output.lines().any(|line| {
        line.strip_prefix("SSH_CONNECTION=")
            .is_some_and(|value| !value.trim().is_empty())
    })
}

// ---- Failures of a change ----------------------------------------------

/// A failed trust change: the OSStatus when the output carries one, and the
/// output itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustCallError {
    /// The error code, when the output ends with one in parentheses (such as
    /// `(-60007)`). `security` itself prints the Security framework's message
    /// without the code (`cssmPerror`), so this is usually `None` and the
    /// message decides ([`diagnose`]).
    pub code: Option<i32>,
    /// What the call reported (`security`'s stderr), or why it could not run.
    pub output: String,
}

impl TrustCallError {
    /// An error with no code, such as a command that could not be started.
    pub fn other(output: impl Into<String>) -> Self {
        Self {
            code: None,
            output: output.into(),
        }
    }

    /// The error of a call that printed `stderr`: the code is the number in
    /// the parentheses that end the message, when there is one.
    pub fn from_output(stderr: &str) -> Self {
        let output = stderr.trim().to_string();
        Self {
            code: trailing_code(&output),
            output,
        }
    }
}

impl std::fmt::Display for TrustCallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.output)
    }
}

fn trailing_code(text: &str) -> Option<i32> {
    let inner = text.trim_end().strip_suffix(')')?;
    let open = inner.rfind('(')?;
    inner[open + 1..].trim().parse().ok()
}

/// `errAuthorizationDenied`
/// (<https://developer.apple.com/documentation/security/errauthorizationdenied>).
pub const ERR_AUTHORIZATION_DENIED: i32 = -60005;
/// `errAuthorizationCanceled`
/// (<https://developer.apple.com/documentation/security/errauthorizationcanceled>).
pub const ERR_AUTHORIZATION_CANCELED: i32 = -60006;
/// `errAuthorizationInteractionNotAllowed`
/// (<https://developer.apple.com/documentation/security/errauthorizationinteractionnotallowed>).
pub const ERR_AUTHORIZATION_INTERACTION_NOT_ALLOWED: i32 = -60007;
/// `errSecInteractionNotAllowed`
/// (<https://developer.apple.com/documentation/security/errsecinteractionnotallowed>).
pub const ERR_SEC_INTERACTION_NOT_ALLOWED: i32 = -25308;
/// `errSecAuthFailed`
/// (<https://developer.apple.com/documentation/security/errsecauthfailed>).
pub const ERR_SEC_AUTH_FAILED: i32 = -25293;

/// The messages `security` prints (through `cssmPerror`) for the
/// authorization failures, lowercased: the comments of
/// `Authorization.h` and `SecBase.h`
/// (<https://github.com/apple-oss-distributions/Security/blob/main/OSX/libsecurity_authorization/lib/Authorization.h>,
/// <https://github.com/apple-oss-distributions/Security/blob/main/base/SecBase.h>).
mod message {
    /// `errAuthorizationInteractionNotAllowed` (-60007), as the fleet Mac
    /// printed it.
    pub const INTERACTION_NOT_POSSIBLE: &str = "no user interaction was possible";
    /// `errSecInteractionNotAllowed` (-25308).
    pub const INTERACTION_NOT_ALLOWED: &str = "user interaction is not allowed";
    /// `errAuthorizationCanceled` (-60006).
    pub const CANCELED: &str = "canceled by the user";
    /// `errAuthorizationDenied` (-60005): "The authorization was denied.",
    /// which -60007's message extends with "since …", hence the period.
    pub const DENIED: &str = "the authorization was denied.";
    /// `errSecAuthFailed` (-25293).
    pub const AUTH_FAILED: &str = "passphrase you entered is not correct";
    /// `errSecItemNotFound` (-25300): `remove-trusted-cert` for a certificate
    /// that has no trust setting in the domain.
    pub const ITEM_NOT_FOUND: &str = "could not be found";
    /// `errSecNoTrustSettings` (-25263), "No Trust Settings were found.":
    /// `remove-trusted-cert` in a domain that holds no trust settings at all.
    pub const NO_TRUST_SETTINGS: &str = "no trust settings were found";
}

/// Why a trust change failed, when it is one of the known causes (`reason`
/// of a change in `fix-proxy-trust --json`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FailureReason {
    /// Refused up front: this session cannot answer the authorization the
    /// change needs (no graphical session, the login window, or another
    /// user at the Mac's screen). It needs the user at the Mac's own screen
    /// or over Screen Sharing.
    NeedsConsoleUser,
    /// The `security` call ran and macOS answered that it could not present
    /// the trust-settings authorization ("no user interaction was
    /// possible"). That happens with nobody at the screen; the replaced
    /// `osascript` mechanism also produced it with the user at the screen
    /// (decision Q102), so this reason does not say which.
    InteractionNotPossible,
    /// The authorization dialog was cancelled.
    AuthorizationCanceled,
    /// The dialog was answered with credentials that are not an
    /// administrator's.
    AuthorizationDenied,
}

/// A failed change, explained.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnosis {
    /// The known cause, if any.
    pub reason: Option<FailureReason>,
    /// What to tell the operator.
    pub message: String,
}

/// The message of a change that needs the user at the Mac's own screen,
/// because `why` (refused up front, [`FailureReason::NeedsConsoleUser`]).
pub fn needs_console_user_message(why: &str) -> String {
    format!(
        "The macOS trust settings change only after an administrator approves macOS's \
         authorization dialog on the Mac's own screen, and {why}. Nothing was changed. Run \
         `{FIX_PROXY_TRUST_COMMAND}` again, without sudo, from a terminal on the Mac itself (at \
         its screen, or over Screen Sharing), logged in as this user. Running it over SSH while \
         nobody is at the Mac's screen does not help, with or without sudo: since macOS 11 the \
         change needs that authorization even for root."
    )
}

/// The message of a `security` call macOS could not present the
/// trust-settings authorization for ([`FailureReason::InteractionNotPossible`]).
///
/// Nobody at the screen is the usual cause. When the session shows its own
/// user at the screen in the graphical session, that is not the cause, and
/// the message says so and names what else keeps the dialog from this
/// process: a terminal multiplexer server started outside the graphical
/// session, whose shells inherit that server's session (decision Q107).
pub fn interaction_not_possible_message(session: &SessionSignals) -> String {
    let lead = "The `security` call could not present the macOS trust-settings authorization \
                (macOS: \"no user interaction was possible\"), so nothing was changed.";
    let reach = session.reach();
    let user_at_screen = reach == PromptReach::Here
        && session.gui_session == Some(true)
        && session.console_uid.is_some()
        && session.console_uid == session.user_uid;
    if user_at_screen {
        return format!(
            "{lead} This session is in the graphical login session of the user at the Mac's \
             screen, so nobody being at the screen is not the cause. Run \
             `{FIX_PROXY_TRUST_COMMAND}` from a new window of a terminal app on the Mac itself \
             (Terminal or iTerm2), logged in as this user, without sudo and outside tmux or \
             screen, so that macOS shows its dialog there."
        );
    }
    let context = match &reach {
        PromptReach::Unreachable { why } | PromptReach::OnTheMacsScreen { why } => {
            format!(" (here, {why})")
        }
        PromptReach::Here => String::new(),
    };
    format!(
        "{lead} That happens when nobody is at the Mac's screen to answer it{context}. Run \
         `{FIX_PROXY_TRUST_COMMAND}` again, without sudo, from a terminal on the Mac itself (at \
         its screen, or over Screen Sharing), logged in as this user. Running it over SSH while \
         nobody is at the Mac's screen does not help."
    )
}

/// Explain the failure `error` of a trust change made in `session`. The
/// error code (or, without one, `security`'s message) decides the cause; the
/// session only chooses the wording.
pub fn diagnose(error: &TrustCallError, session: &SessionSignals) -> Diagnosis {
    let text = error.output.to_ascii_lowercase();
    let reason = match error.code {
        Some(ERR_AUTHORIZATION_INTERACTION_NOT_ALLOWED | ERR_SEC_INTERACTION_NOT_ALLOWED) => {
            Some(FailureReason::InteractionNotPossible)
        }
        Some(ERR_AUTHORIZATION_CANCELED) => Some(FailureReason::AuthorizationCanceled),
        Some(ERR_AUTHORIZATION_DENIED | ERR_SEC_AUTH_FAILED) => {
            Some(FailureReason::AuthorizationDenied)
        }
        // `security` prints the Security framework's message without the
        // code, such as `SecTrustSettingsSetTrustSettings: The authorization
        // was denied since no user interaction was possible.`
        _ if text.contains(message::INTERACTION_NOT_POSSIBLE)
            || text.contains(message::INTERACTION_NOT_ALLOWED) =>
        {
            Some(FailureReason::InteractionNotPossible)
        }
        _ if text.contains(message::CANCELED) => Some(FailureReason::AuthorizationCanceled),
        _ if text.contains(message::DENIED) || text.contains(message::AUTH_FAILED) => {
            Some(FailureReason::AuthorizationDenied)
        }
        _ => None,
    };
    let reach = session.reach();
    let remote_hint = |why: &str| {
        format!(
            " The authorization dialog appears on the Mac's own screen and {why}, so it must be \
             answered there or over Screen Sharing."
        )
    };
    let message = match reason {
        Some(FailureReason::InteractionNotPossible) => interaction_not_possible_message(session),
        // `diagnose` never yields it: it is the up-front refusal's.
        Some(FailureReason::NeedsConsoleUser) => needs_console_user_message(match &reach {
            PromptReach::Unreachable { why } | PromptReach::OnTheMacsScreen { why } => why,
            PromptReach::Here => "nobody could answer it",
        }),
        Some(FailureReason::AuthorizationCanceled) => {
            let mut message = format!(
                "The macOS authorization dialog was cancelled, so nothing was changed. Run \
                 `{FIX_PROXY_TRUST_COMMAND}` again and approve the dialog."
            );
            if let PromptReach::OnTheMacsScreen { why } = &reach {
                message.push_str(&remote_hint(why));
            }
            message
        }
        Some(FailureReason::AuthorizationDenied) => format!(
            "macOS refused the authorization: the name and password given are not an \
             administrator's. Nothing was changed. Run `{FIX_PROXY_TRUST_COMMAND}` again and \
             authenticate as an administrator."
        ),
        None => {
            let mut message = format!("the trust change failed: {}", error.output);
            if let PromptReach::OnTheMacsScreen { why } = &reach {
                message.push('.');
                message.push_str(&remote_hint(why));
            }
            message
        }
    };
    Diagnosis { reason, message }
}

// ---- The command lines --------------------------------------------------

fn argv(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_string()).collect()
}

/// `security login-keychain`: prints the path of this user's login keychain
/// (`man security`, "login-keychain").
pub fn login_keychain_command() -> Vec<String> {
    argv(&[SECURITY_TOOL, "login-keychain"])
}

/// The path `security login-keychain` printed (`    "/Users/…/login.keychain-db"`).
/// Only the indentation and the surrounding quotes are removed, so a path
/// with spaces or quotes inside it is kept whole.
pub fn parse_keychain_path(stdout: &str) -> Option<String> {
    let line = stdout.lines().map(str::trim).find(|line| !line.is_empty())?;
    let path = line.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')).unwrap_or(line);
    (!path.is_empty()).then(|| path.to_string())
}

/// Accept `path` as the login keychain of the user whose home is `home`
/// only when it is a keychain file (`.keychain-db`, or `.keychain` before
/// macOS 10.12) at an absolute path inside that home, with no `.` or `..`
/// component. A trust change adds the CA to this keychain, so anything else
/// `security login-keychain` might print (another user's keychain, the
/// System keychain, a relative path) is refused rather than written.
pub fn check_login_keychain(path: &str, home: &std::path::Path) -> Result<(), String> {
    use std::path::{Component, Path};
    let candidate = Path::new(path);
    // `Path::components` drops interior `.` components and repeated
    // separators, so the text itself is checked: every segment after the
    // leading `/` is a plain name.
    let plain_text = |text: &str| {
        text.strip_prefix('/').is_some_and(|rest| {
            rest.split('/')
                .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
        })
    };
    let plain = |p: &Path| {
        p.is_absolute()
            && p.components()
                .all(|component| matches!(component, Component::RootDir | Component::Normal(_)))
    };
    let is_keychain = candidate
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".keychain-db") || name.ends_with(".keychain"));
    if plain_text(path)
        && plain(candidate)
        && plain(home)
        && candidate.starts_with(home)
        && candidate != home
        && is_keychain
    {
        Ok(())
    } else {
        Err(format!(
            "`security login-keychain` named {path:?}, which is not a keychain inside this user's \
             home ({}); nothing was changed",
            home.display()
        ))
    }
}

/// Trust the certificate file `cert_path` as a root for SSL only, in the
/// admin trust domain (`-d`), adding the certificate to `keychain` (the
/// login keychain).
pub fn trust_command(cert_path: &str, keychain: &str) -> Vec<String> {
    argv(&[
        SECURITY_TOOL,
        "add-trusted-cert",
        "-d",
        "-r",
        "trustRoot",
        "-p",
        "ssl",
        "-k",
        keychain,
        cert_path,
    ])
}

/// Remove the admin-domain trust setting of the certificate file
/// `cert_path`, wherever the certificate is kept.
pub fn remove_trust_command(cert_path: &str) -> Vec<String> {
    argv(&[SECURITY_TOOL, "remove-trusted-cert", "-d", cert_path])
}

/// List the SHA-1 hashes of every certificate in `keychain`.
pub fn find_certificates_command(keychain: &str) -> Vec<String> {
    argv(&[SECURITY_TOOL, "find-certificate", "-a", "-Z", keychain])
}

/// Delete the certificate whose SHA-1 is `sha1_hex` from `keychain`.
pub fn delete_certificate_command(sha1_hex: &str, keychain: &str) -> Vec<String> {
    argv(&[
        SECURITY_TOOL,
        "delete-certificate",
        "-Z",
        sha1_hex,
        keychain,
    ])
}

/// Whether `security find-certificate -a -Z` printed a certificate whose
/// SHA-1 is `sha1_hex` (a `SHA-1 hash: <HEX>` line per certificate).
pub fn listing_has_sha1(stdout: &str, sha1_hex: &str) -> bool {
    stdout.lines().any(|line| {
        line.trim()
            .strip_prefix("SHA-1 hash:")
            .is_some_and(|hash| hash.trim().eq_ignore_ascii_case(sha1_hex))
    })
}

/// The SHA-1 of a DER certificate, uppercase hex (what `security
/// delete-certificate -Z` takes).
pub fn sha1_hex(cert_der: &[u8]) -> String {
    hex::encode_upper(sha1::Sha1::digest(cert_der))
}

/// The command that deletes a copy of a certificate (SHA-1 `sha1_hex`) an
/// earlier version put into the System keychain: the one step that needs
/// root, which the repair only names.
pub fn delete_from_system_keychain_hint(sha1_hex: &str) -> String {
    format!("sudo {SECURITY_TOOL} delete-certificate -Z {sha1_hex} {SYSTEM_KEYCHAIN}")
}

// ---- Running `security` -------------------------------------------------

/// What a command printed, and whether it succeeded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandOutput {
    /// It exited with status 0.
    pub success: bool,
    /// Its stdout.
    pub stdout: String,
    /// Its stderr.
    pub stderr: String,
}

/// Runs one command as this process's own user: `argv[0]` with the rest as
/// separate arguments, never through a shell, so a path cannot be read as
/// anything but one argument.
pub trait CommandRunner: Send + Sync {
    /// Run `argv` to completion. `Err` when it could not be started.
    fn run(&self, argv: &[String]) -> Result<CommandOutput, String>;
}

/// The real runner. stdin is `/dev/null`: the authorization is macOS's own
/// dialog, never the terminal, and `security` reads nothing else.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessRunner;

impl CommandRunner for ProcessRunner {
    fn run(&self, argv: &[String]) -> Result<CommandOutput, String> {
        let (program, args) = argv.split_first().ok_or("an empty command")?;
        let output = std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .reliable_output()
            .map_err(|error| format!("could not run {program}: {error}"))?;
        Ok(CommandOutput {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

/// The trust changes, made with `security` run as this user (decision
/// Q107): the module documentation has the reasons.
pub struct SecurityCli<R> {
    runner: R,
    /// The home directory of the user `security` runs as: the login
    /// keychain must be inside it ([`check_login_keychain`]).
    home: std::path::PathBuf,
}

impl<R: CommandRunner> SecurityCli<R> {
    /// Changes made through `runner`, for the user whose home is `home`.
    pub fn new(runner: R, home: impl Into<std::path::PathBuf>) -> Self {
        Self {
            runner,
            home: home.into(),
        }
    }

    /// Run `argv`; a failure carries `security`'s stderr.
    fn run(&self, argv: &[String]) -> Result<String, TrustCallError> {
        let output = self.runner.run(argv).map_err(TrustCallError::other)?;
        if output.success {
            return Ok(output.stdout);
        }
        let mut error = TrustCallError::from_output(&output.stderr);
        if error.output.is_empty() {
            error.output = format!("`{}` failed", argv.join(" "));
        }
        Err(error)
    }

    /// This user's login keychain, refused unless it is inside the user's
    /// home ([`check_login_keychain`]).
    pub fn login_keychain(&self) -> Result<String, TrustCallError> {
        let stdout = self.run(&login_keychain_command())?;
        let path = parse_keychain_path(&stdout).ok_or_else(|| {
            TrustCallError::other("`security login-keychain` printed no keychain".to_string())
        })?;
        check_login_keychain(&path, &self.home).map_err(TrustCallError::other)?;
        Ok(path)
    }

    /// Trust `cert_pem` for SSL (macOS shows its authorization dialog).
    pub fn trust(&self, cert_pem: &str) -> Result<(), TrustCallError> {
        let keychain = self.login_keychain()?;
        let (_dir, path) = cert_file(cert_pem)?;
        self.run(&trust_command(&path, &keychain)).map(drop)
    }

    /// Remove the trust of `cert_pem` (macOS shows its authorization
    /// dialog), then delete it from the login keychain if it is there. A
    /// certificate whose trust setting is already gone counts as removed.
    pub fn untrust(&self, cert_pem: &str, cert_der: &[u8]) -> Result<(), TrustCallError> {
        let (_dir, path) = cert_file(cert_pem)?;
        match self.run(&remove_trust_command(&path)) {
            Ok(_) => {}
            Err(error) if already_removed(&error) => {}
            Err(error) => return Err(error),
        }
        let keychain = self.login_keychain()?;
        let sha1 = sha1_hex(cert_der);
        if listing_has_sha1(&self.run(&find_certificates_command(&keychain))?, &sha1) {
            self.run(&delete_certificate_command(&sha1, &keychain))?;
        }
        Ok(())
    }
}

/// Whether a failed `remove-trusted-cert` means the trust setting is already
/// gone: the certificate has none in the domain (`errSecItemNotFound`), or
/// the domain holds no trust settings at all (`errSecNoTrustSettings`).
fn already_removed(error: &TrustCallError) -> bool {
    let text = error.output.to_ascii_lowercase();
    text.contains(message::ITEM_NOT_FOUND) || text.contains(message::NO_TRUST_SETTINGS)
}

/// Write `cert_pem` to a fresh file in a directory only this process
/// created (mode `0700`, removed with the returned guard), for `security`
/// to read.
fn cert_file(cert_pem: &str) -> Result<(tempfile::TempDir, String), TrustCallError> {
    let dir = tempfile::tempdir()
        .map_err(|error| TrustCallError::other(format!("temporary directory: {error}")))?;
    let path = dir.path().join("proxy-ca.pem");
    std::fs::write(&path, cert_pem)
        .map_err(|error| TrustCallError::other(format!("write {}: {error}", path.display())))?;
    Ok((dir, path.to_string_lossy().into_owned()))
}

/// Refuse a trust change made as root through `sudo`: the certificate would
/// go into root's login keychain, out of reach of the user's agents, and the
/// authorization needs no root (decision Q107).
pub fn refuse_sudo(euid: u32, sudo_uid: Option<&str>) -> Result<(), TrustCallError> {
    if euid == 0 && sudo_uid.is_some_and(|value| !value.trim().is_empty()) {
        return Err(TrustCallError::other(format!(
            "this command runs as root through sudo, and the proxy CAs must be trusted for the \
             user the agents run as. Run `{FIX_PROXY_TRUST_COMMAND}` without sudo: macOS asks \
             for an administrator's password in its own dialog."
        )));
    }
    Ok(())
}

/// How long a session probe ([`probe_stdout`]) may take.
#[cfg(any(target_os = "macos", test))]
pub const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// The stdout of `program args` when it exits successfully within `timeout`,
/// `None` otherwise. Used for the read-only session probes (`launchctl
/// managername`, `tmux show-environment`): a probe that hangs, such as a tmux
/// client whose server does not answer, must not hang the repair. A probe
/// still running at the deadline is killed: that is this process's own
/// child (the client), never the server it talks to. Its stdout goes to a
/// temporary file rather than a pipe, so a chatty probe cannot fill a pipe
/// and stall before the deadline is checked.
#[cfg(any(target_os = "macos", test))]
pub fn probe_stdout(program: &str, args: &[&str], timeout: std::time::Duration) -> Option<String> {
    use std::io::{Read as _, Seek as _};
    use std::process::{Command, Stdio};
    use wait_timeout::ChildExt as _;

    let mut out = tempfile::tempfile().ok()?;
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(out.try_clone().ok()?))
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let status = match child.wait_timeout(timeout) {
        Ok(Some(status)) => status,
        Ok(None) | Err(_) => {
            // Best effort: the probe's answer is discarded either way.
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
    };
    if !status.success() {
        return None;
    }
    let mut text = String::new();
    out.rewind().ok()?;
    out.read_to_string(&mut text).ok()?;
    Some(text)
}

/// The system trust probe of this host: `Some` on macOS only.
pub fn production() -> Option<std::sync::Arc<dyn SystemTrust>> {
    #[cfg(target_os = "macos")]
    {
        Some(std::sync::Arc::new(macos::MacSystemTrust::new()))
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

#[cfg(target_os = "macos")]
pub mod macos {
    //! The macOS trust settings.

    use std::os::unix::fs::MetadataExt as _;

    use ah_macos_keychain::{SslTrust, TrustDomain, ssl_trust};

    #[cfg(test)]
    use super::{CommandRunner as _, login_keychain_command, parse_keychain_path};
    use super::{
        PROBE_TIMEOUT, ProcessRunner, SecurityCli, SessionSignals, SystemTrust, TrustCallError,
        TrustState, acting_uid, probe_stdout, refuse_sudo, tmux_environment_has_ssh,
    };

    /// The macOS trust settings, read through Security.framework and changed
    /// with `security` run as this user ([`SecurityCli`]).
    pub struct MacSystemTrust {
        cli: SecurityCli<ProcessRunner>,
    }

    impl MacSystemTrust {
        /// The trust settings of this Mac.
        pub fn new() -> Self {
            Self {
                cli: SecurityCli::new(ProcessRunner, user_home()),
            }
        }

        /// The trust changes never run as root through sudo.
        fn not_under_sudo() -> Result<(), TrustCallError> {
            refuse_sudo(
                nix::unistd::geteuid().as_raw(),
                std::env::var("SUDO_UID").ok().as_deref(),
            )
        }
    }

    /// The home directory of the user this process runs as, from the user
    /// database rather than `$HOME`, which the environment can point
    /// anywhere. Empty when unknown, which makes every login keychain
    /// refused ([`super::check_login_keychain`]).
    fn user_home() -> std::path::PathBuf {
        nix::unistd::User::from_uid(nix::unistd::geteuid())
            .ok()
            .flatten()
            .map(|user| user.dir)
            .unwrap_or_default()
    }

    impl Default for MacSystemTrust {
        fn default() -> Self {
            Self::new()
        }
    }

    impl SystemTrust for MacSystemTrust {
        fn state(&self, cert_der: &[u8]) -> Result<TrustState, String> {
            for domain in [TrustDomain::Admin, TrustDomain::User] {
                match ssl_trust(cert_der, domain).map_err(|error| error.to_string())? {
                    SslTrust::Trusted => return Ok(TrustState::Trusted),
                    SslTrust::Denied => return Ok(TrustState::Denied),
                    SslTrust::NotTrusted => {}
                }
            }
            Ok(TrustState::NotTrusted)
        }

        fn trust(&self, cert_pem: &str, _sha256: &str) -> Result<(), TrustCallError> {
            Self::not_under_sudo()?;
            self.cli.trust(cert_pem)
        }

        fn untrust(&self, cert_pem: &str, _sha256: &str) -> Result<(), TrustCallError> {
            Self::not_under_sudo()?;
            let der = super::super::pem_to_der(cert_pem).map_err(TrustCallError::other)?;
            self.cli.untrust(cert_pem, &der)
        }

        fn session(&self) -> SessionSignals {
            let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
            let ssh_env = set("SSH_CONNECTION") || set("SSH_CLIENT") || set("SSH_TTY");
            // `tmux` reaches only the server `$TMUX` names (the one this
            // process runs under) and only reads the session environment.
            let tmux_attached_over_ssh = set("TMUX")
                && probe_stdout(
                    "tmux",
                    &["show-environment", "SSH_CONNECTION"],
                    PROBE_TIMEOUT,
                )
                .is_some_and(|stdout| tmux_environment_has_ssh(&stdout));
            let gui_session = probe_stdout("/bin/launchctl", &["managername"], PROBE_TIMEOUT)
                .map(|stdout| stdout.trim() == "Aqua");
            let console_uid = std::fs::metadata("/dev/console").ok().map(|meta| meta.uid());
            let sudo_uid = std::env::var("SUDO_UID").ok();
            let user_uid = Some(acting_uid(
                nix::unistd::getuid().as_raw(),
                sudo_uid.as_deref(),
            ));
            SessionSignals {
                ssh_env,
                tmux_attached_over_ssh,
                gui_session,
                console_uid,
                user_uid,
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The probe of this Mac's session yields a user and a console owner
        /// (it reads only; it runs no privileged command).
        #[test]
        #[serial_test::parallel(env)]
        fn the_session_probe_reads_the_users() {
            let signals = MacSystemTrust::new().session();
            assert!(signals.user_uid.is_some(), "{signals:?}");
            assert!(signals.console_uid.is_some(), "{signals:?}");
        }

        /// The real `security login-keychain` names this user's login
        /// keychain, the keychain the trust change adds the CA to (decision
        /// Q107). Read-only: no keychain or trust setting is changed.
        ///
        /// A per-user login keychain is created by a GUI login, so an account
        /// that has never had one -- a CI runner's service account -- has no
        /// login keychain at all, and `security login-keychain` answers with
        /// `/Library/Keychains/System.keychain` instead. Refusing that is
        /// exactly what [`check_login_keychain`] is for, and the refusal is
        /// what this host produces; there is no login keychain here for the
        /// test to be about, so it records a skip rather than asserting that
        /// the host has a desktop user (2026-10-30, `Rust tests |
        /// aarch64-darwin`: home `/var/lib/github-runners`, named keychain
        /// `/Library/Keychains/System.keychain`).
        #[test]
        #[serial_test::parallel(env)]
        fn the_login_keychain_is_this_users() {
            let home = user_home();
            let named = ProcessRunner
                .run(&login_keychain_command())
                .ok()
                .filter(|output| output.success)
                .and_then(|output| parse_keychain_path(&output.stdout));
            let under_home = named
                .as_deref()
                .is_some_and(|path: &str| home.to_str().is_some_and(|home| path.starts_with(home)));
            if !under_home {
                let reason = match named.as_deref() {
                    Some(path) => format!(
                        "`security login-keychain` named {path}, which is not inside this \
                         user's home ({}): this account has no login keychain of its own",
                        home.display()
                    ),
                    None => "`security login-keychain` named no keychain".to_string(),
                };
                ci_skip_tracker::record_skipped_test("the_login_keychain_is_this_users", &reason);
                #[allow(clippy::disallowed_methods)] // test-only skip diagnostic
                {
                    eprintln!("[skip the_login_keychain_is_this_users] {reason}");
                }
                return;
            }

            let keychain = SecurityCli::new(ProcessRunner, home)
                .login_keychain()
                .expect("security login-keychain");
            assert_eq!(
                Some(keychain.as_str()),
                named.as_deref(),
                "the accepted keychain is the one `security` named"
            );
            assert!(
                keychain.ends_with(".keychain-db") || keychain.ends_with(".keychain"),
                "{keychain}"
            );
        }
    }
}
