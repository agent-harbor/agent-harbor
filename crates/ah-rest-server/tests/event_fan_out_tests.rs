// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E tests for server-side session event fan-out.
//!
//! Validates that when a child session emits events, they are automatically
//! wrapped in SubAgent events and broadcast to the parent session's subscribers.
//!
//! These tests exercise `InMemorySessionStore` directly (no HTTP server needed),
//! making them fast and deterministic.
//!
//! @tag ah-rest-server event-fan-out

use std::collections::HashMap;
use std::time::Duration;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, RepoConfig, RepoMode, RuntimeConfig, RuntimeType, SessionEvent,
    SessionLogLevel, SessionToolStatus,
};
use ah_rest_server::models::{InMemorySessionStore, SessionStore};
use tokio::time::timeout;

/// Create a minimal task request for session creation.
fn sample_task_request(prompt: &str) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: Some("tenant-test".into()),
        project_id: Some("project-test".into()),
        prompt: prompt.to_string(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("Test Agent".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: ah_rest_api_contract::OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

/// Create a ToolUse event for testing.
fn make_tool_use_event(tool_name: &str, exec_id: &str) -> SessionEvent {
    SessionEvent::tool_use(
        tool_name.to_string(),
        r#"{"arg": "value"}"#.to_string(),
        exec_id.to_string(),
        SessionToolStatus::Started,
        chrono::Utc::now().timestamp_millis() as u64,
    )
}

/// Create a ContextFiles event for testing.
fn make_context_files_event(kind: &str, total_count: u32) -> SessionEvent {
    let files_json = r#"[{"path":"src/main.rs","contentHash":"abc123","reason":"requested"}]"#;
    SessionEvent::context_files(
        kind.to_string(),
        files_json.to_string(),
        total_count,
        chrono::Utc::now().timestamp_millis() as u64,
    )
}

/// Create a log event for testing.
fn make_log_event(message: &str) -> SessionEvent {
    SessionEvent::log(
        SessionLogLevel::Info,
        message.to_string(),
        None,
        chrono::Utc::now().timestamp_millis() as u64,
    )
}

// =============================================================================
// Test 1: Parent receives child events wrapped in SubAgent
// =============================================================================

/// When a child session emits a ToolUse event, the parent session's broadcast
/// subscriber should receive a SubAgent event wrapping that ToolUse. The child
/// session's own event list should contain the original ToolUse.
///
/// @tag ah-rest-server event-fan-out
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_event_fan_out_parent_receives_child_events() {
    let store = InMemorySessionStore::new();

    // Create parent and child sessions
    let parent_ids = store
        .create_session(&sample_task_request("parent session"))
        .await
        .expect("create parent");
    let parent_id = parent_ids.first().unwrap().clone();

    let child_ids = store
        .create_session(&sample_task_request("child session"))
        .await
        .expect("create child");
    let child_id = child_ids.first().unwrap().clone();

    // Register parent-child relationship
    store
        .register_parent_session(&child_id, &parent_id)
        .await
        .expect("register parent");

    // Subscribe to parent session events BEFORE emitting child events
    let mut parent_rx = store
        .subscribe_session_events(&parent_id)
        .await
        .expect("parent should have a broadcaster");

    // Push a ToolUse event to the child session
    let tool_event = make_tool_use_event("bash", "exec-001");
    store
        .add_session_event(&child_id, tool_event.clone())
        .await
        .expect("add child event");

    // Receive the SubAgent event on the parent's subscriber
    let received = timeout(Duration::from_secs(2), parent_rx.recv())
        .await
        .expect("should not time out waiting for parent event")
        .expect("should receive event on parent broadcast");

    // Verify it is a SubAgent event
    assert!(
        matches!(&received, SessionEvent::SubAgent(_)),
        "Parent should receive a SubAgent event, got: {:?}",
        received
    );

    // Verify the SubAgent event wraps the correct child session ID
    if let SessionEvent::SubAgent(ref sub) = received {
        let sub_agent_id = String::from_utf8_lossy(&sub.sub_agent_id);
        assert_eq!(
            sub_agent_id, child_id,
            "SubAgent event should reference the child session"
        );
        let parent_session_id = String::from_utf8_lossy(&sub.parent_session_id);
        assert_eq!(
            parent_session_id, parent_id,
            "SubAgent event should reference the parent session"
        );

        // Verify the inner event is the original ToolUse
        let inner_json = String::from_utf8_lossy(&sub.inner_event);
        let inner: SessionEvent =
            serde_json::from_str(&inner_json).expect("inner event should be valid JSON");
        assert!(
            matches!(&inner, SessionEvent::ToolUse(_)),
            "Inner event should be ToolUse, got: {:?}",
            inner
        );
    }

    // Verify the child session's own event list contains the original ToolUse
    let child_events = store.get_session_events(&child_id).await.expect("get child events");
    let has_tool_use = child_events.iter().any(|e| matches!(e, SessionEvent::ToolUse(_)));
    assert!(
        has_tool_use,
        "Child session should contain the original ToolUse event"
    );

    // Verify the parent session's event list contains the SubAgent event
    let parent_events = store.get_session_events(&parent_id).await.expect("get parent events");
    let has_sub_agent = parent_events.iter().any(|e| matches!(e, SessionEvent::SubAgent(_)));
    assert!(
        has_sub_agent,
        "Parent session's stored events should include the SubAgent event"
    );
}

// =============================================================================
// Test 2: SubAgent events are NOT re-wrapped (no infinite recursion)
// =============================================================================

/// When a child session emits a SubAgent event, it should NOT be forwarded to
/// the parent session. This prevents infinite recursion in deeply nested
/// parent-child hierarchies. The child's own event list should still contain it.
///
/// @tag ah-rest-server event-fan-out
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_event_fan_out_no_infinite_recursion() {
    let store = InMemorySessionStore::new();

    // Create parent and child sessions
    let parent_ids = store
        .create_session(&sample_task_request("parent session"))
        .await
        .expect("create parent");
    let parent_id = parent_ids.first().unwrap().clone();

    let child_ids = store
        .create_session(&sample_task_request("child session"))
        .await
        .expect("create child");
    let child_id = child_ids.first().unwrap().clone();

    // Register parent-child relationship
    store
        .register_parent_session(&child_id, &parent_id)
        .await
        .expect("register parent");

    // Subscribe to parent session events
    let mut parent_rx = store
        .subscribe_session_events(&parent_id)
        .await
        .expect("parent should have a broadcaster");

    // Push a SubAgent event to the child session (simulating a grandchild event)
    let sub_agent_event = SessionEvent::sub_agent(
        "grandchild-session".to_string(),
        child_id.clone(),
        r#"{"Log":{"level":"info","message":[103,114,97,110,100,99,104,105,108,100],"timestamp":1000}}"#.to_string(),
        chrono::Utc::now().timestamp_millis() as u64,
    );
    store
        .add_session_event(&child_id, sub_agent_event.clone())
        .await
        .expect("add SubAgent event to child");

    // The parent subscriber should NOT receive anything (recursion guard)
    let result = timeout(Duration::from_millis(300), parent_rx.recv()).await;
    assert!(
        result.is_err(),
        "Parent should NOT receive SubAgent events from child (recursion guard). Got: {:?}",
        result
    );

    // Verify the child's own event list DOES contain the SubAgent event
    let child_events = store.get_session_events(&child_id).await.expect("get child events");
    let has_sub_agent = child_events.iter().any(|e| matches!(e, SessionEvent::SubAgent(_)));
    assert!(
        has_sub_agent,
        "Child session should still store the SubAgent event locally"
    );

    // Verify the parent's event list does NOT contain any SubAgent event
    // (other than the initial Queued status events)
    let parent_events = store.get_session_events(&parent_id).await.expect("get parent events");
    let parent_sub_agents: Vec<_> = parent_events
        .iter()
        .filter(|e| matches!(e, SessionEvent::SubAgent(_)))
        .collect();
    assert!(
        parent_sub_agents.is_empty(),
        "Parent should have no SubAgent events when child emits SubAgent. Got: {:?}",
        parent_sub_agents
    );
}

// =============================================================================
// Test 3: Multiple children fan out to the same parent
// =============================================================================

/// When two children are registered to the same parent and both emit events,
/// the parent should receive SubAgent-wrapped events from both children.
///
/// @tag ah-rest-server event-fan-out
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_event_fan_out_multiple_children() {
    let store = InMemorySessionStore::new();

    // Create parent session
    let parent_ids = store
        .create_session(&sample_task_request("parent session"))
        .await
        .expect("create parent");
    let parent_id = parent_ids.first().unwrap().clone();

    // Create two child sessions
    let child1_ids = store
        .create_session(&sample_task_request("child 1"))
        .await
        .expect("create child 1");
    let child1_id = child1_ids.first().unwrap().clone();

    let child2_ids = store
        .create_session(&sample_task_request("child 2"))
        .await
        .expect("create child 2");
    let child2_id = child2_ids.first().unwrap().clone();

    // Register both children to the parent
    store
        .register_parent_session(&child1_id, &parent_id)
        .await
        .expect("register child 1");
    store
        .register_parent_session(&child2_id, &parent_id)
        .await
        .expect("register child 2");

    // Subscribe to parent session events
    let mut parent_rx = store
        .subscribe_session_events(&parent_id)
        .await
        .expect("parent should have a broadcaster");

    // Push events to child 1
    let event1 = make_log_event("child-1-hello");
    store.add_session_event(&child1_id, event1).await.expect("add child 1 event");

    // Push events to child 2
    let event2 = make_tool_use_event("read_file", "exec-002");
    store.add_session_event(&child2_id, event2).await.expect("add child 2 event");

    // Collect two SubAgent events from parent subscriber
    let mut received_sub_agent_ids = Vec::new();
    for _ in 0..2 {
        let received = timeout(Duration::from_secs(2), parent_rx.recv())
            .await
            .expect("should not time out")
            .expect("should receive event");

        if let SessionEvent::SubAgent(ref sub) = received {
            received_sub_agent_ids.push(String::from_utf8_lossy(&sub.sub_agent_id).to_string());
        } else {
            panic!(
                "Expected SubAgent event from parent subscriber, got: {:?}",
                received
            );
        }
    }

    // Verify we received events from both children
    assert!(
        received_sub_agent_ids.contains(&child1_id),
        "Parent should receive SubAgent event from child 1. Got IDs: {:?}",
        received_sub_agent_ids
    );
    assert!(
        received_sub_agent_ids.contains(&child2_id),
        "Parent should receive SubAgent event from child 2. Got IDs: {:?}",
        received_sub_agent_ids
    );

    // Verify parent's stored events contain SubAgent events from both children
    let parent_events = store.get_session_events(&parent_id).await.expect("get parent events");
    let stored_sub_agent_ids: Vec<String> = parent_events
        .iter()
        .filter_map(|e| {
            if let SessionEvent::SubAgent(sub) = e {
                Some(String::from_utf8_lossy(&sub.sub_agent_id).to_string())
            } else {
                None
            }
        })
        .collect();

    assert!(
        stored_sub_agent_ids.contains(&child1_id),
        "Parent stored events should include SubAgent from child 1"
    );
    assert!(
        stored_sub_agent_ids.contains(&child2_id),
        "Parent stored events should include SubAgent from child 2"
    );
}

// =============================================================================
// Test 4: ContextFiles event fans out from child to parent
// =============================================================================

/// When a child session emits a ContextFiles event, the parent session's broadcast
/// subscriber should receive a SubAgent event wrapping that ContextFiles event.
///
/// @tag ah-rest-server event-fan-out context-files
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_context_files_event_fan_out() {
    let store = InMemorySessionStore::new();

    // Create parent and child sessions
    let parent_ids = store
        .create_session(&sample_task_request("parent session"))
        .await
        .expect("create parent");
    let parent_id = parent_ids.first().unwrap().clone();

    let child_ids = store
        .create_session(&sample_task_request("child session"))
        .await
        .expect("create child");
    let child_id = child_ids.first().unwrap().clone();

    // Register parent-child relationship
    store
        .register_parent_session(&child_id, &parent_id)
        .await
        .expect("register parent");

    // Subscribe to parent session events BEFORE emitting child events
    let mut parent_rx = store
        .subscribe_session_events(&parent_id)
        .await
        .expect("parent should have a broadcaster");

    // Push a ContextFiles event to the child session
    let ctx_event = make_context_files_event("added", 5);
    store
        .add_session_event(&child_id, ctx_event.clone())
        .await
        .expect("add child context_files event");

    // Receive the SubAgent event on the parent's subscriber
    let received = timeout(Duration::from_secs(2), parent_rx.recv())
        .await
        .expect("should not time out waiting for parent event")
        .expect("should receive event on parent broadcast");

    // Verify it is a SubAgent event wrapping ContextFiles
    assert!(
        matches!(&received, SessionEvent::SubAgent(_)),
        "Parent should receive a SubAgent event, got: {:?}",
        received
    );

    if let SessionEvent::SubAgent(ref sub) = received {
        let sub_agent_id = String::from_utf8_lossy(&sub.sub_agent_id);
        assert_eq!(
            sub_agent_id, child_id,
            "SubAgent event should reference the child session"
        );

        // Verify the inner event is ContextFiles
        let inner_json = String::from_utf8_lossy(&sub.inner_event);
        let inner: SessionEvent =
            serde_json::from_str(&inner_json).expect("inner event should be valid JSON");
        assert!(
            matches!(&inner, SessionEvent::ContextFiles(_)),
            "Inner event should be ContextFiles, got: {:?}",
            inner
        );

        // Verify fields survived the wrapping
        if let SessionEvent::ContextFiles(ref cf) = inner {
            let kind = String::from_utf8_lossy(&cf.kind);
            assert_eq!(kind, "added");
            assert_eq!(cf.total_count, 5);
            let files = String::from_utf8_lossy(&cf.files);
            assert!(
                files.contains("src/main.rs"),
                "files should contain the file path, got: {}",
                files
            );
        }
    }

    // Verify the child session's own event list contains the original ContextFiles
    let child_events = store.get_session_events(&child_id).await.expect("get child events");
    let has_context_files = child_events.iter().any(|e| matches!(e, SessionEvent::ContextFiles(_)));
    assert!(
        has_context_files,
        "Child session should contain the original ContextFiles event"
    );

    // Verify the parent session's event list contains the SubAgent event
    let parent_events = store.get_session_events(&parent_id).await.expect("get parent events");
    let has_sub_agent = parent_events.iter().any(|e| matches!(e, SessionEvent::SubAgent(_)));
    assert!(
        has_sub_agent,
        "Parent session's stored events should include the SubAgent-wrapped ContextFiles event"
    );
}

// =============================================================================
// Test 5: ContextFiles event delivery via session store subscription
// =============================================================================

/// Push a ContextFiles event directly into a session and verify it appears
/// on the subscriber channel with correct fields. This tests the in-process
/// event delivery pipeline without needing HTTP or child-parent relationships.
///
/// @tag ah-rest-server event-fan-out context-files
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_context_files_event_delivery() {
    let store = InMemorySessionStore::new();

    // Create a session
    let session_ids = store
        .create_session(&sample_task_request("context files session"))
        .await
        .expect("create session");
    let session_id = session_ids.first().unwrap().clone();

    // Subscribe to session events
    let mut rx = store
        .subscribe_session_events(&session_id)
        .await
        .expect("session should have a broadcaster");

    // Push a ContextFiles event
    let ctx_event = make_context_files_event("snapshot", 3);
    store
        .add_session_event(&session_id, ctx_event.clone())
        .await
        .expect("add context_files event");

    // Receive the event on the subscriber
    let received = timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("should not time out waiting for event")
        .expect("should receive event on broadcast");

    // Verify it is a ContextFiles event with correct fields
    assert!(
        matches!(&received, SessionEvent::ContextFiles(_)),
        "Subscriber should receive a ContextFiles event, got: {:?}",
        received
    );

    if let SessionEvent::ContextFiles(ref cf) = received {
        let kind = String::from_utf8_lossy(&cf.kind);
        assert_eq!(kind, "snapshot", "Event kind should be 'snapshot'");
        assert_eq!(cf.total_count, 3, "Total count should be 3");

        let files = String::from_utf8_lossy(&cf.files);
        assert!(
            files.contains("src/main.rs"),
            "files should contain the file path, got: {}",
            files
        );
    }

    // Verify the stored events also contain the ContextFiles event
    let stored_events = store.get_session_events(&session_id).await.expect("get events");
    let stored_context_files: Vec<_> = stored_events
        .iter()
        .filter(|e| matches!(e, SessionEvent::ContextFiles(_)))
        .collect();
    assert_eq!(
        stored_context_files.len(),
        1,
        "Session should have exactly 1 ContextFiles event stored"
    );
}
