// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A debug-build-only seam for the CLI tests of `ah health fix-proxy-trust`
//! on any host: [`FAKE_MACOS_ENV`] names a JSON script, and the command then
//! runs against a macOS-shaped context made of fakes (an in-memory key store
//! and scripted system trust settings) instead of this host's.
//!
//! The module is compiled only with `debug_assertions`, as
//! `AH_TEST_PROXY_CA_KEY_IN_FILE` is honoured only by a debug build
//! (`specs/Remote-LLM-Proxy-Trust.md` § CA trust and key custody, "Tests"):
//! a release build has no way to be pointed at fake trust settings. With the
//! seam, nothing reaches a real keychain, Secret Service or trust store.
//!
//! The script:
//!
//! ```json
//! {
//!   "session": { "ssh_env": true, "gui_session": false, "console_uid": 501, "user_uid": 501 },
//!   "trust_error": { "code": -60006, "output": "User canceled. (-128)" },
//!   "trusted": ["/tmp/…/remote-ca.pem"]
//! }
//! ```
//!
//! `session` is the [`SessionSignals`] the repair sees; `trust_error`, when
//! present, is what every trust change fails with (otherwise it succeeds and
//! the certificate reads as trusted afterwards). `trusted` names PEM files of
//! certificates the trust settings trust from the start. The remote proxy is
//! the configured `[llm-proxy]` one, as in production.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ah_proxy_ca_custody::{CustodyPlatform, KeyringCaKeyStore};
use anyhow::Context as _;
use serde::Deserialize;

use super::ProxyTrustContext;
use super::system_trust::{SessionSignals, SystemTrust, TrustCallError, TrustState};

/// The variable naming the script.
pub const FAKE_MACOS_ENV: &str = "AH_TEST_PROXY_TRUST_FAKE_MACOS";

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
struct ErrorScript {
    code: Option<i32>,
    output: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Script {
    #[serde(default)]
    session: SessionScript,
    trust_error: Option<ErrorScript>,
    /// PEM files of certificates the trust settings trust from the start.
    #[serde(default)]
    trusted: Vec<PathBuf>,
}

/// Scripted trust settings, in memory.
struct ScriptedTrust {
    trusted: Mutex<HashSet<Vec<u8>>>,
    session: SessionSignals,
    error: Option<TrustCallError>,
}

impl ScriptedTrust {
    fn result(&self, cert_pem: &str, trusted: bool) -> Result<(), TrustCallError> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        let der = super::pem_to_der(cert_pem).map_err(TrustCallError::other)?;
        let mut set = self.trusted.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if trusted {
            set.insert(der);
        } else {
            set.remove(&der);
        }
        Ok(())
    }
}

impl SystemTrust for ScriptedTrust {
    fn state(&self, cert_der: &[u8]) -> Result<TrustState, String> {
        let set = self.trusted.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(if set.contains(cert_der) {
            TrustState::Trusted
        } else {
            TrustState::NotTrusted
        })
    }

    fn trust(&self, cert_pem: &str, _sha256: &str) -> Result<(), TrustCallError> {
        self.result(cert_pem, true)
    }

    fn untrust(&self, cert_pem: &str, _sha256: &str) -> Result<(), TrustCallError> {
        self.result(cert_pem, false)
    }

    fn session(&self) -> SessionSignals {
        self.session.clone()
    }
}

/// The fake macOS context, when [`FAKE_MACOS_ENV`] is set.
pub fn context_from_env(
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
    let trust = ScriptedTrust {
        trusted: Mutex::new(trusted),
        session,
        error: script.trust_error.map(|error| TrustCallError {
            code: error.code,
            output: error.output,
        }),
    };
    Ok(Some(ProxyTrustContext {
        platform: CustodyPlatform::MacOs,
        key_store: Arc::new(KeyringCaKeyStore::in_memory("the test Keychain")?),
        system_trust: Some(Arc::new(trust)),
        state_dir: crate::llm_proxy_client::default_state_dir()?,
        // The configured `[llm-proxy]` server, as in production: the CLI
        // tests point it at a stand-in server (decision Q105).
        remote: super::production::configured_remote(),
        serve_remote_dir,
        systemd_credential: None,
    }))
}
