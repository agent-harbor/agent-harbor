// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server-Sent Events (SSE) streaming support

use ah_rest_api_contract::SessionEvent;
use eventsource_client::{Client, ClientBuilder, SSE};
use futures::StreamExt;
use futures::stream::Stream;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::sync::mpsc;

use crate::auth::AuthConfig;
use crate::client::RestClient;
use crate::error::{RestClientError, RestClientResult};

/// SSE event stream for session events
pub struct SessionEventStream {
    receiver: mpsc::Receiver<Result<SessionEvent, RestClientError>>,
    _handle: tokio::task::JoinHandle<()>,
}

/// How one SSE connection ended, as far as the stream's owner cares.
enum ConnectionEnd {
    /// The server refused the request's credential (`401`) before any event
    /// was delivered. Carries the error the stream reports when the refusal
    /// stands. Nothing was forwarded for this connection, so the owner may
    /// renew the credential and connect again without losing or repeating an
    /// event.
    Unauthorized(String),
    /// The stream ended (its consumer went away, or an error was already
    /// forwarded to it). Nothing more to do.
    Finished,
}

impl SessionEventStream {
    /// Create a new SSE stream for session events, authenticated with
    /// `client`'s credential ([`Self::connect_after`]).
    pub async fn connect(client: &RestClient, session_id: &str) -> RestClientResult<Self> {
        Self::connect_after(client, session_id, None).await
    }

    /// Create a new SSE stream for session events after an optional
    /// server-side event cursor, authenticated with `client`'s credential.
    ///
    /// The credential is renewed the way `client`'s other requests renew it
    /// ([`RestClient::with_credential_renewal`], Self-Hosted-Fleet.md §3.5): a
    /// credential known to be expired is renewed before the request, and a
    /// `401` answer renews it once and connects again with the renewed
    /// credential. The refusal arrives before the server sends any event, so
    /// the second connection resumes from the same `after` cursor. A second
    /// `401` is the server's answer and ends the stream with it; a refused
    /// renewal ends it with the renewal's own message
    /// ([`RestClientError::Auth`]). The stream does not reconnect on its own
    /// after other errors; a caller that reconnects calls this again, so its
    /// reconnect is renewed the same way.
    pub async fn connect_after(
        client: &RestClient,
        session_id: &str,
        after: Option<usize>,
    ) -> RestClientResult<Self> {
        let path = match after {
            Some(after) => format!("/api/v1/sessions/{}/events?after={}", session_id, after),
            None => format!("/api/v1/sessions/{}/events", session_id),
        };
        let url = client.base_url().join(&path).map_err(RestClientError::from)?;

        // The first connection is prepared here, so a credential known to be
        // expired that cannot be renewed, or one that cannot be rendered as a
        // header, fails this call rather than the stream's first item.
        client.ensure_fresh_credential().await?;
        let auth = client.effective_auth();
        let first = authenticated_source(&url, &auth)?;

        let client = client.clone();
        let (tx, rx) = mpsc::channel(32);
        let handle = tokio::spawn(async move {
            let mut source = first;
            let mut presented = auth.method;
            let mut renewed = false;
            loop {
                let message = match forward_events(source, &tx).await {
                    ConnectionEnd::Finished => return,
                    ConnectionEnd::Unauthorized(message) => message,
                };
                // Renew once per stream, naming the credential the refused
                // request actually carried, so a renewal shared by concurrent
                // requests can tell that another one already replaced it.
                let outcome = if renewed {
                    Ok(false)
                } else {
                    client.renew_after_rejecting(&presented).await
                };
                let failure = match outcome {
                    Ok(true) => {
                        renewed = true;
                        let auth = client.effective_auth();
                        match authenticated_source(&url, &auth) {
                            Ok(next) => {
                                source = next;
                                presented = auth.method;
                                continue;
                            }
                            Err(err) => err,
                        }
                    }
                    // No renewal configured, or the renewed credential was
                    // refused too: the server's answer stands.
                    Ok(false) => RestClientError::Sse(message),
                    Err(err) => err,
                };
                let _ = tx.send(Err(failure)).await;
                return;
            }
        });

        Ok(SessionEventStream {
            receiver: rx,
            _handle: handle,
        })
    }

    /// Create a new SSE stream for a **shared permalink** — the stable
    /// `<base>/s/<session_id>?st=<token>[&after=N]` route (Session-Sharing M6).
    ///
    /// Unlike [`Self::connect_after`], this attaches **no** credential and
    /// renews nothing: the `st` capability token is the sole authorization for
    /// a permalink, so no bearer/tenant headers are attached. The event-decode
    /// path is identical (`event_type == "session"`).
    pub async fn connect_permalink(
        base_url: &url::Url,
        session_id: &str,
        token: &str,
        after: Option<usize>,
    ) -> RestClientResult<Self> {
        let mut url =
            base_url.join(&format!("/s/{}", session_id)).map_err(RestClientError::from)?;
        {
            let mut qp = url.query_pairs_mut();
            qp.append_pair("st", token);
            if let Some(after) = after {
                qp.append_pair("after", &after.to_string());
            }
        }

        let builder = ClientBuilder::for_url(url.as_str())
            .map_err(|e| RestClientError::Sse(e.to_string()))?;

        // No `auth.headers()`: the `st` token in the query is the authorization.
        let source = builder.build();
        let (tx, rx) = mpsc::channel(32);
        let handle = tokio::spawn(async move {
            if let ConnectionEnd::Unauthorized(message) = forward_events(source, &tx).await {
                let _ = tx.send(Err(RestClientError::Sse(message))).await;
            }
        });

        Ok(SessionEventStream {
            receiver: rx,
            _handle: handle,
        })
    }
}

/// An eventsource client for `url` that presents `auth`'s headers; the
/// generic session-event route authenticates via headers.
fn authenticated_source(url: &url::Url, auth: &AuthConfig) -> RestClientResult<impl Client> {
    let mut builder =
        ClientBuilder::for_url(url.as_str()).map_err(|e| RestClientError::Sse(e.to_string()))?;
    let headers = auth.headers().map_err(|e| RestClientError::Auth(e.to_string()))?;
    for (name, value) in headers.iter() {
        if let Ok(val) = value.to_str() {
            builder = builder
                .header(name.as_str(), val)
                .map_err(|e| RestClientError::Sse(e.to_string()))?;
        }
    }
    Ok(builder.build())
}

/// Decode `session` SSE frames from one eventsource connection into `tx`
/// until the connection or its consumer ends.
///
/// A `401` answer is handed back unforwarded
/// ([`ConnectionEnd::Unauthorized`]) so the owner can renew the credential;
/// every other error is forwarded and ends the connection (the eventsource
/// client's own reconnect, which would present the same headers again, is
/// never polled).
async fn forward_events(
    source: impl Client,
    tx: &mpsc::Sender<Result<SessionEvent, RestClientError>>,
) -> ConnectionEnd {
    let mut stream = source.stream();
    while let Some(event) = stream.next().await {
        match event {
            Ok(SSE::Connected(_)) => {
                // Keep the stream alive; no payload to decode.
            }
            Ok(SSE::Event(ev)) => {
                // Default event type is "message"; server uses "session"
                if ev.event_type != "session" && !ev.event_type.is_empty() {
                    continue;
                }
                match serde_json::from_str::<SessionEvent>(&ev.data) {
                    Ok(parsed) => {
                        if tx.send(Ok(parsed)).await.is_err() {
                            return ConnectionEnd::Finished;
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(Err(RestClientError::Sse(err.to_string()))).await;
                        return ConnectionEnd::Finished;
                    }
                }
            }
            Ok(SSE::Comment(_)) => {}
            // The refusal is the answer to the request itself, so no event of
            // this connection has been forwarded yet.
            Err(eventsource_client::Error::UnexpectedResponse(response, _))
                if response.status() == 401 =>
            {
                return ConnectionEnd::Unauthorized(format!(
                    "unexpected response: {}",
                    response.status()
                ));
            }
            Err(err) => {
                let _ = tx.send(Err(RestClientError::Sse(err.to_string()))).await;
                return ConnectionEnd::Finished;
            }
        }
    }
    ConnectionEnd::Finished
}

impl Stream for SessionEventStream {
    type Item = Result<SessionEvent, RestClientError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.receiver.poll_recv(cx)
    }
}

#[cfg(test)]
mod tests {

    /// Verifies that SessionEvent JSON can be correctly deserialized into the Status variant
    /// with proper field extraction.
    #[test]
    fn test_session_event_parsing() {
        let event_json = r#"{
            "type": "status",
            "status": "running",
            "timestamp": 1733030400
        }"#;

        let event: ah_rest_api_contract::SessionEvent = serde_json::from_str(event_json).unwrap();
        match event {
            ah_rest_api_contract::SessionEvent::Status(event) => {
                assert_eq!(event.status, ah_rest_api_contract::SessionStatus::Running);
            }
            _ => panic!("Expected Status event"),
        }
    }
}
