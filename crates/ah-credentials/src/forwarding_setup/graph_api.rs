// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Outlook / Microsoft 365 API playbook over Microsoft Graph
//! (`specs/Email-Login-Link-Forwarding.md` § 4, "Outlook / Microsoft 365
//! playbook (part B)", "Graph sign-in for the API variant").
//!
//! * [`GraphRules`] lists and creates inbox rules:
//!   `GET` / `POST /me/mailFolders/inbox/messageRules`
//!   (<https://learn.microsoft.com/en-us/graph/api/mailfolder-post-messagerules?view=graph-rest-1.0>),
//!   whose least privileged permission is `MailboxSettings.ReadWrite`.
//! * [`DeviceCodeSignIn`] obtains that token with the OAuth 2.0 device
//!   authorization grant (RFC 8628, <https://www.rfc-editor.org/rfc/rfc8628>;
//!   Microsoft's endpoints,
//!   <https://learn.microsoft.com/en-us/entra/identity-platform/v2-oauth2-device-code>)
//!   against `consumers` (personal accounts) or `organizations` (work or
//!   school), **without** `offline_access`, so Microsoft issues no refresh
//!   token. Agent Harbor ships no Entra app registration: the operator
//!   supplies the client id of their own (or a token file).
//! * [`GraphApiPlaybook`] creates the rule that **redirects** (Graph
//!   `redirectTo`) mail whose sender address includes `@<domain>` to the
//!   login address, and reads the rules back for the gate. Mailbox
//!   forwarding cannot be read through Graph, so rule 2 of the gate is
//!   reported unchecked ([`GlobalForwarding::Unreadable`]).
//!
//! The token never appears in an error, a log or a `Debug` print; no error
//! carries a request URL or the rule body (it holds the login address).

use std::time::{Duration, Instant};

use reqwest::{StatusCode, Url};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use super::PlaybookError;
use super::outlook::{OUTLOOK_RULE_NAME, outlook_delivery_hint, outlook_notes};
use super::provider::MailProvider;
use super::runner::{AppliedChange, Playbook, RunContext, StepKind, StepSpec};
use super::scope::{
    ForwardAction, ForwardingFilter, ForwardingState, GlobalForwarding, SenderCondition,
    sender_contains_values,
};
use super::step_up::SetupCancel;
use super::target::PlaybookTarget;

/// Microsoft Graph's production origin.
pub const GRAPH_API_BASE: &str = "https://graph.microsoft.com";
/// The Microsoft identity platform's production origin.
pub const MICROSOFT_LOGIN_BASE: &str = "https://login.microsoftonline.com";
/// The one scope the playbook requests: read and write mailbox settings,
/// which covers inbox rules. Never `offline_access`, never `Mail.Read`.
pub const SCOPE_MAILBOX_SETTINGS_READWRITE: &str =
    "https://graph.microsoft.com/MailboxSettings.ReadWrite";

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// The most `@odata.nextLink` pages the rule list follows before refusing
/// to read part of it.
const MAX_RULE_PAGES: usize = 20;
/// RFC 8628 § 3.5: a `slow_down` answer adds five seconds to the interval.
const SLOW_DOWN_SECONDS: u64 = 5;
/// RFC 8628 § 3.2: the default polling interval when none is returned.
const DEFAULT_INTERVAL_SECONDS: u64 = 5;

/// Which kind of Microsoft account the mailbox is (`--microsoft-account`):
/// the start page, the token endpoint and the tenant-policy hints differ,
/// and the playbook does not guess.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MicrosoftAccount {
    /// An Outlook.com personal account.
    Personal,
    /// A Microsoft 365 work or school account.
    Work,
}

impl MicrosoftAccount {
    /// The CLI identifier.
    pub fn id(self) -> &'static str {
        match self {
            Self::Personal => "personal",
            Self::Work => "work",
        }
    }

    /// The identity platform tenant segment of the device-code endpoints.
    pub fn tenant(self) -> &'static str {
        match self {
            Self::Personal => "consumers",
            Self::Work => "organizations",
        }
    }
}

fn transport_error(what: &str, error: reqwest::Error) -> PlaybookError {
    PlaybookError::Api(format!("{what}: {}", error.without_url()))
}

/// A Microsoft Graph access token, held in memory only and zeroed on drop.
pub struct GraphToken(Zeroizing<String>);

impl GraphToken {
    /// Wrap `token`; an empty token is refused.
    pub fn new(token: Zeroizing<String>) -> Result<Self, PlaybookError> {
        if token.trim().is_empty() {
            return Err(PlaybookError::Invalid(
                "the Microsoft Graph access token is empty".into(),
            ));
        }
        Ok(Self(token))
    }

    fn as_str(&self) -> &str {
        self.0.trim()
    }
}

impl std::fmt::Debug for GraphToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GraphToken(<redacted>)")
    }
}

/// The inbox rules of the token's mailbox (module documentation).
pub struct GraphRules {
    client: reqwest::Client,
    base: Url,
    token: GraphToken,
}

impl std::fmt::Debug for GraphRules {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GraphRules")
            .field("base", &self.base.as_str())
            .field("token", &self.token)
            .finish()
    }
}

/// The error a Graph answer means: its status and Graph's `error.code`
/// (never `error.message`, never the request), with the permission hint for
/// `401` / `403`.
fn graph_error(what: &str, status: StatusCode, body: &Value) -> PlaybookError {
    let code = body["error"]["code"]
        .as_str()
        .filter(|c| c.len() <= 64 && c.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_'))
        .unwrap_or("no error code");
    let hint = if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        "; the token needs the MailboxSettings.ReadWrite permission for this mailbox"
    } else {
        ""
    };
    PlaybookError::Api(format!(
        "{what} answered {} ({code}){hint}",
        status.as_u16()
    ))
}

/// The forwarding filters one Graph `messageRule` means: one per recipient
/// of each of its `redirectTo`, `forwardTo` and `forwardAsAttachmentTo`
/// actions, all sharing its sender condition (`senderContains` members and
/// `fromAddresses` addresses) and `isEnabled`. A rule that does not forward
/// yields none. A malformed rule is refused rather than read in part.
pub fn graph_rule_filters(rule: &Value) -> Result<Vec<ForwardingFilter>, PlaybookError> {
    let malformed =
        |what: &str| PlaybookError::Api(format!("a messageRule has a malformed {what}"));
    let strings = |value: &Value, what: &str| -> Result<Vec<String>, PlaybookError> {
        match value {
            Value::Null => Ok(Vec::new()),
            Value::Array(items) => items
                .iter()
                .map(|item| item.as_str().map(str::to_string).ok_or_else(|| malformed(what)))
                .collect(),
            _ => Err(malformed(what)),
        }
    };
    let recipients = |value: &Value, what: &str| -> Result<Vec<String>, PlaybookError> {
        match value {
            Value::Null => Ok(Vec::new()),
            Value::Array(items) => items
                .iter()
                .map(|item| {
                    item["emailAddress"]["address"]
                        .as_str()
                        .filter(|a| a.contains('@'))
                        .map(|a| a.trim().to_ascii_lowercase())
                        .ok_or_else(|| malformed(what))
                })
                .collect(),
            _ => Err(malformed(what)),
        }
    };
    let conditions = &rule["conditions"];
    let mut sender: Vec<SenderCondition> =
        strings(&conditions["senderContains"], "senderContains")?
            .into_iter()
            .map(SenderCondition::Contains)
            .collect();
    sender.extend(
        recipients(&conditions["fromAddresses"], "fromAddresses")?
            .into_iter()
            .map(SenderCondition::Address),
    );
    // Rule 1 needs an enabled rule; a rule whose state is not reported is
    // not counted as one.
    let enabled = rule["isEnabled"].as_bool().unwrap_or(false);
    let actions = &rule["actions"];
    let mut filters = Vec::new();
    for (key, action) in [
        ("redirectTo", ForwardAction::Redirect),
        ("forwardTo", ForwardAction::Forward),
        ("forwardAsAttachmentTo", ForwardAction::ForwardAsAttachment),
    ] {
        for to in recipients(&actions[key], key)? {
            filters.push(ForwardingFilter {
                sender: sender.clone(),
                forward_to: Some(to),
                action,
                enabled,
            });
        }
    }
    Ok(filters)
}

impl GraphRules {
    /// A client at the production Graph (`/v1.0`), or on the hermetic mock
    /// for a hermetic target.
    pub fn new(target: &PlaybookTarget, token: GraphToken) -> Result<Self, PlaybookError> {
        let base = match target {
            PlaybookTarget::Production => format!("{GRAPH_API_BASE}/v1.0/"),
            PlaybookTarget::Hermetic(endpoint) => endpoint.url("/v1.0/"),
        };
        let base = Url::parse(&base)
            .map_err(|e| PlaybookError::Api(format!("the Graph base URL: {e}")))?;
        let client = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| transport_error("the Graph client", e))?;
        Ok(Self {
            client,
            base,
            token,
        })
    }

    fn rules_url(&self) -> Result<Url, PlaybookError> {
        self.base
            .join("me/mailFolders/inbox/messageRules")
            .map_err(|e| PlaybookError::Api(format!("the rules URL: {e}")))
    }

    async fn send(
        &self,
        what: &str,
        request: reqwest::RequestBuilder,
    ) -> Result<Value, PlaybookError> {
        let response = request
            .bearer_auth(self.token.as_str())
            .send()
            .await
            .map_err(|e| transport_error(what, e))?;
        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            return Err(graph_error(what, status, &body));
        }
        Ok(body)
    }

    /// Every inbox rule (`GET …/messageRules`, following `@odata.nextLink`
    /// on the same origin, at most [`MAX_RULE_PAGES`] pages).
    pub async fn list_rules(&self) -> Result<Vec<Value>, PlaybookError> {
        let first = self.rules_url()?;
        let mut url = first.clone();
        let mut rules = Vec::new();
        for _ in 0..MAX_RULE_PAGES {
            let body = self.send("GET messageRules", self.client.get(url.clone())).await?;
            match &body["value"] {
                Value::Array(page) => rules.extend(page.iter().cloned()),
                _ => {
                    return Err(PlaybookError::Api(
                        "GET messageRules answered without a rule list".into(),
                    ));
                }
            }
            match body["@odata.nextLink"].as_str() {
                None => return Ok(rules),
                Some(next) => {
                    let next = Url::parse(next).map_err(|_| {
                        PlaybookError::Api("GET messageRules answered a malformed nextLink".into())
                    })?;
                    if next.origin() != first.origin() {
                        return Err(PlaybookError::Api(
                            "GET messageRules pointed its next page at another origin".into(),
                        ));
                    }
                    url = next;
                }
            }
        }
        Err(PlaybookError::Api(format!(
            "the rule list is longer than {MAX_RULE_PAGES} pages; refusing to read part of it"
        )))
    }

    /// Create the sender-scoped redirect rule (spec, "Steps"): enabled, at
    /// the end of the list, "Stop processing more rules" off.
    pub async fn create_redirect_rule(
        &self,
        domains: &[String],
        inbound: &str,
        sequence: i64,
    ) -> Result<(), PlaybookError> {
        let body = json!({
            "displayName": OUTLOOK_RULE_NAME,
            "sequence": sequence,
            "isEnabled": true,
            "conditions": { "senderContains": sender_contains_values(domains) },
            "actions": {
                "redirectTo": [{ "emailAddress": { "address": inbound } }],
                "stopProcessingRules": false,
            },
        });
        self.send(
            "POST messageRules",
            self.client.post(self.rules_url()?).json(&body),
        )
        .await
        .map(|_| ())
    }

    /// The mailbox's forwarding state as Graph shows it. Mailbox forwarding
    /// is [`GlobalForwarding::Unreadable`]; there are no registered
    /// addresses (rules need none).
    pub async fn forwarding_state(&self) -> Result<(ForwardingState, i64), PlaybookError> {
        let rules = self.list_rules().await?;
        let mut filters = Vec::new();
        let mut last_sequence = 0;
        for rule in &rules {
            filters.extend(graph_rule_filters(rule)?);
            last_sequence = last_sequence.max(rule["sequence"].as_i64().unwrap_or(0));
        }
        Ok((
            ForwardingState {
                addresses: Vec::new(),
                global: GlobalForwarding::Unreadable,
                filters,
            },
            last_sequence,
        ))
    }
}

/// What the device authorization endpoint answered: what the operator needs
/// (`user_code`, `verification_uri`) and the device code the poll uses
/// (bearer material: `Debug` redacts it).
pub struct DeviceCodeGrant {
    device_code: Zeroizing<String>,
    /// The code the operator enters at [`Self::verification_uri`].
    pub user_code: String,
    /// Where the operator signs in.
    pub verification_uri: String,
    /// How long the codes are valid.
    pub expires_in: Duration,
    /// The polling interval, in seconds.
    pub interval: u64,
}

impl std::fmt::Debug for DeviceCodeGrant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceCodeGrant")
            .field("device_code", &"<redacted>")
            .field("verification_uri", &self.verification_uri)
            .field("expires_in", &self.expires_in)
            .field("interval", &self.interval)
            .finish()
    }
}

/// The device-code sign-in to Microsoft Graph (module documentation).
pub struct DeviceCodeSignIn {
    client: reqwest::Client,
    authority: Url,
    tenant: &'static str,
    client_id: String,
    hermetic: bool,
    interval_unit: Duration,
}

impl std::fmt::Debug for DeviceCodeSignIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceCodeSignIn")
            .field("authority", &self.authority.as_str())
            .field("tenant", &self.tenant)
            .field("client_id", &self.client_id)
            .finish()
    }
}

/// Whether `id` looks like an application (client) id: 1-64 characters of
/// ASCII letters, digits and `-` (Entra issues GUIDs).
fn valid_client_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

impl DeviceCodeSignIn {
    /// A sign-in for `account` with the operator's Entra app `client_id`,
    /// against Microsoft's identity platform or, for a hermetic target, the
    /// mock.
    pub fn new(
        target: &PlaybookTarget,
        account: MicrosoftAccount,
        client_id: &str,
    ) -> Result<Self, PlaybookError> {
        if !valid_client_id(client_id) {
            return Err(PlaybookError::Invalid(
                "--graph-client-id must be the application (client) id of an Entra app \
                 registration"
                    .into(),
            ));
        }
        let authority = match target {
            PlaybookTarget::Production => format!("{MICROSOFT_LOGIN_BASE}/"),
            PlaybookTarget::Hermetic(endpoint) => endpoint.url("/"),
        };
        let authority = Url::parse(&authority)
            .map_err(|e| PlaybookError::GraphSignIn(format!("the authority URL: {e}")))?;
        let client = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| PlaybookError::GraphSignIn(e.without_url().to_string()))?;
        Ok(Self {
            client,
            authority,
            tenant: account.tenant(),
            client_id: client_id.to_string(),
            hermetic: target.is_hermetic(),
            interval_unit: Duration::from_secs(1),
        })
    }

    /// Test hook: the duration of one "second" of the RFC 8628 intervals, so
    /// a hermetic test of `slow_down` does not wait five real seconds.
    pub fn with_interval_unit(mut self, unit: Duration) -> Self {
        self.interval_unit = unit;
        self
    }

    /// The scope requested: [`SCOPE_MAILBOX_SETTINGS_READWRITE`] alone.
    pub fn requested_scope() -> &'static str {
        SCOPE_MAILBOX_SETTINGS_READWRITE
    }

    fn endpoint(&self, name: &str) -> Result<Url, PlaybookError> {
        self.authority
            .join(&format!("{}/oauth2/v2.0/{name}", self.tenant))
            .map_err(|e| PlaybookError::GraphSignIn(format!("the {name} URL: {e}")))
    }

    async fn post(
        &self,
        name: &str,
        form: &[(&str, &str)],
    ) -> Result<(StatusCode, Value), PlaybookError> {
        let response =
            self.client.post(self.endpoint(name)?).form(form).send().await.map_err(|e| {
                PlaybookError::GraphSignIn(format!("{name} request: {}", e.without_url()))
            })?;
        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        Ok((status, body))
    }

    /// Ask for a device code and a user code (RFC 8628 § 3.1-3.2).
    pub async fn start(&self) -> Result<DeviceCodeGrant, PlaybookError> {
        let (status, body) = self
            .post(
                "devicecode",
                &[
                    ("client_id", self.client_id.as_str()),
                    ("scope", SCOPE_MAILBOX_SETTINGS_READWRITE),
                ],
            )
            .await?;
        if !status.is_success() {
            return Err(PlaybookError::GraphSignIn(format!(
                "the device-code endpoint answered {} ({})",
                status.as_u16(),
                oauth_error_code(&body)
            )));
        }
        let field = |name: &str| {
            body[name]
                .as_str()
                .filter(|v| !v.is_empty())
                .map(str::to_string)
                .ok_or_else(|| {
                    PlaybookError::GraphSignIn(format!("the device-code answer has no {name}"))
                })
        };
        let verification_uri = field("verification_uri")?;
        // The operator is sent there: it must be an https page (or the
        // mock's loopback page).
        let uri_ok = Url::parse(&verification_uri)
            .is_ok_and(|u| u.scheme() == "https" || (self.hermetic && u.scheme() == "http"));
        if !uri_ok {
            return Err(PlaybookError::GraphSignIn(
                "the device-code answer's verification_uri is not an https URL".into(),
            ));
        }
        Ok(DeviceCodeGrant {
            device_code: Zeroizing::new(field("device_code")?),
            user_code: field("user_code")?,
            verification_uri,
            expires_in: Duration::from_secs(body["expires_in"].as_u64().unwrap_or(900)),
            interval: body["interval"]
                .as_u64()
                .filter(|i| *i > 0)
                .unwrap_or(DEFAULT_INTERVAL_SECONDS),
        })
    }

    /// Poll the token endpoint until the operator signs in (RFC 8628 § 3.4-3.5):
    /// wait on `authorization_pending`, add five seconds on `slow_down`, and
    /// stop on `authorization_declined`, `expired_token`, any other error,
    /// the codes' expiry or `cancel`. The token is returned in memory only;
    /// a refresh token, if Microsoft sent one anyway, is dropped unread.
    pub async fn poll(
        &self,
        grant: &DeviceCodeGrant,
        cancel: &SetupCancel,
    ) -> Result<GraphToken, PlaybookError> {
        let deadline = Instant::now() + grant.expires_in;
        let mut interval = grant.interval;
        loop {
            if cancel.is_cancelled() {
                return Err(PlaybookError::Cancelled);
            }
            tokio::time::sleep(self.interval_unit * u32::try_from(interval).unwrap_or(u32::MAX))
                .await;
            if Instant::now() >= deadline {
                return Err(PlaybookError::GraphSignIn(
                    "the sign-in code expired before the sign-in completed".into(),
                ));
            }
            let (status, body) = self
                .post(
                    "token",
                    &[
                        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                        ("client_id", self.client_id.as_str()),
                        ("device_code", grant.device_code.as_str()),
                    ],
                )
                .await?;
            if status.is_success() {
                let token = body["access_token"]
                    .as_str()
                    .filter(|t| !t.is_empty())
                    .map(|t| Zeroizing::new(t.to_string()))
                    .ok_or_else(|| {
                        PlaybookError::GraphSignIn("the token answer has no access_token".into())
                    })?;
                let granted = body["scope"].as_str().unwrap_or_default();
                if !granted.split_whitespace().any(|s| {
                    s.eq_ignore_ascii_case(SCOPE_MAILBOX_SETTINGS_READWRITE)
                        || s.eq_ignore_ascii_case("MailboxSettings.ReadWrite")
                }) {
                    return Err(PlaybookError::GraphSignIn(
                        "Microsoft did not grant MailboxSettings.ReadWrite".into(),
                    ));
                }
                return GraphToken::new(token);
            }
            match oauth_error_code(&body) {
                "authorization_pending" => {}
                "slow_down" => interval += SLOW_DOWN_SECONDS,
                "authorization_declined" => {
                    return Err(PlaybookError::GraphSignIn(
                        "the sign-in was declined".into(),
                    ));
                }
                "expired_token" => {
                    return Err(PlaybookError::GraphSignIn(
                        "the sign-in code expired before the sign-in completed".into(),
                    ));
                }
                other => {
                    return Err(PlaybookError::GraphSignIn(format!(
                        "Microsoft's token endpoint answered {} ({other})",
                        status.as_u16()
                    )));
                }
            }
        }
    }
}

/// An OAuth error code (`error`), if it is a plain token; never the
/// description.
fn oauth_error_code(body: &Value) -> &str {
    body["error"]
        .as_str()
        .filter(|c| c.len() <= 64 && c.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_'))
        .unwrap_or("no error code")
}

/// The Outlook API playbook (module documentation).
pub struct GraphApiPlaybook {
    rules: GraphRules,
    account: MicrosoftAccount,
    last_sequence: std::sync::atomic::AtomicI64,
}

const CREATE_RULE: &str = "create-redirect-rule";

impl GraphApiPlaybook {
    /// The playbook for `account`'s mailbox, through `rules`.
    pub fn new(rules: GraphRules, account: MicrosoftAccount) -> Self {
        Self {
            rules,
            account,
            last_sequence: std::sync::atomic::AtomicI64::new(0),
        }
    }
}

#[async_trait::async_trait]
impl Playbook for GraphApiPlaybook {
    fn provider(&self) -> MailProvider {
        MailProvider::OutlookM365
    }

    fn uses_browser(&self) -> bool {
        false
    }

    fn steps(&self) -> Vec<StepSpec> {
        vec![
            StepSpec::new(
                CREATE_RULE,
                StepKind::Api,
                "create an inbox rule that redirects only the provider's login mail",
            ),
            StepSpec::new(
                "verify-scope",
                StepKind::Verify,
                "verify the rule is sender-scoped and redirects to the login address",
            ),
        ]
    }

    async fn observe(&self, _cx: &RunContext<'_>) -> Result<ForwardingState, PlaybookError> {
        let (state, last_sequence) = self.rules.forwarding_state().await?;
        self.last_sequence.store(last_sequence, std::sync::atomic::Ordering::SeqCst);
        Ok(state)
    }

    fn satisfied(&self, step: &StepSpec, state: &ForwardingState, cx: &RunContext<'_>) -> bool {
        step.id == CREATE_RULE && state.has_scoped_redirect(cx.inbound(), cx.sender_domains())
    }

    async fn run_step(
        &self,
        step: &StepSpec,
        _state: &ForwardingState,
        cx: &RunContext<'_>,
    ) -> Result<Vec<AppliedChange>, PlaybookError> {
        match step.id {
            CREATE_RULE => {
                let sequence =
                    self.last_sequence.load(std::sync::atomic::Ordering::SeqCst).saturating_add(1);
                self.rules
                    .create_redirect_rule(cx.sender_domains(), cx.inbound(), sequence)
                    .await?;
                Ok(vec![AppliedChange::RedirectRuleCreated])
            }
            other => Err(PlaybookError::Invalid(format!("unknown step {other}"))),
        }
    }

    fn notes(&self, state: &ForwardingState, cx: &RunContext<'_>) -> Vec<String> {
        outlook_notes(self.account, state, cx.inbound(), true)
    }

    fn delivery_failure_hint(&self) -> Option<String> {
        Some(outlook_delivery_hint(self.account))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The device code is bearer material: `Debug` shows what the operator
    /// and the poll need, and redacts the device code (the type's
    /// documentation).
    #[test]
    fn device_code_grant_debug_redacts_the_device_code() {
        let log = crate::test_utils::TestLog::new("device_code_grant_debug_redaction");
        let grant = DeviceCodeGrant {
            device_code: Zeroizing::new("device-code-secret-fixture".to_string()),
            user_code: "FIXTURE42".to_string(),
            verification_uri: "https://login.example.test/devicelogin".to_string(),
            expires_in: Duration::from_secs(900),
            interval: 5,
        };
        let shown = format!("{grant:?}");
        log.append(format!("Debug output: {shown}"));
        for fragment in [
            "DeviceCodeGrant",
            "device_code: \"<redacted>\"",
            "verification_uri: \"https://login.example.test/devicelogin\"",
            "expires_in: 900s",
            "interval: 5",
        ] {
            assert!(
                shown.contains(fragment),
                "Debug output must contain {fragment:?}; log: {}",
                log.path().display()
            );
        }
        assert!(
            !shown.contains("device-code-secret-fixture"),
            "Debug output must not contain the device code; log: {}",
            log.path().display()
        );
    }

    #[test]
    fn graph_rules_map_to_filters() {
        let rule = json!({
            "displayName": "x",
            "sequence": 2,
            "isEnabled": true,
            "conditions": {
                "senderContains": ["@MAIL.ANTHROPIC.COM"],
                "fromAddresses": [{ "emailAddress": { "address": "a@b.example" } }],
            },
            "actions": {
                "redirectTo": [{ "emailAddress": { "address": "To@Example.org" } }],
                "forwardTo": [{ "emailAddress": { "address": "other@example.org" } }],
            },
        });
        let filters = graph_rule_filters(&rule).unwrap();
        assert_eq!(filters.len(), 2);
        assert_eq!(filters[0].forward_to.as_deref(), Some("to@example.org"));
        assert_eq!(filters[0].action, ForwardAction::Redirect);
        assert_eq!(filters[1].action, ForwardAction::Forward);
        assert_eq!(
            filters[0].sender,
            [
                SenderCondition::Contains("@MAIL.ANTHROPIC.COM".into()),
                SenderCondition::Address("a@b.example".into())
            ]
        );
        assert!(
            graph_rule_filters(&json!({ "actions": { "moveToFolder": "x" } }))
                .unwrap()
                .is_empty()
        );
        for broken in [
            json!({ "conditions": { "senderContains": "@a.example" }, "actions": {} }),
            json!({ "actions": { "redirectTo": [{ "emailAddress": {} }] } }),
        ] {
            assert!(graph_rule_filters(&broken).is_err(), "{broken}");
        }
        assert!(
            !format!(
                "{:?}",
                GraphToken::new(Zeroizing::new("secret-token".into())).unwrap()
            )
            .contains("secret")
        );
        assert!(valid_client_id("00000000-1111-2222-3333-444444444444"));
        assert!(!valid_client_id("") && !valid_client_id("a b") && !valid_client_id("x/y"));
    }
}
