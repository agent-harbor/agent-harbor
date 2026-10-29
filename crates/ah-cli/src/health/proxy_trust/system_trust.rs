// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The system trust settings (RLP-AREQ2): read, and changed only by the
//! repair command under administrator rights.
//!
//! On macOS a proxy CA is trusted as a root for SSL only, in the admin trust
//! domain, with the certificate in the System keychain:
//!
//! ```text
//! security add-trusted-cert -d -r trustRoot -p ssl -k /Library/Keychains/System.keychain ca.pem
//! ```
//!
//! (`man security`, "add-trusted-cert"). Removing a stale CA Agent Harbor
//! added is `security remove-trusted-cert -d` followed by `security
//! delete-certificate -Z <SHA-1>` on the System keychain. Both need
//! administrator rights: in a graphical session that is not an SSH session
//! they are obtained through the macOS authorization prompt (`osascript …
//! with administrator privileges`), otherwise through `sudo`, which asks for
//! the password itself ([`choose_elevation`]). This module never reads,
//! stores or passes a password.
//!
//! 🚧 **The mechanism is being replaced** (decision Q102,
//! `specs/Remote-LLM-Proxy-Trust.md` § CA trust and key custody, "A session
//! that cannot answer the authorization prompt"). Since macOS 11 a change of
//! the admin trust settings needs an interactive authorization even when it
//! runs as root (<https://developer.apple.com/forums/thread/686068>,
//! <https://developer.apple.com/forums/thread/671582>). On a fleet Mac the
//! `osascript` path failed with "The authorization was denied since no user
//! interaction was possible" (`-60007`) on every attempt, with the operator
//! at the Mac's screen, while `sudo security add-trusted-cert` from a
//! terminal in the graphical session at the screen succeeded. The root
//! context of `do shell script … with administrator privileges` evidently
//! cannot present that second authorization. `sudo` over SSH with nobody at
//! the screen fails the same way.
//!
//! Before a change the repair reads [`SessionSignals`] and refuses up front,
//! with a message naming the Mac's own screen, when nobody can answer
//! ([`PromptReach::Unreachable`]); after a failed change it explains the
//! failure from the error code of the call ([`diagnose`]), using the session
//! to choose wording that is true for what is known.
//!
//! The command lines, the session assessment and the diagnosis are pure
//! functions, tested on every host; only [`macos::MacSystemTrust`] runs
//! commands and probes the session.

use serde::Serialize;
use sha1::Digest as _;

use ah_proxy_ca_custody::FIX_PROXY_TRUST_COMMAND;

/// The System keychain, where trusted proxy CAs go.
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
    /// obtaining administrator rights.
    fn trust(&self, cert_pem: &str, sha256: &str) -> Result<(), TrustCallError>;

    /// Remove the trust of `cert_pem` and the certificate itself, obtaining
    /// administrator rights.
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

/// A failed privileged trust change: the OSStatus or AppleScript error code
/// when the output carries one, and the output itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustCallError {
    /// The error code (`(-60007)` at the end of `osascript`'s message).
    pub code: Option<i32>,
    /// What the call reported (`osascript`'s and `security`'s stderr), or
    /// why it could not run.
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
    /// the parentheses that end `osascript`'s "execution error" message
    /// (such as `User canceled. (-128)`), when there is one.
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
/// AppleScript's `userCanceledErr`, what `osascript` reports when the
/// prompt is cancelled
/// (<https://developer.apple.com/library/archive/documentation/AppleScript/Conceptual/AppleScriptLangGuide/reference/ASLR_error_codes.html>).
pub const APPLESCRIPT_USER_CANCELED: i32 = -128;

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
    /// The privileged call ran and macOS answered that it could not present
    /// the trust-settings authorization ("no user interaction was
    /// possible"). That happens with nobody at the screen, and it has also
    /// happened with the user at the screen (decision Q102), so this reason
    /// does not say which.
    InteractionNotPossible,
    /// The prompt was cancelled.
    AuthorizationCanceled,
    /// The prompt was answered with credentials that are not an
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
        "The macOS trust settings change only after an administrator authorization is approved \
         on the Mac's own screen, and {why}. Nothing was changed. Run \
         `{FIX_PROXY_TRUST_COMMAND}` again from a terminal on the Mac itself (at its screen, or \
         over Screen Sharing), logged in as this user. Running it with sudo over SSH while nobody \
         is at the Mac's screen does not help: since macOS 11 the change needs that \
         authorization even for root."
    )
}

/// The message of a privileged call macOS could not present the
/// trust-settings authorization for ([`FailureReason::InteractionNotPossible`]).
///
/// Nobody at the screen is one cause; on a fleet Mac the same failure came
/// with the operator at the screen, from the root context of the
/// authorization prompt (decision Q102). So the message blames the absence
/// of a user only as one possibility, and when the session shows its own
/// user at the screen in the graphical session, it says that this was not
/// the cause.
pub fn interaction_not_possible_message(session: &SessionSignals) -> String {
    let lead = "The privileged `security` call could not present the macOS trust-settings \
                authorization (macOS: \"no user interaction was possible\"), so nothing was \
                changed.";
    let reach = session.reach();
    let user_at_screen = reach == PromptReach::Here
        && session.gui_session == Some(true)
        && session.console_uid.is_some()
        && session.console_uid == session.user_uid;
    if user_at_screen {
        return format!(
            "{lead} This session is in the graphical login session of the user at the Mac's \
             screen, so nobody being at the screen is not the cause: the way this command obtains \
             administrator rights could not show that authorization from here (a known problem \
             that is being fixed). Run `{FIX_PROXY_TRUST_COMMAND}` from a terminal on the Mac \
             itself, logged in as this user."
        );
    }
    let context = match &reach {
        PromptReach::Unreachable { why } | PromptReach::OnTheMacsScreen { why } => {
            format!(" (here, {why})")
        }
        PromptReach::Here => String::new(),
    };
    format!(
        "{lead} That happens when nobody is at the Mac's screen to answer it{context}, and it has \
         also been seen with the user at the screen. Run `{FIX_PROXY_TRUST_COMMAND}` again from a \
         terminal on the Mac itself (at its screen, or over Screen Sharing), logged in as this \
         user. Running it with sudo over SSH while nobody is at the Mac's screen does not help."
    )
}

/// Explain the failure `error` of a trust change made in `session`. The
/// error code (or, without one, the message) decides the cause; the session
/// only chooses the wording.
pub fn diagnose(error: &TrustCallError, session: &SessionSignals) -> Diagnosis {
    let text = error.output.to_ascii_lowercase();
    let reason = match error.code {
        Some(ERR_AUTHORIZATION_INTERACTION_NOT_ALLOWED | ERR_SEC_INTERACTION_NOT_ALLOWED) => {
            Some(FailureReason::InteractionNotPossible)
        }
        Some(ERR_AUTHORIZATION_CANCELED | APPLESCRIPT_USER_CANCELED) => {
            Some(FailureReason::AuthorizationCanceled)
        }
        Some(ERR_AUTHORIZATION_DENIED | ERR_SEC_AUTH_FAILED) => {
            Some(FailureReason::AuthorizationDenied)
        }
        // `security` itself prints the Security framework's message without
        // the code (`cssmPerror`), and `osascript` then ends with the exit
        // status of the shell script, such as `… no user interaction was
        // possible. (1)`.
        _ if text.contains("no user interaction was possible")
            || text.contains("user interaction is not allowed") =>
        {
            Some(FailureReason::InteractionNotPossible)
        }
        _ if text.contains("canceled by the user") || text.contains("user canceled") => {
            Some(FailureReason::AuthorizationCanceled)
        }
        _ => None,
    };
    let reach = session.reach();
    let remote_hint = |why: &str| {
        format!(
            " The authorization appears on the Mac's own screen and {why}, so it must be answered \
             there or over Screen Sharing."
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
                "The macOS authorization prompt was cancelled, so nothing was changed. Run \
                 `{FIX_PROXY_TRUST_COMMAND}` again and approve the prompt."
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
            let mut message = format!("the privileged `security` call failed: {}", error.output);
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

/// The commands that trust the certificate file `cert_path` for SSL.
pub fn trust_commands(cert_path: &str) -> Vec<Vec<String>> {
    vec![
        [
            SECURITY_TOOL,
            "add-trusted-cert",
            "-d",
            "-r",
            "trustRoot",
            "-p",
            "ssl",
            "-k",
            SYSTEM_KEYCHAIN,
            cert_path,
        ]
        .map(str::to_string)
        .to_vec(),
    ]
}

/// The commands that remove the trust of the certificate file `cert_path`
/// and delete the certificate (by its SHA-1, `sha1_hex`) from the System
/// keychain.
pub fn untrust_commands(cert_path: &str, sha1_hex: &str) -> Vec<Vec<String>> {
    vec![
        [SECURITY_TOOL, "remove-trusted-cert", "-d", cert_path]
            .map(str::to_string)
            .to_vec(),
        [
            SECURITY_TOOL,
            "delete-certificate",
            "-Z",
            sha1_hex,
            SYSTEM_KEYCHAIN,
        ]
        .map(str::to_string)
        .to_vec(),
    ]
}

/// The SHA-1 of a DER certificate, uppercase hex (what `security
/// delete-certificate -Z` takes).
pub fn sha1_hex(cert_der: &[u8]) -> String {
    hex::encode_upper(sha1::Sha1::digest(cert_der))
}

/// Quote `arg` for a POSIX shell.
fn shell_quote(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', r"'\''"))
}

/// One shell script running `commands` in order, stopping at the first
/// failure.
pub fn shell_script(commands: &[Vec<String>]) -> String {
    commands
        .iter()
        .map(|command| command.iter().map(|arg| shell_quote(arg)).collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join(" && ")
}

/// How administrator rights are obtained (🚧 decision Q102: this selection
/// is being replaced, see the module documentation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Elevation {
    /// The macOS authorization prompt (a graphical session).
    AuthorizationPrompt,
    /// `sudo` on the terminal (no graphical session, such as over SSH).
    Sudo,
}

/// Choose the elevation: the authorization prompt in a graphical session
/// (`launchctl managername` answers `Aqua`) that is not an SSH session,
/// `sudo` otherwise.
pub const fn choose_elevation(aqua_session: bool, ssh_session: bool) -> Elevation {
    if aqua_session && !ssh_session {
        Elevation::AuthorizationPrompt
    } else {
        Elevation::Sudo
    }
}

impl SessionSignals {
    /// The elevation for this session ([`choose_elevation`]): a session
    /// whose graphical state could not be read counts as non-graphical.
    pub const fn elevation(&self) -> Elevation {
        choose_elevation(matches!(self.gui_session, Some(true)), self.ssh_env)
    }
}

/// The argv that runs `commands` with administrator rights, explaining
/// `why` in the authorization prompt (`do shell script … with administrator
/// privileges`,
/// <https://developer.apple.com/library/archive/technotes/tn2065/_index.html>).
pub fn elevated_argv(commands: &[Vec<String>], elevation: Elevation, why: &str) -> Vec<String> {
    let script = shell_script(commands);
    match elevation {
        Elevation::AuthorizationPrompt => {
            // AppleScript string literals escape `\` and `"`
            // (https://developer.apple.com/library/archive/documentation/AppleScript/Conceptual/AppleScriptLangGuide/reference/ASLR_classes.html#//apple_ref/doc/uid/TP40000983-CH1g-SW6).
            let escape = |text: &str| text.replace('\\', r"\\").replace('"', "\\\"");
            vec![
                "/usr/bin/osascript".to_string(),
                "-e".to_string(),
                format!(
                    "do shell script \"{}\" with prompt \"{}\" with administrator privileges",
                    escape(&script),
                    escape(why)
                ),
            ]
        }
        Elevation::Sudo => vec![
            "/usr/bin/sudo".to_string(),
            "/bin/sh".to_string(),
            "-c".to_string(),
            script,
        ],
    }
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
        Some(std::sync::Arc::new(macos::MacSystemTrust))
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
    use std::process::{Command, Stdio};

    use ah_macos_keychain::{SslTrust, TrustDomain, ssl_trust};

    use super::{
        Elevation, PROBE_TIMEOUT, SessionSignals, SystemTrust, TrustCallError, TrustState,
        acting_uid, elevated_argv, probe_stdout, sha1_hex, tmux_environment_has_ssh,
        trust_commands, untrust_commands,
    };

    /// The macOS trust settings, read through Security.framework and changed
    /// with `security` under administrator rights ([`elevated_argv`]).
    pub struct MacSystemTrust;

    impl MacSystemTrust {
        fn run(&self, commands: &[Vec<String>], why: &str) -> Result<(), TrustCallError> {
            let elevation = self.session().elevation();
            let argv = elevated_argv(commands, elevation, why);
            // `sudo` asks for the password on the terminal (it opens
            // `/dev/tty`, or falls back to stdin), so stdin stays the
            // terminal's; the authorization prompt needs none.
            let stdin = match elevation {
                Elevation::Sudo => Stdio::inherit(),
                Elevation::AuthorizationPrompt => Stdio::null(),
            };
            // stderr is captured: it carries the error code the failure is
            // diagnosed from.
            let output = Command::new(&argv[0])
                .args(&argv[1..])
                .stdin(stdin)
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .output()
                .map_err(|error| {
                    TrustCallError::other(format!("could not run {}: {error}", argv[0]))
                })?;
            if output.status.success() {
                Ok(())
            } else {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let mut error = TrustCallError::from_output(&stderr);
                if error.output.is_empty() {
                    error.output = format!("{} exited with {}", argv[0], output.status);
                }
                Err(error)
            }
        }

        /// Write `cert_pem` to a fresh file only this process created, for
        /// `security`.
        fn cert_file(cert_pem: &str) -> Result<(tempfile::TempDir, String), TrustCallError> {
            let dir = tempfile::tempdir()
                .map_err(|error| TrustCallError::other(format!("temporary directory: {error}")))?;
            let path = dir.path().join("proxy-ca.pem");
            std::fs::write(&path, cert_pem).map_err(|error| {
                TrustCallError::other(format!("write {}: {error}", path.display()))
            })?;
            Ok((dir, path.to_string_lossy().into_owned()))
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

        fn trust(&self, cert_pem: &str, sha256: &str) -> Result<(), TrustCallError> {
            let (_dir, path) = Self::cert_file(cert_pem)?;
            self.run(
                &trust_commands(&path),
                &format!(
                    "Agent Harbor wants to trust its LLM proxy CA {} for SSL.",
                    &sha256[..16.min(sha256.len())]
                ),
            )
        }

        fn untrust(&self, cert_pem: &str, sha256: &str) -> Result<(), TrustCallError> {
            let der = super::super::pem_to_der(cert_pem).map_err(TrustCallError::other)?;
            let (_dir, path) = Self::cert_file(cert_pem)?;
            self.run(
                &untrust_commands(&path, &sha1_hex(&der)),
                &format!(
                    "Agent Harbor wants to remove the trust of its replaced LLM proxy CA {}.",
                    &sha256[..16.min(sha256.len())]
                ),
            )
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
        fn the_session_probe_reads_the_users() {
            let signals = MacSystemTrust.session();
            assert!(signals.user_uid.is_some(), "{signals:?}");
            assert!(signals.console_uid.is_some(), "{signals:?}");
        }
    }
}
