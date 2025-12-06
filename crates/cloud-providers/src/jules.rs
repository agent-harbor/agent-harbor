// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use crate::types::*;
use url::Url;

#[derive(Debug)]
pub struct GoogleJulesAdapter;

impl CloudProviderAdapter for GoogleJulesAdapter {
    fn id(&self) -> &'static str {
        ID_JULES
    }

    fn display_name(&self) -> &'static str {
        "Google Jules"
    }

    fn supports_origin(&self, origin: &Url) -> bool {
        matches!(origin.domain(), Some(domain) if domain.contains("jules.google") || domain.contains("ai.google"))
    }

    fn driver_config(&self, params: &ProviderParams) -> ProviderDriverConfig {
        ProviderDriverConfig {
            start_url: Url::parse("https://jules.google.com/").expect("static url is valid"),
            payload: default_payload(self.id(), params),
        }
    }
}
