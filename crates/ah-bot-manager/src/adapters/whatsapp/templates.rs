// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WhatsApp Cloud API template-message rendering.
//!
//! When the 24-hour session window has expired, the bot may only send
//! pre-approved *template messages* — fixed templates registered with
//! Meta in advance, with named parameters that the sender fills in at
//! call time.
//!
//! Per Meta's documentation
//! (<https://developers.facebook.com/docs/whatsapp/cloud-api/guides/send-message-templates>),
//! the outbound JSON for a template send looks like:
//!
//! ```json
//! {
//!   "messaging_product": "whatsapp",
//!   "to": "<E.164>",
//!   "type": "template",
//!   "template": {
//!     "name": "<template_name>",
//!     "language": {"code": "en_US"},
//!     "components": [
//!       {"type": "body", "parameters": [
//!         {"type": "text", "text": "<param1>"},
//!         {"type": "text", "text": "<param2>"}
//!       ]}
//!     ]
//!   }
//! }
//! ```
//!
//! M1 supports the canonical case: a single body component with N
//! text parameters in declaration order.  M2 will extend to
//! header / button components when the onboarding flow needs them.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// One template parameter.  M1 only supports `text` parameters; M2
/// extends to currency / date_time / image / document parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateParameter {
    /// Text body of the parameter — substituted into the corresponding
    /// `{{N}}` placeholder in the pre-approved template's body text.
    pub text: String,
}

impl TemplateParameter {
    /// Convenience: wrap a string as a text parameter.
    pub fn text(s: impl Into<String>) -> Self {
        Self { text: s.into() }
    }
}

/// A WhatsApp template-message invocation.  The template `name` and
/// `language_code` must match a template the operator pre-registered
/// in the WhatsApp Business Manager.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhatsAppTemplate {
    /// Pre-approved template name (`name` in the WhatsApp Business
    /// Manager — e.g. `"agent_reply_template"`).
    pub name: String,
    /// BCP 47 language tag of the template variant to send
    /// (e.g. `"en_US"`, `"es_MX"`).
    pub language_code: String,
    /// Body-component parameter list in declaration order.  Each
    /// substitutes into the corresponding `{{N}}` placeholder.
    pub parameters: Vec<TemplateParameter>,
}

impl WhatsAppTemplate {
    /// Convenience constructor — `name`, `language_code`, and a vector
    /// of plain-text parameters.
    pub fn new(
        name: impl Into<String>,
        language_code: impl Into<String>,
        parameters: Vec<TemplateParameter>,
    ) -> Self {
        Self {
            name: name.into(),
            language_code: language_code.into(),
            parameters,
        }
    }

    /// Render this template into the JSON body the Cloud API expects
    /// at `POST /v18.0/<phone_number_id>/messages`.
    ///
    /// `to` is the recipient's E.164 phone number (no leading `+`,
    /// per Meta's convention — the adapter's
    /// [`crate::adapters::whatsapp::client::WhatsAppApiClient::send_template_message`]
    /// canonicalises before calling this helper).
    pub fn render(&self, to: &str) -> Value {
        let components = if self.parameters.is_empty() {
            json!([])
        } else {
            json!([
                {
                    "type": "body",
                    "parameters": self.parameters.iter().map(|p| json!({
                        "type": "text",
                        "text": p.text,
                    })).collect::<Vec<_>>(),
                }
            ])
        };
        json!({
            "messaging_product": "whatsapp",
            "to": to,
            "type": "template",
            "template": {
                "name": self.name,
                "language": {"code": self.language_code},
                "components": components,
            }
        })
    }
}
