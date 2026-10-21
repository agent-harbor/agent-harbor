// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Gmail API playbooks (`specs/Email-Login-Link-Forwarding.md` § 4,
//! "Provider playbooks").
//!
//! * **Consumer Gmail** (`--via api`): Google lets only service accounts with
//!   domain-wide delegation call `forwardingAddresses.create`
//!   (<https://developers.google.com/gmail/api/reference/rest/v1/users.settings.forwardingAddresses/create>),
//!   so the operator adds the address in Gmail's settings; the playbook waits
//!   for it to appear, confirms it from the login mailbox, and creates the
//!   filter with `users.settings.filters.create` under the
//!   `gmail.settings.basic` scope
//!   (<https://developers.google.com/gmail/api/reference/rest/v1/users.settings.filters/create>).
//! * **Google Workspace with domain-wide delegation**: a service-account JWT
//!   assertion (RFC 7523, as Google documents it at
//!   <https://developers.google.com/identity/protocols/oauth2/service-account#httprest>)
//!   acting as the mailbox user creates the forwarding address, the filter,
//!   and turns forward-all off when it targets the inbound address
//!   (`users.settings.updateAutoForwarding`, delegation only).

use std::time::{Duration, Instant};

use chrono::Utc;
use reqwest::{Method, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zeroize::{Zeroize, Zeroizing};

use super::PlaybookError;
use super::provider::MailProvider;
use super::runner::{AppliedChange, Playbook, RunContext, StepKind, StepSpec};
use super::scope::{
    ForwardingAddress, ForwardingFilter, ForwardingState, GlobalForwarding, sender_criterion,
};
use super::target::PlaybookTarget;

/// The Gmail API's production base URL.
pub const GMAIL_API_BASE: &str = "https://gmail.googleapis.com";
/// Google's token endpoint host (a service-account key's `token_uri`).
pub const GOOGLE_TOKEN_HOST: &str = "oauth2.googleapis.com";
/// Manage basic mail settings (filters, auto-forwarding reads).
pub const SCOPE_SETTINGS_BASIC: &str = "https://www.googleapis.com/auth/gmail.settings.basic";
/// Manage sensitive mail settings (forwarding addresses, auto-forwarding).
pub const SCOPE_SETTINGS_SHARING: &str = "https://www.googleapis.com/auth/gmail.settings.sharing";

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

fn api_error(what: &str, error: impl std::fmt::Display) -> PlaybookError {
    PlaybookError::Api(format!("{what}: {error}"))
}

/// A transport error without its URL: a request URL names the mailbox and,
/// for `forwardingAddresses.delete`, the inbound address (a routing secret).
fn transport_error(what: &str, error: reqwest::Error) -> PlaybookError {
    api_error(what, error.without_url())
}

/// A Google service-account key file (the JSON the Cloud console issues).
#[derive(Deserialize)]
pub struct ServiceAccountKey {
    #[serde(rename = "type")]
    kind: String,
    /// The service account's email (the JWT issuer).
    pub client_email: String,
    private_key: String,
    /// The token endpoint.
    pub token_uri: String,
}

impl Drop for ServiceAccountKey {
    fn drop(&mut self) {
        self.private_key.zeroize();
    }
}

impl std::fmt::Debug for ServiceAccountKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceAccountKey")
            .field("client_email", &self.client_email)
            .field("private_key", &"<redacted>")
            .field("token_uri", &self.token_uri)
            .finish()
    }
}

#[derive(Serialize)]
struct AssertionClaims<'a> {
    iss: &'a str,
    sub: &'a str,
    scope: String,
    aud: &'a str,
    iat: i64,
    exp: i64,
}

impl ServiceAccountKey {
    /// Parse a key file. The text is not kept.
    pub fn from_json(text: &str) -> Result<Self, PlaybookError> {
        let key: Self = serde_json::from_str(text)
            .map_err(|e| PlaybookError::Invalid(format!("service-account key: {e}")))?;
        if key.kind != "service_account"
            || key.client_email.is_empty()
            || key.private_key.is_empty()
            || key.token_uri.is_empty()
        {
            return Err(PlaybookError::Invalid(
                "the file is not a service-account key (type, client_email, private_key and \
                 token_uri are required)"
                    .to_string(),
            ));
        }
        Ok(key)
    }

    /// An access token acting as `subject` with `scopes`, by a signed
    /// JWT-bearer assertion. The key's `token_uri` must be Google's `https`
    /// endpoint (or, for a hermetic target, on the mock).
    pub async fn delegated_access_token(
        &self,
        subject: &str,
        scopes: &[&str],
        target: &PlaybookTarget,
    ) -> Result<Zeroizing<String>, PlaybookError> {
        let token_ok = match target {
            PlaybookTarget::Production => Url::parse(&self.token_uri)
                .is_ok_and(|u| u.scheme() == "https" && u.host_str() == Some(GOOGLE_TOKEN_HOST)),
            PlaybookTarget::Hermetic(_) => target.origin_allowed(&self.token_uri, &[]),
        };
        if !token_ok {
            return Err(PlaybookError::Invalid(format!(
                "the service-account key's token_uri must be https://{GOOGLE_TOKEN_HOST}/token"
            )));
        }
        let now = Utc::now().timestamp();
        let claims = AssertionClaims {
            iss: &self.client_email,
            sub: subject,
            scope: scopes.join(" "),
            aud: &self.token_uri,
            iat: now,
            exp: now + 3600,
        };
        let key = jsonwebtoken::EncodingKey::from_rsa_pem(self.private_key.as_bytes())
            .map_err(|e| PlaybookError::Invalid(format!("service-account private key: {e}")))?;
        let assertion = Zeroizing::new(
            jsonwebtoken::encode(
                &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256),
                &claims,
                &key,
            )
            .map_err(|e| PlaybookError::Invalid(format!("sign the assertion: {e}")))?,
        );
        let client = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|e| transport_error("token client", e))?;
        let response = client
            .post(&self.token_uri)
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                ("assertion", assertion.as_str()),
            ])
            .send()
            .await
            .map_err(|e| transport_error("token request", e))?;
        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            // Google's error body (`error`, `error_description`) is secret-free.
            let reason = body["error_description"]
                .as_str()
                .or(body["error"].as_str())
                .unwrap_or("no reason given");
            return Err(PlaybookError::Api(format!(
                "the token endpoint refused the delegation ({}): {reason}",
                status.as_u16()
            )));
        }
        body["access_token"]
            .as_str()
            .filter(|t| !t.is_empty())
            .map(|t| Zeroizing::new(t.to_string()))
            .ok_or_else(|| PlaybookError::Api("the token response has no access_token".into()))
    }
}

/// A Gmail settings resource: a forwarding address.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiForwardingAddress {
    /// The address.
    pub forwarding_email: String,
    /// `accepted` or `pending`.
    #[serde(default)]
    pub verification_status: String,
}

/// A Gmail settings resource: auto-forwarding.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiAutoForwarding {
    /// Whether forward-all is on.
    #[serde(default)]
    pub enabled: bool,
    /// Its destination.
    #[serde(default)]
    pub email_address: Option<String>,
}

/// A Gmail settings resource: a filter (the parts the scope gate reads).
#[derive(Debug, Clone, Deserialize)]
pub struct ApiFilter {
    /// The filter id.
    #[serde(default)]
    pub id: String,
    /// Its criteria; `from` is the sender criterion.
    #[serde(default)]
    pub criteria: Value,
    /// Its action; `forward` is the destination.
    #[serde(default)]
    pub action: Value,
}

/// A Gmail settings API client for one mailbox (`users/{user}/settings`).
pub struct GmailApi {
    client: reqwest::Client,
    base: Url,
    user: String,
    token: Zeroizing<String>,
}

impl std::fmt::Debug for GmailApi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GmailApi")
            .field("base", &self.base.as_str())
            .field("user", &self.user)
            .field("token", &"<redacted>")
            .finish()
    }
}

impl GmailApi {
    /// A client for `user` (`me` for the token's own mailbox) at the
    /// production API, or on the hermetic mock for a hermetic target.
    pub fn new(
        target: &PlaybookTarget,
        user: &str,
        token: Zeroizing<String>,
    ) -> Result<Self, PlaybookError> {
        let base = match target {
            PlaybookTarget::Production => GMAIL_API_BASE.to_string(),
            PlaybookTarget::Hermetic(endpoint) => endpoint.url(""),
        };
        let base = Url::parse(&base).map_err(|e| api_error("API base", e))?;
        if user.is_empty() || token.is_empty() {
            return Err(PlaybookError::Invalid(
                "a Gmail API user and token are required".into(),
            ));
        }
        let client = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| transport_error("API client", e))?;
        Ok(Self {
            client,
            base,
            user: user.to_string(),
            token,
        })
    }

    fn url(&self, path: &[&str]) -> Result<Url, PlaybookError> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|()| PlaybookError::Api("the API base cannot carry a path".into()))?
            .pop_if_empty()
            .extend(["gmail", "v1", "users", &self.user, "settings"])
            .extend(path);
        Ok(url)
    }

    async fn call(
        &self,
        method: Method,
        path: &[&str],
        body: Option<Value>,
    ) -> Result<Option<Value>, PlaybookError> {
        let what = format!(
            "{method} settings/{}",
            path.first().copied().unwrap_or_default()
        );
        let mut request =
            self.client.request(method, self.url(path)?).bearer_auth(self.token.as_str());
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.map_err(|e| transport_error(&what, e))?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let value: Value = response.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            // Google's `error.message` names the problem, not the request.
            let reason = value["error"]["message"].as_str().unwrap_or("no reason given");
            return Err(PlaybookError::Api(format!(
                "{what} answered {}: {reason}",
                status.as_u16()
            )));
        }
        Ok(Some(value))
    }

    /// `forwardingAddresses.list`.
    pub async fn list_forwarding_addresses(
        &self,
    ) -> Result<Vec<ApiForwardingAddress>, PlaybookError> {
        let value = self.call(Method::GET, &["forwardingAddresses"], None).await?;
        let list = value.map(|v| v["forwardingAddresses"].clone()).unwrap_or(Value::Null);
        if list.is_null() {
            return Ok(Vec::new());
        }
        serde_json::from_value(list).map_err(|e| api_error("forwardingAddresses.list", e))
    }

    /// `forwardingAddresses.create` (domain-wide delegation only).
    pub async fn create_forwarding_address(
        &self,
        email: &str,
    ) -> Result<ApiForwardingAddress, PlaybookError> {
        let value = self
            .call(
                Method::POST,
                &["forwardingAddresses"],
                Some(json!({ "forwardingEmail": email })),
            )
            .await?
            .ok_or_else(|| PlaybookError::Api("forwardingAddresses.create: not found".into()))?;
        serde_json::from_value(value).map_err(|e| api_error("forwardingAddresses.create", e))
    }

    /// `forwardingAddresses.delete` (domain-wide delegation only).
    pub async fn delete_forwarding_address(&self, email: &str) -> Result<(), PlaybookError> {
        self.call(Method::DELETE, &["forwardingAddresses", email], None)
            .await
            .map(|_| ())
    }

    /// `getAutoForwarding`.
    pub async fn auto_forwarding(&self) -> Result<ApiAutoForwarding, PlaybookError> {
        let value = self
            .call(Method::GET, &["autoForwarding"], None)
            .await?
            .ok_or_else(|| PlaybookError::Api("getAutoForwarding: not found".into()))?;
        serde_json::from_value(value).map_err(|e| api_error("getAutoForwarding", e))
    }

    /// `updateAutoForwarding` to disabled (domain-wide delegation only).
    pub async fn disable_auto_forwarding(&self) -> Result<(), PlaybookError> {
        self.call(
            Method::PUT,
            &["autoForwarding"],
            Some(json!({ "enabled": false })),
        )
        .await
        .map(|_| ())
    }

    /// `filters.list`.
    pub async fn list_filters(&self) -> Result<Vec<ApiFilter>, PlaybookError> {
        let value = self.call(Method::GET, &["filters"], None).await?;
        let list = value.map(|v| v["filter"].clone()).unwrap_or(Value::Null);
        if list.is_null() {
            return Ok(Vec::new());
        }
        serde_json::from_value(list).map_err(|e| api_error("filters.list", e))
    }

    /// `filters.create` with a sender criterion and a forward action.
    pub async fn create_filter(
        &self,
        from: &str,
        forward: &str,
    ) -> Result<ApiFilter, PlaybookError> {
        let value = self
            .call(
                Method::POST,
                &["filters"],
                Some(json!({ "criteria": { "from": from }, "action": { "forward": forward } })),
            )
            .await?
            .ok_or_else(|| PlaybookError::Api("filters.create: not found".into()))?;
        serde_json::from_value(value).map_err(|e| api_error("filters.create", e))
    }

    /// The mailbox's forwarding state.
    pub async fn forwarding_state(&self) -> Result<ForwardingState, PlaybookError> {
        let addresses = self
            .list_forwarding_addresses()
            .await?
            .into_iter()
            .map(|a| ForwardingAddress {
                email: a.forwarding_email.to_ascii_lowercase(),
                confirmed: a.verification_status == "accepted",
            })
            .collect();
        let auto = self.auto_forwarding().await?;
        let global = match (auto.enabled, auto.email_address) {
            (true, Some(to)) => GlobalForwarding::Enabled {
                to: to.to_ascii_lowercase(),
            },
            (true, None) => GlobalForwarding::Enabled { to: String::new() },
            (false, _) => GlobalForwarding::Disabled,
        };
        let filters = self
            .list_filters()
            .await?
            .into_iter()
            .map(|f| {
                ForwardingFilter::gmail(
                    f.criteria["from"].as_str().filter(|s| !s.is_empty()).map(str::to_string),
                    f.action["forward"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_ascii_lowercase),
                )
            })
            .collect();
        Ok(ForwardingState {
            addresses,
            global,
            filters,
        })
    }
}

/// The Gmail API playbook (module documentation).
pub struct GmailApiPlaybook {
    provider: MailProvider,
    api: GmailApi,
}

const AWAIT_OPERATOR_ADDRESS: &str = "await-operator-added-address";
const CREATE_ADDRESS: &str = "create-forwarding-address";
const DISABLE_GLOBAL: &str = "disable-global-forwarding-to-inbound";
const CREATE_FILTER: &str = "create-sender-filter";

impl GmailApiPlaybook {
    /// The consumer path: the operator adds the address; the token needs
    /// `gmail.settings.basic`.
    pub fn consumer(api: GmailApi) -> Self {
        Self {
            provider: MailProvider::ConsumerGmail,
            api,
        }
    }

    /// The Workspace path: `api` carries a domain-wide delegated token with
    /// `gmail.settings.basic` and `gmail.settings.sharing`.
    pub fn workspace(api: GmailApi) -> Self {
        Self {
            provider: MailProvider::GoogleWorkspace,
            api,
        }
    }

    /// Wait until the operator's address appears at Gmail.
    async fn wait_for_operator(&self, cx: &RunContext<'_>) -> Result<(), PlaybookError> {
        let inbound = cx.inbound();
        cx.prompter
            .notice(&format!(
                "In Gmail, open Settings → Forwarding and POP/IMAP and add the forwarding address \
                 {inbound} (if it is already listed as unverified, click \"Re-send email\"). \
                 Setup continues as soon as Gmail lists it; keep \"Disable forwarding\" selected."
            ))
            .await;
        let deadline = Instant::now() + cx.config().step_up_timeout;
        loop {
            let listed = self.api.list_forwarding_addresses().await?;
            if listed.iter().any(|a| a.forwarding_email.eq_ignore_ascii_case(inbound)) {
                return Ok(());
            }
            if cx.is_cancelled() {
                return Err(PlaybookError::Cancelled);
            }
            if Instant::now() >= deadline {
                return Err(PlaybookError::Api(
                    "the forwarding address was not added in Gmail's settings in time".into(),
                ));
            }
            tokio::time::sleep(cx.config().poll_interval).await;
        }
    }
}

#[async_trait::async_trait]
impl Playbook for GmailApiPlaybook {
    fn provider(&self) -> MailProvider {
        self.provider
    }

    fn uses_browser(&self) -> bool {
        false
    }

    fn steps(&self) -> Vec<StepSpec> {
        let mut steps = Vec::new();
        if self.provider == MailProvider::GoogleWorkspace {
            steps.push(StepSpec::triggering(
                CREATE_ADDRESS,
                StepKind::Api,
                "create the login address as a forwarding address (delegated)",
            ));
        } else {
            steps.push(StepSpec::triggering(
                AWAIT_OPERATOR_ADDRESS,
                StepKind::Api,
                "wait for you to add the login address in Gmail's forwarding settings",
            ));
        }
        steps.push(StepSpec::new(
            "await-confirmation",
            StepKind::AwaitConfirmation,
            "take Gmail's forwarding confirmation from the login mailbox and confirm it",
        ));
        if self.provider == MailProvider::GoogleWorkspace {
            steps.push(StepSpec::new(
                DISABLE_GLOBAL,
                StepKind::Api,
                "turn forward-all off if it targets the login address",
            ));
        }
        steps.push(StepSpec::new(
            CREATE_FILTER,
            StepKind::Api,
            "create a filter that forwards only the provider's login mail",
        ));
        steps.push(StepSpec::new(
            "verify-scope",
            StepKind::Verify,
            "verify the rule is sender-scoped and global forwarding is off",
        ));
        steps
    }

    async fn observe(&self, _cx: &RunContext<'_>) -> Result<ForwardingState, PlaybookError> {
        self.api.forwarding_state().await
    }

    fn satisfied(&self, step: &StepSpec, state: &ForwardingState, cx: &RunContext<'_>) -> bool {
        let inbound = cx.inbound();
        match step.id {
            AWAIT_OPERATOR_ADDRESS | CREATE_ADDRESS => {
                state.is_confirmed(inbound)
                    || (state.address(inbound).is_some() && cx.confirmation_requested())
            }
            DISABLE_GLOBAL => !state.global_forwards_to(inbound),
            CREATE_FILTER => state.has_scoped_filter(inbound, cx.sender_domains()),
            _ => false,
        }
    }

    async fn run_step(
        &self,
        step: &StepSpec,
        state: &ForwardingState,
        cx: &RunContext<'_>,
    ) -> Result<Vec<AppliedChange>, PlaybookError> {
        let inbound = cx.inbound();
        match step.id {
            AWAIT_OPERATOR_ADDRESS => {
                self.wait_for_operator(cx).await?;
                // The operator registered it, not Agent Harbor.
                Ok(Vec::new())
            }
            CREATE_ADDRESS => {
                if state.address(inbound).is_some() {
                    // Pending from an earlier attempt; the API cannot re-send
                    // its mail, so the address is registered afresh.
                    self.api.delete_forwarding_address(inbound).await?;
                }
                self.api.create_forwarding_address(inbound).await?;
                Ok(vec![AppliedChange::ForwardingAddressRegistered])
            }
            DISABLE_GLOBAL => {
                self.api.disable_auto_forwarding().await?;
                Ok(vec![AppliedChange::GlobalForwardingDisabled])
            }
            CREATE_FILTER => {
                self.api.create_filter(&sender_criterion(cx.sender_domains()), inbound).await?;
                Ok(vec![AppliedChange::SenderFilterCreated])
            }
            other => Err(PlaybookError::Invalid(format!("unknown step {other}"))),
        }
    }
}
