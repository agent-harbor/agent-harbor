// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ForwardingSetupSession` and the `ConfirmationFollower`
//! (`specs/Email-Login-Link-Forwarding.md` § 1 "Self-Completing Forwarding
//! Verification" and § 4 "ForwardingSetupSession contract").
//!
//! A mail provider refuses to forward to a new address until the destination
//! proves control by following a link (or entering a code) the provider mails
//! to it. The destination is the account's login mailbox, so the session
//! takes that mail through the login-mailbox path — the same DKIM / DMARC
//! verification, correlation and single-use take as a login link — but only
//! with a **forwarding-confirmation** sender profile, never a login profile.
//!
//! The follower then confirms the destination over plain HTTP: confirming
//! proves control of the inbound address, which Agent Harbor owns, and does
//! not act on the mail account, so it needs no account session and no window.

use std::time::Duration as StdDuration;

use chrono::Utc;
use reqwest::Url;

use crate::login_mail_channel::{
    LoginMailChannel, LoginMailChannelError, OpenRequest, PendingLogin, PendingLoginPurpose,
};
use crate::login_sender_profiles::{
    CUSTOM_FORWARDING_CONFIRMATION_PROFILE, FORWARDING_CONFIRMATION_PROFILE_NAMES,
};

use super::PlaybookError;
use super::html::{self, FormEdits, FormMethod};
use super::provider::MailProvider;
use super::step_up::SetupCancel;
use super::target::PlaybookTarget;

/// The sender profiles a `ForwardingSetupSession` may open with: the
/// providers' forwarding-confirmation profiles, and nothing that carries
/// login mail.
pub const FORWARDING_CONFIRMATION_PROFILES: &[&str] = &FORWARDING_CONFIRMATION_PROFILE_NAMES;

/// The confirmation a provider mailed to the inbound address. The link and
/// the code are bearer material: `Debug` prints whether each is present.
#[derive(Clone, PartialEq, Eq)]
pub struct ForwardingConfirmation {
    /// The confirmation link, if the mail carried one.
    pub link: Option<String>,
    /// The confirmation code, if the mail carried one.
    pub code: Option<String>,
    /// The authenticated sender domain.
    pub sender_domain: String,
}

impl std::fmt::Debug for ForwardingConfirmation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ForwardingConfirmation")
            .field("link", &self.link.as_ref().map(|_| "<redacted>"))
            .field("code", &self.code.as_ref().map(|_| "<redacted>"))
            .field("sender_domain", &self.sender_domain)
            .finish()
    }
}

impl ForwardingConfirmation {
    /// The link, if it is on one of `provider`'s confirmation origins (or
    /// the hermetic mock's origin). A link elsewhere is refused and must
    /// never be opened.
    pub fn trusted_link(
        &self,
        provider: MailProvider,
        target: &PlaybookTarget,
    ) -> Result<Option<&str>, PlaybookError> {
        match self.link.as_deref() {
            None => Ok(None),
            Some(link) if target.origin_allowed(link, provider.confirmation_origins()) => {
                Ok(Some(link))
            }
            Some(_) => Err(PlaybookError::UntrustedConfirmationLink),
        }
    }

    /// Tier 2: the link, if it is on one of `origins` (the operator-confirmed
    /// web-mail origins; the hermetic mock's origin for a hermetic target).
    pub fn trusted_link_on(
        &self,
        origins: &[String],
        target: &PlaybookTarget,
    ) -> Result<Option<&str>, PlaybookError> {
        let origins: Vec<&str> = origins.iter().map(String::as_str).collect();
        match self.link.as_deref() {
            None => Ok(None),
            Some(link) if target.origin_allowed(link, &origins) => Ok(Some(link)),
            Some(_) => Err(PlaybookError::UntrustedConfirmationLink),
        }
    }
}

/// A setup-time pending login on the account's login mailbox (module
/// documentation).
pub struct ForwardingSetupSession<'c> {
    channel: &'c dyn LoginMailChannel,
    pending: PendingLogin,
    open: bool,
}

impl std::fmt::Debug for ForwardingSetupSession<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ForwardingSetupSession")
            .field("nonce", &self.pending.nonce)
            .field("profile", &self.pending.profile)
            .field("open", &self.open)
            .finish()
    }
}

impl<'c> ForwardingSetupSession<'c> {
    /// Open a session for `provider`'s confirmation profile.
    pub async fn open(
        channel: &'c dyn LoginMailChannel,
        provider: MailProvider,
        ttl: Option<StdDuration>,
    ) -> Result<Self, PlaybookError> {
        let profile = provider
            .confirmation_profile()
            .ok_or(PlaybookError::NoConfirmationProfile(provider))?;
        Self::open_for_profile(channel, profile, ttl).await
    }

    /// Open a session with `profile`, which must be one of
    /// [`FORWARDING_CONFIRMATION_PROFILES`]; a login profile (`claude`, …)
    /// is refused before anything is opened.
    pub async fn open_for_profile(
        channel: &'c dyn LoginMailChannel,
        profile: &str,
        ttl: Option<StdDuration>,
    ) -> Result<Self, PlaybookError> {
        if !FORWARDING_CONFIRMATION_PROFILES.contains(&profile) {
            return Err(PlaybookError::NotAConfirmationProfile(profile.to_string()));
        }
        let pending = channel.open(profile, ttl).await.map_err(PlaybookError::Mailbox)?;
        Ok(Self {
            channel,
            pending,
            open: true,
        })
    }

    /// Tier 2: open a session for the setup-scoped forwarding-confirmation
    /// profile of `sender_domain` (`--confirmation-sender-domain`), which
    /// lives only for this session. The caller validated the domain against
    /// every login profile ([`crate::login_sender_profiles::validate_custom_confirmation_domain`]);
    /// the server refuses it again.
    pub async fn open_custom(
        channel: &'c dyn LoginMailChannel,
        sender_domain: &str,
        ttl: Option<StdDuration>,
    ) -> Result<Self, PlaybookError> {
        let pending = channel
            .open_with(&OpenRequest {
                profile: CUSTOM_FORWARDING_CONFIRMATION_PROFILE,
                ttl,
                purpose: PendingLoginPurpose::Login,
                confirmation_sender_domain: Some(sender_domain),
            })
            .await
            .map_err(PlaybookError::Mailbox)?;
        Ok(Self {
            channel,
            pending,
            open: true,
        })
    }

    /// The pending login.
    pub fn pending(&self) -> &PendingLogin {
        &self.pending
    }

    /// Whether the pending login is still open (not taken, not closed).
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Wait for the confirmation until `timeout` (capped by the pending
    /// login's window) or cancellation, polling every `poll`.
    pub async fn wait(
        &mut self,
        timeout: StdDuration,
        poll: StdDuration,
        cancel: &SetupCancel,
    ) -> Result<ForwardingConfirmation, PlaybookError> {
        if !self.open {
            return Err(PlaybookError::Mailbox(LoginMailChannelError::Gone {
                reason: "closed".to_string(),
            }));
        }
        let wanted = Utc::now()
            + chrono::Duration::from_std(timeout).unwrap_or_else(|_| chrono::Duration::hours(1));
        let deadline = wanted.min(self.pending.expires_at);
        loop {
            if cancel.is_cancelled() {
                return Err(PlaybookError::Cancelled);
            }
            match self.channel.take(self.pending.nonce).await {
                Ok(Some(resolved)) => {
                    // The take consumed the login.
                    self.open = false;
                    if resolved.nonce != self.pending.nonce {
                        return Err(PlaybookError::Mailbox(LoginMailChannelError::Rejected(
                            "the login mailbox returned mail for another pending login".into(),
                        )));
                    }
                    return Ok(ForwardingConfirmation {
                        link: resolved.url.clone(),
                        code: resolved.code.clone(),
                        sender_domain: resolved.sender_domain.clone(),
                    });
                }
                Ok(None) => {}
                Err(error @ LoginMailChannelError::Gone { .. }) => {
                    self.open = false;
                    return Err(PlaybookError::Mailbox(error));
                }
                Err(error) => return Err(PlaybookError::Mailbox(error)),
            }
            if Utc::now() >= deadline {
                return Err(PlaybookError::ConfirmationTimedOut);
            }
            tokio::time::sleep(poll).await;
        }
    }

    /// Close the pending login if it is still open; returns whether it was
    /// closed now. A close that fails is logged and reported as not closed
    /// (the login then ends with its window).
    pub async fn close(&mut self) -> bool {
        if !self.open {
            return false;
        }
        match self.channel.close(self.pending.nonce).await {
            Ok(_) => {
                self.open = false;
                true
            }
            Err(error) => {
                tracing::warn!(nonce = %self.pending.nonce, %error, "could not close the forwarding-confirmation login");
                false
            }
        }
    }
}

/// Follows a forwarding-confirmation link over HTTP, without cookies, and
/// submits the provider's confirmation form (module documentation).
///
/// The link is bearer material, so no error this produces carries a URL
/// (`reqwest::Error::without_url`), and no request leaves the provider's
/// confirmation origins: each redirect is checked against them before it is
/// followed, not afterwards.
#[derive(Debug, Default, Clone, Copy)]
pub struct ConfirmationFollower;

/// A transport error without the URL it was for (the URL is the link).
fn transport_error(what: &str, error: reqwest::Error) -> PlaybookError {
    PlaybookError::Confirmation(format!("{what}: {}", error.without_url()))
}

impl ConfirmationFollower {
    /// A follower. Its HTTP client is built per [`Self::follow`], because the
    /// redirect policy depends on the provider and the target.
    pub fn new() -> Result<Self, PlaybookError> {
        Ok(Self)
    }

    /// A cookie-less client that follows at most five redirects, each only
    /// onto `origins` under `target`.
    fn client(
        origins: Vec<String>,
        target: &PlaybookTarget,
    ) -> Result<reqwest::Client, PlaybookError> {
        let target = target.clone();
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::custom(move |attempt| {
                let allowed: Vec<&str> = origins.iter().map(String::as_str).collect();
                if attempt.previous().len() > 5
                    || !target.origin_allowed(attempt.url().as_str(), &allowed)
                {
                    attempt.stop()
                } else {
                    attempt.follow()
                }
            }))
            .timeout(StdDuration::from_secs(30))
            .build()
            .map_err(|e| transport_error("build the HTTP client", e))
    }

    /// Open `link` and submit the page's confirmation form. Every URL
    /// involved must be allowed for `provider` under `target`. The caller
    /// learns whether the provider accepted the confirmation by reading the
    /// provider's state afterwards; this only performs the request.
    pub async fn follow(
        &self,
        link: &str,
        provider: MailProvider,
        target: &PlaybookTarget,
    ) -> Result<(), PlaybookError> {
        let origins: Vec<String> =
            provider.confirmation_origins().iter().map(|o| o.to_string()).collect();
        self.follow_on(link, &origins, target).await
    }

    /// Tier 2: [`Self::follow`] with the confirmation origins given (the
    /// operator-confirmed web-mail origins).
    pub async fn follow_on(
        &self,
        link: &str,
        origins: &[String],
        target: &PlaybookTarget,
    ) -> Result<(), PlaybookError> {
        let allowed: Vec<&str> = origins.iter().map(String::as_str).collect();
        let origins = allowed.as_slice();
        if !target.origin_allowed(link, origins) {
            return Err(PlaybookError::UntrustedConfirmationLink);
        }
        let client = Self::client(origins.iter().map(|o| o.to_string()).collect(), target)?;
        let response =
            client.get(link).send().await.map_err(|e| transport_error("open the link", e))?;
        // A redirect the policy stopped leaves its 3xx response here; one it
        // followed stayed on the allowed origins. The final URL is checked
        // anyway, as the form below is resolved against it.
        let page_url = response.url().clone();
        if response.status().is_redirection() || !target.origin_allowed(page_url.as_str(), origins)
        {
            return Err(PlaybookError::UntrustedConfirmationLink);
        }
        let status = response.status();
        let body = response.text().await.map_err(|e| transport_error("read the page", e))?;
        if !status.is_success() {
            return Err(PlaybookError::Confirmation(format!(
                "the confirmation page answered {}",
                status.as_u16()
            )));
        }
        // The page's single POST form is the confirmation; a page without one
        // confirmed on GET.
        let submitters: Vec<_> = html::elements(&body)
            .into_iter()
            .filter(html::is_submitter)
            .filter_map(|s| html::form_submission(&body, &page_url, &s, &FormEdits::default()))
            .filter(|f| f.method == FormMethod::Post)
            .collect();
        let submission = match submitters.as_slice() {
            [] => return Ok(()),
            [one] => one.clone(),
            _ => {
                return Err(PlaybookError::Confirmation(
                    "the confirmation page has more than one form".to_string(),
                ));
            }
        };
        if !target.origin_allowed(submission.url.as_str(), origins) {
            return Err(PlaybookError::UntrustedConfirmationLink);
        }
        let response = client
            .post(Url::clone(&submission.url))
            .form(&submission.fields)
            .send()
            .await
            .map_err(|e| transport_error("submit the confirmation", e))?;
        if !response.status().is_success() {
            return Err(PlaybookError::Confirmation(format!(
                "the confirmation was answered {}",
                response.status().as_u16()
            )));
        }
        Ok(())
    }
}
