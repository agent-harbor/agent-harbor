// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use crate::types::*;
use url::Url;

#[derive(Debug)]
pub struct CursorClaudeAdapter;

impl CloudProviderAdapter for CursorClaudeAdapter {
    fn id(&self) -> &'static str {
        ID_CURSOR
    }

    fn display_name(&self) -> &'static str {
        "Cursor (Claude)"
    }

    fn supports_origin(&self, origin: &Url) -> bool {
        matches!(origin.domain(), Some(domain) if domain.contains("cursor.sh") || domain.contains("claude.ai"))
    }

    fn driver_config(&self, params: &ProviderParams) -> ProviderDriverConfig {
        ProviderDriverConfig {
            start_url: Url::parse("https://cursor.sh/").expect("static url is valid"),
            payload: default_payload(self.id(), params),
        }
    }
}
