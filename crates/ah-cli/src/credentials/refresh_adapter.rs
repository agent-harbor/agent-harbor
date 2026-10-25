// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-agent credential **refresh adapters** (milestone M8).
//!
//! A refresh adapter drives a provider login to mint a fresh credential. It
//! generalizes the existing `ah credentials reauth --method web` flow
//! ([`crate::credentials::web_reauth`]) — the "first version" of this
//! automation — into a per-agent abstraction built over two reusable pieces:
//!
//! - the AMPA [`Primitive`](ah_ampa_ui_adapter_sdk::Primitive) trait
//!   (`navigate` / `type_with_cadence` / `click_with_motion` / `evaluate_json` /
//!   `screenshot`), which is how an adapter actually drives the login page; and
//! - a **bound Agent Browser Profile**, which supplies the authenticated
//!   origin/session state the login relies on.
//!
//! Two driving modes share the *same* adapter logic, matching the spec's
//! "Local vs. remote refresh — the automation script is identical":
//!
//! - [`RefreshMode::Web`] launches the agent's own login command with the
//!   browser routed through an AH profile (the existing reauth wrapper, reused
//!   verbatim via [`web_reauth::build_web_acquisition_options`]). This is the
//!   real, human-completes-the-flow path the `ah credentials refresh` CLI uses.
//! - [`RefreshMode::Native`] runs the agent's native login flow unchanged.
//!
//! Independently of the mode, an adapter can be driven through an explicit
//! [`Primitive`] via [`RefreshAdapter::extract_via_primitive`]. That is the
//! deterministic path the M8 verification test exercises against a mock login
//! page: navigate to the provider's login URL, submit the form, and read the
//! minted credential back out with `evaluate_json`. It keeps the
//! adapter→extract→registry path genuinely under test without a live provider.

use ah_ampa_ui_adapter_sdk::{
    MouseMotionOpts, Primitive, PrimitiveError, TypingCadenceOpts, TypingPreset,
};
use ah_credentials::AgentSoftware;
use serde_json::Value;
use thiserror::Error;

use crate::credentials::web_reauth::{
    ProviderLogin, provider_login_for_agent, provider_login_for_service,
};

/// Errors a refresh adapter can return.
#[derive(Debug, Error)]
pub enum RefreshAdapterError {
    /// The agent has no subscription-provider login flow (e.g. an API-key agent).
    #[error("agent '{0}' has no refreshable provider-login flow")]
    Unsupported(&'static str),
    /// The underlying browser/desktop primitive failed.
    #[error("primitive failure during refresh: {0}")]
    Primitive(#[from] PrimitiveError),
    /// The login page did not yield a usable credential payload.
    #[error("refresh did not produce a credential: {0}")]
    NoCredential(String),
    /// The extracted credential was not a JSON object.
    #[error("refreshed credential is not a JSON object")]
    NotJsonObject,
}

/// Which login flow the adapter should drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshMode {
    /// Run the agent's native login flow as before.
    Native,
    /// Route the browser-based login through an Agent Harbor browser profile.
    Web,
}

/// Locators + extraction script for driving a provider login page through an
/// AMPA [`Primitive`]. These describe *where* on the page the adapter types the
/// username/password and *how* it reads the minted credential back out.
///
/// For the real providers these would target the live DOM; the values here are
/// the small, stable contract the deterministic mock login page in the M8 test
/// also implements, so the adapter logic is exercised end to end.
#[derive(Debug, Clone)]
pub struct LoginPageContract {
    /// CSS selector for the username/email input.
    pub username_locator: &'static str,
    /// CSS selector for the password input.
    pub password_locator: &'static str,
    /// CSS selector for the submit button.
    pub submit_locator: &'static str,
    /// JavaScript expression returning the minted credential as a JSON object
    /// (e.g. `window.__ah_refreshed_credential`). Evaluated after submit.
    pub credential_script: &'static str,
}

impl Default for LoginPageContract {
    fn default() -> Self {
        Self {
            username_locator: "input[name=username]",
            password_locator: "input[name=password]",
            submit_locator: "button[type=submit]",
            credential_script: "window.__ah_refreshed_credential",
        }
    }
}

/// Credentials an adapter submits to a provider login page.
#[derive(Debug, Clone)]
pub struct LoginInput {
    /// Account username / email for the provider.
    pub username: String,
    /// Account password / secret for the provider.
    pub password: String,
}

/// A per-agent refresh adapter: it knows which provider login backs the agent
/// and how to drive that login page through an AMPA primitive to mint a fresh
/// credential.
///
/// Concrete adapters are obtained via [`adapter_for_agent`]; the per-agent types
/// ([`CodexAdapter`], [`ClaudeAdapter`], [`CursorAdapter`], [`GeminiAdapter`])
/// delegate to the shared [`web_reauth`] mapping rather than re-encoding any
/// provider knowledge.
#[async_trait::async_trait]
pub trait RefreshAdapter: Send + Sync {
    /// The agent this adapter refreshes.
    fn agent(&self) -> AgentSoftware;

    /// The provider login that backs the agent (e.g. ChatGPT for Codex).
    fn provider_login(&self) -> Result<ProviderLogin, RefreshAdapterError> {
        provider_login_for_agent(self.agent())
            .ok_or(RefreshAdapterError::Unsupported(self.agent().cli_arg()))
    }

    /// The login-page contract for driving this provider through a primitive.
    fn login_page_contract(&self) -> LoginPageContract {
        LoginPageContract::default()
    }

    /// Drive the provider login through the given AMPA [`Primitive`] and a bound
    /// browser profile, returning the freshly minted credential as a JSON
    /// object. This is the deterministic, primitive-driven path:
    ///
    /// 1. `navigate` to the provider's login URL,
    /// 2. `type_with_cadence` the username + password into the form,
    /// 3. `click_with_motion` the submit button,
    /// 4. `evaluate_json` the credential-extraction script and return its value.
    ///
    /// The `bound_profile` is forwarded for provenance/logging; the live binding
    /// of a profile to a session is the primitive's responsibility (a
    /// [`BrowserPrimitive`](ah_ampa_ui_adapter_sdk::BrowserPrimitive) is
    /// constructed from the profile's session handle).
    async fn extract_via_primitive(
        &self,
        primitive: &dyn Primitive,
        bound_profile: &str,
        input: &LoginInput,
    ) -> Result<Value, RefreshAdapterError> {
        let provider = self.provider_login()?;
        let contract = self.login_page_contract();
        drive_login_via_primitive(&provider, &contract, primitive, bound_profile, input).await
    }
}

/// Drive a provider login page through an AMPA [`Primitive`] — the shared
/// navigate→type→click→eval sequence used by both the agent-keyed
/// [`RefreshAdapter`] and the service-keyed [`ServiceRefreshAdapter`], so the
/// automation logic is encoded exactly once.
async fn drive_login_via_primitive(
    provider: &ProviderLogin,
    contract: &LoginPageContract,
    primitive: &dyn Primitive,
    bound_profile: &str,
    input: &LoginInput,
) -> Result<Value, RefreshAdapterError> {
    let _ = bound_profile; // bound at primitive-construction time; kept for callers.

    primitive.navigate(provider.login_url).await?;
    let cadence = TypingCadenceOpts::preset(TypingPreset::Thoughtful);
    primitive
        .type_with_cadence(contract.username_locator, &input.username, &cadence)
        .await?;
    primitive
        .type_with_cadence(contract.password_locator, &input.password, &cadence)
        .await?;
    primitive
        .click_with_motion(contract.submit_locator, &MouseMotionOpts::default())
        .await?;

    let value = primitive.evaluate_json(contract.credential_script).await?;
    if value.is_null() {
        return Err(RefreshAdapterError::NoCredential(format!(
            "{} login page returned no credential",
            provider.display_name
        )));
    }
    if !value.is_object() {
        return Err(RefreshAdapterError::NotJsonObject);
    }
    Ok(value)
}

/// A **service-keyed** refresh adapter — the scaffold that generalizes the
/// agent-keyed [`RefreshAdapter`] to a *named service credential* (Extras
/// §"Credential Integration"), the Figma PAT/OAuth being the first beyond the
/// agent logins. It selects a provider login by **service name** (via
/// [`provider_login_for_service`]) rather than [`AgentSoftware`], and drives it
/// through the same [`drive_login_via_primitive`] sequence to mint/rotate the
/// credential.
///
/// This is a scaffold deliverable: the plumbing (provider selection + primitive
/// driving) and a `figma` entry are wired and exercised against a deterministic
/// mock login page, but no live browser login is performed. The live flow is the
/// same `ah credentials reauth --method web` browser-profile plumbing keyed by
/// service instead of agent.
#[derive(Debug, Clone)]
pub struct ServiceRefreshAdapter {
    service: &'static str,
    provider: ProviderLogin,
    contract: LoginPageContract,
}

impl ServiceRefreshAdapter {
    /// The service this adapter refreshes (e.g. `figma`).
    pub fn service(&self) -> &'static str {
        self.service
    }

    /// The provider login backing this service.
    pub fn provider_login(&self) -> &ProviderLogin {
        &self.provider
    }

    /// The login-page contract used to drive the provider through a primitive.
    pub fn login_page_contract(&self) -> &LoginPageContract {
        &self.contract
    }

    /// Drive the service's provider login through the given AMPA [`Primitive`]
    /// and a bound browser profile, returning the freshly minted credential as a
    /// JSON object. Identical driving logic to
    /// [`RefreshAdapter::extract_via_primitive`], only selected by service.
    pub async fn extract_via_primitive(
        &self,
        primitive: &dyn Primitive,
        bound_profile: &str,
        input: &LoginInput,
    ) -> Result<Value, RefreshAdapterError> {
        drive_login_via_primitive(
            &self.provider,
            &self.contract,
            primitive,
            bound_profile,
            input,
        )
        .await
    }
}

/// Return the service-keyed refresh adapter for a named service, or `None` when
/// the service has no provider-login flow. Mirrors [`adapter_for_agent`] on the
/// service axis; `figma` is the wired scaffold entry.
pub fn service_adapter(service: &str) -> Option<ServiceRefreshAdapter> {
    let provider = provider_login_for_service(service)?;
    Some(ServiceRefreshAdapter {
        service: provider.service,
        provider,
        contract: LoginPageContract::default(),
    })
}

macro_rules! per_agent_adapter {
    ($name:ident, $agent:expr, $doc:literal) => {
        #[doc = $doc]
        #[derive(Debug, Default, Clone, Copy)]
        pub struct $name;

        impl RefreshAdapter for $name {
            fn agent(&self) -> AgentSoftware {
                $agent
            }
        }
    };
}

per_agent_adapter!(
    CodexAdapter,
    AgentSoftware::Codex,
    "Refresh adapter for Codex (backed by the ChatGPT subscription login)."
);
per_agent_adapter!(
    ClaudeAdapter,
    AgentSoftware::Claude,
    "Refresh adapter for Claude (backed by the claude.ai subscription login)."
);
per_agent_adapter!(
    CursorAdapter,
    AgentSoftware::CursorCli,
    "Refresh adapter for the Cursor CLI (backed by the cursor.com login)."
);
per_agent_adapter!(
    GeminiAdapter,
    AgentSoftware::Gemini,
    "Refresh adapter for Gemini (backed by the Google/Gemini login)."
);

/// Return the refresh adapter for an agent, or `None` when the agent has no
/// refreshable provider-login flow. The returned adapter is boxed so callers can
/// treat every agent uniformly.
pub fn adapter_for_agent(agent: AgentSoftware) -> Option<Box<dyn RefreshAdapter>> {
    match agent {
        AgentSoftware::Codex => Some(Box::new(CodexAdapter)),
        AgentSoftware::Claude => Some(Box::new(ClaudeAdapter)),
        AgentSoftware::CursorCli => Some(Box::new(CursorAdapter)),
        AgentSoftware::Gemini => Some(Box::new(GeminiAdapter)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A recording fake [`Primitive`] backed by a tiny in-memory "login page".
    /// It captures every adapter action and, on `evaluate_json`, returns the
    /// credential the caller pre-loaded — standing in for a page that mints a
    /// token after the form is submitted. No live runtime / provider involved.
    struct FakeLoginPrimitive {
        credential: Value,
        calls: Mutex<Vec<String>>,
        submitted: Mutex<bool>,
    }

    impl FakeLoginPrimitive {
        fn new(credential: Value) -> Self {
            Self {
                credential,
                calls: Mutex::new(Vec::new()),
                submitted: Mutex::new(false),
            }
        }
        fn record(&self, s: String) {
            self.calls.lock().expect("lock").push(s);
        }
    }

    #[async_trait::async_trait]
    impl Primitive for FakeLoginPrimitive {
        async fn navigate(&self, url: &str) -> Result<(), PrimitiveError> {
            self.record(format!("navigate {url}"));
            Ok(())
        }
        async fn type_with_cadence(
            &self,
            locator: &str,
            text: &str,
            _opts: &TypingCadenceOpts,
        ) -> Result<(), PrimitiveError> {
            self.record(format!("type {locator}={text}"));
            Ok(())
        }
        async fn click_with_motion(
            &self,
            locator: &str,
            _opts: &MouseMotionOpts,
        ) -> Result<(), PrimitiveError> {
            self.record(format!("click {locator}"));
            *self.submitted.lock().expect("lock") = true;
            Ok(())
        }
        async fn evaluate_json(&self, script: &str) -> Result<Value, PrimitiveError> {
            self.record(format!("eval {script}"));
            // The credential is only "minted" once the form has been submitted.
            if *self.submitted.lock().expect("lock") {
                Ok(self.credential.clone())
            } else {
                Ok(Value::Null)
            }
        }
        async fn screenshot(&self) -> Result<Vec<u8>, PrimitiveError> {
            Ok(Vec::new())
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn adapter_maps_each_supported_agent_to_its_provider() {
        for agent in [
            AgentSoftware::Codex,
            AgentSoftware::Claude,
            AgentSoftware::CursorCli,
            AgentSoftware::Gemini,
        ] {
            let adapter = adapter_for_agent(agent).expect("adapter present");
            assert_eq!(adapter.agent(), agent);
            let provider = adapter.provider_login().expect("provider");
            // The adapter reuses web_reauth's provider mapping rather than
            // re-encoding provider knowledge.
            assert_eq!(
                provider,
                provider_login_for_agent(agent).expect("web_reauth provider")
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn adapter_absent_for_api_key_only_agents() {
        assert!(adapter_for_agent(AgentSoftware::Copilot).is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn service_adapter_selects_provider_by_service_name() {
        let figma = service_adapter("figma").expect("figma service adapter present");
        assert_eq!(figma.service(), "figma");
        assert_eq!(
            figma.provider_login(),
            &provider_login_for_service("figma").expect("web_reauth service provider")
        );
        // A service with no provider-login flow yields no adapter.
        assert!(service_adapter("no-such-service").is_none());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn service_adapter_drives_figma_login_and_returns_credential() {
        let minted = serde_json::json!({
            "name": "figma-pat",
            "service": "figma",
            "kind": "bearer_token",
            "token": "figd_FRESH-figma-pat-123",
        });
        let primitive = FakeLoginPrimitive::new(minted.clone());
        let adapter = service_adapter("figma").expect("figma adapter");
        let input = LoginInput {
            username: "designer@example.com".into(),
            password: "hunter2".into(),
        };

        let out = adapter
            .extract_via_primitive(&primitive, "default", &input)
            .await
            .expect("service refresh extracts a credential");
        assert_eq!(out, minted);

        // The service adapter drove the same navigate→type→click→eval sequence
        // as the agent adapters, against the figma login URL.
        let calls = primitive.calls.lock().expect("lock").clone();
        assert!(calls.iter().any(|c| c.starts_with("navigate https://www.figma.com")));
        assert!(calls.iter().any(|c| c.contains("designer@example.com")));
        assert!(calls.iter().any(|c| c.starts_with("click")));
        assert!(calls.iter().any(|c| c.starts_with("eval")));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn extract_via_primitive_drives_login_and_returns_credential() {
        let minted = serde_json::json!({
            "auth": { "access_token": "fresh-codex-token", "refresh_token": "rt-1" }
        });
        let primitive = FakeLoginPrimitive::new(minted.clone());
        let adapter = CodexAdapter;
        let input = LoginInput {
            username: "alice@example.com".into(),
            password: "hunter2".into(),
        };

        let out = adapter
            .extract_via_primitive(&primitive, "default", &input)
            .await
            .expect("refresh extracts a credential");
        assert_eq!(out, minted);

        // The adapter drove the full navigate→type→click→eval sequence.
        let calls = primitive.calls.lock().expect("lock").clone();
        assert!(calls.iter().any(|c| c.starts_with("navigate https://chatgpt.com")));
        assert!(calls.iter().any(|c| c.contains("alice@example.com")));
        assert!(calls.iter().any(|c| c.starts_with("click")));
        assert!(calls.iter().any(|c| c.starts_with("eval")));
    }
}
