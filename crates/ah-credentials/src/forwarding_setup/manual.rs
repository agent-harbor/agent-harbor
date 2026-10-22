// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Manual forwarding recipes (`specs/Email-Login-Link-Forwarding.md` § 6,
//! "Manual forwarding with a copyable address and sender filter";
//! Credential-Automation M23 part T2C).
//!
//! `ah credentials email-forwarding setup --mode manual` prints, after the
//! login address, the provider's settings page and the steps that create a
//! rule forwarding only the login sender's mail, in that provider's words.
//! Each provider module builds its recipe from the label table its playbook
//! drives (`GmailUiLocators`, `OutlookUiLocators`, `YahooUiLocators`,
//! `FastmailUiLocators`, `ProtonUiLocators`) and from the values the playbook
//! types, so a label the live verification corrects is corrected in the
//! playbook and in the recipe at once. [`manual_recipe`] picks the provider's
//! recipe, or the generic one for a provider without a playbook (`other`).
//!
//! A recipe never contains the login address: the steps say "the forwarding
//! address above", because the address is printed once, on its own line.

use serde::Serialize;

use super::provider::MailProvider;

/// The step every recipe ends with.
pub const DO_NOT_FORWARD_ALL: &str = "Do not forward all mail to this address.";

/// The provider id of the generic recipe.
pub const OTHER_PROVIDER_ID: &str = "other";

/// One provider's manual forwarding recipe (module documentation). It
/// serializes as the `filter` object of `setup --mode manual --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManualRecipe {
    /// The `--provider` id (`gmail`, …, `other`).
    pub provider: String,
    /// The sender domains the rule must match, and only those.
    pub sender_domains: Vec<String>,
    /// The provider's page where the rule is created (`None` for `other`).
    pub settings_url: Option<String>,
    /// The steps, in order; the last is [`DO_NOT_FORWARD_ALL`].
    pub steps: Vec<String>,
    /// The rule's condition, in the provider's terms
    /// (`from:(mail.anthropic.com)`, `Sender address includes
    /// @mail.anthropic.com`, …).
    pub filter_text: String,
    /// The rule's action, in the provider's terms (`Forward it to`,
    /// `Redirect to`, …).
    pub action_text: String,
}

impl ManualRecipe {
    /// A recipe whose steps end with [`DO_NOT_FORWARD_ALL`].
    pub(crate) fn new(
        provider: &str,
        sender_domains: &[String],
        settings_url: Option<String>,
        mut steps: Vec<String>,
        filter_text: String,
        action_text: String,
    ) -> Self {
        steps.push(DO_NOT_FORWARD_ALL.to_string());
        Self {
            provider: provider.to_string(),
            sender_domains: sender_domains.to_vec(),
            settings_url,
            steps,
            filter_text,
            action_text,
        }
    }

    /// The recipe as the lines `setup --mode manual` prints after the
    /// address.
    pub fn render(&self) -> String {
        let mut text = format!(
            "Create a rule that forwards only the login mail from {} to the forwarding address \
             above:\n",
            self.sender_domains.join(", ")
        );
        if let Some(url) = &self.settings_url {
            text.push_str(&format!("  Settings page: {url}\n"));
        }
        text.push_str(&format!("  Condition: {}\n", self.filter_text));
        text.push_str(&format!("  Action: {}\n", self.action_text));
        for (index, step) in self.steps.iter().enumerate() {
            text.push_str(&format!("  {}. {step}\n", index + 1));
        }
        text
    }
}

/// The `@domain` sender-address substrings a rule matches (the leading `@`
/// keeps `x@notmail.example` out), as the rule-only playbooks type them.
pub(crate) fn at_domains(domains: &[String]) -> Vec<String> {
    super::scope::sender_contains_values(domains)
}

/// The recipe of `provider`, or the generic one when `None` (`--provider
/// other`, the default).
pub fn manual_recipe(provider: Option<MailProvider>, sender_domains: &[String]) -> ManualRecipe {
    match provider {
        Some(provider @ (MailProvider::ConsumerGmail | MailProvider::GoogleWorkspace)) => {
            super::gmail::manual_recipe(provider, sender_domains)
        }
        Some(MailProvider::OutlookM365) => super::outlook::manual_recipe(sender_domains),
        Some(MailProvider::YahooMail) => super::yahoo::manual_recipe(sender_domains),
        Some(MailProvider::Fastmail) => super::fastmail::manual_recipe(sender_domains),
        Some(MailProvider::ProtonMail) => super::proton::manual_recipe(sender_domains),
        None => generic_recipe(sender_domains),
    }
}

/// The recipe for a provider without a playbook: a rule "sender contains
/// `@domain`" that redirects (or forwards) the original message.
pub fn generic_recipe(sender_domains: &[String]) -> ManualRecipe {
    let values = at_domains(sender_domains);
    let filter_text = format!("sender contains {}", values.join(" or "));
    ManualRecipe::new(
        OTHER_PROVIDER_ID,
        sender_domains,
        None,
        vec![
            "In your mail provider's settings, create a rule (filter) for incoming mail."
                .to_string(),
            format!(
                "Give it one condition per sender domain, matching when any of them matches: \
                 {filter_text}. Add no other condition."
            ),
            "As its action, redirect the original message to the forwarding address above, or \
             forward it unchanged (not as an attachment); redirect keeps the sender's DKIM \
             signature, which Agent Harbor checks."
                .to_string(),
            "Leave forwarding of all mail (a mailbox-wide forwarding setting) off.".to_string(),
        ],
        filter_text,
        "redirect (or forward) the original message to the forwarding address".to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn domains(list: &[&str]) -> Vec<String> {
        list.iter().map(|d| d.to_string()).collect()
    }

    /// Every recipe names every domain, never an address, and ends with the
    /// warning against forwarding all mail.
    #[test]
    fn every_recipe_names_each_domain_and_ends_with_the_warning() {
        let two = domains(&["mail.anthropic.com", "tm.openai.com"]);
        let providers = MailProvider::ALL.iter().copied().map(Some).chain([None]);
        for provider in providers {
            let recipe = manual_recipe(provider, &two);
            assert_eq!(
                recipe.steps.last().map(String::as_str),
                Some(DO_NOT_FORWARD_ALL)
            );
            for domain in &two {
                assert!(recipe.filter_text.contains(domain.as_str()), "{recipe:?}");
            }
            assert!(!recipe.render().contains("login-"), "{recipe:?}");
            assert_eq!(recipe.sender_domains, two);
        }
        let other = manual_recipe(None, &domains(&["mail.anthropic.com"]));
        assert_eq!(other.provider, "other");
        assert_eq!(other.filter_text, "sender contains @mail.anthropic.com");
        assert!(other.settings_url.is_none());
        let json = serde_json::to_value(&other).expect("json");
        for key in [
            "provider",
            "senderDomains",
            "filterText",
            "actionText",
            "steps",
            "settingsUrl",
        ] {
            assert!(json.get(key).is_some(), "{key}");
        }
    }
}
