// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use crate::types::*;
use url::Url;

#[derive(Debug)]
pub struct CopilotAdapter;

impl CloudProviderAdapter for CopilotAdapter {
    fn id(&self) -> &'static str {
        ID_COPILOT
    }

    fn display_name(&self) -> &'static str {
        "GitHub Copilot"
    }

    fn supports_origin(&self, origin: &Url) -> bool {
        matches!(origin.domain(), Some(domain) if domain.contains("github.com") || domain.contains("copilot.github.com") || domain.contains("copilot.new"))
    }

    fn driver_config(&self, params: &ProviderParams) -> ProviderDriverConfig {
        ProviderDriverConfig {
            start_url: Url::parse("https://github.com/copilot").expect("static url is valid"),
            payload: default_payload(self.id(), params),
        }
    }
}
