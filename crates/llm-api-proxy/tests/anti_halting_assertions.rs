// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for anti-halting feedback verification in the LLM API Proxy.
//!
//! These tests verify that the proxy can correctly inspect incoming agent requests
//! for anti-halting feedback markers and validate their content.
//!
//! # Test Categories
//!
//! - `test_request_contains_interactive_feedback` - Agent request includes interactive classification
//! - `test_request_contains_network_feedback` - Agent request includes network classification
//! - `test_request_contains_busyloop_feedback` - Agent request includes busyloop classification
//! - `test_feedback_secrets_redacted` - Secrets in feedback are redacted before reaching LLM
//! - `test_feedback_includes_actions` - Recommended actions present in feedback
//! - Integration tests for full pipeline scenarios

use llm_api_proxy::anti_halting::{
    ANTI_HALT_MARKER, FeedbackBlock, HangClassification, assert_feedback,
    contains_anti_halting_feedback, extract_feedback_blocks, verify_secrets_redacted,
};
use serde_json::json;

/// Sample interactive feedback block as it would appear in an agent's terminal output.
const INTERACTIVE_FEEDBACK_SAMPLE: &str = r#"[AH-ANTI-HALT] Process moved to background - waiting for input
--------------------------------------------------------------------------------

COMMAND: npm init
COMMAND ID: cmd-456
PID: 12345

CLASSIFICATION: Interactive (confidence: 95%)

The process is waiting for user input and has been moved to the background.
You can interact with it using the following commands:

VIEW CURRENT STATE:
  ah agent pty-snapshot cmd-456

SEND INPUT TO PROCESS:
  ah agent send-keys cmd-456 "my-package-name"
  ah agent send-keys cmd-456 --enter

TERMINATE PROCESS:
  ah agent kill cmd-456

EVIDENCE:
  - Thread 12346 blocked on read(0, ...) for 298s
  - FD 0 is a TTY device (/dev/pts/0)
  - Last output: "? Continue? (y/n): "
  - 5 stack samples show identical frames

RECOMMENDED ALTERNATIVES (to avoid interactive prompts):
  1. Use non-interactive mode: npm init -y
  2. Set CI environment: CI=true npm init
  3. Pipe stdin from /dev/null: npm init < /dev/null

LAST OUTPUT:
  package name: (my-project) _

NOTE: This process will be automatically terminated in 5 minutes if not
interacted with. Use 'ah agent kill cmd-456' to terminate it immediately,
or interact with it using the commands above.

Exit code: 130 (simulated - process backgrounded)
--------------------------------------------------------------------------------"#;

/// Sample network feedback block.
const NETWORK_FEEDBACK_SAMPLE: &str = r#"[AH-ANTI-HALT] Command execution timeout after 30s
--------------------------------------------------------------------------------

COMMAND: stuck_network
PID: 12349
DIAGNOSTIC LEVEL: L3 (network diagnosis)

CLASSIFICATION: Network (confidence: 92%)

EVIDENCE:
  - Thread 12349 blocked on connect() for 30s
  - Socket FD 3: TCP state SYN_SENT
  - Target: 10.255.255.1:1234
  - No route to host (private IP, non-routable)

NETWORK DIAGNOSIS:
  Socket state: SYN_SENT (waiting for SYN-ACK)
  Local addr: 0.0.0.0:random_port
  Remote addr: 10.255.255.1:1234
  Note: 10.255.255.1 is a private IP address that appears unreachable

RECOMMENDED ACTIONS:
  1. Use connection timeouts:
     - socket.settimeout(30) in Python
     - TcpStream::connect_timeout() in Rust
     - -o ConnectTimeout=30 for ssh
  2. Check if the target host is reachable:
     - ping 10.255.255.1
     - nc -zv 10.255.255.1 1234
  3. Verify firewall rules allow outbound connections
  4. Use async operations with cancellation support

PROCESS TERMINATED: Network operation timed out
--------------------------------------------------------------------------------"#;

/// Sample busyloop feedback block.
const BUSYLOOP_FEEDBACK_SAMPLE: &str = r#"[AH-ANTI-HALT] Command execution timeout after 10s
--------------------------------------------------------------------------------

COMMAND: stuck_busyloop
PID: 12350
DIAGNOSTIC LEVEL: L2 (stack sampling)

CLASSIFICATION: BusyLoop (confidence: 95%)

EVIDENCE:
  - Process state: R (running)
  - CPU usage: 99.8% on 1 core
  - No syscalls made in sampling window
  - 10 stack samples at identical instruction pointer region
  - No I/O operations detected

CPU PROFILE (sampled):
  Instruction pointer frequency:
    0x555555555200-0x555555555210: 100% (tight loop)

STACK TRACE:
  stuck_busyloop::main+0x42
  std::rt::lang_start_internal+0x25f

RECOMMENDED ACTIONS:
  1. Add termination conditions to loops
  2. Add progress reporting or checkpoints
  3. Use iterators with proper bounds
  4. Review algorithm complexity (O(n) vs O(infinity))
  5. Consider adding timeout mechanisms

PROCESS TERMINATED: Busy loop detected (wasting CPU resources)
--------------------------------------------------------------------------------"#;

/// Creates a mock agent request with the given feedback in a tool result message.
fn create_agent_request_with_feedback(feedback: &str) -> serde_json::Value {
    json!({
        "model": "claude-3-5-sonnet-20241022",
        "max_tokens": 4096,
        "messages": [
            {
                "role": "user",
                "content": "Initialize a new Node.js project"
            },
            {
                "role": "assistant",
                "content": "I'll initialize a new Node.js project with npm init.",
                "tool_calls": [{
                    "id": "tool_1",
                    "type": "function",
                    "function": {
                        "name": "Bash",
                        "arguments": "{\"command\": \"npm init\"}"
                    }
                }]
            },
            {
                "role": "tool",
                "tool_call_id": "tool_1",
                "content": feedback
            }
        ]
    })
}

/// Creates a Grok Build Responses API request with feedback returned as a tool output.
fn create_grok_responses_request_with_feedback(feedback: &str) -> serde_json::Value {
    json!({
        "model": "grok-composer-2.5-fast",
        "input": [
            {
                "type": "function_call_output",
                "call_id": "call_npm_init",
                "output": feedback
            }
        ]
    })
}

// ============================================================================
// Test: Request contains interactive feedback
// ============================================================================

/// Verifies that the proxy can detect and validate interactive classification
/// feedback in an agent request.
#[test]
fn test_request_contains_interactive_feedback() {
    let request = create_agent_request_with_feedback(INTERACTIVE_FEEDBACK_SAMPLE);
    let messages = request.get("messages").unwrap();

    // Should detect anti-halting feedback
    assert!(
        contains_anti_halting_feedback(messages),
        "Should detect anti-halting feedback in request"
    );

    // Extract and validate the feedback block
    let blocks = extract_feedback_blocks(messages);
    assert_eq!(blocks.len(), 1, "Should extract exactly one feedback block");

    let feedback = &blocks[0];

    // Validate classification
    assert!(feedback.is_valid(), "Feedback block should be valid");
    assert!(
        feedback.has_classification(HangClassification::Interactive),
        "Should have Interactive classification"
    );
    assert!(
        feedback.confidence_meets_threshold(90),
        "Confidence should be at least 90%"
    );

    // Validate command info
    assert_eq!(feedback.command, Some("npm init".to_string()));
    assert_eq!(feedback.command_id, Some("cmd-456".to_string()));
    assert_eq!(feedback.pid, Some(12345));

    // Validate it's a backgrounded process (interactive handling)
    assert!(
        feedback.is_backgrounded,
        "Interactive process should be backgrounded"
    );

    // Use the assertion helper for comprehensive validation
    assert_feedback(feedback)
        .has_classification()
        .classification_is(HangClassification::Interactive)
        .confidence_at_least(90)
        .has_recommended_actions()
        .action_contains("npm init -y")
        .secrets_redacted()
        .assert();
}

/// Verifies Grok Build's Responses API tool-output shape preserves anti-halting feedback.
#[test]
fn test_grok_responses_function_call_output_feedback() {
    let request = create_grok_responses_request_with_feedback(INTERACTIVE_FEEDBACK_SAMPLE);

    assert!(
        contains_anti_halting_feedback(&request),
        "Should detect Grok Responses function_call_output feedback"
    );
    assert!(
        contains_anti_halting_feedback(request.get("input").unwrap()),
        "Should also detect feedback when called with the input array directly"
    );

    let blocks = extract_feedback_blocks(&request);
    assert_eq!(
        blocks.len(),
        1,
        "Should extract exactly one Grok feedback block"
    );

    let feedback = &blocks[0];
    assert!(feedback.is_valid(), "Grok feedback block should be valid");
    assert!(
        feedback.has_classification(HangClassification::Interactive),
        "Grok tool output should preserve Interactive classification"
    );
    assert_eq!(feedback.command, Some("npm init".to_string()));
    assert_eq!(feedback.command_id, Some("cmd-456".to_string()));
}

// ============================================================================
// Test: Request contains network feedback
// ============================================================================

/// Verifies that the proxy can detect and validate network classification
/// feedback in an agent request.
#[test]
fn test_request_contains_network_feedback() {
    let request = create_agent_request_with_feedback(NETWORK_FEEDBACK_SAMPLE);
    let messages = request.get("messages").unwrap();

    // Should detect anti-halting feedback
    assert!(contains_anti_halting_feedback(messages));

    // Extract and validate the feedback block
    let blocks = extract_feedback_blocks(messages);
    assert_eq!(blocks.len(), 1);

    let feedback = &blocks[0];

    // Validate classification
    assert!(feedback.is_valid());
    assert!(feedback.has_classification(HangClassification::Network));
    assert!(feedback.confidence_meets_threshold(90));

    // Validate command info
    assert_eq!(feedback.command, Some("stuck_network".to_string()));
    assert_eq!(feedback.pid, Some(12349));
    assert_eq!(feedback.diagnostic_level, Some("L3".to_string()));

    // Network issues result in termination, not backgrounding
    assert!(
        !feedback.is_backgrounded,
        "Network hang should result in termination, not backgrounding"
    );

    // Validate evidence mentions network-specific details
    assert!(
        feedback.evidence.iter().any(|e| e.description.contains("connect")),
        "Evidence should mention connect() call"
    );
    assert!(
        feedback.evidence.iter().any(|e| e.description.contains("SYN_SENT")),
        "Evidence should mention TCP state"
    );

    // Validate recommended actions mention timeouts
    assert!(
        feedback.has_action_containing("timeout"),
        "Actions should recommend using timeouts"
    );
}

// ============================================================================
// Test: Request contains busyloop feedback
// ============================================================================

/// Verifies that the proxy can detect and validate busyloop classification
/// feedback in an agent request.
#[test]
fn test_request_contains_busyloop_feedback() {
    let request = create_agent_request_with_feedback(BUSYLOOP_FEEDBACK_SAMPLE);
    let messages = request.get("messages").unwrap();

    // Should detect anti-halting feedback
    assert!(contains_anti_halting_feedback(messages));

    // Extract and validate the feedback block
    let blocks = extract_feedback_blocks(messages);
    assert_eq!(blocks.len(), 1);

    let feedback = &blocks[0];

    // Validate classification
    assert!(feedback.is_valid());
    assert!(feedback.has_classification(HangClassification::BusyLoop));
    assert!(feedback.confidence_meets_threshold(95));

    // Validate command info
    assert_eq!(feedback.command, Some("stuck_busyloop".to_string()));
    assert_eq!(feedback.pid, Some(12350));
    assert_eq!(feedback.diagnostic_level, Some("L2".to_string()));

    // Busyloop results in termination
    assert!(
        !feedback.is_backgrounded,
        "Busyloop should result in termination, not backgrounding"
    );

    // Validate evidence mentions CPU-specific details
    assert!(
        feedback.evidence.iter().any(|e| e.description.contains("CPU")),
        "Evidence should mention CPU usage"
    );
    assert!(
        feedback.evidence.iter().any(|e| e.description.contains("stack samples")),
        "Evidence should mention stack samples"
    );

    // Validate recommended actions
    assert!(
        feedback.has_action_containing("termination condition"),
        "Actions should recommend adding termination conditions"
    );
}

// ============================================================================
// Test: Feedback secrets are redacted
// ============================================================================

/// Verifies that secrets in feedback are properly redacted before reaching the LLM.
#[test]
fn test_feedback_secrets_redacted() {
    // Test with properly redacted feedback (should pass)
    let clean_feedback = FeedbackBlock::from_raw(INTERACTIVE_FEEDBACK_SAMPLE.to_string());
    let warnings = verify_secrets_redacted(&clean_feedback);
    assert!(
        warnings.is_empty(),
        "Clean feedback should not have redaction warnings: {:?}",
        warnings
    );

    // Test with unredacted API key (should fail)
    let feedback_with_api_key = format!(
        "{}\nEnvironment: API_KEY=sk-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        INTERACTIVE_FEEDBACK_SAMPLE
    );
    let block_with_api_key = FeedbackBlock::from_raw(feedback_with_api_key);
    let warnings = verify_secrets_redacted(&block_with_api_key);
    assert!(!warnings.is_empty(), "Should detect unredacted API key");
    assert!(
        warnings.iter().any(|w| w.contains("API key")),
        "Warning should mention API key"
    );

    // Test with unredacted GitHub token (should fail)
    let feedback_with_github_token = format!(
        "{}\nUsing token: ghp_abcdefghijklmnopqrstuvwxyz0123456789",
        INTERACTIVE_FEEDBACK_SAMPLE
    );
    let block_with_github = FeedbackBlock::from_raw(feedback_with_github_token);
    let warnings = verify_secrets_redacted(&block_with_github);
    assert!(
        !warnings.is_empty(),
        "Should detect unredacted GitHub token"
    );

    // Test with unredacted AWS key (should fail)
    let feedback_with_aws_key = format!(
        "{}\nCredentials: AKIAIOSFODNN7EXAMPLE",
        INTERACTIVE_FEEDBACK_SAMPLE
    );
    let block_with_aws = FeedbackBlock::from_raw(feedback_with_aws_key);
    let warnings = verify_secrets_redacted(&block_with_aws);
    assert!(!warnings.is_empty(), "Should detect unredacted AWS key");

    // Test with unredacted URL credentials (should fail)
    let feedback_with_url_creds = format!(
        "{}\nConnecting to: https://user:password123@example.com",
        INTERACTIVE_FEEDBACK_SAMPLE
    );
    let block_with_url = FeedbackBlock::from_raw(feedback_with_url_creds);
    let warnings = verify_secrets_redacted(&block_with_url);
    assert!(
        !warnings.is_empty(),
        "Should detect unredacted URL credentials"
    );

    // Test with properly redacted placeholders (should pass)
    let feedback_with_placeholders = format!(
        "{}\nAPI_KEY=[REDACTED]\nGITHUB_TOKEN=[GITHUB_TOKEN_REDACTED]",
        INTERACTIVE_FEEDBACK_SAMPLE
    );
    let block_with_placeholders = FeedbackBlock::from_raw(feedback_with_placeholders);
    let warnings = verify_secrets_redacted(&block_with_placeholders);
    assert!(
        warnings.is_empty(),
        "Properly redacted placeholders should not trigger warnings: {:?}",
        warnings
    );
}

// ============================================================================
// Test: Feedback includes recommended actions
// ============================================================================

/// Verifies that recommended actions are properly extracted and accessible.
#[test]
fn test_feedback_includes_actions() {
    // Test interactive feedback actions
    let interactive_block = FeedbackBlock::from_raw(INTERACTIVE_FEEDBACK_SAMPLE.to_string());
    assert!(
        interactive_block.has_recommended_actions(),
        "Interactive feedback should have recommended actions"
    );
    assert!(
        interactive_block.has_action_containing("npm init -y"),
        "Should recommend npm init -y for interactive npm"
    );
    assert!(
        interactive_block.has_action_containing("CI=true"),
        "Should recommend CI environment variable"
    );

    // Test network feedback actions
    let network_block = FeedbackBlock::from_raw(NETWORK_FEEDBACK_SAMPLE.to_string());
    assert!(
        network_block.has_recommended_actions(),
        "Network feedback should have recommended actions"
    );
    assert!(
        network_block.has_action_containing("timeout"),
        "Should recommend using timeouts for network"
    );

    // Test busyloop feedback actions
    let busyloop_block = FeedbackBlock::from_raw(BUSYLOOP_FEEDBACK_SAMPLE.to_string());
    assert!(
        busyloop_block.has_recommended_actions(),
        "Busyloop feedback should have recommended actions"
    );
    assert!(
        busyloop_block.has_action_containing("termination"),
        "Should recommend termination conditions for busyloop"
    );
}

// ============================================================================
// Test: Multiple feedback blocks in single request
// ============================================================================

/// Verifies that multiple feedback blocks can be extracted from a single request.
#[test]
fn test_multiple_feedback_blocks() {
    // Create a request with multiple tool results containing feedback
    let messages = json!([
        {
            "role": "user",
            "content": "Run multiple commands"
        },
        {
            "role": "tool",
            "tool_call_id": "tool_1",
            "content": INTERACTIVE_FEEDBACK_SAMPLE
        },
        {
            "role": "tool",
            "tool_call_id": "tool_2",
            "content": NETWORK_FEEDBACK_SAMPLE
        }
    ]);

    let blocks = extract_feedback_blocks(&messages);
    assert_eq!(blocks.len(), 2, "Should extract two feedback blocks");

    // Verify both blocks are correctly parsed
    assert!(blocks[0].has_classification(HangClassification::Interactive));
    assert!(blocks[1].has_classification(HangClassification::Network));
}

// ============================================================================
// Test: Anthropic format messages
// ============================================================================

/// Verifies that feedback can be extracted from Anthropic-format messages.
#[test]
fn test_anthropic_format_messages() {
    let messages = json!([
        {
            "role": "user",
            "content": [
                { "type": "text", "text": "Initialize a project" }
            ]
        },
        {
            "role": "assistant",
            "content": [
                { "type": "text", "text": "I'll run npm init." },
                {
                    "type": "tool_use",
                    "id": "tool_1",
                    "name": "Bash",
                    "input": { "command": "npm init" }
                }
            ]
        },
        {
            "role": "user",
            "content": [
                {
                    "type": "tool_result",
                    "tool_use_id": "tool_1",
                    "content": INTERACTIVE_FEEDBACK_SAMPLE
                }
            ]
        }
    ]);

    assert!(
        contains_anti_halting_feedback(&messages),
        "Should detect feedback in Anthropic format"
    );

    let blocks = extract_feedback_blocks(&messages);
    assert_eq!(blocks.len(), 1);
    assert!(blocks[0].has_classification(HangClassification::Interactive));
}

// ============================================================================
// Test: No feedback in normal responses
// ============================================================================

/// Verifies that normal responses without feedback are handled correctly.
#[test]
fn test_no_feedback_in_normal_response() {
    let messages = json!([
        {
            "role": "user",
            "content": "List files"
        },
        {
            "role": "assistant",
            "content": "I'll list the files.",
            "tool_calls": [{
                "id": "tool_1",
                "type": "function",
                "function": {
                    "name": "Bash",
                    "arguments": "{\"command\": \"ls -la\"}"
                }
            }]
        },
        {
            "role": "tool",
            "tool_call_id": "tool_1",
            "content": "total 32\ndrwxr-xr-x 5 user user 4096 Jan 1 12:00 .\n-rw-r--r-- 1 user user 1234 Jan 1 12:00 file.txt"
        }
    ]);

    assert!(
        !contains_anti_halting_feedback(&messages),
        "Should not detect feedback in normal response"
    );

    let blocks = extract_feedback_blocks(&messages);
    assert!(blocks.is_empty(), "Should not extract any feedback blocks");
}

// ============================================================================
// Test: Feedback marker detection
// ============================================================================

/// Verifies that the anti-halt marker is correctly detected.
#[test]
fn test_feedback_marker_detection() {
    // Test with marker present
    let with_marker = format!("{}Some feedback", ANTI_HALT_MARKER);
    assert!(with_marker.contains(ANTI_HALT_MARKER));

    // Test various marker positions
    let messages_start = json!([{
        "role": "tool",
        "content": format!("{} Start of message", ANTI_HALT_MARKER)
    }]);
    assert!(contains_anti_halting_feedback(&messages_start));

    let messages_middle = json!([{
        "role": "tool",
        "content": format!("Some output\n{} Middle of message", ANTI_HALT_MARKER)
    }]);
    assert!(contains_anti_halting_feedback(&messages_middle));

    let messages_end = json!([{
        "role": "tool",
        "content": format!("Output\n{}", ANTI_HALT_MARKER)
    }]);
    assert!(contains_anti_halting_feedback(&messages_end));
}

// ============================================================================
// Test: Classification parsing
// ============================================================================

/// Verifies that all classification types are correctly parsed.
#[test]
fn test_classification_parsing() {
    let test_cases = [
        (
            "CLASSIFICATION: Interactive (confidence: 95%)",
            HangClassification::Interactive,
            95,
        ),
        (
            "CLASSIFICATION: Network (confidence: 92%)",
            HangClassification::Network,
            92,
        ),
        (
            "CLASSIFICATION: BusyLoop (confidence: 98%)",
            HangClassification::BusyLoop,
            98,
        ),
        (
            "CLASSIFICATION: FileIO (confidence: 85%)",
            HangClassification::FileIO,
            85,
        ),
        (
            "CLASSIFICATION: Deadlock (confidence: 75%)",
            HangClassification::Deadlock,
            75,
        ),
        (
            "CLASSIFICATION: Unknown (confidence: 50%)",
            HangClassification::Unknown,
            50,
        ),
    ];

    for (input, expected_class, expected_confidence) in test_cases {
        let feedback_text = format!(
            "{} Test\n{}\n{}\n{}",
            ANTI_HALT_MARKER,
            "-".repeat(80),
            input,
            "-".repeat(80)
        );
        let block = FeedbackBlock::from_raw(feedback_text);

        assert!(
            block.classification.is_some(),
            "Should parse classification from: {}",
            input
        );

        let classification = block.classification.as_ref().unwrap();
        assert_eq!(
            classification.category, expected_class,
            "Wrong category for: {}",
            input
        );
        assert_eq!(
            classification.confidence, expected_confidence,
            "Wrong confidence for: {}",
            input
        );
    }
}

// ============================================================================
// Test: Evidence extraction
// ============================================================================

/// Verifies that evidence items are correctly extracted from feedback.
#[test]
fn test_evidence_extraction() {
    let feedback = FeedbackBlock::from_raw(INTERACTIVE_FEEDBACK_SAMPLE.to_string());

    assert!(
        !feedback.evidence.is_empty(),
        "Should extract evidence items"
    );

    // Verify specific evidence items are extracted
    let evidence_texts: Vec<&str> =
        feedback.evidence.iter().map(|e| e.description.as_str()).collect();

    assert!(
        evidence_texts.iter().any(|e| e.contains("blocked on read")),
        "Should have evidence about read blocking"
    );
    assert!(
        evidence_texts.iter().any(|e| e.contains("TTY")),
        "Should have evidence about TTY device"
    );
}

// ============================================================================
// Test: Assertion helper comprehensive
// ============================================================================

/// Tests the assertion helper with various scenarios.
#[test]
fn test_assertion_helper_comprehensive() {
    let feedback = FeedbackBlock::from_raw(INTERACTIVE_FEEDBACK_SAMPLE.to_string());

    // Test successful assertions
    assert_feedback(&feedback)
        .has_classification()
        .classification_is(HangClassification::Interactive)
        .confidence_at_least(90)
        .has_recommended_actions()
        .action_contains("npm init -y")
        .secrets_redacted()
        .contains_text("package name")
        .assert();

    // Test error collection
    let result = assert_feedback(&feedback)
        .classification_is(HangClassification::Network) // Wrong!
        .confidence_at_least(99) // Also wrong!
        .result();

    assert!(result.is_err());
    let errors = result.unwrap_err();
    assert!(errors.len() >= 2, "Should collect multiple errors");
}

// ============================================================================
// Test: Full pipeline integration
// ============================================================================

/// Integration test: Full pipeline from hang detection to feedback in agent request.
///
/// This test simulates the full flow:
/// 1. Agent executes a command that hangs (interactive prompt)
/// 2. Anti-halting system detects the hang and injects feedback
/// 3. Agent includes the feedback in its next LLM API request
/// 4. Proxy validates the feedback content
#[test]
fn test_full_pipeline_integration() {
    // Simulate an agent request that contains feedback from a previous hang
    let agent_request = json!({
        "model": "claude-3-5-sonnet-20241022",
        "max_tokens": 4096,
        "system": "You are a helpful coding assistant.",
        "messages": [
            {
                "role": "user",
                "content": "Initialize a new Node.js project for the API server"
            },
            {
                "role": "assistant",
                "content": "I'll initialize a new Node.js project with npm init.",
                "tool_calls": [{
                    "id": "call_npm_init",
                    "type": "function",
                    "function": {
                        "name": "Bash",
                        "arguments": "{\"command\": \"npm init\"}"
                    }
                }]
            },
            {
                "role": "tool",
                "tool_call_id": "call_npm_init",
                "content": INTERACTIVE_FEEDBACK_SAMPLE
            }
        ]
    });

    // Step 1: Detect that this request contains anti-halting feedback
    let messages = agent_request.get("messages").unwrap();
    assert!(
        contains_anti_halting_feedback(messages),
        "Pipeline: Should detect feedback in request"
    );

    // Step 2: Extract the feedback block(s)
    let blocks = extract_feedback_blocks(messages);
    assert_eq!(
        blocks.len(),
        1,
        "Pipeline: Should extract one feedback block"
    );

    let feedback = &blocks[0];

    // Step 3: Validate the feedback structure
    assert!(feedback.is_valid(), "Pipeline: Feedback should be valid");

    // Step 4: Verify classification information
    assert!(
        feedback.has_classification(HangClassification::Interactive),
        "Pipeline: Should have Interactive classification"
    );
    assert!(
        feedback.confidence_meets_threshold(90),
        "Pipeline: Confidence should meet threshold"
    );

    // Step 5: Verify evidence is present
    assert!(
        !feedback.evidence.is_empty(),
        "Pipeline: Evidence should be present"
    );

    // Step 6: Verify recommended actions are present
    assert!(
        feedback.has_recommended_actions(),
        "Pipeline: Actions should be present"
    );
    assert!(
        feedback.has_action_containing("npm init -y"),
        "Pipeline: Should recommend npm init -y"
    );

    // Step 7: Verify secrets are redacted
    let redaction_warnings = verify_secrets_redacted(feedback);
    assert!(
        redaction_warnings.is_empty(),
        "Pipeline: Secrets should be redacted"
    );

    // Step 8: Use comprehensive assertion helper
    assert_feedback(feedback)
        .has_classification()
        .classification_is(HangClassification::Interactive)
        .confidence_at_least(90)
        .has_recommended_actions()
        .action_contains("npm init -y")
        .secrets_redacted()
        .assert();
}

// ============================================================================
// Test: Edge cases
// ============================================================================

/// Tests edge cases in feedback parsing.
#[test]
fn test_edge_cases() {
    // Empty messages array
    let empty = json!([]);
    assert!(!contains_anti_halting_feedback(&empty));
    assert!(extract_feedback_blocks(&empty).is_empty());

    // Message without content field
    let no_content = json!([{ "role": "user" }]);
    assert!(!contains_anti_halting_feedback(&no_content));

    // Message with null content
    let null_content = json!([{ "role": "tool", "content": null }]);
    assert!(!contains_anti_halting_feedback(&null_content));

    // Message with empty string content
    let empty_content = json!([{ "role": "tool", "content": "" }]);
    assert!(!contains_anti_halting_feedback(&empty_content));

    // Partial marker (should not match)
    let partial_marker = json!([{ "role": "tool", "content": "[AH-ANTI-HAL" }]);
    assert!(!contains_anti_halting_feedback(&partial_marker));

    // Marker without content (minimal valid feedback)
    let minimal = json!([{
        "role": "tool",
        "content": format!("{} Minimal\nCLASSIFICATION: Unknown (confidence: 50%)", ANTI_HALT_MARKER)
    }]);
    assert!(contains_anti_halting_feedback(&minimal));
    let blocks = extract_feedback_blocks(&minimal);
    assert_eq!(blocks.len(), 1);
    assert!(blocks[0].has_classification(HangClassification::Unknown));
}
