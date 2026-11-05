// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reassembling captured LLM traffic from its AHR `LlmTraffic` chunks
//! (`specs/Halt-Discovery.md` § "LLM traffic capture in AHR").
//!
//! The proxy splits each part of an exchange (its request, its response) into
//! numbered chunks, and chunk 0 carries the part's [`LlmTrafficHead`]. This is
//! the one place that joins them back: `ah_recorder::llm_traffic` (the halt
//! investigator's report, `ah agent replay --print-llm-traffic`) and the
//! visualizer's `ah_llm_traffic::TrafficView` both build on it
//! (`specs/LLM-Traffic-Visualizer.md` § "Assembly"). It lives beside the event
//! types because both depend on this crate and on little else in common.
//!
//! It does no redaction: the chunks were redacted before they were written,
//! and a reader that serves them applies its own serve-time pass.

use std::collections::BTreeMap;

use crate::{
    LLM_TRAFFIC_PART_REQUEST, LLM_TRAFFIC_PART_RESPONSE, LlmTrafficHead, SessionLlmTrafficEvent,
};

/// The chunks of one part (request or response) of one exchange.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LlmTrafficPartChunks {
    head: Option<LlmTrafficHead>,
    chunk_count: u32,
    chunks: BTreeMap<u32, String>,
}

impl LlmTrafficPartChunks {
    /// Add one chunk. A chunk seen twice replaces itself, so a repeated event
    /// changes nothing; the head is read from chunk 0 (a head that does not
    /// parse is left absent rather than failing the part).
    pub fn push(&mut self, chunk: &SessionLlmTrafficEvent) {
        self.chunk_count = self.chunk_count.max(chunk.chunk_count);
        if chunk.chunk_index == 0 && !chunk.head.is_empty() {
            self.head = serde_json::from_slice(&chunk.head).ok();
        }
        self.chunks.insert(
            chunk.chunk_index,
            String::from_utf8_lossy(&chunk.body).into_owned(),
        );
    }

    /// The part's head, when chunk 0 arrived and its head parsed.
    pub fn head(&self) -> Option<&LlmTrafficHead> {
        self.head.as_ref()
    }

    /// How many chunks the part has, by its own count.
    pub fn chunk_count(&self) -> u32 {
        self.chunk_count
    }

    /// The chunk indices that have not arrived.
    pub fn missing_chunks(&self) -> Vec<u32> {
        (0..self.chunk_count).filter(|index| !self.chunks.contains_key(index)).collect()
    }

    /// Whether every chunk arrived.
    pub fn is_whole(&self) -> bool {
        (0..self.chunk_count).all(|index| self.chunks.contains_key(&index))
    }

    /// The chunks that arrived, joined in index order.
    pub fn body(&self) -> String {
        self.chunks.values().map(String::as_str).collect()
    }
}

/// The parts of one exchange.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LlmTrafficExchangeChunks {
    request: Option<LlmTrafficPartChunks>,
    response: Option<LlmTrafficPartChunks>,
}

impl LlmTrafficExchangeChunks {
    /// Add one chunk to its part. `false` (and nothing changed) for a part
    /// that is neither [`LLM_TRAFFIC_PART_REQUEST`] nor
    /// [`LLM_TRAFFIC_PART_RESPONSE`].
    pub fn push(&mut self, chunk: &SessionLlmTrafficEvent) -> bool {
        let part = match chunk.part.as_slice() {
            part if part == LLM_TRAFFIC_PART_REQUEST.as_bytes() => &mut self.request,
            part if part == LLM_TRAFFIC_PART_RESPONSE.as_bytes() => &mut self.response,
            _ => return false,
        };
        part.get_or_insert_with(LlmTrafficPartChunks::default).push(chunk);
        true
    }

    /// The request, when any of its chunks arrived.
    pub fn request(&self) -> Option<&LlmTrafficPartChunks> {
        self.request.as_ref()
    }

    /// The response, when any of its chunks arrived.
    pub fn response(&self) -> Option<&LlmTrafficPartChunks> {
        self.response.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(
        id: &str,
        part: &str,
        index: u32,
        count: u32,
        head: &str,
        body: &str,
    ) -> SessionLlmTrafficEvent {
        SessionLlmTrafficEvent {
            exchange_id: id.as_bytes().to_vec(),
            part: part.as_bytes().to_vec(),
            chunk_index: index,
            chunk_count: count,
            head: head.as_bytes().to_vec(),
            body: body.as_bytes().to_vec(),
            timestamp: 1,
        }
    }

    #[test]
    fn chunks_join_in_index_order_whatever_the_arrival_order() {
        let head = r#"{"transport":"http","path":"/v1/messages","inference":true}"#;
        let mut exchange = LlmTrafficExchangeChunks::default();
        assert!(exchange.push(&chunk("x", "request", 2, 3, "", "c")));
        assert!(exchange.push(&chunk("x", "request", 0, 3, head, "a")));
        assert!(exchange.push(&chunk("x", "request", 1, 3, "", "b")));
        let request = exchange.request().expect("request");
        assert_eq!(request.body(), "abc");
        assert!(request.is_whole());
        assert_eq!(request.chunk_count(), 3);
        assert_eq!(
            request.head().map(|head| head.path.as_str()),
            Some("/v1/messages")
        );
        assert!(exchange.response().is_none());
    }

    #[test]
    fn a_missing_chunk_is_reported_and_a_repeated_one_is_idempotent() {
        let mut exchange = LlmTrafficExchangeChunks::default();
        exchange.push(&chunk(
            "x",
            "response",
            0,
            3,
            r#"{"transport":"http","status":200}"#,
            "a",
        ));
        exchange.push(&chunk("x", "response", 2, 3, "", "c"));
        exchange.push(&chunk("x", "response", 2, 3, "", "c"));
        let response = exchange.response().expect("response");
        assert_eq!(response.missing_chunks(), vec![1]);
        assert!(!response.is_whole());
        assert_eq!(response.body(), "ac");
        assert_eq!(response.head().and_then(|head| head.status), Some(200));
    }

    #[test]
    fn an_unknown_part_or_an_unreadable_head_is_not_fatal() {
        let mut exchange = LlmTrafficExchangeChunks::default();
        assert!(!exchange.push(&chunk("x", "trailer", 0, 1, "", "?")));
        assert!(exchange.request().is_none() && exchange.response().is_none());
        exchange.push(&chunk("x", "request", 0, 1, "{not json", "body"));
        let request = exchange.request().expect("request");
        assert!(request.head().is_none());
        assert_eq!(request.body(), "body");
    }
}
