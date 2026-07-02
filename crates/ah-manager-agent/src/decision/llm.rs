// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The LLM boundary the decision framework talks to, and a scripted test
//! double.
//!
//! The Manager's model is the *only* non-deterministic seam in the framework.
//! Modelling it as a trait keeps that seam mockable: production wires a real
//! provider (or the ACP/loop-driver harness) behind [`ManagerLlm`], while tests
//! drive it with [`ScriptedManagerLlm`] — pre-scripted responses keyed to the
//! situation, exactly like the LLM API Proxy / mock-agent scenario mechanism
//! (`specs/Public/Scenario-Format.md`) that the higher-layer harnesses use.
//! No test in this initiative ever contacts a live provider.

use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;

use crate::decision::situation::ManagerSituation;

/// Errors from the Manager LLM boundary.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ManagerLlmError {
    /// The scripted double had no response scripted for the requested
    /// situation.
    #[error("no scripted response for situation {0:?}")]
    NoScriptedResponse(&'static str),
    /// A production provider failure.
    #[error("manager LLM error: {0}")]
    Provider(String),
}

/// The seam the framework calls to get the Manager's response to an assembled
/// prompt. Implementations are expected to send `prompt` to the model and
/// return the raw response text (which the framework then parses into a
/// [`ManagerAction`](crate::decision::ManagerAction)).
#[async_trait]
pub trait ManagerLlm: Send + Sync {
    /// Send the assembled prompt for `situation` and return the raw response
    /// text.
    async fn respond(
        &self,
        situation: ManagerSituation,
        prompt: &str,
    ) -> Result<String, ManagerLlmError>;
}

/// A deterministic [`ManagerLlm`] that replays scripted responses keyed by
/// situation.
///
/// This is the unit-layer analogue of a scenario file's `llmResponse` events:
/// a fixed, replayable script with no live provider. It also records every
/// prompt it was asked to respond to, so tests can assert on prompt assembly
/// (that the injected context actually reached the model).
#[derive(Default)]
pub struct ScriptedManagerLlm {
    responses: HashMap<ManagerSituation, String>,
    recorded_prompts: Mutex<Vec<(ManagerSituation, String)>>,
}

impl ScriptedManagerLlm {
    /// A scripted double with no responses yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Script the response for a situation (builder style).
    pub fn with(mut self, situation: ManagerSituation, response: impl Into<String>) -> Self {
        self.responses.insert(situation, response.into());
        self
    }

    /// The prompts this double was asked to respond to, in call order. Lets
    /// tests assert the injected context reached the model.
    pub fn recorded_prompts(&self) -> Vec<(ManagerSituation, String)> {
        self.recorded_prompts.lock().unwrap().clone()
    }
}

#[async_trait]
impl ManagerLlm for ScriptedManagerLlm {
    async fn respond(
        &self,
        situation: ManagerSituation,
        prompt: &str,
    ) -> Result<String, ManagerLlmError> {
        self.recorded_prompts.lock().unwrap().push((situation, prompt.to_string()));
        self.responses
            .get(&situation)
            .cloned()
            .ok_or(ManagerLlmError::NoScriptedResponse(
                situation.template_stem(),
            ))
    }
}

/// Blanket forwarding so a shared [`Arc`]-wrapped boundary satisfies
/// [`ManagerLlm`]. Lets callers keep a handle to a [`ScriptedManagerLlm`] (to
/// read its [`recorded_prompts`](ScriptedManagerLlm::recorded_prompts)) while
/// also handing an owning value to a framework that takes `L` by value.
#[async_trait]
impl<T: ManagerLlm + ?Sized> ManagerLlm for std::sync::Arc<T> {
    async fn respond(
        &self,
        situation: ManagerSituation,
        prompt: &str,
    ) -> Result<String, ManagerLlmError> {
        (**self).respond(situation, prompt).await
    }
}

/// A production [`ManagerLlm`] that speaks the OpenAI-style
/// `POST {base_url}/chat/completions` chat API and returns the assistant
/// message text.
///
/// This is the real invocation seam the Manager uses in production and in the
/// higher-layer end-to-end harnesses: pointed at a live provider it talks to
/// that provider; pointed at the **LLM API Proxy** (`crates/llm-api-proxy`,
/// `specs/Public/Scenario-Format.md`) it is driven by scripted `llmResponse`
/// events, which is how the deterministic end-to-end test drives the Manager
/// through a proxied LLM without contacting any live provider.
///
/// The framework only needs the raw assistant text back (it does its own
/// [`ManagerAction`](crate::decision::ManagerAction) parsing), so the request
/// is a single-user-message, non-streaming completion — the smallest surface
/// the proxy scenario mechanism recognises.
pub struct HttpManagerLlm {
    client: reqwest::Client,
    /// The base URL the `chat/completions` path is joined onto (e.g. the proxy
    /// base URL, or `https://api.openai.com/v1`).
    base_url: String,
    api_key: String,
    model: String,
}

impl HttpManagerLlm {
    /// Build an HTTP Manager LLM against `base_url` (trailing slash optional),
    /// authenticating with `api_key` and requesting `model`.
    pub fn new(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key: api_key.into(),
            model: model.into(),
        }
    }

    /// The fully-qualified chat-completions endpoint.
    fn endpoint(&self) -> String {
        format!("{}/chat/completions", self.base_url)
    }
}

#[async_trait]
impl ManagerLlm for HttpManagerLlm {
    async fn respond(
        &self,
        _situation: ManagerSituation,
        prompt: &str,
    ) -> Result<String, ManagerLlmError> {
        let body = serde_json::json!({
            "model": self.model,
            "stream": false,
            "messages": [
                { "role": "user", "content": prompt }
            ],
        });

        let resp = self
            .client
            .post(self.endpoint())
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .await
            .map_err(|e| ManagerLlmError::Provider(format!("request failed: {e}")))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(ManagerLlmError::Provider(format!(
                "provider returned {status}: {text}"
            )));
        }

        let value: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| ManagerLlmError::Provider(format!("decode failed: {e}")))?;

        extract_openai_message_text(&value).ok_or_else(|| {
            ManagerLlmError::Provider(format!("no assistant text in response: {value}"))
        })
    }
}

/// Extract the assistant message text from an OpenAI-style chat-completions
/// response body. Tolerates the `content` being either a plain string or the
/// array-of-parts form some providers/proxies emit.
fn extract_openai_message_text(value: &serde_json::Value) -> Option<String> {
    let content = value.get("choices")?.as_array()?.first()?.get("message")?.get("content")?;

    match content {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Array(parts) => {
            let joined = parts
                .iter()
                .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                .collect::<Vec<_>>()
                .join("");
            (!joined.is_empty()).then_some(joined)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn scripted_replays_and_records() {
        let llm = ScriptedManagerLlm::new()
            .with(ManagerSituation::HeartbeatDecision, "resp-a")
            .with(ManagerSituation::AnswerImplementerQuestion, "resp-b");

        let a = llm.respond(ManagerSituation::HeartbeatDecision, "prompt-1").await.unwrap();
        assert_eq!(a, "resp-a");

        let recorded = llm.recorded_prompts();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].1, "prompt-1");
    }

    #[tokio::test]
    async fn missing_script_errors() {
        let llm = ScriptedManagerLlm::new();
        let err = llm.respond(ManagerSituation::HeartbeatDecision, "p").await.unwrap_err();
        assert!(matches!(err, ManagerLlmError::NoScriptedResponse(_)));
    }

    #[test]
    fn extracts_string_content() {
        let v = serde_json::json!({
            "choices": [ { "message": { "role": "assistant", "content": "hello" } } ]
        });
        assert_eq!(extract_openai_message_text(&v).as_deref(), Some("hello"));
    }

    #[test]
    fn extracts_array_content_parts() {
        let v = serde_json::json!({
            "choices": [ { "message": { "content": [
                { "type": "text", "text": "part-a " },
                { "type": "text", "text": "part-b" }
            ] } } ]
        });
        assert_eq!(
            extract_openai_message_text(&v).as_deref(),
            Some("part-a part-b")
        );
    }

    #[test]
    fn missing_content_yields_none() {
        let v = serde_json::json!({ "choices": [] });
        assert!(extract_openai_message_text(&v).is_none());
    }

    #[test]
    fn http_endpoint_trims_trailing_slash() {
        let llm = HttpManagerLlm::new("http://127.0.0.1:9/v1/", "k", "m");
        assert_eq!(llm.endpoint(), "http://127.0.0.1:9/v1/chat/completions");
    }
}
