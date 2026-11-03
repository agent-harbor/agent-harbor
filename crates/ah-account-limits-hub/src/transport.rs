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
//!
//! Milestone AL49: a catalog entry may name the hub by several addresses
//! (`fallback_urls`, Self-Hosted-Fleet.md §3.10). [`RestHubTransport`] walks
//! them with the entry's [`HubAddresses`] under the deadline the reader
//! passes: the resolver chooses the address, a transport failure or a `421`
//! moves on, and when no address answers the walk's typed outcome is
//! [`TransportError::DeadlineExhausted`] or
//! [`TransportError::AllAddressesRefused`]. The resolver's per-address cap
//! bounds connecting to an address; an address that accepted the
//! connection has the rest of the deadline to answer. A stream's deadline covers
//! connecting up to its response headers; once open, nothing here closes it
//! for time (the reader's silence rule does), and when its connection breaks
//! the address is forgotten, so the reconnect starts the order again at
//! `url`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_rest_client::event_stream::{SseDecoder, SseItem};
use ah_rest_client::{RestClient, RestClientError};
use async_trait::async_trait;
use futures::StreamExt as _;
use futures::stream::BoxStream;

use crate::addresses::{Attempt, HubAddresses, WalkError};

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
    /// A multi-address entry: the deadline ran out before any address
    /// answered (the resolver's `DeadlineExhausted`). A single-address entry
    /// reports [`Self::Timeout`] instead.
    DeadlineExhausted,
    /// A multi-address entry: every address refused at the transport level,
    /// or with `421`, before the deadline ran out (the resolver's
    /// `AllAddressesRefused`). A single-address entry reports
    /// [`Self::Unreachable`] instead.
    AllAddressesRefused,
}

/// The events and comments of an open hub stream; an `Err` ends it.
pub type HubEventStream = BoxStream<'static, Result<SseItem, TransportError>>;

/// A connection to the hub with its credential (module docs).
#[async_trait]
pub trait HubTransport: Send + Sync {
    /// GET `path` (relative to the hub's base URL, query included), reading
    /// at most `max_bytes` of the body: a longer body is
    /// [`TransportError::TooLarge`] and is not read further. The answer,
    /// its body included, is due by `deadline` (the reader's `hub-timeout`).
    async fn get(
        &self,
        path: &str,
        max_bytes: usize,
        deadline: Instant,
    ) -> Result<HubAnswer, TransportError>;

    /// Open the SSE stream at `path`. Answers once the hub has answered a
    /// `2xx` status, which is due by `deadline`; each event may be at most
    /// `max_event_bytes`. The open stream has no deadline.
    async fn stream(
        &self,
        path: &str,
        max_event_bytes: usize,
        deadline: Instant,
    ) -> Result<HubEventStream, TransportError>;
}

/// [`HubTransport`] over a REST client that carries the hub's catalog
/// credential (`server_access::resolve_server_access` in `ah-cli`), at
/// every address of its catalog entry (module docs).
pub struct RestHubTransport {
    addresses: Arc<HubAddresses>,
}

impl RestHubTransport {
    /// How long establishing a connection may take; a hub behind a dropped
    /// route otherwise waits for the operating system's connect timeout. The
    /// reader bounds the whole request by `hub-timeout` as well. For an
    /// entry of several addresses [`HubAddresses::new`] replaces it with the
    /// resolver's per-address cap.
    pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

    /// A transport over `client` and every address it knows
    /// ([`RestClient::addresses`]), its connect time bounded.
    pub fn new(client: RestClient) -> Result<Self, RestClientError> {
        Ok(Self::with_addresses(Arc::new(HubAddresses::new(
            Self::prepare(client)?,
        )?)))
    }

    /// `client` with the connect bound this transport needs; a caller that
    /// shares one [`HubAddresses`] between this transport and another (the
    /// daemon's sync worker) builds it over this.
    pub fn prepare(client: RestClient) -> Result<RestClient, RestClientError> {
        client.with_connect_timeout(Self::CONNECT_TIMEOUT)
    }

    /// A transport over `addresses`, shared with other users of the same
    /// catalog entry, so the resolver's stickiness is the entry's.
    pub fn with_addresses(addresses: Arc<HubAddresses>) -> Self {
        Self { addresses }
    }

    /// The walk's typed outcome in the transport's vocabulary: an entry of
    /// one address keeps the words it had before AL49.
    fn exhausted(&self, failure: ah_config_types::server::AddressFailure) -> TransportError {
        use ah_config_types::server::AddressFailure;
        match (self.addresses.is_multi(), failure) {
            (true, AddressFailure::DeadlineExhausted) => TransportError::DeadlineExhausted,
            (true, AddressFailure::AllAddressesRefused) => TransportError::AllAddressesRefused,
            (false, AddressFailure::DeadlineExhausted) => TransportError::Timeout,
            (false, AddressFailure::AllAddressesRefused) => TransportError::Unreachable,
        }
    }

    /// One attempt of the walk: GET `path` at `address`, classified. A
    /// transport failure moves a multi-address entry on, and is the
    /// single-address entry's failure as before; a `421` moves a
    /// multi-address entry on; every other status is the answer.
    async fn attempt(
        &self,
        address: String,
        path: &str,
        accept: &str,
    ) -> Attempt<reqwest::Response, TransportError> {
        match self.addresses.client().get_response_via(&address, path, accept).await {
            Ok(response)
                if self.addresses.is_multi()
                    && response.status() == reqwest::StatusCode::MISDIRECTED_REQUEST =>
            {
                Attempt::Refused
            }
            Ok(response) => Attempt::Answered(response),
            // Connection refused, connect timeout, TLS: the next address may
            // answer. The error text is dropped.
            Err(RestClientError::Http(_) | RestClientError::Timeout)
                if self.addresses.is_multi() =>
            {
                Attempt::Refused
            }
            Err(error) => Attempt::Stopped(transport_error(error)),
        }
    }

    /// The response headers of `path` from the first address that answers.
    async fn open(
        &self,
        path: &str,
        accept: &str,
        deadline: Instant,
    ) -> Result<(usize, reqwest::Response), TransportError> {
        self.addresses
            .walk(deadline, |address| self.attempt(address, path, accept))
            .await
            .map_err(|error| match error {
                WalkError::Exhausted(failure) => self.exhausted(failure),
                WalkError::Stopped(error) => error,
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
    async fn get(
        &self,
        path: &str,
        max_bytes: usize,
        deadline: Instant,
    ) -> Result<HubAnswer, TransportError> {
        let (_, mut response) = self.open(path, "application/json", deadline).await?;
        let status = response.status().as_u16();
        // A declared length over the bound is refused before any byte of it
        // is read.
        if response.content_length().is_some_and(|length| length > max_bytes as u64) {
            return Err(TransportError::TooLarge);
        }
        // The body is due by the same deadline. An address that answered its
        // headers and then stalls is the hub being slow, not an address that
        // cannot be reached: `Timeout`, whatever the entry's addresses.
        let read = async {
            let mut body = Vec::new();
            loop {
                match response.chunk().await {
                    Ok(Some(chunk)) => {
                        if body.len() + chunk.len() > max_bytes {
                            return Err(TransportError::TooLarge);
                        }
                        body.extend_from_slice(&chunk);
                    }
                    Ok(None) => return Ok(body),
                    Err(error) if error.is_timeout() => return Err(TransportError::Timeout),
                    Err(_) => return Err(TransportError::Unreachable),
                }
            }
        };
        let body = tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), read)
            .await
            .map_err(|_| TransportError::Timeout)??;
        Ok(HubAnswer { status, body })
    }

    async fn stream(
        &self,
        path: &str,
        max_event_bytes: usize,
        deadline: Instant,
    ) -> Result<HubEventStream, TransportError> {
        let (index, response) = self.open(path, "text/event-stream", deadline).await?;
        if !response.status().is_success() {
            return Err(TransportError::Status(response.status().as_u16()));
        }
        let mut body = response.bytes_stream();
        let mut decoder = SseDecoder::with_max_bytes(max_event_bytes);
        // When the open stream's connection breaks or ends, its address is
        // forgotten: the reconnect starts the order again at `url`.
        let addresses = Arc::clone(&self.addresses);
        let items = async_stream::stream! {
            while let Some(chunk) = body.next().await {
                let chunk = match chunk {
                    Ok(chunk) => chunk,
                    Err(_) => {
                        // Before the error is yielded: its consumer stops
                        // reading at it.
                        addresses.forget(index);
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
            // The hub ended the stream: its connection is gone.
            addresses.forget(index);
        };
        Ok(Box::pin(items))
    }
}
