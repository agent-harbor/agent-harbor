// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use chrono::Utc;
use cloud_automation_core::DriverEvent;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use tracing::warn;
use url::Url;

pub const ID_CODEX: &str = "cloud-codex";
pub const ID_COPILOT: &str = "cloud-copilot";
pub const ID_CURSOR: &str = "cloud-cursor";
pub const ID_JULES: &str = "cloud-jules";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderParams {
    pub workspace: Option<String>,
    pub instructions: Option<String>,
    pub task_id: Option<String>,
    pub extra: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderDriverConfig {
    pub start_url: Url,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "event")]
pub enum ProviderEvent {
    Stage {
        provider: String,
        stage: String,
        task_id: Option<String>,
        message: Option<String>,
        workspace: Option<String>,
    },
    Stream {
        provider: String,
        task_id: Option<String>,
        token: String,
    },
    Result {
        provider: String,
        task_id: Option<String>,
        ok: bool,
        workspace: Option<String>,
        error: Option<String>,
        result: Option<Value>,
    },
}

pub trait CloudProviderAdapter: Send + Sync {
    fn id(&self) -> &'static str;
    fn display_name(&self) -> &'static str;
    fn supports_origin(&self, origin: &Url) -> bool;
    fn driver_config(&self, params: &ProviderParams) -> ProviderDriverConfig;
    fn map_driver_event(&self, event: &DriverEvent) -> Option<ProviderEvent> {
        decode_provider_event(event, Some(self.id()))
    }
}

#[derive(Default)]
pub struct ProviderRegistry {
    pub(crate) adapters: Vec<Arc<dyn CloudProviderAdapter>>,
}

impl ProviderRegistry {
    pub fn with_defaults() -> Self {
        let mut registry = Self::default();
        registry.register(Arc::new(crate::CodexAdapter));
        registry.register(Arc::new(crate::CopilotAdapter));
        registry.register(Arc::new(crate::CursorClaudeAdapter));
        registry.register(Arc::new(crate::GoogleJulesAdapter));
        registry
    }

    pub fn register(&mut self, adapter: Arc<dyn CloudProviderAdapter>) {
        self.adapters.push(adapter);
    }

    pub fn detect(
        &self,
        selector: &cloud_automation_core::LoginSelector,
    ) -> Vec<Arc<dyn CloudProviderAdapter>> {
        self.adapters
            .iter()
            .filter(|adapter| adapter.supports_origin(&selector.origin))
            .cloned()
            .collect()
    }

    pub fn detect_one(
        &self,
        selector: &cloud_automation_core::LoginSelector,
    ) -> Option<Arc<dyn CloudProviderAdapter>> {
        let mut matches = self.detect(selector);
        if matches.len() > 1 {
            let ids: Vec<&str> = matches.iter().map(|a| a.id()).collect();
            warn!(
                origin = %selector.origin,
                ?ids,
                "multiple provider adapters matched origin; defaulting to first"
            );
        }
        matches.pop()
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn CloudProviderAdapter>> {
        self.adapters.iter().find(|adapter| adapter.id() == id).cloned()
    }
}

pub(crate) fn default_payload(provider: &str, params: &ProviderParams) -> Value {
    let mut payload = json!({
        "type": "task",
        "provider": provider,
        "taskId": params.task_id.clone().unwrap_or_else(|| format!("task-{}", Utc::now().timestamp_millis())),
        "workspace": params.workspace,
        "instructions": params.instructions,
    });

    if let Some(extra) = &params.extra {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("extra".into(), extra.clone());
        }
    }

    payload
}

pub(crate) fn decode_provider_custom(
    value: &Value,
    provider_id: Option<&str>,
) -> Option<ProviderEvent> {
    let obj = value.as_object()?;
    let provider = obj.get("provider").and_then(|v| v.as_str()).unwrap_or("unknown");

    if let Some(expected) = provider_id {
        if provider != expected {
            return None;
        }
    }

    let ty = obj.get("type")?.as_str()?;
    match ty {
        "provider" => Some(ProviderEvent::Stage {
            provider: provider.to_string(),
            stage: obj.get("stage").and_then(|v| v.as_str()).unwrap_or("unknown").to_string(),
            task_id: obj.get("taskId").and_then(|v| v.as_str()).map(String::from),
            message: obj.get("message").and_then(|v| v.as_str()).map(String::from),
            workspace: obj.get("workspace").and_then(|v| v.as_str()).map(String::from),
        }),
        "stream" => {
            let token = obj.get("token").and_then(|v| v.as_str()).unwrap_or_default().to_string();
            Some(ProviderEvent::Stream {
                provider: provider.to_string(),
                task_id: obj.get("taskId").and_then(|v| v.as_str()).map(String::from),
                token,
            })
        }
        "result" => Some(ProviderEvent::Result {
            provider: provider.to_string(),
            task_id: obj.get("taskId").and_then(|v| v.as_str()).map(String::from),
            ok: obj.get("ok").and_then(|v| v.as_bool()).unwrap_or(false),
            workspace: obj.get("workspace").and_then(|v| v.as_str()).map(String::from),
            error: obj.get("error").and_then(|v| v.as_str()).map(String::from),
            result: obj.get("result").cloned(),
        }),
        _ => None,
    }
}

pub fn decode_provider_event(
    event: &DriverEvent,
    provider_id: Option<&str>,
) -> Option<ProviderEvent> {
    match event {
        DriverEvent::Custom(value) => decode_provider_custom(value, provider_id),
        DriverEvent::Console { .. }
        | DriverEvent::Started { .. }
        | DriverEvent::Navigation { .. }
        | DriverEvent::Done { .. } => None,
    }
}
