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
//! administrator rights: in a graphical session they are obtained through
//! the macOS authorization prompt (`osascript … with administrator
//! privileges`), on a terminal without one through `sudo`, which asks for
//! the password itself. This module never reads, stores or passes a
//! password.
//!
//! The command lines are built by pure functions ([`trust_commands`],
//! [`untrust_commands`], [`elevated_argv`]) so they are tested on every host;
//! only [`macos::MacSystemTrust`] runs them.

use sha1::Digest as _;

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
    fn trust(&self, cert_pem: &str, sha256: &str) -> Result<(), String>;

    /// Remove the trust of `cert_pem` and the certificate itself, obtaining
    /// administrator rights.
    fn untrust(&self, cert_pem: &str, sha256: &str) -> Result<(), String>;
}

/// How administrator rights are obtained.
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

/// The argv that runs `commands` with administrator rights, explaining
/// `why` in the authorization prompt.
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

    use std::process::Command;

    use ah_macos_keychain::{SslTrust, TrustDomain, ssl_trust};

    use super::{
        Elevation, SystemTrust, TrustState, choose_elevation, elevated_argv, sha1_hex,
        trust_commands, untrust_commands,
    };

    /// The macOS trust settings, read through Security.framework and changed
    /// with `security` under administrator rights.
    pub struct MacSystemTrust;

    impl MacSystemTrust {
        fn elevation() -> Elevation {
            let aqua = Command::new("/bin/launchctl")
                .arg("managername")
                .output()
                .ok()
                .is_some_and(|output| String::from_utf8_lossy(&output.stdout).trim() == "Aqua");
            let ssh = std::env::var_os("SSH_CONNECTION").is_some()
                || std::env::var_os("SSH_TTY").is_some();
            choose_elevation(aqua, ssh)
        }

        fn run(commands: &[Vec<String>], why: &str) -> Result<(), String> {
            let argv = elevated_argv(commands, Self::elevation(), why);
            let status = Command::new(&argv[0])
                .args(&argv[1..])
                .status()
                .map_err(|error| format!("could not run {}: {error}", argv[0]))?;
            if status.success() {
                Ok(())
            } else {
                Err(format!(
                    "the privileged `security` call failed ({status}); administrator rights may \
                     have been refused"
                ))
            }
        }

        /// Write `cert_pem` to a fresh file only this process created, for
        /// `security`.
        fn cert_file(cert_pem: &str) -> Result<(tempfile::TempDir, String), String> {
            let dir =
                tempfile::tempdir().map_err(|error| format!("temporary directory: {error}"))?;
            let path = dir.path().join("proxy-ca.pem");
            std::fs::write(&path, cert_pem)
                .map_err(|error| format!("write {}: {error}", path.display()))?;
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

        fn trust(&self, cert_pem: &str, sha256: &str) -> Result<(), String> {
            let (_dir, path) = Self::cert_file(cert_pem)?;
            Self::run(
                &trust_commands(&path),
                &format!(
                    "Agent Harbor wants to trust its LLM proxy CA {} for SSL.",
                    &sha256[..16.min(sha256.len())]
                ),
            )
        }

        fn untrust(&self, cert_pem: &str, sha256: &str) -> Result<(), String> {
            let der = super::super::pem_to_der(cert_pem)?;
            let (_dir, path) = Self::cert_file(cert_pem)?;
            Self::run(
                &untrust_commands(&path, &sha1_hex(&der)),
                &format!(
                    "Agent Harbor wants to remove the trust of its replaced LLM proxy CA {}.",
                    &sha256[..16.min(sha256.len())]
                ),
            )
        }
    }
}
