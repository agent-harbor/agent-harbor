// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The HTTPS client of the sender: one request, one bounded answer.
//!
//! - Redirects are never followed: the installation token goes only to the
//!   configured endpoint (spec § Installation credential).
//! - An answer body is read up to 16 KiB; the service's answers are a small
//!   JSON object or RFC 9457 Problem+JSON.
//! - From a problem, only a reason code is taken (`type` =
//!   `about:blank#<reason>`, the platform form), and only when it is a code;
//!   the title and detail are never read, so nothing the network says reaches
//!   the local log or a status line as free text.
//! - A transport failure is reported without its message, which can quote a
//!   URL or an address.

use std::time::Duration;

use reqwest::Url;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER};

use super::credential::InstallationToken;
use super::local_log::is_reason_code;

/// The most bytes of an answer body read.
const MAX_ANSWER_BYTES: usize = 16 * 1024;
/// How long a connection may take to establish.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a whole request may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// The HTTP client could not be built (no TLS backend, for instance).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the breakage reports HTTP client could not be built")]
pub struct TransportBuildError;

/// The HTTPS client of the sender, registration and opt-out.
#[derive(Debug, Clone)]
pub struct HttpTransport {
    /// For every endpoint but a loopback one; honours the environment's
    /// proxy settings (`HTTPS_PROXY`, `NO_PROXY`, …), which a remote HTTPS
    /// endpoint may need and which see only the tunnelled TLS.
    client: reqwest::Client,
    /// For a loopback endpoint: never through a proxy. Such an endpoint may
    /// be plain `http://`, and an `HTTP_PROXY` would otherwise receive the
    /// bearer token in clear text, which must reach only the configured
    /// endpoint (spec § Installation credential).
    direct: reqwest::Client,
}

/// The request did not produce an answer (connection refused, timeout, TLS).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TransportFailure;

/// One HTTP answer, reduced to what the sender acts on.
#[derive(Debug, Clone)]
pub(crate) struct Answer {
    pub(crate) status: u16,
    /// `Retry-After` in delta-seconds (RFC 9110 §10.2.3). The HTTP-date form,
    /// which the service never sends, reads as absent.
    pub(crate) retry_after: Option<u64>,
    pub(crate) body: Vec<u8>,
}

impl Answer {
    /// The Problem+JSON reason code, when the body is a problem whose `type`
    /// is `about:blank#<reason code>`.
    pub(crate) fn problem_reason(&self) -> Option<String> {
        let value: serde_json::Value = serde_json::from_slice(&self.body).ok()?;
        let reason = value.get("type")?.as_str()?.strip_prefix("about:blank#")?;
        is_reason_code(reason).then(|| reason.to_string())
    }

    /// A member of a JSON object body, as a string.
    pub(crate) fn string_member(&self, name: &str) -> Option<String> {
        let value: serde_json::Value = serde_json::from_slice(&self.body).ok()?;
        value.get(name)?.as_str().map(str::to_string)
    }
}

impl HttpTransport {
    /// A client with no redirects and bounded timeouts.
    pub fn new() -> Result<Self, TransportBuildError> {
        let builder = || {
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(CONNECT_TIMEOUT)
                .timeout(REQUEST_TIMEOUT)
        };
        Ok(Self {
            client: builder().build().map_err(|_| TransportBuildError)?,
            direct: builder().no_proxy().build().map_err(|_| TransportBuildError)?,
        })
    }

    /// The client for `url`: [`Self::direct`] for a loopback host.
    fn client_for(&self, url: &Url) -> &reqwest::Client {
        if is_loopback_host(url) {
            &self.direct
        } else {
            &self.client
        }
    }

    /// `POST` a JSON body, with the token as a bearer when given.
    pub(crate) async fn post_json(
        &self,
        url: &Url,
        token: Option<&InstallationToken>,
        body: Vec<u8>,
    ) -> Result<Answer, TransportFailure> {
        let mut request = self
            .client_for(url)
            .post(url.clone())
            .header(CONTENT_TYPE, "application/json")
            .body(body);
        if let Some(token) = token {
            request = request.header(AUTHORIZATION, format!("Bearer {}", token.expose()));
        }
        Self::answer(request).await
    }

    /// `DELETE` with the token as a bearer.
    pub(crate) async fn delete(
        &self,
        url: &Url,
        token: &InstallationToken,
    ) -> Result<Answer, TransportFailure> {
        let request = self
            .client_for(url)
            .delete(url.clone())
            .header(AUTHORIZATION, format!("Bearer {}", token.expose()));
        Self::answer(request).await
    }

    async fn answer(request: reqwest::RequestBuilder) -> Result<Answer, TransportFailure> {
        let mut response = request.send().await.map_err(|_| TransportFailure)?;
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|text| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|text| text.parse::<u64>().ok());
        let mut body = Vec::new();
        // A body that fails mid-way or runs past the cap is cut where it is:
        // the status is the answer, the body only refines it.
        while let Ok(Some(chunk)) = response.chunk().await {
            let room = MAX_ANSWER_BYTES.saturating_sub(body.len());
            body.extend_from_slice(&chunk[..chunk.len().min(room)]);
            if body.len() >= MAX_ANSWER_BYTES {
                break;
            }
        }
        Ok(Answer {
            status,
            retry_after,
            body,
        })
    }
}

/// Whether `url`'s host is `localhost` or a loopback address (`127.0.0.0/8`,
/// `::1`). The `url` crate has already normalized the host (lower case, IPv4
/// numbers in dotted form), so `localhost.example.com` or `127.0.0.1.nip.io`
/// are domains and do not match.
pub(crate) fn is_loopback_host(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    // `host_str` spells an IPv6 host in brackets (WHATWG URL § host
    // serializing), which `IpAddr` does not parse.
    let bare = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
    bare.eq_ignore_ascii_case("localhost")
        || bare.parse::<std::net::IpAddr>().is_ok_and(|address| address.is_loopback())
}
