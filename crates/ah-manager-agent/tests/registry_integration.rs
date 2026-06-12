// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the [`ManagerAgentToolRegistry`] dispatcher.
//!
//! These tests don't touch the database -- they exercise the registry
//! invariants in isolation with a stub `EchoTool`.  Database-coupled
//! tests live in
//! `crates/ah-scheduled-tasks-tools/tests/manager_shim_integration.rs`.

use std::sync::Arc;

use ah_domain_types::scheduled_task::TenantId;
use ah_local_db::{Database, PoolConfig};
use ah_manager_agent::{ManagerAgentToolRegistry, Tool, ToolContext, ToolError};
use async_trait::async_trait;
use serde_json::json;
use tempfile::TempDir;

// ---------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------

/// Per-test on-disk sqlite database.  Never `:memory:` per the
/// project's database convention.
async fn fresh_db() -> (Database, TempDir) {
    let dir = tempfile::tempdir().expect("create tempdir");
    let path = dir.path().join("manager_agent_registry.sqlite");
    let url = format!("sqlite:{}", path.display());
    let db = Database::open(&url, &PoolConfig::default())
        .await
        .expect("open sqlite database");
    (db, dir)
}

/// Tool that returns its input back so dispatch routing can be
/// asserted by inspecting the response payload.
struct EchoTool {
    name: &'static str,
}

#[async_trait]
impl Tool for EchoTool {
    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        "echoes its input back"
    }

    fn input_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "additionalProperties": true,
        })
    }

    async fn execute(
        &self,
        input: serde_json::Value,
        _ctx: &ToolContext<'_>,
    ) -> Result<serde_json::Value, ToolError> {
        Ok(json!({
            "tool": self.name,
            "echo": input,
        }))
    }
}

// =====================================================================
// Test 1 -- dispatch routes by name
// =====================================================================

#[tokio::test]
async fn registry_dispatch_routes_by_name() {
    let (db, _dir) = fresh_db().await;
    let tenant: TenantId = "00000000-0000-0000-0000-00000000000a".into();

    let mut reg = ManagerAgentToolRegistry::new();
    reg.register(Box::new(EchoTool {
        name: "manager.test.alpha",
    }));
    reg.register(Box::new(EchoTool {
        name: "manager.test.beta",
    }));

    let ctx = ToolContext::new(&tenant, db.pool());

    let alpha = reg
        .dispatch("manager.test.alpha", json!({"k": "v_alpha"}), &ctx)
        .await
        .expect("dispatch alpha");
    assert_eq!(alpha["tool"], "manager.test.alpha");
    assert_eq!(alpha["echo"]["k"], "v_alpha");

    let beta = reg
        .dispatch("manager.test.beta", json!({"k": "v_beta"}), &ctx)
        .await
        .expect("dispatch beta");
    assert_eq!(beta["tool"], "manager.test.beta");
    assert_eq!(beta["echo"]["k"], "v_beta");
}

// =====================================================================
// Test 2 -- unknown tool name returns NotFound
// =====================================================================

#[tokio::test]
async fn registry_unknown_tool_returns_error() {
    let (db, _dir) = fresh_db().await;
    let tenant: TenantId = "00000000-0000-0000-0000-00000000000a".into();

    let mut reg = ManagerAgentToolRegistry::new();
    reg.register(Box::new(EchoTool {
        name: "manager.test.alpha",
    }));

    let ctx = ToolContext::new(&tenant, db.pool());
    let err = reg
        .dispatch("manager.test.unknown", json!({}), &ctx)
        .await
        .expect_err("unknown tool must error");
    match err {
        ToolError::NotFound { detail } => {
            assert!(
                detail.contains("manager.test.unknown"),
                "NotFound detail should mention the missing tool name; got {detail:?}"
            );
        }
        other => panic!("expected NotFound, got {other:?}"),
    }
}

// =====================================================================
// Test 3 -- descriptors lists all registered tools
// =====================================================================

#[tokio::test]
async fn registry_descriptors_lists_all_registered_tools() {
    let mut reg = ManagerAgentToolRegistry::new();
    reg.register(Box::new(EchoTool {
        name: "manager.test.a",
    }));
    reg.register(Box::new(EchoTool {
        name: "manager.test.b",
    }));

    let descriptors = reg.descriptors();
    assert_eq!(descriptors.len(), 2);
    let names: Vec<String> = descriptors.iter().map(|d| d.name.clone()).collect();
    assert!(names.contains(&"manager.test.a".to_string()));
    assert!(names.contains(&"manager.test.b".to_string()));

    // Each descriptor carries the tool's description + input schema.
    for desc in &descriptors {
        assert_eq!(desc.description, "echoes its input back");
        assert!(desc.input_schema.is_object());
        assert_eq!(desc.input_schema["type"], "object");
    }
}

// =====================================================================
// Test 4 -- context carries optional user + notification router
// =====================================================================

#[tokio::test]
async fn registry_context_carries_optional_fields() {
    let (db, _dir) = fresh_db().await;
    let tenant: TenantId = "00000000-0000-0000-0000-00000000000a".into();

    let mut reg = ManagerAgentToolRegistry::new();
    reg.register(Box::new(ContextProbeTool));

    let ctx = ToolContext::new(&tenant, db.pool()).with_user("alice@example.com");
    let out = reg
        .dispatch("manager.test.probe", json!({}), &ctx)
        .await
        .expect("dispatch probe");
    assert_eq!(out["user"], "alice@example.com");
    assert_eq!(out["tenant"], "00000000-0000-0000-0000-00000000000a");
    assert_eq!(out["has_router"], false);
}

/// Tool that reports back what it saw on the [`ToolContext`].
struct ContextProbeTool;

#[async_trait]
impl Tool for ContextProbeTool {
    fn name(&self) -> &str {
        "manager.test.probe"
    }

    fn description(&self) -> &str {
        "echoes ToolContext fields"
    }

    fn input_schema(&self) -> serde_json::Value {
        json!({"type": "object"})
    }

    async fn execute(
        &self,
        _input: serde_json::Value,
        ctx: &ToolContext<'_>,
    ) -> Result<serde_json::Value, ToolError> {
        Ok(json!({
            "user": ctx.user_id.unwrap_or(""),
            "tenant": ctx.tenant_id.clone(),
            "has_router": ctx.notification_router.is_some(),
        }))
    }
}

// =====================================================================
// Test 5 -- registry surfaces tool's internal errors verbatim
// =====================================================================

#[tokio::test]
async fn registry_propagates_tool_errors() {
    let (db, _dir) = fresh_db().await;
    let tenant: TenantId = "00000000-0000-0000-0000-00000000000a".into();

    let mut reg = ManagerAgentToolRegistry::new();
    reg.register(Box::new(BoomTool));

    let ctx = ToolContext::new(&tenant, db.pool());
    let err = reg
        .dispatch("manager.test.boom", json!({}), &ctx)
        .await
        .expect_err("BoomTool must error");
    match err {
        ToolError::Internal { detail } => assert_eq!(detail, "boom"),
        other => panic!("expected Internal, got {other:?}"),
    }
}

struct BoomTool;

#[async_trait]
impl Tool for BoomTool {
    fn name(&self) -> &str {
        "manager.test.boom"
    }

    fn description(&self) -> &str {
        "always returns Internal { detail = \"boom\" }"
    }

    fn input_schema(&self) -> serde_json::Value {
        json!({"type": "object"})
    }

    async fn execute(
        &self,
        _input: serde_json::Value,
        _ctx: &ToolContext<'_>,
    ) -> Result<serde_json::Value, ToolError> {
        Err(ToolError::Internal {
            detail: "boom".to_string(),
        })
    }
}

// Keep the unused-import lints quiet while still asserting the trait
// boundaries: `Arc<dyn NotificationRouter>` should be accepted by
// `with_notification_router`.  We construct one through a no-op test
// double to avoid wiring up the production sink registry.
#[tokio::test]
async fn registry_context_accepts_notification_router() {
    use ah_notification_routing::{NewNotification, Notification};
    use ah_notification_routing::{NotificationRouter, RouterError};

    struct NoopRouter;

    #[async_trait]
    impl NotificationRouter for NoopRouter {
        async fn publish(&self, _notif: NewNotification) -> Result<Notification, RouterError> {
            unreachable!("not invoked by this test")
        }

        async fn publish_and_await(
            &self,
            _notif: NewNotification,
        ) -> Result<ah_notification_routing::ResolvedNotification, RouterError> {
            unreachable!("not invoked by this test")
        }
    }

    let (db, _dir) = fresh_db().await;
    let tenant: TenantId = "00000000-0000-0000-0000-00000000000a".into();

    let router: Arc<dyn NotificationRouter> = Arc::new(NoopRouter);
    let ctx = ToolContext::new(&tenant, db.pool()).with_notification_router(&router);
    assert!(ctx.notification_router.is_some());
}
