// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Typed calls of the public telemetry badge endpoints
//! (`specs/Public-Telemetry-Badges.md` § "HTTP Endpoints & Caching
//! Contract"), over the wire shapes of
//! [`ah_rest_api_contract::telemetry_badge`]:
//!
//! - the signed-in user's settings (`GET` / `PUT
//!   /api/v1/user/telemetry-badge-config`, §3), which `ah profile badge` and
//!   the WebUI settings page edit;
//! - the request organization's badge opt-out (`GET` / `PUT
//!   /api/v1/org/telemetry-badge-settings`, §3);
//! - the session-less merge observations a daemon's periodic detector
//!   delivers to the server holding the user's badge ledger (`POST
//!   /api/v1/user/badge-observations`, §4);
//! - the public JSON and SVG badges of a handle (§1 and §2), which need no
//!   credential but are read through this client so that a caller reaches
//!   them on the same server, address and transport as its settings.
//!
//! A child module of [`crate::client`] so it shares the client's private
//! request helpers instead of re-implementing them.

use ah_domain_types::telemetry_badge::{
    BadgeTheme, BadgeWindow, TelemetryBadgeConfig, normalize_badge_handle,
};
use ah_rest_api_contract::telemetry_badge::{
    BadgeObservationsRequest, MAX_BADGE_OBSERVATIONS, OrgTelemetryBadgeSettings,
    TelemetryBadgeConfigResponse, TelemetryBadgeJson,
};
use reqwest::StatusCode;
use reqwest::header::CONTENT_TYPE;

use super::request_path::api_path;
use super::{RestClient, error_for_status};
use crate::error::{RestClientError, RestClientResult};

/// `GET` / `PUT` path of the signed-in user's badge settings.
pub const TELEMETRY_BADGE_CONFIG_PATH: &str = "/api/v1/user/telemetry-badge-config";

/// `GET` / `PUT` path of the request organization's badge opt-out.
pub const ORG_TELEMETRY_BADGE_SETTINGS_PATH: &str = "/api/v1/org/telemetry-badge-settings";

/// `POST` path of the session-less merge observations.
pub const BADGE_OBSERVATIONS_PATH: &str = "/api/v1/user/badge-observations";

/// The media type the SVG badge is served as (§1, "Response Headers").
const SVG_MEDIA_TYPE: &str = "image/svg+xml";

/// The public SVG badge's path for `handle`:
/// `/badges/users/<handle>/telemetry.svg`. `handle` must already be in its
/// stored form ([`normalize_badge_handle`]), which is one URL path segment
/// that needs no encoding.
pub fn telemetry_badge_svg_path(handle: &str) -> String {
    format!("/badges/users/{handle}/telemetry.svg")
}

/// The query of a public SVG badge request (§1, "Query Parameters"). A
/// field left `None` (or `compact` left `false`) is not sent, so the server
/// applies the owner's default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TelemetryBadgeSvgQuery {
    /// `window=`: the highlighted window.
    pub window: Option<BadgeWindow>,
    /// `theme=`: the palette.
    pub theme: Option<BadgeTheme>,
    /// `compact=true`: the one-row card.
    pub compact: bool,
}

impl TelemetryBadgeSvgQuery {
    /// The query string, without its `?`; empty when nothing is chosen.
    /// Every value is one of the fixed labels, so none needs encoding.
    pub fn to_query_string(&self) -> String {
        let mut pairs = Vec::new();
        if let Some(window) = self.window {
            pairs.push(format!("window={}", window.as_str()));
        }
        if let Some(theme) = self.theme {
            pairs.push(format!("theme={}", theme.as_str()));
        }
        if self.compact {
            pairs.push("compact=true".to_string());
        }
        pairs.join("&")
    }
}

/// `handle` in its stored form, or the refusal of a handle that is not one,
/// made before anything is sent: a handle is interpolated into a path, so a
/// value outside the handle alphabet must never reach the request.
fn checked_handle(handle: &str) -> RestClientResult<String> {
    normalize_badge_handle(handle.trim()).ok_or_else(|| {
        RestClientError::UnexpectedResponse(format!(
            "`{handle}` is not a badge handle (1 to 39 ASCII letters, digits, '-' or '_', \
             starting with a letter or digit)"
        ))
    })
}

impl RestClient {
    /// `GET /api/v1/user/telemetry-badge-config`: the signed-in user's badge
    /// settings, their revision, the included-organizations list and the
    /// server's public origin.
    pub async fn get_telemetry_badge_config(
        &self,
    ) -> RestClientResult<TelemetryBadgeConfigResponse> {
        self.get(&api_path!(TELEMETRY_BADGE_CONFIG_PATH)?).await
    }

    /// `PUT /api/v1/user/telemetry-badge-config`: replace the signed-in
    /// user's whole badge configuration with `config` (§3: a field left at
    /// its default is saved as the default, so a caller that changes one
    /// setting reads the current configuration first and sends all of it).
    /// The server refuses a malformed handle, an enabled badge without a
    /// handle and too many hidden organizations with `400`, and a handle
    /// another user holds with `409`; both come back as
    /// [`RestClientError::ServerError`] with the server's reason.
    pub async fn put_telemetry_badge_config(
        &self,
        config: &TelemetryBadgeConfig,
    ) -> RestClientResult<TelemetryBadgeConfigResponse> {
        self.put(&api_path!(TELEMETRY_BADGE_CONFIG_PATH)?, config).await
    }

    /// `GET /api/v1/org/telemetry-badge-settings`: whether the request's
    /// organization opted out of badges.
    pub async fn get_org_telemetry_badge_settings(
        &self,
    ) -> RestClientResult<OrgTelemetryBadgeSettings> {
        self.get(&api_path!(ORG_TELEMETRY_BADGE_SETTINGS_PATH)?).await
    }

    /// `PUT /api/v1/org/telemetry-badge-settings`: set the request
    /// organization's opt-out (`403` unless the caller administers it).
    pub async fn put_org_telemetry_badge_settings(
        &self,
        settings: &OrgTelemetryBadgeSettings,
    ) -> RestClientResult<OrgTelemetryBadgeSettings> {
        self.put(&api_path!(ORG_TELEMETRY_BADGE_SETTINGS_PATH)?, settings).await
    }

    /// `POST /api/v1/user/badge-observations`: deliver session-less merge
    /// observations to this server's badge ledger under the client's user
    /// credential (§4). The server applies each to the caller's own rows
    /// only and answers `204` whether or not one matched, so success says
    /// nothing about the ledger. A request of more than
    /// [`MAX_BADGE_OBSERVATIONS`] is refused here, before anything is sent;
    /// a caller splits a longer list.
    pub async fn post_badge_observations(
        &self,
        request: &BadgeObservationsRequest,
    ) -> RestClientResult<()> {
        if request.observations.len() > MAX_BADGE_OBSERVATIONS {
            return Err(RestClientError::UnexpectedResponse(format!(
                "at most {MAX_BADGE_OBSERVATIONS} badge observations are sent at once, not {}",
                request.observations.len()
            )));
        }
        self.post(&api_path!(BADGE_OBSERVATIONS_PATH)?, request).await
    }

    /// `GET /api/v1/users/<handle>/telemetry-badge.json`: the public badge
    /// numbers of `handle`. A disabled or unknown badge is the server's
    /// constant `404`.
    pub async fn get_public_telemetry_badge_json(
        &self,
        handle: &str,
    ) -> RestClientResult<TelemetryBadgeJson> {
        let handle = checked_handle(handle)?;
        self.get(&api_path!("/api/v1/users/{}/telemetry-badge.json", handle)?).await
    }

    /// `GET /badges/users/<handle>/telemetry.svg?<query>`: the public SVG
    /// badge of `handle`, its bytes exactly as served.
    ///
    /// A disabled, unknown or malformed handle is the server's constant
    /// `404` "unavailable" card (§ "Default-Off Gate"); that answer is a
    /// [`RestClientError::ServerError`] with status `404`, never bytes a
    /// caller could mistake for the badge. A `2xx` answer that is not
    /// `image/svg+xml` is refused as well.
    pub async fn get_public_telemetry_badge_svg(
        &self,
        handle: &str,
        query: &TelemetryBadgeSvgQuery,
    ) -> RestClientResult<Vec<u8>> {
        let handle = checked_handle(handle)?;
        let url = api_path!("/badges/users/{}/telemetry.svg", handle)?
            .query_opt("window", query.window.map(|window| window.as_str()))
            .query_opt("theme", query.theme.map(|theme| theme.as_str()))
            .query_opt("compact", query.compact.then_some("true"))
            .url_on(&self.base_url)?;
        let request = self.http_client.get(url).header(reqwest::header::ACCEPT, SVG_MEDIA_TYPE);
        let response = self.send_authenticated(request).await?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            // The body is the constant unavailable SVG; its text says nothing
            // a reader needs, so the error carries the meaning instead.
            return Err(error_for_status(
                status,
                format!("the telemetry badge of `{handle}` is unavailable (not enabled)"),
            ));
        }
        if !status.is_success() {
            let text = response.text().await?;
            return Err(error_for_status(status, text));
        }
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !content_type.starts_with(SVG_MEDIA_TYPE) {
            return Err(RestClientError::UnexpectedResponse(format!(
                "the telemetry badge answer is `{content_type}`, not {SVG_MEDIA_TYPE}"
            )));
        }
        Ok(response.bytes().await?.to_vec())
    }
}

#[cfg(test)]
mod tests {
    //! The client's side of the badge calls against a stand-in HTTP server.
    //!
    //! **Why a stand-in, not the real server:** `ah-rest-server` depends on
    //! this crate, so its router cannot be a dependency here. What these
    //! tests check is the client's own work — the method, path, query and
    //! body it sends, the credential it presents, and how it reads each
    //! answer (including the unavailable `404` and a wrong media type) — so
    //! the stand-in records requests and answers fixed bodies. The real
    //! server is exercised end to end by `ah-cli`'s
    //! `tests/profile_badge_cli.rs`, which drives these calls through the
    //! `ah profile badge` binary against the real routes.

    use super::*;
    use crate::auth::{AuthConfig, AuthMethod};
    use axum::{
        Router,
        body::Bytes,
        extract::State,
        http::{HeaderMap, Method, StatusCode as AxumStatus, Uri},
        response::IntoResponse,
        routing::any,
    };
    use std::sync::{Arc, Mutex};

    /// One request the stand-in received.
    #[derive(Debug, Clone)]
    struct Seen {
        method: Method,
        uri: String,
        authorization: Option<String>,
        accept: Option<String>,
        body: String,
    }

    type Log = Arc<Mutex<Vec<Seen>>>;

    const CONFIG_BODY: &str = r#"{"enabled":true,"handle":"zah","default_window":"30d",
        "default_theme":"light","require_forge_verified_commits":false,
        "visibility":{"expose_token_counts":true},"hidden_org_ids":["org-b"],
        "revision":3,"organizations":[{"org_id":"org-b","included":false,"hidden":true,
        "opted_out":false}],"public_origin":"https://badges.example.test"}"#;

    const SVG_BODY: &str = r#"<svg xmlns="http://www.w3.org/2000/svg"/>"#;

    async fn answer(
        State(log): State<Log>,
        method: Method,
        uri: Uri,
        headers: HeaderMap,
        body: Bytes,
    ) -> axum::response::Response {
        let header = |name: &str| {
            headers.get(name).and_then(|value| value.to_str().ok()).map(str::to_string)
        };
        log.lock().expect("log").push(Seen {
            method: method.clone(),
            uri: uri.to_string(),
            authorization: header("authorization"),
            accept: header("accept"),
            body: String::from_utf8_lossy(&body).into_owned(),
        });
        let path = uri.path();
        if path == TELEMETRY_BADGE_CONFIG_PATH {
            return ([("content-type", "application/json")], CONFIG_BODY).into_response();
        }
        if path == ORG_TELEMETRY_BADGE_SETTINGS_PATH {
            return (
                [("content-type", "application/json")],
                r#"{"badges_opt_out":true}"#,
            )
                .into_response();
        }
        match path {
            "/badges/users/zah/telemetry.svg" => {
                ([("content-type", "image/svg+xml; charset=utf-8")], SVG_BODY).into_response()
            }
            "/badges/users/html/telemetry.svg" => {
                ([("content-type", "text/html")], "<html></html>").into_response()
            }
            _ => (
                AxumStatus::NOT_FOUND,
                [("content-type", "image/svg+xml; charset=utf-8")],
                "<svg><text>Telemetry badge unavailable</text></svg>",
            )
                .into_response(),
        }
    }

    async fn stand_in() -> (RestClient, Log) {
        let log: Log = Arc::default();
        let app = Router::new().fallback(any(answer)).with_state(Arc::clone(&log));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });
        let auth = AuthConfig {
            method: AuthMethod::Bearer("badge-token".to_string()),
            ..AuthConfig::default()
        };
        let client = RestClient::from_url(&format!("http://{address}"), auth).expect("client");
        (client, log)
    }

    fn seen(log: &Log) -> Vec<Seen> {
        log.lock().expect("log").clone()
    }

    /// The settings calls send the credential to the settings path, `PUT`
    /// the whole configuration as its body, and read the response shape,
    /// `public_origin` included.
    #[tokio::test]
    async fn settings_calls_send_the_whole_config_with_the_credential() {
        let (client, log) = stand_in().await;
        let read = client.get_telemetry_badge_config().await.expect("get");
        assert_eq!(read.revision, 3);
        assert_eq!(read.config.handle.as_deref(), Some("zah"));
        assert_eq!(
            read.public_origin.as_deref(),
            Some("https://badges.example.test")
        );
        assert!(read.organizations[0].hidden);

        let mut config = read.config.clone();
        config.visibility.expose_deep_research = true;
        client.put_telemetry_badge_config(&config).await.expect("put");
        let org = client.get_org_telemetry_badge_settings().await.expect("org get");
        assert!(org.badges_opt_out);
        client
            .put_org_telemetry_badge_settings(&OrgTelemetryBadgeSettings {
                badges_opt_out: false,
            })
            .await
            .expect("org put");

        let requests = seen(&log);
        let methods_and_paths: Vec<(Method, &str)> =
            requests.iter().map(|seen| (seen.method.clone(), seen.uri.as_str())).collect();
        assert_eq!(
            methods_and_paths,
            vec![
                (Method::GET, TELEMETRY_BADGE_CONFIG_PATH),
                (Method::PUT, TELEMETRY_BADGE_CONFIG_PATH),
                (Method::GET, ORG_TELEMETRY_BADGE_SETTINGS_PATH),
                (Method::PUT, ORG_TELEMETRY_BADGE_SETTINGS_PATH),
            ]
        );
        for request in &requests {
            assert_eq!(request.authorization.as_deref(), Some("Bearer badge-token"));
        }
        let sent: TelemetryBadgeConfig =
            serde_json::from_str(&requests[1].body).expect("the PUT body is a configuration");
        assert_eq!(sent, config, "the PUT carries the whole configuration");
        assert_eq!(requests[3].body, r#"{"badges_opt_out":false}"#);
    }

    /// The SVG call asks for `image/svg+xml` at the handle's lowercase path
    /// with only the chosen query values, and returns the bytes as served.
    #[tokio::test]
    async fn svg_call_returns_the_served_bytes_for_the_chosen_query() {
        let (client, log) = stand_in().await;
        let bytes = client
            .get_public_telemetry_badge_svg("Zah", &TelemetryBadgeSvgQuery::default())
            .await
            .expect("svg");
        assert_eq!(bytes, SVG_BODY.as_bytes());
        client
            .get_public_telemetry_badge_svg(
                "zah",
                &TelemetryBadgeSvgQuery {
                    window: Some(BadgeWindow::Days90),
                    theme: Some(BadgeTheme::Light),
                    compact: true,
                },
            )
            .await
            .expect("svg with a query");
        let requests = seen(&log);
        assert_eq!(requests[0].uri, "/badges/users/zah/telemetry.svg");
        assert_eq!(
            requests[1].uri,
            "/badges/users/zah/telemetry.svg?window=90d&theme=light&compact=true"
        );
        assert_eq!(requests[0].accept.as_deref(), Some(SVG_MEDIA_TYPE));
    }

    /// The unavailable `404` is an error naming the status, never the
    /// unavailable card's bytes; a `2xx` that is not SVG is refused; a value
    /// that is not a handle is refused before any request is sent.
    #[tokio::test]
    async fn svg_call_refuses_the_unavailable_card_other_media_and_non_handles() {
        let (client, log) = stand_in().await;
        let unavailable = client
            .get_public_telemetry_badge_svg("nobody", &TelemetryBadgeSvgQuery::default())
            .await
            .expect_err("a 404 is an error");
        match &unavailable {
            RestClientError::ServerError { status, .. } => {
                assert_eq!(*status, StatusCode::NOT_FOUND)
            }
            other => panic!("expected a 404 server error, got {other:?}"),
        }
        assert!(
            !unavailable.to_string().contains("<svg"),
            "the error does not carry the card: {unavailable}"
        );
        let html = client
            .get_public_telemetry_badge_svg("html", &TelemetryBadgeSvgQuery::default())
            .await
            .expect_err("text/html is refused");
        assert!(html.to_string().contains("text/html"), "{html}");

        let before = seen(&log).len();
        for not_a_handle in [
            "",
            "../api",
            "a/b",
            "-dash",
            "x".repeat(40).as_str(),
            "zah?x=1",
        ] {
            let refused = client
                .get_public_telemetry_badge_svg(not_a_handle, &TelemetryBadgeSvgQuery::default())
                .await
                .expect_err("not a handle");
            assert!(
                refused.to_string().contains("is not a badge handle"),
                "{refused}"
            );
            client
                .get_public_telemetry_badge_json(not_a_handle)
                .await
                .expect_err("not a handle");
        }
        assert_eq!(
            seen(&log).len(),
            before,
            "nothing was sent for a non-handle"
        );
    }
}
