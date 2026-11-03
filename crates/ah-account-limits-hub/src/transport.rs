// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How the reader talks to the hub: a GET whose body is bounded, and an SSE
//! stream. [`HubTransport`] is a trait so that each caller supplies the hub's
//! credential it resolved itself (the daemon, the CLI and the TUI each
//! resolve the `[servers.<name>]` catalog entry; spec § "Pull: every display
//! surface from the hub", "One rule decides direct or relayed"), and
//! [`RestHubTransport`] is the one implementation, over
//! [`ah_rest_client::RestClient`], whose credential is renewed after a `401`
//! like every other REST call.
//!
//! The transport reports failures in a fixed vocabulary
//! ([`TransportError`]) and keeps no response text: the reader turns them
//! into a `view.reason`, which must never carry text from the hub (spec
//! § "The `view` object").

use std::time::Duration;

use ah_rest_client::event_stream::{SseDecoder, SseItem};
use ah_rest_client::{RestClient, RestClientError};
use async_trait::async_trait;
use futures::StreamExt as _;
use futures::stream::BoxStream;

/// An answer of the hub: its status and its body, read in full up to the
/// caller's bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubAnswer {
    /// The HTTP status.
    pub status: u16,
    /// The body, at most the bound the request named.
    pub body: Vec<u8>,
}

/// Why a request to the hub produced no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportError {
    /// No connection: refused, no route, DNS, or the connection broke before
    /// the answer was complete.
    Unreachable,
    /// The transport's own deadline passed (the reader also bounds every call
    /// by `hub-timeout`).
    Timeout,
    /// The credential could not be presented: its renewal was refused.
    Refused,
    /// The answer, or one event of the stream, was larger than the bound.
    TooLarge,
    /// The stream answered a non-`2xx` status.
    Status(u16),
}

/// The events and comments of an open hub stream; an `Err` ends it.
pub type HubEventStream = BoxStream<'static, Result<SseItem, TransportError>>;

/// A connection to the hub with its credential (module docs).
#[async_trait]
pub trait HubTransport: Send + Sync {
    /// GET `path` (relative to the hub's base URL, query included), reading
    /// at most `max_bytes` of the body: a longer body is
    /// [`TransportError::TooLarge`] and is not read further.
    async fn get(&self, path: &str, max_bytes: usize) -> Result<HubAnswer, TransportError>;

    /// Open the SSE stream at `path`. Answers once the hub has answered a
    /// `2xx` status; each event may be at most `max_event_bytes`.
    async fn stream(
        &self,
        path: &str,
        max_event_bytes: usize,
    ) -> Result<HubEventStream, TransportError>;
}

/// [`HubTransport`] over a REST client that carries the hub's catalog
/// credential (`server_access::resolve_server_access` in `ah-cli`).
pub struct RestHubTransport {
    client: RestClient,
}

impl RestHubTransport {
    /// How long establishing a connection may take; a hub behind a dropped
    /// route otherwise waits for the operating system's connect timeout. The
    /// reader bounds the whole request by `hub-timeout` as well.
    pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

    /// A transport over `client`, its connect time bounded.
    pub fn new(client: RestClient) -> Result<Self, RestClientError> {
        Ok(Self {
            client: client.with_connect_timeout(Self::CONNECT_TIMEOUT)?,
        })
    }
}

/// A failed call in the transport's vocabulary; the error text is dropped.
fn transport_error(error: RestClientError) -> TransportError {
    match error {
        RestClientError::Http(error) if error.is_timeout() => TransportError::Timeout,
        RestClientError::Timeout => TransportError::Timeout,
        RestClientError::Auth(_) => TransportError::Refused,
        _ => TransportError::Unreachable,
    }
}

#[async_trait]
impl HubTransport for RestHubTransport {
    async fn get(&self, path: &str, max_bytes: usize) -> Result<HubAnswer, TransportError> {
        let mut response = self
            .client
            .get_response(path, "application/json")
            .await
            .map_err(transport_error)?;
        let status = response.status().as_u16();
        // A declared length over the bound is refused before any byte of it
        // is read.
        if response.content_length().is_some_and(|length| length > max_bytes as u64) {
            return Err(TransportError::TooLarge);
        }
        let mut body = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    if body.len() + chunk.len() > max_bytes {
                        return Err(TransportError::TooLarge);
                    }
                    body.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(error) if error.is_timeout() => return Err(TransportError::Timeout),
                Err(_) => return Err(TransportError::Unreachable),
            }
        }
        Ok(HubAnswer { status, body })
    }

    async fn stream(
        &self,
        path: &str,
        max_event_bytes: usize,
    ) -> Result<HubEventStream, TransportError> {
        let response = self
            .client
            .get_response(path, "text/event-stream")
            .await
            .map_err(transport_error)?;
        if !response.status().is_success() {
            return Err(TransportError::Status(response.status().as_u16()));
        }
        let mut body = response.bytes_stream();
        let mut decoder = SseDecoder::with_max_bytes(max_event_bytes);
        let items = async_stream::stream! {
            while let Some(chunk) = body.next().await {
                let chunk = match chunk {
                    Ok(chunk) => chunk,
                    Err(_) => {
                        yield Err(TransportError::Unreachable);
                        return;
                    }
                };
                match decoder.push(&chunk) {
                    Ok(items) => {
                        for item in items {
                            yield Ok(item);
                        }
                    }
                    Err(_) => {
                        yield Err(TransportError::TooLarge);
                        return;
                    }
                }
            }
        };
        Ok(Box::pin(items))
    }
}
