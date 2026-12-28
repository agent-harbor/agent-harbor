// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which server an import uploads to, and with which credential
//! (`specs/Fleet-Session-Archive.md` §3 "Authentication").
//!
//! The server is `--server`, else `[import] server`, else the server of this
//! host's default enrollment. The credential is, in order:
//!
//! 1. the server's own credential, as every `--server` command resolves it
//!    (`crate::server_access`: the session `ah login` stored, else the
//!    `[servers.<name>]` API key), sent with this machine's device id, from
//!    which a single-user server derives the origin node;
//! 2. otherwise a recording-upload token with the `session_import` scope,
//!    which the enrollment daemon obtains over the enrollment's fleet
//!    connection (`IssueSessionImportToken`) and hands over its owner-only
//!    control socket (`{"verb": "import-token"}`). It is asked for again when
//!    the server refuses an expired one.
//!
//! A multi-tenant server refuses a user's credential for an import (`403`):
//! a hosted machine imports through its enrollment. When the first
//! registration is refused that way and an enrollment of this host connects
//! to the same server, the import continues with the enrollment's token
//! ([`ImportTarget::enrollment_fallback`]).
//!
//! The chat-history import (`ah chat-history sync`,
//! `specs/Hub-Synced-Session-Search.md` § "How a device obtains the import
//! token") resolves its hub and credential the same way, with the
//! enrollment's `chat_history_import` token instead
//! ([`EnrollmentTokenScope::ChatHistoryImport`],
//! `crate::chat_history_hub_credentials`).

use std::path::PathBuf;
use std::sync::Arc;

use ah_rest_client::{AuthConfig, AuthMethod, CredentialRenewal, RestClient};
use anyhow::{Context, Result, bail};
use tokio::sync::Mutex;

use crate::enroll::control_protocol::{ControlRequest, ControlResponse, send_request};
use crate::server_access::{ServerAccessContext, resolve_server_access};

/// How the import authenticates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CredentialKind {
    /// The server's configured credential, with this machine's device id.
    Configured,
    /// The `session_import` token of this enrollment.
    Enrollment(String),
}

/// The server an import uploads to.
pub(crate) struct ImportTarget {
    /// The server's base URL.
    pub(crate) url: String,
    pub(crate) client: RestClient,
    pub(crate) credential: CredentialKind,
}

/// Which token the enrollment daemon is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum EnrollmentTokenScope {
    /// `session_import`: the session import routes and their recordings
    /// (`{"verb": "import-token"}`).
    #[default]
    SessionImport,
    /// `chat_history_import`: the hub's chat-history ingestion route only
    /// (`{"verb": "chat-import-token"}`).
    ChatHistoryImport,
}

impl EnrollmentTokenScope {
    /// The token's name in messages.
    fn what(self) -> &'static str {
        match self {
            Self::SessionImport => "session-import",
            Self::ChatHistoryImport => "chat-history import",
        }
    }

    /// The control request that asks `enrollment` for this token.
    fn request(self, enrollment: &str) -> ControlRequest {
        let name = Some(enrollment.to_string());
        match self {
            Self::SessionImport => ControlRequest::ImportToken { name },
            Self::ChatHistoryImport => ControlRequest::ChatImportToken { name },
        }
    }
}

/// The enrollment daemon answered a token request with an error: it issued
/// no token. Typed, so a caller tells it from a missing credential
/// (`ah chat-history sync` reports it `request-failed`, not `unauthorized`).
#[derive(Debug, thiserror::Error)]
#[error("the enrollment daemon issued no {what} token: {message}")]
pub(crate) struct NoTokenIssued {
    /// The token's name ([`EnrollmentTokenScope`]).
    pub(crate) what: &'static str,
    /// The daemon's message.
    pub(crate) message: String,
}

/// The enrollment daemon's control socket, and how to ask it for tokens.
#[derive(Debug, Clone)]
pub(crate) struct EnrollmentDaemon {
    pub(crate) socket: PathBuf,
    /// The token [`Self::import_token`] asks for.
    pub(crate) scope: EnrollmentTokenScope,
}

/// `url` without a trailing slash, for comparing server URLs.
pub(crate) fn normalize_url(url: &str) -> String {
    let parsed = url::Url::parse(url).map(|url| url.to_string()).unwrap_or_else(|_| url.into());
    parsed.trim_end_matches('/').to_string()
}

impl EnrollmentDaemon {
    /// The enrollments this host's daemon runs: `(name, remote_server,
    /// is_default)`.
    async fn enrollments(&self) -> Result<Vec<(String, String, bool)>> {
        match send_request(&self.socket, &ControlRequest::Status)
            .await
            .context("asking the enrollment daemon for its enrollments (is `ah server enrollment-agent` running?)")?
        {
            ControlResponse::Status { enrollments } => Ok(enrollments
                .into_iter()
                .map(|status| (status.name, status.remote_server, status.is_default))
                .collect()),
            ControlResponse::Error { message } => bail!("the enrollment daemon: {message}"),
            other => bail!("unexpected answer from the enrollment daemon: {other:?}"),
        }
    }

    /// The default enrollment's name and server.
    pub(crate) async fn default_enrollment(&self) -> Result<(String, String)> {
        self.enrollments()
            .await?
            .into_iter()
            .find(|(_, _, is_default)| *is_default)
            .map(|(name, server, _)| (name, server))
            .context(
                "no server to import into: pass --server, set [import] server, or enroll this \
                 host with a default enrollment",
            )
    }

    /// The enrollment that connects this host to `url`, if any.
    pub(crate) async fn enrollment_for(&self, url: &str) -> Result<Option<String>> {
        let wanted = normalize_url(url);
        Ok(self
            .enrollments()
            .await?
            .into_iter()
            .find(|(_, server, _)| normalize_url(server) == wanted)
            .map(|(name, _, _)| name))
    }

    /// Ask for the [`Self::scope`] token of `enrollment`: the token and the
    /// server it is valid on. An answer of the other scope is refused.
    pub(crate) async fn import_token(&self, enrollment: &str) -> Result<(String, String)> {
        let what = self.scope.what();
        let answer = send_request(&self.socket, &self.scope.request(enrollment))
            .await
            .with_context(|| format!("asking the enrollment daemon for a {what} token"))?;
        match (self.scope, answer) {
            (
                EnrollmentTokenScope::SessionImport,
                ControlResponse::ImportToken {
                    token,
                    remote_server,
                    ..
                },
            )
            | (
                EnrollmentTokenScope::ChatHistoryImport,
                ControlResponse::ChatImportToken {
                    token,
                    remote_server,
                    ..
                },
            ) => Ok((token.0, remote_server)),
            (_, ControlResponse::Error { message }) => Err(NoTokenIssued { what, message }.into()),
            (_, other) => bail!("unexpected answer from the enrollment daemon: {other:?}"),
        }
    }

    /// A client of `url` authenticated with `enrollment`'s token, renewed
    /// through the daemon when the server refuses it.
    pub(crate) async fn client(&self, url: &str, enrollment: &str) -> Result<RestClient> {
        let (token, _) = self.import_token(enrollment).await?;
        let method = AuthMethod::recording_upload(token);
        let renewal = Arc::new(DaemonTokenRenewal {
            daemon: self.clone(),
            enrollment: enrollment.to_string(),
            current: Mutex::new(Some(method.clone())),
        });
        Ok(RestClient::from_url(
            url,
            AuthConfig {
                method,
                ..AuthConfig::default()
            },
        )
        .with_context(|| format!("invalid server URL {url}"))?
        .with_credential_renewal(renewal as Arc<dyn CredentialRenewal>))
    }
}

/// Asks the daemon for a new token of its scope when the server refuses the
/// current one (an expired token), once per refused token.
struct DaemonTokenRenewal {
    daemon: EnrollmentDaemon,
    enrollment: String,
    current: Mutex<Option<AuthMethod>>,
}

#[async_trait::async_trait]
impl CredentialRenewal for DaemonTokenRenewal {
    async fn renew(&self, rejected: &AuthMethod) -> Result<AuthMethod, String> {
        let mut current = self.current.lock().await;
        if let Some(method) = current.as_ref() {
            if method != rejected {
                return Ok(method.clone());
            }
        }
        let (token, _) = self
            .daemon
            .import_token(&self.enrollment)
            .await
            .map_err(|error| format!("{error:#}"))?;
        let method = AuthMethod::recording_upload(token);
        *current = Some(method.clone());
        Ok(method)
    }
}

/// The server `server` names (`--server` or `[import] server`), or the default
/// enrollment's when `None`, without credentials (for `--dry-run`, which never
/// contacts it).
pub(crate) async fn resolve_url(
    server: Option<&str>,
    ctx: &ServerAccessContext,
    daemon: &EnrollmentDaemon,
) -> Result<String> {
    match server {
        Some(server) => Ok(resolve_server_access(server, ctx)?.url),
        None => Ok(daemon.default_enrollment().await?.1),
    }
}

/// The server to upload to and the client that authenticates to it (see the
/// module documentation).
pub(crate) async fn resolve_target(
    server: Option<&str>,
    ctx: &ServerAccessContext,
    daemon: &EnrollmentDaemon,
) -> Result<ImportTarget> {
    let Some(server) = server else {
        let (enrollment, url) = daemon.default_enrollment().await?;
        let client = daemon.client(&url, &enrollment).await?;
        return Ok(ImportTarget {
            url,
            client,
            credential: CredentialKind::Enrollment(enrollment),
        });
    };
    let access = resolve_server_access(server, ctx)?;
    if !matches!(access.method, AuthMethod::None) {
        let client = access.rest_client(AuthConfig::default())?;
        return Ok(ImportTarget {
            url: access.url,
            client,
            credential: CredentialKind::Configured,
        });
    }
    let Some(enrollment) = daemon.enrollment_for(&access.url).await? else {
        bail!(
            "no credential for {}: configure its API key ([servers.<name>] api_key, or `ah \
             login`), or enroll this host with it",
            access.url
        );
    };
    let client = daemon.client(&access.url, &enrollment).await?;
    Ok(ImportTarget {
        url: access.url,
        client,
        credential: CredentialKind::Enrollment(enrollment),
    })
}

impl ImportTarget {
    /// After the server refused the configured credential for an import
    /// (`403`, a multi-tenant server): the same server through an enrollment
    /// of this host, if one connects to it.
    pub(crate) async fn enrollment_fallback(
        &self,
        daemon: &EnrollmentDaemon,
    ) -> Result<Option<ImportTarget>> {
        if self.credential != CredentialKind::Configured {
            return Ok(None);
        }
        let Ok(Some(enrollment)) = daemon.enrollment_for(&self.url).await else {
            return Ok(None);
        };
        let client = daemon.client(&self.url, &enrollment).await?;
        Ok(Some(ImportTarget {
            url: self.url.clone(),
            client,
            credential: CredentialKind::Enrollment(enrollment),
        }))
    }
}

/// The enrollment daemon of this host, at the control socket every `ah login`
/// enrollment command uses.
pub(crate) fn enrollment_daemon(resolved: &serde_json::Value) -> Result<EnrollmentDaemon> {
    let paths = crate::enroll::paths::EnrollmentPaths::resolve_for_host(resolved, None, None)
        .context("resolving the enrollment daemon's control socket")?;
    Ok(EnrollmentDaemon {
        socket: paths.control_socket,
        scope: EnrollmentTokenScope::SessionImport,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn server_urls_compare_without_a_trailing_slash() {
        assert_eq!(
            normalize_url("http://127.0.0.1:8080/"),
            normalize_url("http://127.0.0.1:8080")
        );
        assert_eq!(normalize_url("HTTP://Hub.Example/"), "http://hub.example");
        assert_ne!(
            normalize_url("http://127.0.0.1:8080"),
            normalize_url("http://127.0.0.1:8081")
        );
    }
}
