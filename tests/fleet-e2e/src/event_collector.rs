// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SSE event collection for fleet E2E tests.
//!
//! The `FleetEventCollector` subscribes to the REST API's SSE endpoint
//! and collects events for validation.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use futures::StreamExt;
use reqwest::Client;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::timeout;

/// A collected SSE event.
#[derive(Debug, Clone)]
pub struct CollectedEvent {
    /// Event type (e.g., "message", "fleet.assigned", "host.started").
    pub event_type: String,
    /// Event payload as JSON.
    pub payload: serde_json::Value,
    /// Reception timestamp.
    pub received_at: DateTime<Utc>,
    /// Raw event data (for debugging).
    pub raw_data: Option<String>,
}

impl CollectedEvent {
    /// Create a new collected event.
    pub fn new(event_type: impl Into<String>, payload: serde_json::Value) -> Self {
        Self {
            event_type: event_type.into(),
            payload,
            received_at: Utc::now(),
            raw_data: None,
        }
    }

    /// Create an event with raw data.
    pub fn with_raw_data(mut self, raw: impl Into<String>) -> Self {
        self.raw_data = Some(raw.into());
        self
    }

    /// Get a field from the payload.
    pub fn get(&self, field: &str) -> Option<&serde_json::Value> {
        self.payload.get(field)
    }

    /// Get a string field from the payload.
    pub fn get_str(&self, field: &str) -> Option<&str> {
        self.payload.get(field).and_then(|v| v.as_str())
    }

    /// Get an integer field from the payload.
    pub fn get_i64(&self, field: &str) -> Option<i64> {
        self.payload.get(field).and_then(|v| v.as_i64())
    }

    /// Check if this event matches a type pattern.
    pub fn is_type(&self, pattern: &str) -> bool {
        self.event_type == pattern || self.event_type.contains(pattern)
    }
}

/// Collector for SSE events from the REST API.
///
/// The collector connects to an SSE endpoint and collects events until
/// a termination condition is met or a timeout occurs.
pub struct FleetEventCollector {
    /// Collected events.
    events: Vec<CollectedEvent>,
    /// HTTP client.
    client: Client,
    /// SSE endpoint URL.
    sse_url: String,
    /// Collection timeout.
    collection_timeout: Duration,
}

impl FleetEventCollector {
    /// Create a new event collector.
    ///
    /// # Arguments
    ///
    /// * `sse_url` - The SSE endpoint URL (e.g., "http://localhost:8080/api/v1/sessions/{id}/events")
    pub fn new(sse_url: impl Into<String>) -> Self {
        Self {
            events: Vec::new(),
            client: Client::new(),
            sse_url: sse_url.into(),
            collection_timeout: Duration::from_secs(30),
        }
    }

    /// Set the collection timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.collection_timeout = timeout;
        self
    }

    /// Get the collected events.
    pub fn events(&self) -> &[CollectedEvent] {
        &self.events
    }

    /// Get mutable access to collected events.
    pub fn events_mut(&mut self) -> &mut Vec<CollectedEvent> {
        &mut self.events
    }

    /// Clear collected events.
    pub fn clear(&mut self) {
        self.events.clear();
    }

    /// Collect events until the predicate returns true.
    ///
    /// # Arguments
    ///
    /// * `predicate` - Function that receives each event and returns true to stop collection
    ///
    /// # Returns
    ///
    /// All collected events including the one that matched the predicate.
    pub async fn collect_until<F>(&mut self, predicate: F) -> Result<Vec<CollectedEvent>>
    where
        F: Fn(&CollectedEvent) -> bool,
    {
        let (tx, mut rx) = mpsc::channel::<CollectedEvent>(100);

        // Spawn SSE reader task
        let client = self.client.clone();
        let sse_url = self.sse_url.clone();

        let reader_handle = tokio::spawn(async move {
            let response = client
                .get(&sse_url)
                .header("Accept", "text/event-stream")
                .send()
                .await
                .context("Failed to connect to SSE endpoint")?;

            if !response.status().is_success() {
                return Err(anyhow::anyhow!(
                    "SSE connection failed with status: {}",
                    response.status()
                ));
            }

            let mut stream = response.bytes_stream();
            let mut buffer = Vec::new();

            while let Some(chunk_result) = stream.next().await {
                let chunk = chunk_result.context("Failed to read SSE chunk")?;
                buffer.extend_from_slice(&chunk);

                // Parse SSE frames (separated by double newlines)
                while let Some(pos) = buffer.windows(2).position(|w| w == b"\n\n") {
                    let frame: Vec<u8> = buffer.drain(..pos + 2).collect();
                    let text = String::from_utf8_lossy(&frame);

                    // Parse event
                    let mut event_type = String::from("message");
                    let mut data_lines = Vec::new();

                    for line in text.lines() {
                        if let Some(rest) = line.strip_prefix("event:") {
                            event_type = rest.trim().to_string();
                        } else if let Some(rest) = line.strip_prefix("data:") {
                            data_lines.push(rest.trim().to_string());
                        }
                    }

                    if !data_lines.is_empty() {
                        let data = data_lines.join("\n");
                        let payload = serde_json::from_str(&data)
                            .unwrap_or_else(|_| serde_json::json!({ "_raw": data }));

                        let event = CollectedEvent::new(&event_type, payload).with_raw_data(&data);

                        if tx.send(event).await.is_err() {
                            // Receiver dropped, stop collecting
                            break;
                        }
                    }
                }
            }

            Ok::<(), anyhow::Error>(())
        });

        // Collect events until predicate matches or timeout
        let deadline = tokio::time::Instant::now() + self.collection_timeout;

        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }

            match timeout(remaining, rx.recv()).await {
                Ok(Some(event)) => {
                    let should_stop = predicate(&event);
                    self.events.push(event);

                    if should_stop {
                        break;
                    }
                }
                Ok(None) => {
                    // Channel closed, reader finished
                    break;
                }
                Err(_) => {
                    // Timeout
                    break;
                }
            }
        }

        // Abort the reader task
        reader_handle.abort();

        Ok(self.events.clone())
    }

    /// Collect events until a session completion event is received.
    pub async fn collect_until_complete(&mut self) -> Result<Vec<CollectedEvent>> {
        self.collect_until(|event| {
            event.is_type("complete")
                || event.is_type("finished")
                || event.is_type("done")
                || event.is_type("summary")
        })
        .await
    }

    /// Collect events for a fixed duration.
    pub async fn collect_for(&mut self, duration: Duration) -> Result<Vec<CollectedEvent>> {
        let start = tokio::time::Instant::now();
        self.collect_until(|_| start.elapsed() >= duration).await
    }

    /// Collect a fixed number of events.
    pub async fn collect_n(&mut self, count: usize) -> Result<Vec<CollectedEvent>> {
        let collected_count = std::sync::atomic::AtomicUsize::new(0);
        self.collect_until(|_| {
            collected_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1 >= count
        })
        .await
    }

    /// Find events matching a type.
    pub fn find_by_type(&self, event_type: &str) -> Vec<&CollectedEvent> {
        self.events.iter().filter(|e| e.is_type(event_type)).collect()
    }

    /// Find the first event matching a type.
    pub fn find_first(&self, event_type: &str) -> Option<&CollectedEvent> {
        self.events.iter().find(|e| e.is_type(event_type))
    }

    /// Check if any event matches a type.
    pub fn has_event(&self, event_type: &str) -> bool {
        self.events.iter().any(|e| e.is_type(event_type))
    }

    /// Get event count.
    pub fn count(&self) -> usize {
        self.events.len()
    }
}

impl std::fmt::Debug for FleetEventCollector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FleetEventCollector")
            .field("sse_url", &self.sse_url)
            .field("events_count", &self.events.len())
            .field("collection_timeout", &self.collection_timeout)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_collected_event() {
        let payload = serde_json::json!({
            "host": "linux-1",
            "status": "started",
            "code": 0
        });

        let event = CollectedEvent::new("host.started", payload);

        assert!(event.is_type("host.started"));
        assert!(event.is_type("started"));
        assert_eq!(event.get_str("host"), Some("linux-1"));
        assert_eq!(event.get_str("status"), Some("started"));
        assert_eq!(event.get_i64("code"), Some(0));
    }

    #[test]
    fn test_collector_find_events() {
        let mut collector = FleetEventCollector::new("http://localhost/events");

        collector.events.push(CollectedEvent::new(
            "host.started",
            serde_json::json!({"host": "linux-1"}),
        ));
        collector.events.push(CollectedEvent::new(
            "host.output",
            serde_json::json!({"host": "linux-1", "data": "hello"}),
        ));
        collector.events.push(CollectedEvent::new(
            "host.started",
            serde_json::json!({"host": "macos-1"}),
        ));

        let started = collector.find_by_type("started");
        assert_eq!(started.len(), 2);

        let first = collector.find_first("started");
        assert!(first.is_some());
        assert_eq!(first.unwrap().get_str("host"), Some("linux-1"));

        assert!(collector.has_event("output"));
        assert!(!collector.has_event("finished"));
    }
}
