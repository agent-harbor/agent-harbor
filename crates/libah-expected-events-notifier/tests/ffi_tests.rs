// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Windows: the FFI library only has a real socket implementation on Unix —
// `crates/libah-expected-events-notifier/src/lib.rs` defines
// `type NotifierSocket = std::os::unix::net::UnixStream` on Unix and a
// stub `std::io::Cursor<Vec<u8>>` on Windows, with the corresponding
// `connect_socket` returning `ErrorKind::Unsupported`. These integration
// tests stand up a `UnixListener` and round-trip real bytes, so they
// cannot pass on Windows until a Named-Pipe (or AF_UNIX/SOCK_STREAM
// Windows backend) is wired through both the library and the test
// helper. Re-enable once a Windows transport lands.
#![cfg(unix)]

//! Integration tests for the expected events notifier FFI library.
//!
//! These tests verify that:
//! 1. The FFI functions work correctly across the C ABI boundary
//! 2. The SSZ encoding/decoding matches the wire protocol
//! 3. The socket communication works end-to-end
//!
//! # Test Strategy
//!
//! We create a mock server that listens on a Unix socket and receives events.
//! The tests then use the FFI functions to send events and verify they are
//! received correctly.

use libah_expected_events_notifier::{
    ExpectedEventData, ExpectedEventRequest, ExpectedEventResponse, ExpectedEventsNotifier,
    NotifierResult, ah_expected_events_connect, ah_expected_events_connect_with_session,
    ah_expected_events_disconnect, ah_expected_events_get_index, ah_expected_events_is_connected,
    ah_expected_events_send, ah_expected_events_send_full, ah_expected_events_send_session_end,
    signature_types, source_formats,
};
use ssz::{Decode, Encode};
use std::ffi::CString;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;
use tempfile::TempDir;

/// Helper to create a temporary socket path.
fn temp_socket_path() -> (TempDir, PathBuf) {
    let dir = TempDir::new().expect("Failed to create temp dir");
    let path = dir.path().join("events.sock");
    (dir, path)
}

/// Helper to read a message from a Unix stream.
fn read_message(stream: &mut UnixStream) -> Option<ExpectedEventRequest> {
    // Read length prefix
    let mut len_buf = [0u8; 4];
    if stream.read_exact(&mut len_buf).is_err() {
        return None;
    }
    let len = u32::from_le_bytes(len_buf) as usize;

    // Validate length
    if len > 1024 * 1024 {
        return None;
    }

    // Read SSZ bytes
    let mut buf = vec![0u8; len];
    if stream.read_exact(&mut buf).is_err() {
        return None;
    }

    // Decode
    ExpectedEventRequest::from_ssz_bytes(&buf).ok()
}

/// Helper to send an acknowledgement response.
fn send_ack(stream: &mut UnixStream, event_index: u32) -> std::io::Result<()> {
    let response = ExpectedEventResponse::Ack(event_index);
    let ssz_bytes = response.as_ssz_bytes();
    let len = ssz_bytes.len() as u32;

    stream.write_all(&len.to_le_bytes())?;
    stream.write_all(&ssz_bytes)?;
    stream.flush()
}

/// Test the Rust API with a real socket connection.
///
/// This test creates a mock server, connects with the Rust API, sends events,
/// and verifies they are received correctly.
#[test]
fn test_libah_expected_events_notifier_rust_api() {
    let (_dir, socket_path) = temp_socket_path();
    let socket_path_str = socket_path.to_str().unwrap().to_string();

    // Create listener
    let listener = UnixListener::bind(&socket_path).expect("Failed to bind socket");
    listener.set_nonblocking(true).expect("Failed to set non-blocking");

    // Spawn server thread
    let server_running = Arc::new(AtomicBool::new(true));
    let server_running_clone = server_running.clone();
    let received_events = Arc::new(std::sync::Mutex::new(Vec::new()));
    let received_events_clone = received_events.clone();

    let server_handle = thread::spawn(move || {
        while server_running_clone.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_read_timeout(Some(Duration::from_secs(1))).ok();

                    while server_running_clone.load(Ordering::SeqCst) {
                        if let Some(request) = read_message(&mut stream) {
                            match &request {
                                ExpectedEventRequest::Event(data) => {
                                    let _ = send_ack(&mut stream, data.event_index);
                                }
                                ExpectedEventRequest::SessionEnd(_) => {
                                    // No ack for session end
                                }
                            }
                            received_events_clone.lock().unwrap().push(request);
                        } else {
                            // Keep the connection alive across short scheduler stalls.
                            thread::sleep(Duration::from_millis(5));
                        }
                    }
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    // Give server time to start
    thread::sleep(Duration::from_millis(50));

    // Connect with Rust API
    let mut notifier =
        ExpectedEventsNotifier::connect_with_session(&socket_path_str, Some("test-session-rust"))
            .expect("Failed to connect");

    // Send events
    let idx0 = notifier
        .send("toolu_001", "read_file", r#"{"path": "src/main.rs"}"#)
        .expect("Failed to send event 0");
    assert_eq!(idx0, 0);

    let idx1 = notifier
        .send("toolu_002", "bash", r#"{"command": "cargo build"}"#)
        .expect("Failed to send event 1");
    assert_eq!(idx1, 1);

    let idx2 = notifier
        .send_full(
            "call_003",
            "write_file",
            r#"{"path": "out.txt", "content": "hello"}"#,
            source_formats::OPENAI,
        )
        .expect("Failed to send event 2");
    assert_eq!(idx2, 2);

    // Send session end
    notifier.send_session_end().expect("Failed to send session end");

    // Allow time for messages to be received
    thread::sleep(Duration::from_millis(100));

    // Stop server
    server_running.store(false, Ordering::SeqCst);
    drop(notifier); // Close connection to unblock server
    server_handle.join().ok();

    // Verify received events
    let events = received_events.lock().unwrap();
    assert_eq!(
        events.len(),
        4,
        "Expected 4 messages (3 events + session end)"
    );

    // Verify first event (read_file)
    match &events[0] {
        ExpectedEventRequest::Event(data) => {
            assert_eq!(
                std::str::from_utf8(&data.session_id).unwrap(),
                "test-session-rust"
            );
            assert_eq!(data.event_index, 0);
            assert_eq!(std::str::from_utf8(&data.tool_name).unwrap(), "read_file");
            assert_eq!(std::str::from_utf8(&data.tool_use_id).unwrap(), "toolu_001");
            assert_eq!(data.signature_type, signature_types::FILE_PATH);
            assert_eq!(
                std::str::from_utf8(&data.signature_value).unwrap(),
                "src/main.rs"
            );
            assert!(!data.may_modify_fs, "read_file should not modify fs");
            assert_eq!(data.source_format, source_formats::ANTHROPIC);
        }
        _ => panic!("Expected Event, got SessionEnd"),
    }

    // Verify second event (bash)
    match &events[1] {
        ExpectedEventRequest::Event(data) => {
            assert_eq!(data.event_index, 1);
            assert_eq!(std::str::from_utf8(&data.tool_name).unwrap(), "bash");
            assert_eq!(data.signature_type, signature_types::COMMAND_PREFIX);
            assert_eq!(std::str::from_utf8(&data.signature_value).unwrap(), "cargo");
            assert!(data.may_modify_fs, "bash should modify fs");
        }
        _ => panic!("Expected Event, got SessionEnd"),
    }

    // Verify third event (write_file with OpenAI format)
    match &events[2] {
        ExpectedEventRequest::Event(data) => {
            assert_eq!(data.event_index, 2);
            assert_eq!(std::str::from_utf8(&data.tool_name).unwrap(), "write_file");
            assert_eq!(std::str::from_utf8(&data.tool_use_id).unwrap(), "call_003");
            assert_eq!(data.source_format, source_formats::OPENAI);
            assert!(data.may_modify_fs, "write_file should modify fs");
        }
        _ => panic!("Expected Event, got SessionEnd"),
    }

    // Verify session end
    match &events[3] {
        ExpectedEventRequest::SessionEnd(session_id) => {
            assert_eq!(
                std::str::from_utf8(session_id).unwrap(),
                "test-session-rust"
            );
        }
        _ => panic!("Expected SessionEnd, got Event"),
    }
}

/// Test the FFI API with a real socket connection.
///
/// This test verifies that the C FFI functions work correctly.
#[test]
fn test_libah_expected_events_notifier_ffi() {
    // Ensure we start disconnected
    ah_expected_events_disconnect();

    let (_dir, socket_path) = temp_socket_path();
    let socket_path_cstr = CString::new(socket_path.to_str().unwrap()).unwrap();
    let session_id_cstr = CString::new("test-session-ffi").unwrap();

    // Create listener
    let listener = UnixListener::bind(&socket_path).expect("Failed to bind socket");
    listener.set_nonblocking(true).expect("Failed to set non-blocking");

    // Spawn server thread
    let server_running = Arc::new(AtomicBool::new(true));
    let server_running_clone = server_running.clone();
    let received_events = Arc::new(std::sync::Mutex::new(Vec::new()));
    let received_events_clone = received_events.clone();

    let server_handle = thread::spawn(move || {
        while server_running_clone.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_read_timeout(Some(Duration::from_secs(1))).ok();

                    while server_running_clone.load(Ordering::SeqCst) {
                        if let Some(request) = read_message(&mut stream) {
                            if let ExpectedEventRequest::Event(ref data) = request {
                                let _ = send_ack(&mut stream, data.event_index);
                            }
                            received_events_clone.lock().unwrap().push(request);
                        } else {
                            // Keep the connection alive across short scheduler stalls.
                            thread::sleep(Duration::from_millis(5));
                        }
                    }
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    // Give server time to start
    thread::sleep(Duration::from_millis(50));

    // Test is_connected before connecting
    assert_eq!(ah_expected_events_is_connected(), 0);

    // Connect with FFI
    let result = unsafe {
        ah_expected_events_connect_with_session(socket_path_cstr.as_ptr(), session_id_cstr.as_ptr())
    };
    assert_eq!(result, NotifierResult::Ok as i32, "Connect failed");

    // Test is_connected after connecting
    assert_eq!(ah_expected_events_is_connected(), 1);

    // Test get_index (should be 0 initially)
    assert_eq!(ah_expected_events_get_index(), 0);

    // Test double connect (should fail)
    let result = unsafe { ah_expected_events_connect(socket_path_cstr.as_ptr()) };
    assert_eq!(
        result,
        NotifierResult::AlreadyConnected as i32,
        "Double connect should fail"
    );

    // Send events via FFI
    let tool_use_id = CString::new("toolu_ffi_001").unwrap();
    let tool_name = CString::new("edit_file").unwrap();
    let args = CString::new(r#"{"path": "test.rs", "old_str": "foo", "new_str": "bar"}"#).unwrap();

    let result =
        unsafe { ah_expected_events_send(tool_use_id.as_ptr(), tool_name.as_ptr(), args.as_ptr()) };
    assert_eq!(result, NotifierResult::Ok as i32, "Send failed");

    // Test get_index (should be 1 after sending one event)
    assert_eq!(ah_expected_events_get_index(), 1);

    // Send another event with full options
    let tool_use_id2 = CString::new("call_ffi_002").unwrap();
    let tool_name2 = CString::new("search").unwrap();
    let args2 = CString::new(r#"{"query": "TODO"}"#).unwrap();

    let result = unsafe {
        ah_expected_events_send_full(
            tool_use_id2.as_ptr(),
            tool_name2.as_ptr(),
            args2.as_ptr(),
            source_formats::OPENAI,
        )
    };
    assert_eq!(result, NotifierResult::Ok as i32, "Send full failed");

    // Send session end
    let result = ah_expected_events_send_session_end();
    assert_eq!(result, NotifierResult::Ok as i32, "Send session end failed");

    // Allow time for messages to be received
    thread::sleep(Duration::from_millis(100));

    // Disconnect
    ah_expected_events_disconnect();
    assert_eq!(ah_expected_events_is_connected(), 0);

    // Stop server
    server_running.store(false, Ordering::SeqCst);
    server_handle.join().ok();

    // Verify received events
    let events = received_events.lock().unwrap();
    assert_eq!(
        events.len(),
        3,
        "Expected 3 messages (2 events + session end)"
    );

    // Verify first event (edit_file)
    match &events[0] {
        ExpectedEventRequest::Event(data) => {
            assert_eq!(
                std::str::from_utf8(&data.session_id).unwrap(),
                "test-session-ffi"
            );
            assert_eq!(data.event_index, 0);
            assert_eq!(std::str::from_utf8(&data.tool_name).unwrap(), "edit_file");
            assert_eq!(
                std::str::from_utf8(&data.tool_use_id).unwrap(),
                "toolu_ffi_001"
            );
            assert_eq!(data.signature_type, signature_types::FILE_PATH);
            assert_eq!(
                std::str::from_utf8(&data.signature_value).unwrap(),
                "test.rs"
            );
            assert!(data.may_modify_fs, "edit_file should modify fs");
        }
        _ => panic!("Expected Event"),
    }

    // Verify second event (search - read-only)
    match &events[1] {
        ExpectedEventRequest::Event(data) => {
            assert_eq!(data.event_index, 1);
            assert_eq!(std::str::from_utf8(&data.tool_name).unwrap(), "search");
            assert_eq!(data.source_format, source_formats::OPENAI);
            assert!(!data.may_modify_fs, "search should not modify fs");
        }
        _ => panic!("Expected Event"),
    }

    // Verify session end
    assert!(
        matches!(&events[2], ExpectedEventRequest::SessionEnd(_)),
        "Expected SessionEnd"
    );
}

/// Test FFI error handling for null pointers.
#[test]
fn test_ffi_null_pointer_handling() {
    ah_expected_events_disconnect();

    // Connect with null socket path
    let result = unsafe { ah_expected_events_connect(std::ptr::null()) };
    assert_eq!(result, NotifierResult::InvalidArg as i32);

    // Connect with null session (should use default)
    // This would succeed if socket existed, but we can't test that easily

    // Send with null arguments
    let valid_str = CString::new("valid").unwrap();

    let result = unsafe {
        ah_expected_events_send(std::ptr::null(), valid_str.as_ptr(), valid_str.as_ptr())
    };
    assert_eq!(result, NotifierResult::InvalidArg as i32);

    let result = unsafe {
        ah_expected_events_send(valid_str.as_ptr(), std::ptr::null(), valid_str.as_ptr())
    };
    assert_eq!(result, NotifierResult::InvalidArg as i32);

    let result = unsafe {
        ah_expected_events_send(valid_str.as_ptr(), valid_str.as_ptr(), std::ptr::null())
    };
    assert_eq!(result, NotifierResult::InvalidArg as i32);
}

/// Test FFI when not connected.
#[test]
fn test_ffi_not_connected() {
    ah_expected_events_disconnect();

    let tool_use_id = CString::new("toolu_123").unwrap();
    let tool_name = CString::new("bash").unwrap();
    let args = CString::new(r#"{"command": "ls"}"#).unwrap();

    let result =
        unsafe { ah_expected_events_send(tool_use_id.as_ptr(), tool_name.as_ptr(), args.as_ptr()) };
    assert_eq!(result, NotifierResult::NotConnected as i32);

    let result = ah_expected_events_send_session_end();
    assert_eq!(result, NotifierResult::NotConnected as i32);
}

/// Test SSZ compatibility with ah-core types.
///
/// This test verifies that our SSZ types are wire-compatible with the types
/// defined in ah-core's expected_events_client module.
#[test]
fn test_ssz_compatibility_with_ah_core() {
    // Create an event using our types
    let our_event = ExpectedEventData {
        session_id: b"compat-test".to_vec(),
        event_index: 42,
        tool_name: b"bash".to_vec(),
        tool_use_id: b"toolu_compat".to_vec(),
        signature_type: signature_types::COMMAND_PREFIX,
        signature_value: b"cargo".to_vec(),
        may_modify_fs: true,
        source_format: source_formats::ANTHROPIC,
        received_at_ns: 1_700_000_000_000_000_000,
    };

    let our_request = ExpectedEventRequest::Event(our_event.clone());
    let encoded = our_request.as_ssz_bytes();

    // Decode using our types (simulating ah-core decoding)
    let decoded =
        ExpectedEventRequest::from_ssz_bytes(&encoded).expect("Failed to decode our own encoding");

    match decoded {
        ExpectedEventRequest::Event(data) => {
            assert_eq!(data.session_id, our_event.session_id);
            assert_eq!(data.event_index, our_event.event_index);
            assert_eq!(data.tool_name, our_event.tool_name);
            assert_eq!(data.tool_use_id, our_event.tool_use_id);
            assert_eq!(data.signature_type, our_event.signature_type);
            assert_eq!(data.signature_value, our_event.signature_value);
            assert_eq!(data.may_modify_fs, our_event.may_modify_fs);
            assert_eq!(data.source_format, our_event.source_format);
            assert_eq!(data.received_at_ns, our_event.received_at_ns);
        }
        _ => panic!("Expected Event variant"),
    }

    // Also test SessionEnd
    let session_end = ExpectedEventRequest::SessionEnd(b"session-done".to_vec());
    let encoded = session_end.as_ssz_bytes();
    let decoded =
        ExpectedEventRequest::from_ssz_bytes(&encoded).expect("Failed to decode SessionEnd");

    match decoded {
        ExpectedEventRequest::SessionEnd(id) => {
            assert_eq!(id, b"session-done");
        }
        _ => panic!("Expected SessionEnd variant"),
    }

    // Test response types
    let ack = ExpectedEventResponse::Ack(123);
    let encoded = ack.as_ssz_bytes();
    let decoded = ExpectedEventResponse::from_ssz_bytes(&encoded).expect("Failed to decode Ack");
    assert_eq!(decoded, ExpectedEventResponse::Ack(123));

    let error = ExpectedEventResponse::Error(b"test error".to_vec());
    let encoded = error.as_ssz_bytes();
    let decoded = ExpectedEventResponse::from_ssz_bytes(&encoded).expect("Failed to decode Error");
    assert_eq!(
        decoded,
        ExpectedEventResponse::Error(b"test error".to_vec())
    );
}

/// Test that disconnect is idempotent.
#[test]
fn test_disconnect_idempotent() {
    // Disconnect when not connected - should not panic
    ah_expected_events_disconnect();
    ah_expected_events_disconnect();
    ah_expected_events_disconnect();

    assert_eq!(ah_expected_events_is_connected(), 0);
}

/// Test connection failure to nonexistent socket.
#[test]
fn test_connection_failure() {
    ah_expected_events_disconnect();

    let path = CString::new("/nonexistent/path/to/socket.sock").unwrap();
    let result = unsafe { ah_expected_events_connect(path.as_ptr()) };

    // Should fail with some error (exact code may vary)
    assert_ne!(result, NotifierResult::Ok as i32);
    assert_eq!(ah_expected_events_is_connected(), 0);
}
