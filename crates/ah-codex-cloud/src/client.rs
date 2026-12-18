// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The environment-config client (spec § Environment operations).
//!
//! Single requests ([`EnvironmentClient::list`], [`get`], [`create`],
//! [`edit_draft`], [`approve`], [`edit_metadata`]) map one-to-one onto the
//! API. The compound operations implement the two requirements:
//! [`EnvironmentClient::create_and_publish`] (CODEX-AREQ1) and
//! [`EnvironmentClient::update_and_publish`] (CODEX-AREQ2). Neither retries a
//! conflict: a 409 means another writer changed the configuration, and only
//! the caller can decide on the fresh state.
//!
//! [`get`]: EnvironmentClient::get
//! [`create`]: EnvironmentClient::create
//! [`edit_draft`]: EnvironmentClient::edit_draft
//! [`approve`]: EnvironmentClient::approve
//! [`edit_metadata`]: EnvironmentClient::edit_metadata

use std::net::IpAddr;
use std::time::Duration;

use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use url::Url;

use crate::error::{CodexCloudError, scrub_message};
use crate::login::{CodexEnv, CodexLogin};
use crate::model::{
    EnvironmentConfig, EnvironmentSettings, EnvironmentSummary, EnvironmentUpdate, ListPage,
    ListScope, MetadataChange, SettingsChange,
};

/// The Codex Cloud API host.
pub const DEFAULT_BASE_URL: &str = "https://codex-cloud-backend.chatgpt.com";
/// Each request's timeout.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// The header naming the ChatGPT account.
pub const ACCOUNT_HEADER: &str = "chatgpt-account-id";
/// The product header the Codex CLI sends with environment reads.
pub const SKU_HEADER: (&str, &str) = ("x-openai-product-sku", "codex");
/// The most list pages followed, so a server repeating cursors cannot loop.
const MAX_LIST_PAGES: usize = 50;

/// How long [`EnvironmentClient::approve`]'s callers wait for the published
/// version to become ready, and how often they read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PublishWait {
    /// The longest wait.
    pub timeout: Duration,
    /// The pause between reads.
    pub interval: Duration,
}

impl Default for PublishWait {
    /// 60 seconds, reading every 2 (spec § Environment operations).
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(60),
            interval: Duration::from_secs(2),
        }
    }
}

/// The base URL: the override when given, else [`DEFAULT_BASE_URL`]. An
/// override must be `https`, or `http` to a loopback address (a test server);
/// anything else would send the token where it does not belong.
pub fn resolve_base_url(env: &CodexEnv) -> Result<Url, CodexCloudError> {
    let raw = env.base_url.as_deref().unwrap_or(DEFAULT_BASE_URL);
    let url = Url::parse(raw).map_err(|e| CodexCloudError::InvalidBaseUrl {
        reason: format!("{raw:?} is not a URL ({e})"),
    })?;
    let loopback = match url.host() {
        Some(url::Host::Ipv4(ip)) => IpAddr::V4(ip).is_loopback(),
        Some(url::Host::Ipv6(ip)) => IpAddr::V6(ip).is_loopback(),
        Some(url::Host::Domain(d)) => d == "localhost",
        None => false,
    };
    match url.scheme() {
        "https" => {}
        "http" if loopback => {}
        other => {
            return Err(CodexCloudError::InvalidBaseUrl {
                reason: format!("scheme {other:?} to a non-loopback host"),
            });
        }
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(CodexCloudError::InvalidBaseUrl {
            reason: "credentials in the URL".into(),
        });
    }
    Ok(url)
}

/// A client bound to one login and base URL.
#[derive(Clone, Debug)]
pub struct EnvironmentClient {
    http: reqwest::Client,
    base: Url,
    login: CodexLogin,
    wait: PublishWait,
}

impl EnvironmentClient {
    /// A client for `login` at `base`. Redirects are not followed, so the
    /// token never reaches another host.
    pub fn new(base: Url, login: CodexLogin) -> Result<Self, CodexCloudError> {
        if base.cannot_be_a_base() {
            return Err(CodexCloudError::InvalidBaseUrl {
                reason: format!("{base} cannot carry a path"),
            });
        }
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|e| CodexCloudError::Transport {
                detail: e.to_string(),
            })?;
        Ok(Self {
            http,
            base,
            login,
            wait: PublishWait::default(),
        })
    }

    /// The same client with another publication wait.
    pub fn with_publish_wait(mut self, wait: PublishWait) -> Self {
        self.wait = wait;
        self
    }

    fn url(&self, segments: &[&str], query: &[(&str, &str)]) -> Url {
        let mut url = self.base.clone();
        {
            // `path_segments_mut` percent-encodes each segment, so an id's
            // `~` and any `/` stay inside their segment.
            let mut path = url
                .path_segments_mut()
                .expect("`new` refused a base URL that cannot carry a path");
            path.pop_if_empty();
            path.extend(segments);
        }
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        url
    }

    /// Sends one request and decodes a success answer. `subject` names the
    /// configuration in a 404 or 409.
    async fn send<T: DeserializeOwned>(
        &self,
        method: Method,
        url: Url,
        body: Option<&Value>,
        subject: &str,
    ) -> Result<T, CodexCloudError> {
        let secret = self.login.access_token.expose_secret();
        let mut request = self
            .http
            .request(method, url)
            .bearer_auth(secret)
            .header(ACCOUNT_HEADER, &self.login.account_id)
            .header(SKU_HEADER.0, SKU_HEADER.1)
            .header(reqwest::header::ACCEPT, "application/json");
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().await.map_err(|e| CodexCloudError::Transport {
            detail: e.without_url().to_string(),
        })?;
        let status = response.status();
        let text = response.text().await.map_err(|e| CodexCloudError::Transport {
            detail: e.without_url().to_string(),
        })?;
        if status.is_success() {
            return serde_json::from_str(&text).map_err(|e| CodexCloudError::Decode {
                detail: e.to_string(),
            });
        }
        let message = scrub_message(&text, secret);
        Err(match status {
            StatusCode::UNAUTHORIZED => CodexCloudError::LoginExpired {
                detail: format!("the API answered 401: {message}"),
            },
            StatusCode::NOT_FOUND => CodexCloudError::NotFound {
                id: subject.to_owned(),
            },
            StatusCode::CONFLICT => CodexCloudError::Conflict {
                id: subject.to_owned(),
                message,
            },
            StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => {
                CodexCloudError::InvalidRequest { message }
            }
            other => CodexCloudError::Api {
                status: other.as_u16(),
                message,
            },
        })
    }

    /// Every configuration of `scope`, following the pages.
    pub async fn list(&self, scope: ListScope) -> Result<Vec<EnvironmentSummary>, CodexCloudError> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let mut query = vec![
                ("scope", scope.as_str()),
                ("limit", "100"),
                ("omitDraft", "true"),
            ];
            if let Some(c) = cursor.as_deref() {
                query.push(("cursor", c));
            }
            let url = self.url(&["v1", "environment-configs"], &query);
            let page: ListPage = self.send(Method::GET, url, None, "list").await?;
            out.extend(page.data);
            match page.next_cursor {
                Some(next) if Some(&next) != cursor.as_ref() => cursor = Some(next),
                Some(_) => {
                    return Err(CodexCloudError::Decode {
                        detail: "the list repeated its cursor".into(),
                    });
                }
                None => return Ok(out),
            }
        }
        Err(CodexCloudError::Decode {
            detail: format!("the list did not end within {MAX_LIST_PAGES} pages"),
        })
    }

    /// One configuration, with its draft if it has one.
    pub async fn get(&self, id: &str) -> Result<EnvironmentConfig, CodexCloudError> {
        let url = self.url(&["v1", "environment-configs", id], &[]);
        self.send(Method::GET, url, None, id).await
    }

    /// Creates a configuration at revision 1 (not yet selectable).
    pub async fn create(
        &self,
        settings: &EnvironmentSettings,
    ) -> Result<EnvironmentConfig, CodexCloudError> {
        let body = serde_json::to_value(settings).map_err(|e| CodexCloudError::Decode {
            detail: e.to_string(),
        })?;
        let url = self.url(&["v1", "environment-configs"], &[]);
        self.send(Method::POST, url, Some(&body), &settings.name).await
    }

    /// Writes `change` into the draft on top of `base_version_id`. Fields the
    /// change leaves out keep their value. Answers the configuration with its
    /// draft.
    pub async fn edit_draft(
        &self,
        id: &str,
        base_version_id: &str,
        change: &SettingsChange,
    ) -> Result<EnvironmentConfig, CodexCloudError> {
        let mut body = serde_json::to_value(change).map_err(|e| CodexCloudError::Decode {
            detail: e.to_string(),
        })?;
        body["base_version_id"] = json!(base_version_id);
        let url = self.url(&["v1", "environment-configs", id, "draft"], &[]);
        self.send(Method::PATCH, url, Some(&body), id).await
    }

    /// Publishes the draft at `expected_revision`. Answers the configuration
    /// at its new version (which may still be pending).
    pub async fn approve(
        &self,
        id: &str,
        expected_revision: u64,
    ) -> Result<EnvironmentConfig, CodexCloudError> {
        let body = json!({ "expected_revision": expected_revision });
        let url = self.url(&["v1", "environment-configs", id, "draft", "approve"], &[]);
        self.send(Method::POST, url, Some(&body), id).await
    }

    /// Edits name, description or sharing in place (no publication).
    pub async fn edit_metadata(
        &self,
        id: &str,
        change: &MetadataChange,
    ) -> Result<EnvironmentConfig, CodexCloudError> {
        let body = serde_json::to_value(change).map_err(|e| CodexCloudError::Decode {
            detail: e.to_string(),
        })?;
        let url = self.url(&["v1", "environment-configs", id], &[]);
        self.send(Method::PATCH, url, Some(&body), id).await
    }

    /// Deletes a configuration. Used by the live test to remove what it
    /// created; no command exposes it.
    pub async fn delete(&self, id: &str) -> Result<(), CodexCloudError> {
        let url = self.url(&["v1", "environment-configs", id], &[]);
        // The answer's body is not used; any JSON (or `null`) is accepted.
        let _: Option<Value> =
            self.send(Method::DELETE, url, None, id).await.or_else(|e| match e {
                CodexCloudError::Decode { .. } => Ok(None),
                other => Err(other),
            })?;
        Ok(())
    }

    /// Reads the configuration until the version `published` names is ready.
    async fn wait_until_ready(
        &self,
        published: EnvironmentConfig,
    ) -> Result<EnvironmentConfig, CodexCloudError> {
        let deadline = tokio::time::Instant::now() + self.wait.timeout;
        let version_id = published.version_id.clone();
        let mut current = published;
        loop {
            if current.version_id == version_id
                && current.latest_ready_version_id.as_deref() == Some(version_id.as_str())
            {
                return Ok(current);
            }
            if current.status == "failed" {
                return Err(CodexCloudError::PublishFailed {
                    id: current.id,
                    version_id,
                });
            }
            if tokio::time::Instant::now() + self.wait.interval > deadline {
                return Err(CodexCloudError::PublishTimeout {
                    id: current.id,
                    version_id,
                    status: current.status,
                });
            }
            tokio::time::sleep(self.wait.interval).await;
            current = self.get(&current.id).await?;
        }
    }

    /// Writes `change` as a draft on the current version, approves it and
    /// waits until it is ready.
    async fn publish_change(
        &self,
        id: &str,
        base_version_id: &str,
        change: &SettingsChange,
    ) -> Result<EnvironmentConfig, CodexCloudError> {
        let drafted = self.edit_draft(id, base_version_id, change).await?;
        let draft = drafted.draft.ok_or_else(|| CodexCloudError::Decode {
            detail: format!("the draft edit of {id} answered no draft"),
        })?;
        let published = self.approve(id, draft.revision).await?;
        self.wait_until_ready(published).await
    }

    /// CODEX-AREQ1: creates the configuration and publishes it once more so
    /// it is selectable (revision 2), as the Codex web app does. When the
    /// publication fails after the create, the error is
    /// [`CodexCloudError::CreatedNotPublished`] naming the created id.
    pub async fn create_and_publish(
        &self,
        settings: &EnvironmentSettings,
    ) -> Result<EnvironmentConfig, CodexCloudError> {
        let created = self.create(settings).await?;
        // The draft re-states the repositories, the one field the web app's
        // own first publication writes; it must change something to be
        // accepted, and it changes no value.
        let change = SettingsChange {
            repositories: Some(created.repositories.clone()),
            ..SettingsChange::default()
        };
        self.publish_change(&created.id, &created.version_id, &change)
            .await
            .map_err(|source| CodexCloudError::CreatedNotPublished {
                id: created.id.clone(),
                source: Box::new(source),
            })
    }

    /// CODEX-AREQ2: applies `update` and publishes the settings it changes.
    /// Settings it leaves out keep their values. Refused with
    /// [`CodexCloudError::PendingDraft`] when the configuration holds an
    /// unpublished draft with other changes, which this publication would
    /// otherwise carry.
    pub async fn update_and_publish(
        &self,
        id: &str,
        update: &EnvironmentUpdate,
    ) -> Result<EnvironmentConfig, CodexCloudError> {
        let current = self.get(id).await?;
        if !update.settings.is_empty() && current.has_divergent_draft() {
            let draft = current.draft.expect("a divergent draft exists");
            return Err(CodexCloudError::PendingDraft {
                id: id.to_owned(),
                draft_id: draft.id,
                draft_revision: draft.revision,
            });
        }
        let mut latest = current;
        if !update.metadata.is_empty() {
            latest = self.edit_metadata(id, &update.metadata).await?;
        }
        if !update.settings.is_empty() {
            latest = self.publish_change(id, &latest.version_id, &update.settings).await?;
        }
        Ok(latest)
    }
}
