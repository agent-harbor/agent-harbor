// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use crate::types::*;
use url::Url;

#[derive(Debug)]
pub struct CodexAdapter;

impl CloudProviderAdapter for CodexAdapter {
    fn id(&self) -> &'static str {
        ID_CODEX
    }

    fn display_name(&self) -> &'static str {
        "OpenAI Codex (ChatGPT)"
    }

    fn supports_origin(&self, origin: &Url) -> bool {
        matches!(origin.domain(), Some(domain) if domain.contains("chatgpt.com") || domain.ends_with("openai.com"))
    }

    fn driver_config(&self, params: &ProviderParams) -> ProviderDriverConfig {
        ProviderDriverConfig {
            start_url: Url::parse("https://chatgpt.com/").expect("static url is valid"),
            payload: default_payload(self.id(), params),
        }
    }
}
