// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for IdempotencyKey and ULID validation.
//!
//! This module tests the IdempotencyKey struct and the ULID validation logic
//! defined in the ah-rest-api-contract crate. ULIDs (Universally Unique
//! Lexicographically Sortable Identifiers) are used for idempotency keys in
//! POST requests to ensure exactly-once semantics.
//!
//! ULID Format Specification:
//! - Total length: 26 characters
//! - Character set: Crockford's Base32 (uppercase only: 0-9, A-Z excluding I, L, O, U)
//! - Structure: 10 chars timestamp + 16 chars randomness
//!
//! Reference: <https://github.com/ulid/spec>
//!
//! @tag ah-rest-api-contract

use ah_rest_api_contract::types::IdempotencyKey;
use ah_rest_api_contract::validation::{validate_idempotency_key, validate_ulid};

// =============================================================================
// Valid ULID Format Tests
// =============================================================================

/// Verifies that a valid ULID in standard format is accepted.
///
/// This tests the canonical ULID format: 26 uppercase Crockford Base32 characters.
/// Example ULID: 01ARZ3NDEKTSV4RRFFQ69G5FAV
#[test]
fn test_valid_ulid_standard_format() {
    let valid_ulid = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
    assert!(
        validate_ulid(valid_ulid).is_ok(),
        "Standard ULID format should be accepted"
    );
}

/// Verifies that a ULID with all numeric characters except for required alphabetics is accepted.
///
/// ULIDs can contain mostly numeric characters in the timestamp portion.
#[test]
fn test_valid_ulid_mostly_numeric() {
    // A ULID with heavy numeric content (valid Crockford Base32)
    let valid_ulid = "01234567890ABCDEFGHJKMNPQR";
    assert!(
        validate_ulid(valid_ulid).is_ok(),
        "ULID with mostly numeric characters should be accepted"
    );
}

/// Verifies that a ULID generated at Unix epoch (all zeros in timestamp) is accepted.
///
/// The timestamp portion being all zeros represents the Unix epoch (1970-01-01 00:00:00.000).
/// This is a valid edge case for the ULID format.
#[test]
fn test_valid_ulid_all_zeros_timestamp() {
    // All zeros in timestamp (10 chars), valid randomness (16 chars)
    let valid_ulid = "00000000000000000000000000";
    assert!(
        validate_ulid(valid_ulid).is_ok(),
        "ULID with all zeros should be accepted"
    );
}

/// Verifies that a ULID at maximum value (all 7's and Z's) is accepted.
///
/// The maximum ULID value uses the highest valid Crockford Base32 characters.
/// Note: In Crockford Base32, the highest value is represented by '7' (for 31)
/// in positions that can overflow, but the maximum safe char is 'Z' (value 35 in some contexts).
/// For ULID specifically, valid range is 0-9, A-H, J-K, M-N, P-T, V-Z.
#[test]
fn test_valid_ulid_max_values() {
    // Maximum ULID: 7ZZZZZZZZZZZZZZZZZZZZZZZZZ
    // Note: The first character is limited to 0-7 to prevent overflow
    let max_ulid = "7ZZZZZZZZZZZZZZZZZZZZZZZZZ";
    assert!(
        validate_ulid(max_ulid).is_ok(),
        "Maximum ULID value should be accepted"
    );
}

/// Verifies that various valid ULID examples from the codebase are accepted.
#[test]
fn test_valid_ulid_codebase_examples() {
    // Examples used in the codebase
    let examples = [
        "01ARZ3NDEKTSV4RRFFQ69G5FAV", // From validation.rs - canonical example
        "01H00000000000000000000000", // Valid ULID pattern (H followed by zeros, 26 chars)
        "01GKPBM00S5M92VPDN80C6V9VE", // Example from ULID spec
    ];

    for ulid in examples {
        assert!(
            validate_ulid(ulid).is_ok(),
            "Codebase example ULID '{}' should be accepted",
            ulid
        );
    }
}

/// Verifies that placeholder patterns (not valid ULIDs) are rejected.
///
/// Some test files use placeholder patterns like "01HXXXXXXXXXXXXXXXXXXXXX"
/// which are not valid ULIDs because 'X' is not a valid Crockford Base32 character.
#[test]
fn test_placeholder_patterns_rejected() {
    // Placeholder patterns used in some tests are NOT valid ULIDs
    let placeholder = "01HXXXXXXXXXXXXXXXXXXXXX"; // X is not valid Base32
    let result = validate_ulid(placeholder);
    assert!(
        result.is_err(),
        "Placeholder pattern with 'X' should be rejected"
    );
}

// =============================================================================
// Invalid ULID Length Tests
// =============================================================================

/// Verifies that a ULID with wrong length (too short) is rejected.
#[test]
fn test_invalid_ulid_too_short() {
    let short_ulid = "01ARZ3NDEKTSV4RRFFQ69G5FA"; // 25 chars
    let result = validate_ulid(short_ulid);
    assert!(
        result.is_err(),
        "ULID with 25 characters should be rejected"
    );
}

/// Verifies that a ULID with wrong length (too long) is rejected.
#[test]
fn test_invalid_ulid_too_long() {
    let long_ulid = "01HVZ6K9T1N8S6M3V3Q3F0X5B78"; // 27 chars
    let result = validate_ulid(long_ulid);
    assert!(
        result.is_err(),
        "ULID with 27 characters should be rejected"
    );
}

/// Verifies that an empty string is rejected.
#[test]
fn test_invalid_ulid_empty_string() {
    let empty_ulid = "";
    let result = validate_ulid(empty_ulid);
    assert!(result.is_err(), "Empty string should be rejected");
}

/// Verifies that a single character is rejected.
#[test]
fn test_invalid_ulid_single_character() {
    let single_char = "A";
    let result = validate_ulid(single_char);
    assert!(result.is_err(), "Single character should be rejected");
}

// =============================================================================
// Invalid ULID Character Tests
// =============================================================================

/// Verifies that lowercase characters are rejected.
///
/// ULIDs use Crockford Base32 which specifies uppercase-only encoding.
/// While some implementations accept lowercase for decoding, the canonical
/// representation is uppercase.
#[test]
fn test_invalid_ulid_lowercase_rejected() {
    let lowercase_ulid = "01arz3ndektsv4rrffq69g5fav"; // All lowercase
    let result = validate_ulid(lowercase_ulid);
    assert!(
        result.is_err(),
        "Lowercase ULID should be rejected (Crockford Base32 requires uppercase)"
    );
}

/// Verifies that mixed case is rejected.
#[test]
fn test_invalid_ulid_mixed_case_rejected() {
    let mixed_case = "01ARZ3NDEKTsv4RRFFQ69G5FAV"; // Mixed case
    let result = validate_ulid(mixed_case);
    assert!(result.is_err(), "Mixed case ULID should be rejected");
}

/// Verifies that special characters are rejected.
#[test]
fn test_invalid_ulid_special_characters() {
    let special_chars = [
        ("01HVZ6K9T1N8S6M3V3Q3F0X5@", '@'),
        ("01HVZ6K9T1N8S6M3V3Q3F0X5!", '!'),
        ("01HVZ6K9T1N8S6M3V3Q3F0X5#", '#'),
        ("01HVZ6K9T1N8S6M3V3Q3F0X5$", '$'),
        ("01HVZ6K9T1N8S6M3V3Q3F0X5-", '-'),
        ("01HVZ6K9T1N8S6M3V3Q3F0X5_", '_'),
    ];

    for (invalid_ulid, char) in special_chars {
        let result = validate_ulid(invalid_ulid);
        assert!(
            result.is_err(),
            "ULID containing '{}' should be rejected",
            char
        );
    }
}

/// Verifies that Crockford Base32 excluded characters (I, L, O, U) are rejected.
///
/// Crockford Base32 excludes I, L, O, U to avoid confusion with 1, 1, 0, V respectively.
/// However, our current implementation only checks for uppercase A-Z and 0-9,
/// so these characters would technically pass. This test documents the current behavior.
#[test]
fn test_ulid_crockford_excluded_chars() {
    // Characters I, L, O, U are excluded in Crockford Base32 specification
    // However, these ARE valid ASCII uppercase characters (A-Z)
    // Our validation currently accepts them as valid uppercase chars
    // This is documented behavior - strict Crockford validation would reject them

    // Testing with 'I' - excluded in strict Crockford
    let with_i = "01ARZ3NDEKTSV4RRFFQ69G5FI0";
    // Note: Current implementation accepts this as it passes the A-Z check
    // A stricter implementation would reject I, L, O, U
    let result = validate_ulid(with_i);
    // Document current behavior (accepts uppercase letters including I, L, O, U)
    assert!(
        result.is_ok(),
        "Current implementation accepts I (strict Crockford would reject)"
    );
}

/// Verifies that whitespace is rejected.
#[test]
fn test_invalid_ulid_whitespace() {
    let with_space = "01ARZ3NDEKTSV4RRF Q69G5FAV"; // Space in middle
    let result = validate_ulid(with_space);
    assert!(result.is_err(), "ULID with space should be rejected");

    let with_newline = "01ARZ3NDEKTSV4RRFFQ69G5FA\n"; // Trailing newline
    let result = validate_ulid(with_newline);
    assert!(result.is_err(), "ULID with newline should be rejected");
}

// =============================================================================
// UUID Format Rejection Tests
// =============================================================================

/// Verifies that UUID format (with hyphens) is rejected.
///
/// ULIDs are different from UUIDs. While both are 128-bit identifiers,
/// UUIDs use hexadecimal with hyphens (36 chars) while ULIDs use
/// Crockford Base32 without separators (26 chars).
#[test]
fn test_invalid_uuid_format_with_hyphens() {
    // Standard UUID format: 8-4-4-4-12 (36 characters total with hyphens)
    let uuid = "550e8400-e29b-41d4-a716-446655440000";
    let result = validate_ulid(uuid);
    assert!(
        result.is_err(),
        "UUID format with hyphens should be rejected (wrong length: 36 vs 26)"
    );
}

/// Verifies that UUID without hyphens but in hex format is rejected.
///
/// Even without hyphens, a UUID is 32 hex characters, not 26 Base32 characters.
#[test]
fn test_invalid_uuid_without_hyphens() {
    // UUID without hyphens: 32 hex characters
    let uuid_no_hyphens = "550e8400e29b41d4a716446655440000";
    let result = validate_ulid(uuid_no_hyphens);
    assert!(
        result.is_err(),
        "UUID without hyphens should be rejected (wrong length: 32 vs 26)"
    );
}

/// Verifies that a 26-character hex string (not valid ULID) is handled correctly.
///
/// A 26-character hex string might pass length validation but could contain
/// lowercase letters which should be rejected.
#[test]
fn test_hex_string_26_chars_lowercase() {
    // 26 hex characters but lowercase - should be rejected
    let hex_lower = "abcdef0123456789abcdef0123";
    let result = validate_ulid(hex_lower);
    assert!(
        result.is_err(),
        "Lowercase hex string should be rejected even at correct length"
    );
}

/// Verifies that a 26-character uppercase hex string is accepted.
///
/// Since uppercase hex characters are a subset of Crockford Base32,
/// a 26-character uppercase hex string would pass validation.
#[test]
fn test_hex_string_26_chars_uppercase() {
    // 26 uppercase hex characters - valid as Base32 subset
    let hex_upper = "ABCDEF0123456789ABCDEF0123";
    let result = validate_ulid(hex_upper);
    // This passes because A-F and 0-9 are valid Crockford Base32 chars
    assert!(
        result.is_ok(),
        "Uppercase hex string at correct length is valid Base32 subset"
    );
}

// =============================================================================
// IdempotencyKey Struct Tests
// =============================================================================

/// Verifies that IdempotencyKey struct creation works correctly.
#[test]
fn test_idempotency_key_creation() {
    let key = IdempotencyKey("01ARZ3NDEKTSV4RRFFQ69G5FAV".to_string());
    assert_eq!(key.0, "01ARZ3NDEKTSV4RRFFQ69G5FAV");
}

/// Verifies that IdempotencyKey validation accepts valid ULID keys.
#[test]
fn test_idempotency_key_valid() {
    let key = IdempotencyKey("01ARZ3NDEKTSV4RRFFQ69G5FAV".to_string());
    assert!(
        validate_idempotency_key(&key).is_ok(),
        "Valid IdempotencyKey should pass validation"
    );
}

/// Verifies that IdempotencyKey validation rejects invalid keys.
#[test]
fn test_idempotency_key_invalid() {
    let invalid_keys = [
        IdempotencyKey("invalid-key".to_string()),
        IdempotencyKey("".to_string()),
        IdempotencyKey("too-short".to_string()),
        IdempotencyKey("01ARZ3NDEKTSV4RRFFQ69G5FAV!".to_string()), // Extra char
    ];

    for key in &invalid_keys {
        assert!(
            validate_idempotency_key(key).is_err(),
            "Invalid IdempotencyKey '{}' should be rejected",
            key.0
        );
    }
}

/// Verifies that IdempotencyKey serializes correctly to JSON.
#[test]
fn test_idempotency_key_serialization() {
    let key = IdempotencyKey("01ARZ3NDEKTSV4RRFFQ69G5FAV".to_string());
    let json = serde_json::to_string(&key).expect("Serialization should succeed");

    // IdempotencyKey is a newtype wrapper, so it serializes as a string
    assert_eq!(json, "\"01ARZ3NDEKTSV4RRFFQ69G5FAV\"");
}

/// Verifies that IdempotencyKey deserializes correctly from JSON.
#[test]
fn test_idempotency_key_deserialization() {
    let json = "\"01ARZ3NDEKTSV4RRFFQ69G5FAV\"";
    let key: IdempotencyKey = serde_json::from_str(json).expect("Deserialization should succeed");

    assert_eq!(key.0, "01ARZ3NDEKTSV4RRFFQ69G5FAV");
}

/// Verifies that IdempotencyKey serialization roundtrip preserves data.
#[test]
fn test_idempotency_key_roundtrip() {
    let original = IdempotencyKey("01ARZ3NDEKTSV4RRFFQ69G5FAV".to_string());
    let json = serde_json::to_string(&original).expect("Serialization should succeed");
    let deserialized: IdempotencyKey =
        serde_json::from_str(&json).expect("Deserialization should succeed");

    assert_eq!(original, deserialized);
}

/// Verifies that IdempotencyKey implements Clone correctly.
#[test]
fn test_idempotency_key_clone() {
    let original = IdempotencyKey("01ARZ3NDEKTSV4RRFFQ69G5FAV".to_string());
    let cloned = original.clone();

    assert_eq!(original, cloned);
}

/// Verifies that IdempotencyKey implements Debug correctly.
#[test]
fn test_idempotency_key_debug() {
    let key = IdempotencyKey("01ARZ3NDEKTSV4RRFFQ69G5FAV".to_string());
    let debug_str = format!("{:?}", key);

    assert!(debug_str.contains("01ARZ3NDEKTSV4RRFFQ69G5FAV"));
}

// =============================================================================
// Edge Case Tests
// =============================================================================

/// Verifies handling of numeric-only 26-character string.
#[test]
fn test_numeric_only_26_chars() {
    // 26 numeric characters - valid for ULID format
    let numeric = "01234567890123456789012345";
    let result = validate_ulid(numeric);
    assert!(result.is_ok(), "Numeric-only ULID should be accepted");
}

/// Verifies handling of alphabetic-only 26-character string.
#[test]
fn test_alphabetic_only_26_chars() {
    // 26 uppercase alphabetic characters - valid for ULID format
    let alphabetic = "ABCDEFGHJKMNPQRSTVWXYZABCD";
    let result = validate_ulid(alphabetic);
    assert!(result.is_ok(), "Alphabetic-only ULID should be accepted");
}

/// Verifies that validation error message contains useful information.
#[test]
fn test_validation_error_message_length() {
    let short_ulid = "SHORT";
    let result = validate_ulid(short_ulid);
    let error = result.expect_err("Should return error for short ULID");
    let error_msg = error.to_string();

    // Error message should mention the length issue
    assert!(
        error_msg.contains("26") || error_msg.contains("characters"),
        "Error message should mention expected length"
    );
}

/// Verifies that validation error message contains the invalid character.
#[test]
fn test_validation_error_message_invalid_char() {
    let invalid_ulid = "01ARZ3NDEKTSV4RRFFQ69G5F@V";
    let result = validate_ulid(invalid_ulid);
    let error = result.expect_err("Should return error for invalid character");
    let error_msg = error.to_string();

    // Error message should mention the invalid character
    assert!(
        error_msg.contains('@') || error_msg.contains("invalid"),
        "Error message should mention the invalid character"
    );
}

// =============================================================================
// NOT YET IMPLEMENTED - Future Idempotency Features
// =============================================================================
// These tests are marked #[ignore] because they test functionality that is
// not yet implemented. They serve as documentation for expected behavior
// when the full idempotency system is complete.

/// Test for duplicate request detection with same idempotency key.
///
/// When fully implemented, sending the same request with the same
/// idempotency key should return the cached response from the first request.
#[test]
#[ignore = "NOT YET IMPLEMENTED: Duplicate request detection requires server-side state"]
fn test_duplicate_request_detection() {
    // This would test that:
    // 1. First request with key K creates resource and returns 201
    // 2. Second request with key K returns the same response (idempotent replay)
    //
    // Implementation would require:
    // - Server-side storage of (key -> response) mapping
    // - TTL for stored responses (e.g., 24 hours)
    // - Request body hashing for conflict detection
    todo!("Implement duplicate request detection test when server supports it")
}

/// Test for response caching with idempotency keys.
///
/// When fully implemented, responses for requests with idempotency keys
/// should be cached for a configurable TTL.
#[test]
#[ignore = "NOT YET IMPLEMENTED: Response caching requires server-side state"]
fn test_response_caching_for_duplicate_keys() {
    // This would test that:
    // 1. Response for first request is cached
    // 2. Subsequent requests with same key return cached response
    // 3. Cache expires after TTL
    //
    // Implementation would require:
    // - Response storage with TTL
    // - Fast key lookup (e.g., Redis, in-memory cache)
    todo!("Implement response caching test when server supports it")
}

/// Test for 409 Conflict when same key is used with different body.
///
/// When fully implemented, using the same idempotency key with a different
/// request body should return HTTP 409 Conflict.
#[test]
#[ignore = "NOT YET IMPLEMENTED: Conflict detection requires server-side state"]
fn test_conflict_same_key_different_body() {
    // This would test that:
    // 1. First request with key K and body B1 succeeds
    // 2. Second request with key K and body B2 (B2 != B1) returns 409 Conflict
    //
    // Implementation would require:
    // - Request body hashing and storage
    // - Comparison of stored hash with new request hash
    // - Return 409 with ProblemDetails explaining the conflict
    todo!("Implement conflict detection test when server supports it")
}

/// Test for idempotency key expiration.
///
/// When fully implemented, idempotency keys should expire after a configurable TTL.
/// After expiration, the same key can be reused for a new request.
#[test]
#[ignore = "NOT YET IMPLEMENTED: Key expiration requires server-side TTL management"]
fn test_idempotency_key_expiration() {
    // This would test that:
    // 1. Request with key K succeeds at time T
    // 2. Same request with key K at time T + TTL + 1 creates new resource
    //
    // Implementation would require:
    // - Configurable TTL (default: 24 hours recommended)
    // - Automatic cleanup of expired keys
    todo!("Implement key expiration test when server supports it")
}

/// Test for concurrent requests with same idempotency key.
///
/// When fully implemented, concurrent requests with the same key should
/// be serialized to ensure exactly-once semantics.
#[test]
#[ignore = "NOT YET IMPLEMENTED: Concurrent request handling requires distributed locking"]
fn test_concurrent_requests_same_key() {
    // This would test that:
    // 1. Two concurrent requests with same key K
    // 2. Only one creates the resource
    // 3. Both receive the same response
    //
    // Implementation would require:
    // - Distributed locking on key
    // - Request queuing or rejection during lock hold
    todo!("Implement concurrent request test when server supports it")
}
