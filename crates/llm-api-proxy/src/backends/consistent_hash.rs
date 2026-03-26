// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Consistent hashing for session-affinity routing.
//!
//! Ensures that requests from the same conversation/session are routed to the
//! same backend, preserving the KV cache and avoiding thrashing.
//!
//! Hash algorithm adapted from vLLM Router's ConsistentHashPolicy (Apache-2.0).

use std::collections::BTreeMap;
use std::sync::RwLock;

use tracing::debug;

/// Number of virtual nodes per backend for uniform distribution on the ring.
const VIRTUAL_NODES: u32 = 160;

/// Consistent hash ring that maps session keys to backend URLs.
#[derive(Debug)]
pub struct ConsistentHashRing {
    /// Sorted ring: hash value → backend URL.
    ring: RwLock<BTreeMap<u64, String>>,
    /// Snapshot of backend URLs used to build the current ring.
    current_backends: RwLock<Vec<String>>,
}

impl ConsistentHashRing {
    pub fn new() -> Self {
        Self {
            ring: RwLock::new(BTreeMap::new()),
            current_backends: RwLock::new(Vec::new()),
        }
    }

    /// Rebuild the ring if the set of backend URLs has changed.
    pub fn update(&self, backend_urls: &[String]) {
        {
            let current = self.current_backends.read().unwrap();
            if *current == backend_urls {
                return;
            }
        }

        let mut new_ring = BTreeMap::new();
        for url in backend_urls {
            for i in 0..VIRTUAL_NODES {
                let vnode_key = format!("{}:{}", url, i);
                let hash = murmur_hash_64a(vnode_key.as_bytes(), 0);
                new_ring.insert(hash, url.clone());
            }
        }

        *self.ring.write().unwrap() = new_ring;
        *self.current_backends.write().unwrap() = backend_urls.to_vec();

        debug!(
            "Consistent hash ring rebuilt: {} backends, {} vnodes",
            backend_urls.len(),
            backend_urls.len() as u32 * VIRTUAL_NODES,
        );
    }

    /// Look up the backend URL for a session key.
    ///
    /// If `healthy_filter` is provided, skips unhealthy backends by walking
    /// the ring until a healthy one is found (graceful failover).
    pub fn lookup(&self, session_key: &str, is_healthy: impl Fn(&str) -> bool) -> Option<String> {
        let hash = murmur_hash_64a(session_key.as_bytes(), 0);
        let ring = self.ring.read().unwrap();
        if ring.is_empty() {
            return None;
        }

        // Walk the ring starting from our hash point.
        let candidates = ring.range(hash..).chain(ring.iter());
        let mut seen = std::collections::HashSet::new();

        for (_, url) in candidates {
            // Skip duplicate URLs (virtual nodes map many hashes to the same backend).
            if !seen.insert(url.clone()) {
                continue;
            }
            if is_healthy(url) {
                debug!(
                    "Consistent hash: key='{}' hash={:016x} -> '{}'",
                    session_key, hash, url
                );
                return Some(url.clone());
            }
        }

        None // all backends unhealthy
    }

    /// Clear the ring (e.g. on shutdown).
    pub fn clear(&self) {
        self.ring.write().unwrap().clear();
        self.current_backends.write().unwrap().clear();
    }
}

impl Default for ConsistentHashRing {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// MurmurHash64A — deterministic, fast, good distribution.
// Ported from Facebook's mcrouter (used by vLLM Router, Apache-2.0).
// ---------------------------------------------------------------------------

fn murmur_hash_64a(key: &[u8], seed: u64) -> u64 {
    const M: u64 = 0xc6a4a7935bd1e995;
    const R: u32 = 47;

    let mut h = seed ^ (key.len() as u64).wrapping_mul(M);

    let chunks = key.chunks_exact(8);
    let remainder = chunks.remainder();

    for chunk in chunks {
        let mut k = u64::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        k = k.wrapping_mul(M);
        k ^= k >> R;
        k = k.wrapping_mul(M);
        h ^= k;
        h = h.wrapping_mul(M);
    }

    // Process remaining bytes (fallthrough pattern).
    let mut tail: u64 = 0;
    for (i, &byte) in remainder.iter().enumerate() {
        tail |= (byte as u64) << (i * 8);
    }
    if !remainder.is_empty() {
        h ^= tail;
        h = h.wrapping_mul(M);
    }

    h ^= h >> R;
    h = h.wrapping_mul(M);
    h ^= h >> R;

    h
}

// ---------------------------------------------------------------------------
// Session key extraction
// ---------------------------------------------------------------------------

/// Extract a session key from a proxy request for consistent hash routing.
///
/// Priority:
/// 1. `x-session-id` header
/// 2. `user` field in JSON body (OpenAI chat format)
/// 3. Hash of first user message content (fallback)
pub fn extract_session_key(
    headers: &std::collections::HashMap<String, String>,
    payload: &serde_json::Value,
) -> String {
    // 1. HTTP header (most reliable — Open WebUI can be configured to send this).
    for header in &["x-session-id", "x-user-id", "x-tenant-id"] {
        if let Some(val) = headers.get(*header) {
            if !val.is_empty() {
                return format!("header:{}:{}", header, val);
            }
        }
    }

    // 2. `user` field in request body (OpenAI format).
    if let Some(user) = payload.get("user").and_then(|v| v.as_str()) {
        if !user.is_empty() {
            return format!("user:{}", user);
        }
    }

    // 3. Fallback: hash of the first user message.
    if let Some(messages) = payload.get("messages").and_then(|v| v.as_array()) {
        if let Some(first) = messages.first() {
            if let Some(content) = first.get("content").and_then(|v| v.as_str()) {
                let h = murmur_hash_64a(content.as_bytes(), 42);
                return format!("content:{:016x}", h);
            }
        }
    }

    // 4. Last resort: hash of entire payload.
    let payload_str = payload.to_string();
    let h = murmur_hash_64a(payload_str.as_bytes(), 42);
    format!("payload:{:016x}", h)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_is_deterministic() {
        let a = murmur_hash_64a(b"test_session_123", 0);
        let b = murmur_hash_64a(b"test_session_123", 0);
        assert_eq!(a, b);
    }

    #[test]
    fn hash_distribution() {
        // Different keys should produce different hashes (with overwhelming probability).
        let h1 = murmur_hash_64a(b"session_a", 0);
        let h2 = murmur_hash_64a(b"session_b", 0);
        assert_ne!(h1, h2);
    }

    #[test]
    fn ring_consistent_routing() {
        let ring = ConsistentHashRing::new();
        let backends: Vec<String> = vec![
            "http://gpu-001:8000".into(),
            "http://gpu-002:8000".into(),
            "http://gpu-003:8000".into(),
        ];
        ring.update(&backends);

        let key = "session:abc123";
        let r1 = ring.lookup(key, |_| true).unwrap();
        let r2 = ring.lookup(key, |_| true).unwrap();
        let r3 = ring.lookup(key, |_| true).unwrap();
        assert_eq!(r1, r2);
        assert_eq!(r2, r3);
    }

    #[test]
    fn ring_failover_on_unhealthy() {
        let ring = ConsistentHashRing::new();
        let backends: Vec<String> =
            vec!["http://gpu-001:8000".into(), "http://gpu-002:8000".into()];
        ring.update(&backends);

        let key = "session:test";

        // Find which backend the key maps to.
        let primary = ring.lookup(key, |_| true).unwrap();

        // Mark that backend as unhealthy — should fail over to the other.
        let result = ring.lookup(key, |url| url != primary).unwrap();
        assert_ne!(result, primary);
    }

    #[test]
    fn ring_returns_none_when_all_unhealthy() {
        let ring = ConsistentHashRing::new();
        ring.update(&["http://a:8000".into(), "http://b:8000".into()]);
        assert!(ring.lookup("key", |_| false).is_none());
    }

    #[test]
    fn ring_empty() {
        let ring = ConsistentHashRing::new();
        assert!(ring.lookup("key", |_| true).is_none());
    }

    #[test]
    fn session_key_from_header() {
        let mut headers = std::collections::HashMap::new();
        headers.insert("x-session-id".to_string(), "sess-42".to_string());
        let payload = serde_json::json!({"model": "test"});
        let key = extract_session_key(&headers, &payload);
        assert_eq!(key, "header:x-session-id:sess-42");
    }

    #[test]
    fn session_key_from_user_field() {
        let headers = std::collections::HashMap::new();
        let payload = serde_json::json!({"model": "test", "user": "alice"});
        let key = extract_session_key(&headers, &payload);
        assert_eq!(key, "user:alice");
    }

    #[test]
    fn session_key_from_message_content() {
        let headers = std::collections::HashMap::new();
        let payload = serde_json::json!({
            "model": "test",
            "messages": [{"role": "user", "content": "hello world"}]
        });
        let key = extract_session_key(&headers, &payload);
        assert!(key.starts_with("content:"));
    }
}
