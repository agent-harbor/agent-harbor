// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The custody service's response path: it holds a [`ReadKey`] it never
//! releases and answers queries that are **masked** and **charged to the
//! caller's read budget**.
//!
//! Normative text: `specs/Sensitive-Store-Key-Custody.md` § Tier 1 — the
//! service "never releases a key. It answers queries (search, fetch) with
//! results that are masked and charged to the caller's read budget." This is
//! the platform-neutral half of the Linux custody service (SDS21); the peer
//! verification that gates who may reach it is [`crate::linux::broker`], which
//! hands each verified request here.
//!
//! The one invariant every branch upholds: **no response, to any request type
//! — including malformed, unknown and debug ones — ever contains key material.**
//! `MAC` returns an HMAC under the key (the SDS13 served-proof, never the key
//! itself); `SEARCH`/`FETCH` return masked content; `DEBUG` returns a masked
//! status; a request that cannot be parsed is refused with a detail that names
//! no secret.

use std::collections::BTreeMap;
use std::sync::Mutex;

use crate::budget::{ChargeError, ReadBudget};
use crate::key::ReadKey;
use crate::mask;
use crate::protocol::{Refusal, RefusalCode, Request, Response};

/// Content the custody service can be asked to search or fetch. The stored
/// text may contain secrets; every answer drawn from it is masked
/// ([`crate::mask`]) before it leaves the service.
#[derive(Debug, Clone, Default)]
pub struct ContentStore {
    entries: BTreeMap<u64, String>,
}

impl ContentStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Store `content` under `id`.
    pub fn insert(&mut self, id: u64, content: impl Into<String>) {
        self.entries.insert(id, content.into());
    }

    /// The content under `id`, if any.
    pub fn get(&self, id: u64) -> Option<&str> {
        self.entries.get(&id).map(String::as_str)
    }

    /// Every entry whose content contains `needle` (a plain substring search),
    /// by id.
    pub fn search(&self, needle: &str) -> Vec<(u64, &str)> {
        if needle.is_empty() {
            return Vec::new();
        }
        self.entries
            .iter()
            .filter(|(_, content)| content.contains(needle))
            .map(|(id, content)| (*id, content.as_str()))
            .collect()
    }
}

/// The custody service: a key it never releases, the content it can be asked
/// about, and the shared read budget it charges content reads against.
pub struct CustodyService {
    key: ReadKey,
    content: ContentStore,
    /// One budget shared across the service's clients, behind a mutex so the
    /// check-and-charge is one atomic step even when the broker serves
    /// concurrent connections.
    budget: Mutex<ReadBudget>,
}

impl CustodyService {
    /// A service with `content` and `budget` holding `key`.
    pub fn new(key: ReadKey, content: ContentStore, budget: ReadBudget) -> Self {
        Self {
            key,
            content,
            budget: Mutex::new(budget),
        }
    }

    /// A MAC-only service: no content and the full budget. This is the SDS13
    /// shape the broker's [`crate::linux::Broker::bind`] builds, where the only
    /// request is a `MAC` served-proof.
    pub fn mac_only(key: ReadKey) -> Self {
        Self::new(
            key,
            ContentStore::new(),
            ReadBudget::new(crate::budget::FULL_LIMITS),
        )
    }

    /// The HMAC under the key (the SDS13 served-proof). Public so the broker's
    /// MAC path and tests can compute the expected value; it releases a MAC,
    /// never the key.
    pub fn mac(&self, message: &[u8]) -> [u8; 32] {
        self.key.mac(message)
    }

    /// Answer one already-verified request. The caller ([`crate::linux::Broker`])
    /// has confirmed the peer; this decides what the answer is, masks it, and
    /// charges the budget. Never returns key bytes.
    pub fn handle(&self, request: &Request) -> Response {
        match request {
            // The SDS13 served-proof: an HMAC under the key. Not a content
            // read, so it is not charged — it proves the caller is served.
            Request::Mac(message) => Response::Served(self.key.mac(message)),
            Request::Search(query) => self.handle_search(query),
            Request::Fetch(id) => self.handle_fetch(*id),
            Request::Debug => self.handle_debug(),
            // Decision requests go to the broker's decision service, which
            // needs the requesting process; a custody service has none.
            Request::DecisionCreate { .. }
            | Request::DecisionSign { .. }
            | Request::DecisionDelete { .. } => crate::decision::no_decision_service(),
        }
    }

    /// Parse one request line and answer it, so callers (and tests) can drive
    /// the service with raw wire lines including malformed and unknown ones. A
    /// line that cannot be parsed is refused `malformed`, with a detail that
    /// names no secret.
    pub fn handle_line(&self, line: &str) -> Response {
        match Request::parse(line) {
            Ok(request) => self.handle(&request),
            Err(reason) => Response::Refused(Refusal::new(RefusalCode::Malformed, reason)),
        }
    }

    fn handle_search(&self, query: &[u8]) -> Response {
        let Ok(needle) = std::str::from_utf8(query) else {
            return Response::Refused(Refusal::new(
                RefusalCode::Malformed,
                "the query is not UTF-8",
            ));
        };
        // A masked snippet list: ids plus a masked excerpt of each hit. The
        // masking happens before the budget is charged and before anything
        // leaves the service.
        let hits = self.content.search(needle);
        let mut snippet = String::new();
        for (id, content) in &hits {
            let excerpt: String = content.chars().take(80).collect();
            snippet.push_str(&format!("{id}:{}\n", mask::mask(&excerpt)));
        }
        let bytes = snippet.len() as u64;
        if let Err(error) = self.budget.lock().expect("budget mutex").charge_snippet(bytes) {
            return budget_refusal(error);
        }
        Response::Content(snippet.into_bytes())
    }

    fn handle_fetch(&self, id: u64) -> Response {
        let Some(content) = self.content.get(id) else {
            // Names only the id, never content.
            return Response::Refused(Refusal::new(
                RefusalCode::Malformed,
                format!("no content entry {id}"),
            ));
        };
        let masked = mask::mask(content);
        let bytes = masked.len() as u64;
        if let Err(error) = self.budget.lock().expect("budget mutex").charge_session(bytes) {
            return budget_refusal(error);
        }
        Response::Content(masked.into_bytes())
    }

    fn handle_debug(&self) -> Response {
        // A deliberately benign, masked status. An attacker who hopes a debug
        // verb dumps internal state gets only this, which by construction
        // holds no key material. Charged as a snippet so it cannot be used to
        // bypass the budget.
        let budget = self.budget.lock().expect("budget mutex");
        let status = format!(
            "custody-service ok; remaining sessions={} snippets={} bytes={}",
            budget.remaining_sessions(),
            budget.remaining_snippets(),
            budget.remaining_bytes(),
        );
        drop(budget);
        let bytes = status.len() as u64;
        if let Err(error) = self.budget.lock().expect("budget mutex").charge_snippet(bytes) {
            return budget_refusal(error);
        }
        // Masked for good measure, though the status is built from no secret.
        Response::Content(mask::mask(&status).into_bytes())
    }
}

/// Turn a budget charge error into the refusal the wire protocol carries.
fn budget_refusal(error: ChargeError) -> Response {
    Response::Refused(Refusal::new(
        RefusalCode::BudgetExhausted,
        format!("read budget exhausted ({})", error.as_str()),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget::BudgetLimits;
    use crate::key::READ_KEY_LEN;

    const SECRET: &str = "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789_-AbCdEf";

    fn service_with(limits: BudgetLimits) -> (CustodyService, [u8; READ_KEY_LEN]) {
        let key_bytes = [0x5au8; READ_KEY_LEN];
        let mut content = ContentStore::new();
        content.insert(1, format!("the key is {SECRET} do not leak it"));
        content.insert(2, "nothing sensitive here".to_string());
        let service = CustodyService::new(
            ReadKey::from_bytes(key_bytes),
            content,
            ReadBudget::new(limits),
        );
        (service, key_bytes)
    }

    #[test]
    fn a_fetch_is_masked_and_charged() {
        let (service, _key) = service_with(BudgetLimits {
            sessions: 5,
            snippets: 5,
            bytes: 1 << 20,
        });
        let Response::Content(bytes) = service.handle(&Request::Fetch(1)) else {
            panic!("fetch was not served content");
        };
        let text = String::from_utf8(bytes).expect("utf8");
        assert!(!text.contains(SECRET), "the secret survived: {text}");
        assert!(text.contains("[redacted:anthropic-key]"), "{text}");
    }
}
