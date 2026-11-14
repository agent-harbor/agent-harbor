// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon side of a browser handoff, as `ah browser` calls it inside an
//! agent session (`specs/Browser-Automation/Browser-Command.md` § "Handing
//! the page to a person", "From inside a sandbox").
//!
//! Inside a session (`AH_SESSION_TOKEN` is set) the notification store is
//! not opened: in a sandbox it is hidden. `ah browser` raises and follows the
//! handoff through the daemon's `/api/v1/browser-handoffs` routes on the
//! session listener (`AH_DAEMON_SESSION_URL`), presenting the session's
//! capability token, and, on every call about one handoff, the broker key
//! the raise answered (`ah_notification_routing::session_handoff`). The wire
//! types are that module's. Neither the token nor a broker key is ever
//! logged or printed.

use anyhow::{Context as _, Result, anyhow, bail};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use zeroize::Zeroizing;

use ah_notification_routing::session_handoff::{
    BROKER_KEY_HEADER, EndSessionHandoff, EndedSessionHandoff, RaiseSessionHandoff,
    RaisedSessionHandoff, RemoteViewAnswer, SessionHandoffStatus,
};

/// The daemon path of the handoff routes, relative to its root.
const HANDOFFS_PATH: &str = "api/v1/browser-handoffs";
/// How long one status call asks the daemon to wait for an answer.
pub(crate) const STATUS_WAIT_SECS: u64 = 15;
/// Bound on a status call: the daemon's wait plus a margin.
const STATUS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(STATUS_WAIT_SECS + 15);
/// Bound on every other call.
const CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// A client of the daemon's handoff routes for one session.
#[derive(Clone)]
pub(crate) struct DaemonHandoffClient {
    /// The session listener's root, ending with `/`.
    root: String,
    token: std::sync::Arc<Zeroizing<String>>,
    http: reqwest::Client,
}

impl std::fmt::Debug for DaemonHandoffClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonHandoffClient")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

/// The root of the daemon listener `base` names: `AH_DAEMON_SESSION_URL`
/// is the listener's `…/api/v1` (`ah_rest_server::data_auth::SessionCapabilities`),
/// and a bare origin is accepted too.
fn listener_root(base: &str) -> Result<String> {
    let mut url = url::Url::parse(base).context("the daemon session listener URL")?;
    let path = url.path().trim_end_matches('/').to_string();
    let path = path.strip_suffix("/api/v1").unwrap_or(&path).to_string();
    url.set_path(&format!("{path}/"));
    url.set_query(None);
    url.set_fragment(None);
    Ok(url.to_string())
}

impl DaemonHandoffClient {
    /// A client presenting `token` to the session listener at `base`.
    pub fn new(base: &str, token: Zeroizing<String>) -> Result<Self> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            // The listener is on loopback (or the slirp host address); a
            // proxy configured for the agent's own traffic must not see the
            // token.
            .no_proxy()
            .build()
            .context("building the HTTP client")?;
        Ok(Self {
            root: listener_root(base)?,
            token: std::sync::Arc::new(token),
            http,
        })
    }

    async fn call<T: DeserializeOwned>(
        &self,
        method: reqwest::Method,
        path: &str,
        broker_key: Option<&str>,
        body: Option<&(impl Serialize + ?Sized)>,
        timeout: std::time::Duration,
    ) -> Result<T> {
        let url = format!("{}{HANDOFFS_PATH}{path}", self.root);
        let mut request = self.http.request(method, &url).timeout(timeout).header(
            reqwest::header::AUTHORIZATION,
            format!("AhSessionToken {}", self.token.as_str()),
        );
        if let Some(key) = broker_key {
            request = request.header(BROKER_KEY_HEADER, key);
        }
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request
            .send()
            .await
            .context("calling the daemon's session listener about the handoff")?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        if !status.is_success() {
            let detail = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|body| body.get("detail").and_then(Value::as_str).map(str::to_string))
                .unwrap_or_default();
            bail!("the daemon refused the handoff call ({status}): {detail}");
        }
        let text = if text.is_empty() {
            "null"
        } else {
            text.as_str()
        };
        serde_json::from_str(text)
            .map_err(|error| anyhow!("the daemon's answer is not JSON: {error}"))
    }

    /// Raise a handoff.
    pub async fn raise(&self, request: &RaiseSessionHandoff) -> Result<RaisedSessionHandoff> {
        self.call(reqwest::Method::POST, "", None, Some(request), CALL_TIMEOUT).await
    }

    /// Wait (on the daemon, at most [`STATUS_WAIT_SECS`]) for handoff `id`'s
    /// answer.
    pub async fn status(&self, id: uuid::Uuid, broker_key: &str) -> Result<SessionHandoffStatus> {
        self.call(
            reqwest::Method::GET,
            &format!("/{id}?wait_secs={STATUS_WAIT_SECS}"),
            Some(broker_key),
            None::<&Value>,
            STATUS_TIMEOUT,
        )
        .await
    }

    /// Relay the remote view's press.
    pub async fn remote_view_answer(
        &self,
        id: uuid::Uuid,
        broker_key: &str,
        answer: &RemoteViewAnswer,
    ) -> Result<()> {
        let _: Value = self
            .call(
                reqwest::Method::POST,
                &format!("/{id}/remote-view-answer"),
                Some(broker_key),
                Some(answer),
                CALL_TIMEOUT,
            )
            .await?;
        Ok(())
    }

    /// Replace the handoff's measurements.
    pub async fn measurements(
        &self,
        id: uuid::Uuid,
        broker_key: &str,
        record: &Value,
    ) -> Result<()> {
        let _: Value = self
            .call(
                reqwest::Method::PUT,
                &format!("/{id}/measurements"),
                Some(broker_key),
                Some(record),
                CALL_TIMEOUT,
            )
            .await?;
        Ok(())
    }

    /// End the handoff: withdraw it when `withdraw` and still open; the view
    /// URL leaves the store either way.
    pub async fn end(&self, id: uuid::Uuid, broker_key: &str, withdraw: bool) -> Result<bool> {
        let ended: EndedSessionHandoff = self
            .call(
                reqwest::Method::POST,
                &format!("/{id}/end"),
                Some(broker_key),
                Some(&EndSessionHandoff { withdraw }),
                CALL_TIMEOUT,
            )
            .await?;
        Ok(ended.withdrawn)
    }

    /// The measurements of this session's handoffs, newest first.
    pub async fn list(
        &self,
        since: Option<chrono::DateTime<chrono::Utc>>,
        limit: u32,
    ) -> Result<Vec<Value>> {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        query.append_pair("limit", &limit.to_string());
        if let Some(since) = since {
            query.append_pair("since", &since.to_rfc3339());
        }
        let listed: Value = self
            .call(
                reqwest::Method::GET,
                &format!("?{}", query.finish()),
                None,
                None::<&Value>,
                CALL_TIMEOUT,
            )
            .await?;
        Ok(listed.get("handoffs").and_then(Value::as_array).cloned().unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_listener_root_is_found_from_either_spelling() {
        for (base, root) in [
            ("http://127.0.0.1:4100/api/v1", "http://127.0.0.1:4100/"),
            ("http://127.0.0.1:4100/api/v1/", "http://127.0.0.1:4100/"),
            ("http://127.0.0.1:4100", "http://127.0.0.1:4100/"),
            ("http://127.0.0.1:4100/", "http://127.0.0.1:4100/"),
            ("http://10.0.2.2:4100/api/v1", "http://10.0.2.2:4100/"),
        ] {
            assert_eq!(listener_root(base).unwrap(), root, "{base}");
        }
        assert!(listener_root("not a url").is_err());
    }

    #[test]
    fn the_token_is_not_in_the_debug_form() {
        let client =
            DaemonHandoffClient::new("http://127.0.0.1:1/api/v1", Zeroizing::new("s3cr3t".into()))
                .unwrap();
        assert!(!format!("{client:?}").contains("s3cr3t"));
    }
}
