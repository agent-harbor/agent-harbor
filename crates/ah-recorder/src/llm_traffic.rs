// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reading a session's captured LLM traffic back out of its AHR file.
//!
//! With `[monitoring] record-llm-traffic-in-ahr` on, the recorder writes every
//! request and response the agent exchanged through the LLM proxy as AHR
//! `LlmTraffic` events, each one chunk of one part of one exchange
//! (`specs/Halt-Discovery.md` § "LLM traffic capture in AHR"). This module
//! reassembles them into exchanges, links each to its `LlmRequest` event, and
//! renders them: it is what `ah agent replay --print-llm-traffic` prints, and
//! what the halt investigator reads.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use ah_rest_api_contract::{
    LLM_TRAFFIC_PART_REQUEST, LLM_TRAFFIC_PART_RESPONSE, LlmTrafficHead, SessionEvent,
    SessionLlmRequestEvent, SessionLlmTrafficCapReachedEvent,
};
use serde::Serialize;

use crate::{AhrEvent, AhrReader};

/// One reassembled request or response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CapturedPart {
    /// The part's head (transport, method, host, path, status, headers…).
    /// Default when chunk 0 is missing.
    pub head: LlmTrafficHead,
    /// The redacted body: the request body, or the response's event sequence.
    pub body: String,
    /// Chunks the part has, by its own count.
    pub chunk_count: u32,
    /// Chunk indices that are not in the file (a recorder that fell behind
    /// the proxy, or a session that ended mid-write). Empty when whole.
    pub missing_chunks: Vec<u32>,
}

impl CapturedPart {
    /// Whether every chunk is present.
    pub fn is_whole(&self) -> bool {
        self.missing_chunks.is_empty()
    }
}

/// One captured exchange.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CapturedExchange {
    /// The id shared by its chunks and its `LlmRequest`.
    pub exchange_id: String,
    /// When its first chunk was written (Unix seconds).
    pub timestamp: u64,
    /// The request, when captured.
    pub request: Option<CapturedPart>,
    /// The response, when one was received.
    pub response: Option<CapturedPart>,
    /// The `LlmRequest` event this exchange is, when the proxy emitted one
    /// (inference calls it could parse).
    pub llm_request: Option<SessionLlmRequestEvent>,
}

/// Every captured exchange of a session, in the order they were written.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LlmTrafficReport {
    /// The exchanges.
    pub exchanges: Vec<CapturedExchange>,
    /// Set when the capture stopped at `monitoring.llm-traffic-max-bytes`.
    pub cap_reached: Option<SessionLlmTrafficCapReachedEvent>,
    /// `LlmRequest` events that name an exchange the file does not hold.
    pub unmatched_llm_requests: usize,
}

/// Chunks of one part, as they arrive.
#[derive(Default)]
struct PartChunks {
    head: Option<LlmTrafficHead>,
    chunk_count: u32,
    chunks: BTreeMap<u32, String>,
}

impl PartChunks {
    fn finish(self) -> CapturedPart {
        let missing_chunks =
            (0..self.chunk_count).filter(|index| !self.chunks.contains_key(index)).collect();
        CapturedPart {
            head: self.head.unwrap_or_default(),
            body: self.chunks.into_values().collect(),
            chunk_count: self.chunk_count,
            missing_chunks,
        }
    }
}

/// Reassemble the captured traffic of `events` (the session events of one
/// AHR file, in file order).
pub fn assemble_llm_traffic<'a>(
    events: impl IntoIterator<Item = &'a SessionEvent>,
) -> LlmTrafficReport {
    let mut order: Vec<(String, u64)> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut parts: HashMap<(String, String), PartChunks> = HashMap::new();
    let mut llm_requests: HashMap<String, SessionLlmRequestEvent> = HashMap::new();
    let mut cap_reached = None;

    for event in events {
        match event {
            SessionEvent::LlmTraffic(chunk) => {
                let exchange_id = String::from_utf8_lossy(&chunk.exchange_id).into_owned();
                if seen.insert(exchange_id.clone()) {
                    order.push((exchange_id.clone(), chunk.timestamp));
                }
                let part = String::from_utf8_lossy(&chunk.part).into_owned();
                let entry = parts.entry((exchange_id, part)).or_default();
                entry.chunk_count = entry.chunk_count.max(chunk.chunk_count);
                if chunk.chunk_index == 0 && !chunk.head.is_empty() {
                    entry.head = serde_json::from_slice(&chunk.head).ok();
                }
                entry.chunks.insert(
                    chunk.chunk_index,
                    String::from_utf8_lossy(&chunk.body).into_owned(),
                );
            }
            SessionEvent::LlmTrafficCapReached(notice) => {
                cap_reached.get_or_insert_with(|| notice.clone());
            }
            SessionEvent::LlmRequest(request) => {
                if let Some(id) =
                    request.capture.as_ref().and_then(|capture| capture.exchange_id.as_ref())
                {
                    llm_requests.insert(String::from_utf8_lossy(id).into_owned(), request.clone());
                }
            }
            _ => {}
        }
    }

    let mut exchanges = Vec::with_capacity(order.len());
    for (exchange_id, timestamp) in order {
        let request = parts
            .remove(&(exchange_id.clone(), LLM_TRAFFIC_PART_REQUEST.to_string()))
            .map(PartChunks::finish);
        let response = parts
            .remove(&(exchange_id.clone(), LLM_TRAFFIC_PART_RESPONSE.to_string()))
            .map(PartChunks::finish);
        let llm_request = llm_requests.remove(&exchange_id);
        exchanges.push(CapturedExchange {
            exchange_id,
            timestamp,
            request,
            response,
            llm_request,
        });
    }

    LlmTrafficReport {
        exchanges,
        cap_reached,
        unmatched_llm_requests: llm_requests.len(),
    }
}

/// The session events of an AHR file, in file order.
pub fn session_events_from_ahr(path: impl AsRef<Path>) -> std::io::Result<Vec<SessionEvent>> {
    let mut reader = AhrReader::new(path)?;
    Ok(reader
        .read_all_events()?
        .into_iter()
        .filter_map(|event| match event {
            AhrEvent::AgentEvent { payload, .. } => serde_json::from_slice(&payload).ok(),
            _ => None,
        })
        .collect())
}

/// The captured traffic of the AHR file at `path`.
pub fn llm_traffic_from_ahr(path: impl AsRef<Path>) -> std::io::Result<LlmTrafficReport> {
    Ok(assemble_llm_traffic(&session_events_from_ahr(path)?))
}

impl LlmTrafficReport {
    /// A human-readable listing: one block per exchange, its head, its link
    /// to the `LlmRequest`, and both bodies verbatim.
    pub fn render_text(&self) -> String {
        let mut out = String::new();
        if self.exchanges.is_empty() {
            out.push_str("No captured LLM traffic in this recording.\n");
            out.push_str(
                "(It is captured only with `[monitoring] record-llm-traffic-in-ahr = true`.)\n",
            );
        }
        for (index, exchange) in self.exchanges.iter().enumerate() {
            let head = exchange
                .request
                .as_ref()
                .map(|part| &part.head)
                .or_else(|| exchange.response.as_ref().map(|part| &part.head));
            out.push_str(&format!(
                "=== exchange {} [{}] {} {}{} ({}{})\n",
                index + 1,
                exchange.exchange_id,
                head.map_or("", |head| head.method.as_str()),
                head.map_or("", |head| head.host.as_str()),
                head.map_or("", |head| head.path.as_str()),
                head.map_or("", |head| head.transport.as_str()),
                if head.is_some_and(|head| head.inference) {
                    ", inference"
                } else {
                    ""
                },
            ));
            match &exchange.llm_request {
                Some(request) => out.push_str(&format!(
                    "LlmRequest: model={} messages={} tool_calls={}\n",
                    String::from_utf8_lossy(&request.model),
                    request.message_count,
                    request.has_tool_calls
                )),
                None => out.push_str("LlmRequest: none\n"),
            }
            for (label, part) in [
                ("request", &exchange.request),
                ("response", &exchange.response),
            ] {
                let Some(part) = part else {
                    out.push_str(&format!("--- {label}: not captured\n"));
                    continue;
                };
                let mut notes = Vec::new();
                if let Some(status) = part.head.status {
                    notes.push(format!("status {status}"));
                }
                notes.push(format!("{} bytes", part.body.len()));
                if part.head.redactions > 0 {
                    notes.push(format!("{} redacted", part.head.redactions));
                }
                if part.head.incomplete {
                    notes.push("incomplete".to_string());
                }
                if !part.is_whole() {
                    notes.push(format!("missing chunks {:?}", part.missing_chunks));
                }
                out.push_str(&format!("--- {label} ({})\n", notes.join(", ")));
                for (name, value) in &part.head.headers {
                    out.push_str(&format!("{name}: {value}\n"));
                }
                if !part.head.headers.is_empty() {
                    out.push('\n');
                }
                out.push_str(&part.body);
                if !part.body.ends_with('\n') {
                    out.push('\n');
                }
            }
        }
        if let Some(cap) = &self.cap_reached {
            out.push_str(&format!(
                "=== capture stopped: monitoring.llm-traffic-max-bytes reached ({} of {} bytes \
                 captured; first dropped exchange {})\n",
                cap.captured_bytes,
                cap.max_bytes,
                String::from_utf8_lossy(&cap.dropped_exchange_id)
            ));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::{SessionLlmRequestCapture, SessionLlmTrafficEvent};

    fn chunk(id: &str, part: &str, index: u32, count: u32, head: &str, body: &str) -> SessionEvent {
        SessionEvent::LlmTraffic(SessionLlmTrafficEvent {
            exchange_id: id.as_bytes().to_vec(),
            part: part.as_bytes().to_vec(),
            chunk_index: index,
            chunk_count: count,
            head: head.as_bytes().to_vec(),
            body: body.as_bytes().to_vec(),
            timestamp: 7,
        })
    }

    fn llm_request(exchange: &str) -> SessionEvent {
        SessionEvent::LlmRequest(SessionLlmRequestEvent {
            model: b"gpt-5.1-codex".to_vec(),
            message_count: 1,
            response_summary: Vec::new(),
            has_tool_calls: false,
            usage: None,
            serving_credential_account: None,
            is_session_tied: true,
            timestamp: 7,
            capture: Some(std::sync::Arc::new(SessionLlmRequestCapture {
                exchange_id: Some(exchange.as_bytes().to_vec()),
                ..Default::default()
            })),
        })
    }

    #[test]
    fn chunks_reassemble_in_index_order_and_link_their_llm_request() {
        let head = r#"{"transport":"http","method":"POST","host":"api.openai.com","path":"/v1/responses","inference":true,"bodyBytes":6}"#;
        let events = vec![
            chunk("x-1", "request", 1, 2, "", "def"),
            chunk("x-1", "request", 0, 2, head, "abc"),
            chunk(
                "x-1",
                "response",
                0,
                1,
                r#"{"transport":"http","status":200}"#,
                "data: ok\n\n",
            ),
            llm_request("x-1"),
            llm_request("x-gone"),
        ];
        let report = assemble_llm_traffic(&events);
        assert_eq!(report.exchanges.len(), 1);
        let exchange = &report.exchanges[0];
        let request = exchange.request.as_ref().expect("request");
        assert_eq!(request.body, "abcdef");
        assert!(request.is_whole());
        assert_eq!(request.head.path, "/v1/responses");
        assert_eq!(
            exchange.response.as_ref().expect("response").head.status,
            Some(200)
        );
        assert!(exchange.llm_request.is_some(), "linked by exchange id");
        assert_eq!(report.unmatched_llm_requests, 1);
        let text = report.render_text();
        assert!(
            text.contains("abcdef") && text.contains("status 200"),
            "{text}"
        );
    }

    #[test]
    fn a_missing_chunk_is_reported_not_hidden() {
        let events = vec![
            chunk("x-1", "request", 0, 3, "{}", "a"),
            chunk("x-1", "request", 2, 3, "", "c"),
        ];
        let report = assemble_llm_traffic(&events);
        let request = report.exchanges[0].request.as_ref().expect("request");
        assert_eq!(request.missing_chunks, vec![1]);
        assert!(report.render_text().contains("missing chunks [1]"));
    }

    #[test]
    fn the_cap_notice_is_reported() {
        let events = vec![SessionEvent::LlmTrafficCapReached(
            SessionLlmTrafficCapReachedEvent {
                captured_bytes: 10,
                max_bytes: 12,
                dropped_exchange_id: b"x-9".to_vec(),
                timestamp: 7,
            },
        )];
        let report = assemble_llm_traffic(&events);
        assert_eq!(
            report.cap_reached.as_ref().map(|cap| cap.max_bytes),
            Some(12)
        );
        assert!(report.render_text().contains("llm-traffic-max-bytes reached"));
    }
}
