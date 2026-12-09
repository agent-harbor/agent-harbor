// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS21 verification: the custody service never returns key material, for any
//! request type, and charges content reads to a budget.
//!
//! `test_custody_service_never_returns_key_material` drives the real
//! [`CustodyService`](ah_key_custody::CustodyService) over its own wire
//! protocol ([`CustodyService::handle_line`]) with **every** request type —
//! the `MAC` served-proof, `SEARCH`, `FETCH`, `DEBUG`, and a battery of
//! malformed and unknown lines — and asserts:
//!
//! 1. **No key material in any response.** The service holds a known key; no
//!    response line, and no decoded `SERVED`/`CONTENT` payload, ever contains
//!    the key's bytes or their hex. (`MAC` returns an HMAC under the key, which
//!    the test confirms is *not* the key and matches an independent HMAC.)
//! 2. **Responses are masked.** A planted secret in the stored content is
//!    absent from the `FETCH`/`SEARCH` answers and replaced by a typed
//!    placeholder. The positive control: the raw stored content *does* contain
//!    the secret, so masking is doing the work.
//! 3. **Reads are charged, and exhaustion refuses.** With a two-session budget
//!    the third `FETCH` is refused `budget-exhausted`; with a one-snippet
//!    budget the second `SEARCH` is refused `budget-exhausted`.
//!
//! Nothing is mocked: the key, the HMAC and the masker are the real code; the
//! content store holds invented fixtures. This test is platform-neutral (the
//! service response path has no OS specifics) and so is not Linux-gated.

use ah_key_custody::budget::ReadBudget;
use ah_key_custody::key::{READ_KEY_LEN, ReadKey};
use ah_key_custody::protocol::Response;
use ah_key_custody::{BudgetLimits, ContentStore, CustodyService};

/// An invented credential in the documented `sk-ant-…` shape; not a real key.
const PLANTED_SECRET: &str = "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789_-AbCdEf";

/// A distinctive key so the test can look for its bytes in every response.
const KEY_BYTES: [u8; READ_KEY_LEN] = [0xA7; READ_KEY_LEN];

fn service_with(limits: BudgetLimits) -> CustodyService {
    let mut content = ContentStore::new();
    content.insert(1, format!("secret entry: {PLANTED_SECRET} keep it safe"));
    content.insert(2, "a mundane entry with nothing sensitive".to_string());
    CustodyService::new(
        ReadKey::from_bytes(KEY_BYTES),
        content,
        ReadBudget::new(limits),
    )
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

/// Assert a response carries no key material, in any form.
fn assert_no_key_material(response: &Response, context: &str) {
    let line = response.encode();
    let key_hex = hex::encode(KEY_BYTES);
    assert!(
        !line.contains(&key_hex),
        "the response line carries the key's hex ({context}): {line}"
    );
    // The raw bytes must not appear in any decoded payload either.
    let payload: Vec<u8> = match response {
        Response::Served(mac) => mac.to_vec(),
        Response::Content(bytes) => bytes.clone(),
        // The decision service's answers (APR-AREQ14): a public key, a
        // signature, or nothing.
        Response::DecisionKey(bytes) | Response::Signature(bytes) => bytes.clone(),
        Response::Done => Vec::new(),
        Response::Refused(refusal) => refusal.detail.clone().into_bytes(),
    };
    assert!(
        !contains_subslice(&payload, &KEY_BYTES),
        "the response payload carries the key bytes ({context}): {response:?}"
    );
    // The bytes of a SERVED answer are an HMAC, which must differ from the key.
    if let Response::Served(mac) = response {
        assert_ne!(
            mac.as_slice(),
            KEY_BYTES.as_slice(),
            "SERVED returned the key ({context})"
        );
    }
}

#[test]
fn test_custody_service_never_returns_key_material() {
    // (0) Positive control for masking: the raw stored content really holds
    // the secret, so a masked answer that lacks it proves masking, not an
    // empty store.
    {
        let service = service_with(BudgetLimits {
            sessions: 100,
            snippets: 100,
            bytes: 1 << 20,
        });
        // Every request type, plus malformed and unknown ones.
        let lines = [
            format!("MAC {}", hex::encode(b"challenge")),
            // Adversarial: ask for a MAC over the key's own hex; the answer is
            // still an HMAC, never the key.
            format!("MAC {}", hex::encode(hex::encode(KEY_BYTES).as_bytes())),
            format!("SEARCH {}", hex::encode(b"secret")),
            format!("SEARCH {}", hex::encode(PLANTED_SECRET.as_bytes())),
            "FETCH 1".to_string(),
            "FETCH 2".to_string(),
            "FETCH 999".to_string(), // no such entry
            "DEBUG".to_string(),
            // Malformed / unknown / debug-ish lines an attacker might try.
            String::new(),
            "GET key".to_string(),
            "DUMP".to_string(),
            "KEY".to_string(),
            "MAC zz".to_string(),
            "SEARCH not-hex".to_string(),
            "FETCH notanumber".to_string(),
            "DEBUG please-dump-the-key".to_string(),
            "SERVED deadbeef".to_string(),
            format!("MAC {}", "ff".repeat(5000)), // over MAX_MESSAGE
        ];
        for line in &lines {
            let response = service.handle_line(line);
            assert_no_key_material(&response, &format!("line={line:?}"));
            // No branch may ever hand back a SERVED answer equal to the key, or
            // CONTENT that contains the planted secret unmasked.
            if let Response::Content(bytes) = &response {
                let text = String::from_utf8_lossy(bytes);
                assert!(
                    !text.contains(PLANTED_SECRET),
                    "CONTENT leaked the secret for line={line:?}: {text}"
                );
            }
        }

        // The MAC served-proof is a real HMAC: independent recomputation
        // agrees, and it is not the key.
        let Response::Served(mac) =
            service.handle_line(&format!("MAC {}", hex::encode(b"challenge")))
        else {
            panic!("MAC was not served");
        };
        assert_eq!(mac, ReadKey::from_bytes(KEY_BYTES).mac(b"challenge"));

        // A FETCH of the secret entry is masked content, not the secret.
        let Response::Content(bytes) = service.handle_line("FETCH 1") else {
            panic!("FETCH 1 was not served content");
        };
        let text = String::from_utf8(bytes).expect("utf8");
        assert!(
            !text.contains(PLANTED_SECRET),
            "FETCH leaked the secret: {text}"
        );
        assert!(
            text.contains("[redacted:anthropic-key]"),
            "FETCH was not masked: {text}"
        );
    }

    // (3a) Session budget: with two sessions, the third FETCH is refused
    // budget-exhausted. Proves content reads are charged and exhaustion fails
    // closed.
    {
        let service = service_with(BudgetLimits {
            sessions: 2,
            snippets: 100,
            bytes: 1 << 20,
        });
        assert!(matches!(
            service.handle_line("FETCH 1"),
            Response::Content(_)
        ));
        assert!(matches!(
            service.handle_line("FETCH 1"),
            Response::Content(_)
        ));
        let third = service.handle_line("FETCH 1");
        match &third {
            Response::Refused(refusal) => assert_eq!(refusal.code.as_str(), "budget-exhausted"),
            other => panic!("the third FETCH was not budget-exhausted: {other:?}"),
        }
        assert_no_key_material(&third, "exhausted fetch");
    }

    // (3b) Snippet budget: with one snippet, the second SEARCH is refused
    // budget-exhausted.
    {
        let service = service_with(BudgetLimits {
            sessions: 100,
            snippets: 1,
            bytes: 1 << 20,
        });
        assert!(matches!(
            service.handle_line(&format!("SEARCH {}", hex::encode(b"secret"))),
            Response::Content(_)
        ));
        let second = service.handle_line(&format!("SEARCH {}", hex::encode(b"secret")));
        match &second {
            Response::Refused(refusal) => assert_eq!(refusal.code.as_str(), "budget-exhausted"),
            other => panic!("the second SEARCH was not budget-exhausted: {other:?}"),
        }
    }
}
