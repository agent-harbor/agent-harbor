// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The login driver's seam to a login mailbox, and the email-class login
//! driver that uses it (`specs/Email-Login-Link-Forwarding.md` § "Production
//! Login-Mailbox Entry Point", "Who Calls What" and "CLI" → "Login-driver
//! seam"; Inbound Email M3B, the CM5 broker wiring of Credential-Automation
//! M23).
//!
//! A login driver runs wherever it drives a browser; the login mailbox lives
//! in the database of the server whose mail domain receives the forwarded
//! mail. [`LoginMailChannel`] is everything the driver needs from that
//! server:
//!
//! 1. [`LoginMailChannel::open`] a pending login with a sender profile
//!    **before** submitting the provider's "email me a link" form, so the mail
//!    the submission triggers correlates to it;
//! 2. [`LoginMailChannel::take`] the link once the forwarded mail has arrived
//!    (`None` while nothing is held yet; the take consumes the login, single
//!    use);
//! 3. [`LoginMailChannel::close`] the login when the driver gives up, so
//!    nothing held for it lingers.
//!
//! The production implementation is `RestLoginMailChannel` in `ah-cli`, over
//! the owner-scoped `/api/v1/login-mailboxes` routes.
//!
//! [`drive_email_login`] is the email-class login driver: the passwordless
//! flow of the mock provider's `email` class (`ah-cred-test-server`), which is
//! the shape of the Anthropic magic-link sign-in. It opens, submits, takes
//! until the login's window ends, follows the link with its
//! [`LoginTransport`] and captures the credential the provider mints, and
//! closes the login on every failure before consumption.
//!
//! Nothing here logs a link, a code or an address.

use std::time::Duration as StdDuration;

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::email_link::ResolvedLink;
use crate::error::{Error, Result};
use crate::login_driver::{CapturedCredential, LoginTransport, PageDocument};

/// A pending login opened on a login mailbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingLogin {
    /// The correlation nonce (the login's id on the server).
    pub nonce: Uuid,
    /// The sender profile it was opened with.
    pub profile: String,
    /// The sender domains the profile accepts (not secret).
    pub sender_domains: Vec<String>,
    /// When the login's window ends.
    pub expires_at: DateTime<Utc>,
}

/// Why a [`LoginMailChannel`] call failed. The text never carries an address,
/// a link or a code.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LoginMailChannelError {
    /// The pending login no longer exists: consumed, closed, superseded by a
    /// newer login of the mailbox, or expired. `reason` is the server's
    /// problem code, `pending-login-gone`; when the held mail carried no link
    /// the server names the `refused:<code>` refusal in the problem detail and
    /// its audit row, and the login is consumed all the same.
    #[error("the pending login is gone ({reason})")]
    Gone {
        /// The server's reason code.
        reason: String,
    },
    /// The mailbox does not exist for this owner (never set up, or revoked).
    #[error("no login mailbox is set up for this account on the server")]
    NoMailbox,
    /// The server refused the request as invalid (an unknown profile, a TTL
    /// out of range, …).
    #[error("the server refused the request: {0}")]
    Rejected(String),
    /// The server or the transport failed; the call may be retried.
    #[error("the login mailbox is unavailable: {0}")]
    Unavailable(String),
}

/// Why a pending login is opened (`specs/Email-Login-Link-Forwarding.md` § 5,
/// "Activation"; Credential-Automation M23 part T2A).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PendingLoginPurpose {
    /// A login: the link or code is returned by the take. Refused on a
    /// mailbox in `pending-verification` for a login profile.
    #[default]
    Login,
    /// The positive delivery probe of the Tier-2 gate: the server wipes the
    /// link or code at the take, returns neither, and audits it as `probe`.
    Probe,
}

impl PendingLoginPurpose {
    /// The stable wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Login => "login",
            Self::Probe => "probe",
        }
    }
}

/// What [`LoginMailChannel::open_with`] opens.
#[derive(Debug, Clone, Copy)]
pub struct OpenRequest<'a> {
    /// The sender profile.
    pub profile: &'a str,
    /// The login's window (the server's default when `None`).
    pub ttl: Option<StdDuration>,
    /// Why it is opened.
    pub purpose: PendingLoginPurpose,
    /// The sender domain of the setup-scoped forwarding-confirmation profile
    /// (`custom-forwarding-confirmation` only).
    pub confirmation_sender_domain: Option<&'a str>,
}

/// One message dispatched to a login mailbox, as its metadata-only arrival
/// record holds it (no subject, body, address, link or code).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailArrival {
    /// When it arrived.
    pub arrived_at: DateTime<Utc>,
    /// The DKIM-authenticated sender domain, or the `From:` domain when it
    /// did not authenticate.
    pub sender_domain: String,
    /// Whether it authenticated (aligned DKIM / DMARC).
    pub authenticated: bool,
    /// The dispatch outcome (`delivered`, or the drop reason).
    pub outcome: String,
}

/// A login mailbox's channel state (§ 5, "Activation").
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChannelState {
    /// Login mail is consumed.
    Active,
    /// Registered by Tier 2; only probes and forwarding confirmations are
    /// opened until the gate activates it.
    PendingVerification,
}

impl ChannelState {
    /// The stable wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::PendingVerification => "pending-verification",
        }
    }
}

/// The positive probe of a verification record.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeRecord {
    /// The probe login's nonce (the server checks it is the probe it saw
    /// taken).
    pub nonce: Uuid,
    /// `passed`.
    pub outcome: String,
    /// When the probe login was opened.
    pub opened_at: DateTime<Utc>,
    /// When it was taken.
    pub completed_at: DateTime<Utc>,
}

/// The negative probe of a verification record.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NegativeProbeRecord {
    /// The check mail's nonce (in its subject).
    pub check_nonce: String,
    /// Who sent it: `operator` or `outbound-channel`.
    pub sent_by: String,
    /// When it was sent (the start of the watched window).
    pub sent_at: DateTime<Utc>,
    /// When the operator confirmed it arrived in the account's inbox.
    pub confirmed_at: DateTime<Utc>,
    /// When the watched window ended.
    pub window_ended_at: DateTime<Utc>,
    /// `passed`.
    pub outcome: String,
}

/// What the gate proved, sent with the activation
/// (`POST /api/v1/login-mailboxes/{account}/activate`). No address or
/// secret: a digest of the rule text the harness read, the probes'
/// nonces and outcomes, and times.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerificationRecord {
    /// `agent-interactive` (Tier 2; `verify` in part T2C).
    pub mode: String,
    /// The login sender profiles the rule forwards.
    pub sender_profiles: Vec<String>,
    /// The setup-scoped forwarding-confirmation sender domain, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation_sender_domain: Option<String>,
    /// SHA-256 (hex) of the rule text the harness read, the login address
    /// redacted.
    pub rule_digest: String,
    /// Whether the operator confirmed the harness-read summary.
    pub operator_confirmed: bool,
    /// The positive probe.
    pub positive_probe: ProbeRecord,
    /// The negative probe.
    pub negative_probe: NegativeProbeRecord,
    /// When the agent run started.
    pub started_at: DateTime<Utc>,
    /// When the gate completed.
    pub completed_at: DateTime<Utc>,
}

/// The login driver's seam to a login mailbox (module documentation).
#[async_trait::async_trait]
pub trait LoginMailChannel: Send + Sync {
    /// Open a pending login with the sender profile `profile`, valid for
    /// `ttl` (the server's default when `None`). Supersedes any other open
    /// login of the mailbox.
    async fn open(
        &self,
        profile: &str,
        ttl: Option<StdDuration>,
    ) -> std::result::Result<PendingLogin, LoginMailChannelError>;

    /// Take the login's link or code: `Ok(None)` while no mail is held yet.
    /// A successful take consumes the login.
    async fn take(
        &self,
        nonce: Uuid,
    ) -> std::result::Result<Option<ResolvedLink>, LoginMailChannelError>;

    /// Close the login, deleting anything held for it. `Ok(false)` when it
    /// was no longer open.
    async fn close(&self, nonce: Uuid) -> std::result::Result<bool, LoginMailChannelError>;

    /// Tier 2: open a pending login with a purpose (a probe) or the
    /// setup-scoped forwarding-confirmation profile. The default serves a
    /// plain login only, so a channel that predates Tier 2 refuses the rest
    /// rather than open something else.
    async fn open_with(
        &self,
        request: &OpenRequest<'_>,
    ) -> std::result::Result<PendingLogin, LoginMailChannelError> {
        if request.purpose == PendingLoginPurpose::Login
            && request.confirmation_sender_domain.is_none()
        {
            return self.open(request.profile, request.ttl).await;
        }
        Err(LoginMailChannelError::Rejected(
            "this login mailbox channel opens plain logins only".to_string(),
        ))
    }

    /// Tier 2: the mailbox's arrival record since `since` (metadata only).
    async fn arrivals(
        &self,
        _since: DateTime<Utc>,
    ) -> std::result::Result<Vec<MailArrival>, LoginMailChannelError> {
        Err(LoginMailChannelError::Rejected(
            "this login mailbox channel has no arrival record".to_string(),
        ))
    }

    /// Tier 2: move the mailbox from `pending-verification` to `active`
    /// with the gate's `record`; the server checks the record against what it
    /// saw itself.
    async fn activate(
        &self,
        _record: &VerificationRecord,
    ) -> std::result::Result<ChannelState, LoginMailChannelError> {
        Err(LoginMailChannelError::Rejected(
            "this login mailbox channel cannot activate a mailbox".to_string(),
        ))
    }
}

/// What [`drive_email_login`] drives.
#[derive(Debug, Clone)]
pub struct EmailLoginRequest {
    /// The provider's passwordless login form (`POST`).
    pub login_url: String,
    /// The account's login identifier (the email address the provider mails).
    pub username: String,
    /// The sender profile of the provider (`claude`, …).
    pub profile: String,
    /// The pending login's window (the server's default when `None`).
    pub ttl: Option<StdDuration>,
    /// How long to wait between takes.
    pub poll_interval: StdDuration,
}

/// Follow a one-time login link in `transport` and capture the credential the
/// provider mints behind it (the `minted-token` / `token-expiry` /
/// `mint-count` hooks of the mock provider's success page). Shared by
/// [`crate::email_link::EmailLinkAuthenticator::complete_login`] and
/// [`drive_email_login`].
pub(crate) async fn follow_login_link<T: LoginTransport + Sync>(
    transport: &T,
    url: &str,
) -> Result<CapturedCredential> {
    let page = transport.navigate(url).await?;
    capture_from_page(&page)
}

fn capture_from_page(page: &PageDocument) -> Result<CapturedCredential> {
    if page.has_testid("login-error") {
        return Err(Error::LoginFlow(
            "following the email link did not complete the login".into(),
        ));
    }
    let access_token = page.testid("minted-token").filter(|s| !s.is_empty()).ok_or_else(|| {
        Error::LoginFlow("email link followed but no credential was captured".into())
    })?;
    Ok(CapturedCredential {
        provider: "email".to_string(),
        access_token,
        expires_at: page.testid("token-expiry").filter(|s| !s.is_empty()),
        mint_count: page.testid("mint-count").and_then(|s| s.parse().ok()),
    })
}

fn channel_error(error: LoginMailChannelError) -> Error {
    Error::LoginFlow(format!("login mailbox: {error}"))
}

/// Close `nonce` after a failure, best effort: the failure being reported
/// matters more than a close that could not be delivered (the login then
/// expires with its window).
async fn close_quietly<C: LoginMailChannel + ?Sized>(channel: &C, nonce: Uuid) {
    if let Err(error) = channel.close(nonce).await {
        tracing::warn!(%nonce, error = %error, "could not close an abandoned pending login");
    }
}

/// Drive an email-class login end to end over `channel` (module
/// documentation): open the pending login, submit the provider's login form,
/// take until the login's window ends, follow the link and capture the minted
/// credential. The login is closed on every failure before it was consumed.
pub async fn drive_email_login<C, T>(
    channel: &C,
    transport: &T,
    request: &EmailLoginRequest,
) -> Result<CapturedCredential>
where
    C: LoginMailChannel + ?Sized,
    T: LoginTransport + Sync,
{
    // Open first: the provider mails as soon as the form is submitted, and
    // mail that arrives before its login is open is dropped as unsolicited.
    let pending = channel.open(&request.profile, request.ttl).await.map_err(channel_error)?;
    let nonce = pending.nonce;

    let submitted = match transport
        .submit_form(
            &request.login_url,
            &[("username", request.username.as_str())],
        )
        .await
    {
        Ok(page) => page,
        Err(error) => {
            close_quietly(channel, nonce).await;
            return Err(error);
        }
    };
    if submitted.has_testid("login-error") {
        close_quietly(channel, nonce).await;
        return Err(Error::LoginFlow(
            "the provider refused the email login request".into(),
        ));
    }

    let resolved = loop {
        match channel.take(nonce).await {
            Ok(Some(resolved)) => break resolved,
            Ok(None) => {}
            // The login is consumed, closed or superseded: nothing to close.
            Err(error @ LoginMailChannelError::Gone { .. }) => return Err(channel_error(error)),
            Err(error) => {
                close_quietly(channel, nonce).await;
                return Err(channel_error(error));
            }
        }
        if Utc::now() >= pending.expires_at {
            close_quietly(channel, nonce).await;
            return Err(Error::LoginFlow(
                "no login mail arrived before the pending login expired".into(),
            ));
        }
        tokio::time::sleep(request.poll_interval).await;
    };

    // The take consumed the login; from here a failure has nothing to close.
    if resolved.nonce != nonce {
        return Err(Error::LoginFlow(
            "the login mailbox returned mail for another pending login".into(),
        ));
    }
    let url = resolved.url.as_deref().ok_or_else(|| {
        Error::LoginFlow("the login mail carried a code, not a link; relay the code".into())
    })?;
    follow_login_link(transport, url).await
}

#[cfg(test)]
mod tests {
    //! The driver's ordering and failure handling against a scripted channel
    //! and a scripted transport. The end-to-end run over the real server, the
    //! inbound message API and the mock provider is
    //! `ah-rest-server/tests/login_mailboxes_driver.rs`; this unit test only
    //! pins the order of calls and the close-on-failure rule, which that test
    //! cannot observe for the failure paths.

    use std::sync::Mutex;

    use super::*;

    #[derive(Default)]
    struct ScriptedChannel {
        calls: Mutex<Vec<String>>,
        takes_before_mail: Mutex<u32>,
        link: Option<String>,
    }

    #[async_trait::async_trait]
    impl LoginMailChannel for ScriptedChannel {
        async fn open(
            &self,
            profile: &str,
            _ttl: Option<StdDuration>,
        ) -> std::result::Result<PendingLogin, LoginMailChannelError> {
            self.calls.lock().unwrap().push(format!("open:{profile}"));
            Ok(PendingLogin {
                nonce: Uuid::nil(),
                profile: profile.to_string(),
                sender_domains: vec!["mail.example.test".into()],
                expires_at: Utc::now() + chrono::Duration::seconds(5),
            })
        }

        async fn take(
            &self,
            nonce: Uuid,
        ) -> std::result::Result<Option<ResolvedLink>, LoginMailChannelError> {
            self.calls.lock().unwrap().push("take".into());
            let mut waiting = self.takes_before_mail.lock().unwrap();
            if *waiting > 0 {
                *waiting -= 1;
                return Ok(None);
            }
            Ok(self.link.clone().map(|url| ResolvedLink {
                nonce,
                url: Some(url),
                code: None,
                sender_domain: "mail.example.test".into(),
            }))
        }

        async fn close(&self, _nonce: Uuid) -> std::result::Result<bool, LoginMailChannelError> {
            self.calls.lock().unwrap().push("close".into());
            Ok(true)
        }
    }

    struct ScriptedTransport {
        calls: Mutex<Vec<String>>,
        submit_fails: bool,
    }

    impl LoginTransport for ScriptedTransport {
        async fn navigate(&self, url: &str) -> Result<PageDocument> {
            self.calls.lock().unwrap().push(format!("navigate:{url}"));
            Ok(PageDocument {
                final_url: url.to_string(),
                html: "<p data-testid=\"minted-token\">tok-123</p>".to_string(),
            })
        }

        async fn submit_form(&self, url: &str, _form: &[(&str, &str)]) -> Result<PageDocument> {
            self.calls.lock().unwrap().push(format!("submit:{url}"));
            if self.submit_fails {
                return Err(Error::LoginFlow("unreachable provider".into()));
            }
            Ok(PageDocument {
                final_url: url.to_string(),
                html: "<h1 data-testid=\"email-sent\">sent</h1>".to_string(),
            })
        }
    }

    fn request() -> EmailLoginRequest {
        EmailLoginRequest {
            login_url: "http://provider.test/email/login".into(),
            username: "subscriber@example.test".into(),
            profile: "claude".into(),
            ttl: None,
            poll_interval: StdDuration::from_millis(10),
        }
    }

    #[tokio::test]
    async fn opens_before_submitting_and_follows_the_taken_link() {
        let channel = ScriptedChannel {
            link: Some("http://provider.test/email/verify?token=t".into()),
            ..Default::default()
        };
        *channel.takes_before_mail.lock().unwrap() = 2;
        let transport = ScriptedTransport {
            calls: Mutex::default(),
            submit_fails: false,
        };
        let captured = drive_email_login(&channel, &transport, &request()).await.expect("login");
        assert_eq!(captured.access_token, "tok-123");
        assert_eq!(
            *channel.calls.lock().unwrap(),
            ["open:claude", "take", "take", "take"],
            "opened once, polled until held, never closed after consumption"
        );
        assert_eq!(
            *transport.calls.lock().unwrap(),
            [
                "submit:http://provider.test/email/login",
                "navigate:http://provider.test/email/verify?token=t"
            ]
        );
    }

    #[tokio::test]
    async fn closes_the_login_when_the_submission_fails() {
        let channel = ScriptedChannel::default();
        let transport = ScriptedTransport {
            calls: Mutex::default(),
            submit_fails: true,
        };
        assert!(drive_email_login(&channel, &transport, &request()).await.is_err());
        assert_eq!(*channel.calls.lock().unwrap(), ["open:claude", "close"]);
    }

    #[tokio::test]
    async fn closes_the_login_when_no_mail_arrives_in_its_window() {
        let channel = ScriptedChannel::default();
        *channel.takes_before_mail.lock().unwrap() = u32::MAX;
        let transport = ScriptedTransport {
            calls: Mutex::default(),
            submit_fails: false,
        };
        let mut short = request();
        short.poll_interval = StdDuration::from_millis(500);
        let error = drive_email_login(&channel, &transport, &short).await.expect_err("timeout");
        assert!(error.to_string().contains("expired"), "{error}");
        assert_eq!(
            channel.calls.lock().unwrap().last().map(String::as_str),
            Some("close")
        );
    }
}
