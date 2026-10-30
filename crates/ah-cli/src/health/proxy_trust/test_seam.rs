// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A debug-build-only seam for the CLI tests of `ah health fix-proxy-trust`
//! on any host: [`FAKE_MACOS_ENV`] names a JSON script, and the command then
//! runs against a macOS-shaped context made of fakes (an in-memory key store
//! and a scripted `security` tool) instead of this host's.
//!
//! The module is compiled only with `debug_assertions`, as
//! `AH_TEST_PROXY_CA_KEY_IN_FILE` is honoured only by a debug build
//! (`specs/Remote-LLM-Proxy-Trust.md` § CA trust and key custody, "Tests"):
//! a release build has no way to be pointed at fake trust settings. With the
//! seam, nothing reaches a real keychain, Secret Service or trust store.
//!
//! The key store is in memory, unless the harness also names a simulated
//! Keychain (`AH_TEST_PROXY_CA_SIMULATED_KEYCHAIN`,
//! `ah_proxy_ca_custody::simulated_keychain`), which binds each item to the
//! build of `ah` that created or approved it as macOS does, so that two
//! builds of `ah` can be run against one device (decision Q108).
//!
//! The trust changes go through the real mechanism, [`SecurityCli`]
//! (decision Q107), whose commands reach [`ScriptedSecurity`] instead of
//! `/usr/bin/security`: it answers `login-keychain`, `add-trusted-cert`,
//! `remove-trusted-cert`, `find-certificate` and `delete-certificate` the
//! way the tool does, from in-memory trust settings and an in-memory login
//! keychain.
//!
//! The script:
//!
//! ```json
//! {
//!   "session": { "ssh_env": true, "gui_session": false, "console_uid": 501, "user_uid": 501 },
//!   "trust_settings_error": "SecTrustSettingsSetTrustSettings: The authorization was canceled by the user.",
//!   "command_log": "/tmp/…/security-commands.jsonl",
//!   "trusted": ["/tmp/…/remote-ca.pem"]
//! }
//! ```
//!
//! `session` is the [`SessionSignals`] the repair sees.
//! `trust_settings_error`, when present, is what `security` prints on stderr
//! (with exit status 1) for every `add-trusted-cert` and
//! `remove-trusted-cert`, the calls that need macOS's authorization;
//! otherwise they succeed. `command_log`, when present, is a file to which
//! every command is appended as one JSON array of its argv per line.
//! `trusted` names PEM files of certificates trusted from the start, held in
//! the login keychain as this version adds them. The remote proxy is the
//! configured `[llm-proxy]` one, as in production.

use std::collections::HashSet;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ah_proxy_ca_custody::{CaKeyStore, CustodyPlatform, KeyringCaKeyStore, KeystoreInteraction};
use anyhow::Context as _;
use serde::Deserialize;

use super::ProxyTrustContext;
use super::system_trust::{
    CommandOutput, CommandRunner, SECURITY_TOOL, SecurityCli, SessionSignals, SystemTrust,
    TrustCallError, TrustState, sha1_hex,
};

/// The variable naming the script.
pub const FAKE_MACOS_ENV: &str = "AH_TEST_PROXY_TRUST_FAKE_MACOS";

/// The home of the user the scripted `security` runs as.
const FAKE_HOME: &str = "/Users/fake";

/// The login keychain the scripted `security` reports (never opened).
const FAKE_LOGIN_KEYCHAIN: &str = "/Users/fake/Library/Keychains/login.keychain-db";

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionScript {
    #[serde(default)]
    ssh_env: bool,
    #[serde(default)]
    tmux_attached_over_ssh: bool,
    gui_session: Option<bool>,
    console_uid: Option<u32>,
    user_uid: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Script {
    #[serde(default)]
    session: SessionScript,
    trust_settings_error: Option<String>,
    command_log: Option<PathBuf>,
    /// PEM files of certificates trusted from the start (and in the login
    /// keychain).
    #[serde(default)]
    trusted: Vec<PathBuf>,
}

/// The in-memory state of the scripted `security`: the DER certificates
/// with an admin-domain SSL trust setting, and the DER certificates in the
/// login keychain.
#[derive(Default)]
struct FakeMac {
    trusted: HashSet<Vec<u8>>,
    login_keychain: HashSet<Vec<u8>>,
}

/// A scripted `/usr/bin/security`.
struct ScriptedSecurity {
    mac: Arc<Mutex<FakeMac>>,
    trust_settings_error: Option<String>,
    command_log: Option<PathBuf>,
}

fn ok(stdout: impl Into<String>) -> Result<CommandOutput, String> {
    Ok(CommandOutput {
        success: true,
        stdout: stdout.into(),
        stderr: String::new(),
    })
}

fn failed(stderr: impl Into<String>) -> Result<CommandOutput, String> {
    Ok(CommandOutput {
        success: false,
        stdout: String::new(),
        stderr: stderr.into(),
    })
}

impl ScriptedSecurity {
    fn log(&self, argv: &[String]) -> Result<(), String> {
        let Some(path) = &self.command_log else {
            return Ok(());
        };
        let line = serde_json::to_string(argv).map_err(|error| error.to_string())?;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|error| format!("open {}: {error}", path.display()))?;
        writeln!(file, "{line}").map_err(|error| format!("write {}: {error}", path.display()))
    }

    /// The DER certificate in the PEM file `path`, as `security` reads it.
    fn read_cert(path: &str) -> Result<Vec<u8>, String> {
        let pem = std::fs::read_to_string(path).map_err(|error| format!("read {path}: {error}"))?;
        super::pem_to_der(&pem)
    }
}

impl CommandRunner for ScriptedSecurity {
    fn run(&self, argv: &[String]) -> Result<CommandOutput, String> {
        self.log(argv)?;
        let words: Vec<&str> = argv.iter().map(String::as_str).collect();
        let mut mac = self.mac.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match words.as_slice() {
            [SECURITY_TOOL, "login-keychain"] => ok(format!("    \"{FAKE_LOGIN_KEYCHAIN}\"\n")),
            [
                SECURITY_TOOL,
                "add-trusted-cert",
                "-d",
                "-r",
                "trustRoot",
                "-p",
                "ssl",
                "-k",
                FAKE_LOGIN_KEYCHAIN,
                path,
            ] => {
                let der = Self::read_cert(path)?;
                // `-k` adds the certificate before the trust settings change.
                mac.login_keychain.insert(der.clone());
                if let Some(error) = &self.trust_settings_error {
                    return failed(error.clone());
                }
                mac.trusted.insert(der);
                ok("")
            }
            [SECURITY_TOOL, "remove-trusted-cert", "-d", path] => {
                let der = Self::read_cert(path)?;
                if let Some(error) = &self.trust_settings_error {
                    return failed(error.clone());
                }
                if mac.trusted.remove(&der) {
                    ok("")
                } else {
                    failed(
                        "SecTrustSettingsRemoveTrustSettings: The specified item could not be \
                         found in the keychain.",
                    )
                }
            }
            [
                SECURITY_TOOL,
                "find-certificate",
                "-a",
                "-Z",
                FAKE_LOGIN_KEYCHAIN,
            ] => ok(mac
                .login_keychain
                .iter()
                .map(|der| {
                    format!(
                        "SHA-1 hash: {}\nkeychain: \"{FAKE_LOGIN_KEYCHAIN}\"\n",
                        sha1_hex(der)
                    )
                })
                .collect::<String>()),
            [
                SECURITY_TOOL,
                "delete-certificate",
                "-Z",
                sha1,
                FAKE_LOGIN_KEYCHAIN,
            ] => {
                let before = mac.login_keychain.len();
                mac.login_keychain.retain(|der| !sha1_hex(der).eq_ignore_ascii_case(sha1));
                if mac.login_keychain.len() < before {
                    ok("")
                } else {
                    failed(format!("Unable to delete certificate matching \"{sha1}\""))
                }
            }
            _ => failed(format!("the scripted security does not know {argv:?}")),
        }
    }
}

/// The scripted trust settings: the state read from the same in-memory
/// settings the scripted `security` changes.
struct ScriptedTrust {
    mac: Arc<Mutex<FakeMac>>,
    cli: SecurityCli<ScriptedSecurity>,
    session: SessionSignals,
}

impl SystemTrust for ScriptedTrust {
    fn state(&self, cert_der: &[u8]) -> Result<TrustState, String> {
        let mac = self.mac.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(if mac.trusted.contains(cert_der) {
            TrustState::Trusted
        } else {
            TrustState::NotTrusted
        })
    }

    fn trust(&self, cert_pem: &str, _sha256: &str) -> Result<(), TrustCallError> {
        self.cli.trust(cert_pem)
    }

    fn untrust(&self, cert_pem: &str, _sha256: &str) -> Result<(), TrustCallError> {
        let der = super::pem_to_der(cert_pem).map_err(TrustCallError::other)?;
        self.cli.untrust(cert_pem, &der)
    }

    fn session(&self) -> SessionSignals {
        self.session.clone()
    }
}

/// The fake macOS context, when [`FAKE_MACOS_ENV`] is set.
pub fn context_from_env(
    interaction: KeystoreInteraction,
    serve_remote_dir: Option<PathBuf>,
) -> anyhow::Result<Option<ProxyTrustContext>> {
    let Some(path) = std::env::var_os(FAKE_MACOS_ENV) else {
        return Ok(None);
    };
    let path = PathBuf::from(path);
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("read {FAKE_MACOS_ENV} script {}", path.display()))?;
    let script: Script = serde_json::from_str(&text)
        .with_context(|| format!("parse {FAKE_MACOS_ENV} script {}", path.display()))?;
    let session = SessionSignals {
        ssh_env: script.session.ssh_env,
        tmux_attached_over_ssh: script.session.tmux_attached_over_ssh,
        gui_session: script.session.gui_session,
        console_uid: script.session.console_uid,
        user_uid: script.session.user_uid,
    };
    let mut trusted = HashSet::new();
    for pem_file in &script.trusted {
        let pem = std::fs::read_to_string(pem_file)
            .with_context(|| format!("read the trusted certificate {}", pem_file.display()))?;
        trusted.insert(super::pem_to_der(&pem).map_err(anyhow::Error::msg)?);
    }
    let mac = Arc::new(Mutex::new(FakeMac {
        login_keychain: trusted.clone(),
        trusted,
    }));
    let trust = ScriptedTrust {
        mac: mac.clone(),
        cli: SecurityCli::new(
            ScriptedSecurity {
                mac,
                trust_settings_error: script.trust_settings_error,
                command_log: script.command_log,
            },
            FAKE_HOME,
        ),
        session,
    };
    // The key store: the simulated Keychain when the harness names one
    // (`AH_TEST_PROXY_CA_SIMULATED_KEYCHAIN`, which binds items to the
    // binary that created or approved them, as macOS does; decision Q108),
    // else an in-memory store that binds nothing.
    let (key_store, launch_key_store): (Arc<dyn CaKeyStore>, Arc<dyn CaKeyStore>) =
        if ah_proxy_ca_custody::simulated_keychain_active() {
            (
                crate::agent_launchers::proxy_ca_key_store(interaction),
                crate::agent_launchers::proxy_ca_key_store(KeystoreInteraction::NotAllowed),
            )
        } else {
            let store: Arc<dyn CaKeyStore> =
                Arc::new(KeyringCaKeyStore::in_memory("the test Keychain")?);
            (store.clone(), store)
        };
    Ok(Some(ProxyTrustContext {
        platform: CustodyPlatform::MacOs,
        key_store,
        launch_key_store,
        system_trust: Some(Arc::new(trust)),
        state_dir: crate::llm_proxy_client::default_state_dir()?,
        // The configured `[llm-proxy]` server, as in production: the CLI
        // tests point it at a stand-in server (decision Q105).
        remote: super::production::configured_remote(),
        serve_remote_dir,
        systemd_credential: None,
    }))
}
