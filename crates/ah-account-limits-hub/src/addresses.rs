// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's addresses: one `[servers.<name>]` entry naming the hub by `url`
//! and its `fallback_urls`, walked in order by the multi-address resolver of
//! `ah-config-types` (`specs/Self-Hosted-Fleet.md` §3.10; milestone AL49 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`;
//! `specs/Account-Limits-Dashboard.md` § "As implemented (AL49)").
//!
//! [`HubAddresses`] owns the entry's one REST client (one credential, one
//! renewal, every validated origin: [`RestClient::with_alternate_bases`]) and
//! its one [`AddressSelector`], shared by every request made through the
//! entry: the reader's reads and stream ([`crate::RestHubTransport`]) and, in
//! the device daemon, the AL16 sync worker's pushes and pulls. The resolver
//! alone chooses the address within a run:
//!
//! * a run is bounded by the caller's deadline (the reader's `hub-timeout`,
//!   the sync worker's request bound). The selector's per-address cap
//!   bounds **connection establishment** at one address (name resolution,
//!   TCP, TLS: the client's connect timeout, [`RestClient::with_connect_timeout`]),
//!   never the wait for an answer. Once an address has accepted the
//!   connection and the request is sent, that attempt owns the rest of the
//!   deadline: every address names the same hub, so a hub slow to answer (a
//!   large list, a batch it stores before it acknowledges, a slow link) is
//!   the hub being slow, and moving on would only ask it again, or turn a
//!   slow answer into an outage. Self-Hosted-Fleet §3.10 lists the failures
//!   that move on as transport failures (connection refused, connect
//!   timeout, TLS failure), and the cap is applied to exactly those;
//! * a transport failure (connection refused, connect timeout, TLS, a
//!   connection broken before the answer) or a `421` moves on; any other
//!   answer (a `401` included) ends the run as the answer. An attempt that
//!   runs into the deadline ends the run with
//!   [`AddressFailure::DeadlineExhausted`], and its address is reported to
//!   the selector as failed, so the next run starts again at `url`;
//! * the run ends with the address that answered (sticky for later runs,
//!   with the selector's re-probe of `url`), or with the resolver's typed
//!   [`AddressFailure`]: [`AddressFailure::DeadlineExhausted`] or
//!   [`AddressFailure::AllAddressesRefused`].
//!
//! The cap and the re-probe interval are the resolver's defaults
//! ([`DEFAULT_ADDRESS_ATTEMPT_CAP`], [`DEFAULT_REPROBE_INTERVAL`] in
//! `ah-config-types`, OQ-SF1 and OQ-SF2 of Self-Hosted-Fleet §3.10), so the
//! operator's decisions need no change here.
//!
//! **Trade-off of the connect-only cap.** An address that accepts the
//! connection and then never answers (a forwarder in front of a hub that is
//! gone, a pooled keep-alive connection whose route silently died) holds the
//! run until the deadline: the read reports `all_addresses_timeout` and the
//! next run, the reader's outage probe included, starts again at `url`. A
//! cap on the whole attempt would move on sooner in that case, at the price
//! of failing every request a healthy hub answers more slowly than the cap.
//!
//! An entry of one address walks the same way; there is no next address to
//! move on to, so its connect bound stays the caller's (as before AL49), and
//! its caller keeps its own failure vocabulary ([`HubAddresses::is_multi`]).
//!
//! **Concurrency.** A run awaits network attempts, and the resolver's
//! [`AddressSelector::begin`] borrows the selector for the whole run, so a
//! run works on a copy of the selector and writes it back when it ends; of
//! two concurrent runs the later one's observation stands. Each run starts
//! from the latest state written.
//!
//! **Nothing shows an address.** The log lines here are at debug level and
//! name an address by its position in the entry (`0` is `url`), never by its
//! host.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[cfg(doc)]
use ah_config_types::server::DEFAULT_REPROBE_INTERVAL;
use ah_config_types::server::{
    AddressFailure, AddressSelector, DEFAULT_ADDRESS_ATTEMPT_CAP, ServerAuthMode, ServerEntry,
};
use ah_rest_client::RestClient;

/// The clock the selector's stickiness and re-probe are read on. A test
/// moves it forward to reach the re-probe interval without waiting for it;
/// the deadline and the attempts are always on the real clock.
pub type SelectorClock = Arc<dyn Fn() -> Instant + Send + Sync>;

/// How one attempt at one address ended, as its caller classifies it.
pub enum Attempt<T, E> {
    /// An answer: the run ends with it, and its address becomes sticky.
    Answered(T),
    /// A transport failure (connection refused, connect timeout, TLS) or a
    /// `421`: the run moves on to the next address.
    Refused,
    /// The attempt failed in a way no other address can mend (a refused
    /// credential renewal, a path the client refuses): the run ends with it,
    /// and the selector is left as it was.
    Stopped(E),
}

/// Why a run produced no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalkError<E> {
    /// The resolver's typed outcome: the deadline ran out, or every address
    /// refused.
    Exhausted(AddressFailure),
    /// An attempt stopped the run ([`Attempt::Stopped`]).
    Stopped(E),
}

/// One hub's addresses and the selector they are walked with (module docs).
pub struct HubAddresses {
    client: RestClient,
    addresses: Vec<String>,
    selector: Mutex<AddressSelector>,
    clock: SelectorClock,
}

impl std::fmt::Debug for HubAddresses {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // No address: a `Debug` rendering can reach a log.
        f.debug_struct("HubAddresses")
            .field("addresses", &self.addresses.len())
            .finish_non_exhaustive()
    }
}

impl HubAddresses {
    /// The addresses of `client` ([`RestClient::addresses`]: its base URL,
    /// then the alternates it validated), walked with the resolver's
    /// defaults. For an entry of several addresses the client's connect
    /// timeout becomes the resolver's per-address cap (module docs); it fails
    /// only when the HTTP client cannot be rebuilt.
    pub fn new(client: RestClient) -> Result<Self, ah_rest_client::RestClientError> {
        let addresses = client.addresses();
        let client = if addresses.len() > 1 {
            client.with_connect_timeout(DEFAULT_ADDRESS_ATTEMPT_CAP)?
        } else {
            client
        };
        // The resolver is built from an entry; only its addresses matter to
        // the selector.
        let entry = ServerEntry {
            url: addresses[0].clone(),
            fallback_urls: addresses[1..].to_vec(),
            auth_mode: ServerAuthMode::Header,
            api_key: None,
            api_key_file: None,
            user_id: None,
            enabled: true,
            ca_cert_file: None,
        };
        // The selector's attempt timeout is not applied to the whole
        // attempt: the cap bounds connecting (above), and an attempt runs to
        // the deadline (`walk`).
        let selector = AddressSelector::new(&entry);
        Ok(Self {
            client,
            addresses,
            selector: Mutex::new(selector),
            clock: Arc::new(Instant::now),
        })
    }

    /// Read the selector's stickiness and re-probe on `clock` (a test's).
    #[must_use]
    pub fn with_selector_clock(mut self, clock: SelectorClock) -> Self {
        self.clock = clock;
        self
    }

    /// The entry's client, which presents its credential at every address.
    pub fn client(&self) -> &RestClient {
        &self.client
    }

    /// Whether the entry has more than one address (`fallback_urls`).
    pub fn is_multi(&self) -> bool {
        self.addresses.len() > 1
    }

    fn selector(&self) -> std::sync::MutexGuard<'_, AddressSelector> {
        self.selector.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    /// Walk the addresses under `deadline` (module docs): `attempt` is given
    /// each address in the resolver's order. Its connection is bounded by the
    /// per-address cap (the client's connect timeout), the attempt as a whole
    /// by `deadline`. Returns the position of the address that answered (`0`
    /// is `url`) with the answer.
    pub async fn walk<T, E, F, Fut>(
        &self,
        deadline: Instant,
        mut attempt: F,
    ) -> Result<(usize, T), WalkError<E>>
    where
        F: FnMut(String) -> Fut,
        Fut: Future<Output = Attempt<T, E>>,
    {
        let mut selector = self.selector().clone();
        let outcome = {
            let mut run = selector.begin(deadline, (self.clock)());
            loop {
                // The resolver's attempt timeout (the smaller of the
                // remaining deadline and the cap) is honoured by its parts:
                // the cap by the connect timeout, the remaining deadline here.
                let (index, address, _) = match run.next(Instant::now()) {
                    Ok(next) => next,
                    Err(failure) => {
                        tracing::debug!(?failure, "account limits: no address of the hub answered");
                        break Err(WalkError::Exhausted(failure));
                    }
                };
                let bounded = tokio::time::timeout_at(
                    tokio::time::Instant::from_std(deadline),
                    attempt(address),
                );
                match bounded.await {
                    Ok(Attempt::Answered(answer)) => {
                        run.answered(index, (self.clock)());
                        break Ok((index, answer));
                    }
                    Ok(Attempt::Stopped(error)) => break Err(WalkError::Stopped(error)),
                    Ok(Attempt::Refused) => {
                        tracing::debug!(
                            address = index,
                            "account limits: an address of the hub did not answer; trying the next"
                        );
                        run.refused(index);
                    }
                    Err(_) => {
                        // The deadline ran out during this attempt. Its
                        // address is reported as failed, so the next run
                        // starts again at `url` rather than at an address
                        // that held a request this long.
                        tracing::debug!(
                            address = index,
                            "account limits: the deadline ran out at an address of the hub"
                        );
                        run.refused(index);
                        break Err(WalkError::Exhausted(AddressFailure::DeadlineExhausted));
                    }
                }
            }
        };
        *self.selector() = selector;
        outcome
    }

    /// The address at `index` answered earlier and has failed since at the
    /// transport level (an open stream's connection broke): the next run
    /// starts again at `url` when it was the sticky one, as a refusal in a
    /// run would (Self-Hosted-Fleet.md §3.10, "Stickiness and re-probe").
    pub fn forget(&self, index: usize) {
        let mut selector = self.selector();
        let now = (self.clock)();
        // A run that only reports the failure; the resolver has no other
        // way to hear of one after it answered.
        selector.begin(Instant::now(), now).refused(index);
        tracing::debug!(
            address = index,
            "account limits: the hub's stream at this address ended"
        );
    }
}
