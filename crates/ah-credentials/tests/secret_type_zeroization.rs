// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Zeroisation of the secret-carrying types, observed at deallocation.
//!
//! [`SecretToken`] ("an issued token: redacted `Debug`, zeroed on drop") and
//! [`SecretPayload`] ("a stored login: redacted `Debug`, its strings zeroed on
//! drop") promise to overwrite their secret before its memory goes back to the
//! allocator. Nothing in safe Rust can read memory after it is freed, so this
//! test binary watches the frees themselves: it installs a global allocator
//! that, while a test has armed it on that test's own thread, scans every
//! block it is asked to free for a canary byte string. Each test builds a
//! secret around the canary, drops it inside the armed window, and counts the
//! freed blocks that still held the canary. Reading a block inside `dealloc`,
//! before handing it to the system allocator, is sound: it is still allocated
//! then.
//!
//! The arming flag and the counter are thread-local, so the tests of this
//! binary, which the harness runs on parallel threads, never see each other's
//! frees. A control test drops the canary in a plain `String` and a plain JSON
//! value and expects the scanner to report them, so a scanner that saw
//! nothing could not make the secret-type tests pass vacuously.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use ah_credentials::{
    cdp_mint::SecretToken, claude_full_login::SecretPayload, forwarding_setup::ServiceAccountKey,
    test_utils,
};
use serde_json::{Map, Value};

/// A byte string no other allocation of these tests contains.
const CANARY: &[u8] = b"zeroise-canary-5d1f0b7e-4c2a";

thread_local! {
    /// Whether frees on this thread are scanned for [`CANARY`].
    static ARMED: Cell<bool> = const { Cell::new(false) };
    /// How many blocks freed on this thread while armed held [`CANARY`].
    static SIGHTINGS: Cell<usize> = const { Cell::new(0) };
}

/// The system allocator, plus the canary scan of armed frees.
struct CanaryScanningAllocator;

// SAFETY: every method forwards to `System` with the caller's arguments; the
// only addition reads a block that `dealloc` was handed and has not freed yet.
unsafe impl GlobalAlloc for CanaryScanningAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded unchanged; the caller upholds `alloc`'s contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded unchanged; the caller upholds the contract.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: forwarded unchanged; the caller upholds the contract.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // `try_with`: never panic inside the allocator, even while this
        // thread's locals are being torn down. Both locals are `const`
        // initialised `Cell`s without destructors, so reading them does not
        // allocate.
        if ARMED.try_with(Cell::get).unwrap_or(false) {
            // SAFETY: `ptr` points to a live block of `layout.size()` bytes;
            // it is freed only by the `System.dealloc` call below.
            let block = unsafe { std::slice::from_raw_parts(ptr, layout.size()) };
            if block.windows(CANARY.len()).any(|window| window == CANARY) {
                let _ = SIGHTINGS.try_with(|count| count.set(count.get() + 1));
            }
        }
        // SAFETY: forwarded unchanged; the caller upholds the contract.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CanaryScanningAllocator = CanaryScanningAllocator;

/// A fresh heap copy of the canary: exactly one block holds it.
fn canary_string() -> String {
    String::from_utf8(CANARY.to_vec()).expect("the canary is ASCII")
}

/// Drop `value` with the scan armed on this thread and return how many of
/// the blocks freed meanwhile still held the canary.
fn canary_blocks_freed_by_dropping<T>(value: T) -> usize {
    SIGHTINGS.with(|count| count.set(0));
    ARMED.with(|armed| armed.set(true));
    drop(value);
    ARMED.with(|armed| armed.set(false));
    SIGHTINGS.with(Cell::get)
}

/// A login payload with the canary in a top-level string and in a string
/// nested in an array inside an object, so the zeroisation must recurse.
fn canary_payload() -> Value {
    let mut nested = Map::new();
    nested.insert(
        "history".to_string(),
        Value::Array(vec![Value::String(canary_string()), Value::Bool(true)]),
    );
    let mut payload = Map::new();
    payload.insert("access_token".to_string(), Value::String(canary_string()));
    payload.insert("rotation".to_string(), Value::Object(nested));
    payload.insert("expires_at".to_string(), Value::from(1_700_000_000_u64));
    Value::Object(payload)
}

/// The control: memory freed without zeroisation is seen, in a plain string
/// and in both canary strings of a plain JSON payload.
#[test]
fn the_scanner_sees_canaries_freed_without_zeroisation() {
    let log = test_utils::TestLog::new("zeroisation_scanner_control");
    let plain = canary_blocks_freed_by_dropping(canary_string());
    let payload = canary_blocks_freed_by_dropping(canary_payload());
    log.append(format!(
        "control sightings: string={plain} payload={payload}"
    ));
    assert_eq!(
        (plain, payload),
        (1, 2),
        "the allocator scan must see every canary freed as-is; log: {}",
        log.path().display()
    );
}

/// An issued token is overwritten before its memory is freed.
#[test]
fn secret_token_is_zeroed_before_its_memory_is_freed() {
    let log = test_utils::TestLog::new("secret_token_zeroed_on_drop");
    let token = SecretToken::new(canary_string());
    assert_eq!(token.expose().as_bytes(), CANARY);
    let sightings = canary_blocks_freed_by_dropping(token);
    log.append(format!("SecretToken sightings: {sightings}"));
    assert_eq!(
        sightings,
        0,
        "a dropped SecretToken freed its token unzeroed; log: {}",
        log.path().display()
    );
}

/// Every string of a stored login, nested ones included, is overwritten
/// before its memory is freed.
#[test]
fn secret_payload_strings_are_zeroed_before_their_memory_is_freed() {
    let log = test_utils::TestLog::new("secret_payload_zeroed_on_drop");
    let payload = SecretPayload::new(canary_payload());
    assert_eq!(
        payload.expose()["access_token"].as_str().map(str::as_bytes),
        Some(CANARY)
    );
    let sightings = canary_blocks_freed_by_dropping(payload);
    log.append(format!("SecretPayload sightings: {sightings}"));
    assert_eq!(
        sightings,
        0,
        "a dropped SecretPayload freed {sightings} secret string(s) unzeroed; log: {}",
        log.path().display()
    );
}

/// A service-account key file's private key is overwritten before its
/// memory is freed. (Outside the sampled shard: kills the `Drop` mutant of
/// `ServiceAccountKey` in its own verification run.)
#[test]
fn service_account_private_key_is_zeroed_before_its_memory_is_freed() {
    let log = test_utils::TestLog::new("service_account_key_zeroed_on_drop");
    let text = format!(
        r#"{{"type":"service_account","client_email":"robot@example.test","private_key":"{}","token_uri":"https://oauth2.example.test/token"}}"#,
        std::str::from_utf8(CANARY).expect("the canary is ASCII")
    );
    let key = ServiceAccountKey::from_json(&text).expect("a complete key file parses");
    // The key file text holds a copy of the canary too: free it unarmed.
    drop(text);
    let sightings = canary_blocks_freed_by_dropping(key);
    log.append(format!("ServiceAccountKey sightings: {sightings}"));
    assert_eq!(
        sightings,
        0,
        "a dropped ServiceAccountKey freed its private key unzeroed; log: {}",
        log.path().display()
    );
}
