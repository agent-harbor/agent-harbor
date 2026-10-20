// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The provider's forwarding state and the scope gate that ends every
//! playbook (`specs/Email-Login-Link-Forwarding.md` § 3 "Mandatory Scope &
//! Delivery Verification Gate" and § 4 "Scope and delivery verification
//! step").
//!
//! Every playbook reads the provider's settings into one provider-neutral
//! [`ForwardingState`]; [`verify_scope`] decides on that alone, so the gate is
//! the same code for every provider.

/// A forwarding address registered at the provider.
#[derive(Clone, PartialEq, Eq)]
pub struct ForwardingAddress {
    /// The address (lowercased).
    pub email: String,
    /// Whether the destination confirmed it.
    pub confirmed: bool,
}

/// Mailbox-wide ("forward a copy of all incoming mail") forwarding.
#[derive(Clone, PartialEq, Eq)]
pub enum GlobalForwarding {
    /// Off.
    Disabled,
    /// On, to `to` (lowercased).
    Enabled {
        /// The destination.
        to: String,
    },
}

/// A provider rule or filter that forwards mail.
#[derive(Clone, PartialEq, Eq)]
pub struct ForwardingFilter {
    /// The sender criterion as the provider stores it (`from:` in Gmail,
    /// `senderContains` in Graph), if the rule has one.
    pub from: Option<String>,
    /// The forwarding destination (lowercased), if the rule forwards.
    pub forward_to: Option<String>,
}

/// What a playbook read from the provider's settings.
#[derive(Clone, PartialEq, Eq)]
pub struct ForwardingState {
    /// The registered forwarding addresses.
    pub addresses: Vec<ForwardingAddress>,
    /// Mailbox-wide forwarding.
    pub global: GlobalForwarding,
    /// The rules that forward (rules that do not forward may be omitted).
    pub filters: Vec<ForwardingFilter>,
}

impl std::fmt::Debug for ForwardingState {
    // Addresses include the inbound address, a bearer routing secret: print
    // shape only.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ForwardingState")
            .field("addresses", &self.addresses.len())
            .field(
                "confirmed",
                &self.addresses.iter().filter(|a| a.confirmed).count(),
            )
            .field(
                "global_forwarding",
                &!matches!(self.global, GlobalForwarding::Disabled),
            )
            .field("filters", &self.filters.len())
            .finish()
    }
}

impl ForwardingState {
    /// An empty state (nothing registered, nothing forwarding).
    pub fn empty() -> Self {
        Self {
            addresses: Vec::new(),
            global: GlobalForwarding::Disabled,
            filters: Vec::new(),
        }
    }

    /// The registered address `email`, if any.
    pub fn address(&self, email: &str) -> Option<&ForwardingAddress> {
        self.addresses.iter().find(|a| a.email.eq_ignore_ascii_case(email))
    }

    /// Whether `email` is a confirmed forwarding address.
    pub fn is_confirmed(&self, email: &str) -> bool {
        self.address(email).is_some_and(|a| a.confirmed)
    }

    /// Whether global forwarding targets `email`.
    pub fn global_forwards_to(&self, email: &str) -> bool {
        matches!(&self.global, GlobalForwarding::Enabled { to } if to.eq_ignore_ascii_case(email))
    }

    /// The filters that forward to `email`.
    pub fn filters_to<'a>(&'a self, email: &'a str) -> impl Iterator<Item = &'a ForwardingFilter> {
        self.filters
            .iter()
            .filter(move |f| f.forward_to.as_deref().is_some_and(|t| t.eq_ignore_ascii_case(email)))
    }

    /// Whether a sender-scoped filter forwards to `email`.
    pub fn has_scoped_filter(&self, email: &str, allowed_domains: &[String]) -> bool {
        self.filters_to(email).any(|f| filter_is_sender_scoped(f, allowed_domains))
    }
}

/// The members of a sender criterion, or `None` when it is not a plain list
/// of sender terms. Accepted: `a`, `a OR b`, `{a b}`, `(a OR b)`, `a | b`.
/// Anything with a negation, a quote, an operator such as `to:` or a nested
/// group is refused, because its meaning is no longer "mail from these".
pub fn sender_criterion_members(criterion: &str) -> Option<Vec<String>> {
    let mut text = criterion.trim();
    for (open, close) in [('{', '}'), ('(', ')')] {
        if let Some(inner) = text.strip_prefix(open).and_then(|t| t.strip_suffix(close)) {
            text = inner.trim();
            break;
        }
    }
    // A hyphen is legal inside a domain label; only a leading `-` (a
    // negation) is refused, per token below.
    if text.is_empty() || text.contains(['{', '}', '(', ')', '"', '\'', ':', '!']) {
        return None;
    }
    let members: Vec<String> = text
        .split(|c: char| c.is_whitespace() || c == '|' || c == ',')
        .filter(|t| !t.is_empty() && *t != "OR")
        .map(|t| t.to_ascii_lowercase())
        .collect();
    if members.is_empty() || members.iter().any(|m| m.starts_with('-')) {
        return None;
    }
    Some(members)
}

/// The domain a sender term names: `d`, `@d` or `*@d`.
fn term_domain(term: &str) -> Option<&str> {
    let domain = term.strip_prefix("*@").or_else(|| term.strip_prefix('@')).unwrap_or(term);
    (!domain.is_empty() && !domain.contains(['@', '*'])).then_some(domain)
}

/// Whether `filter` forwards only mail from `allowed_domains`.
pub fn filter_is_sender_scoped(filter: &ForwardingFilter, allowed_domains: &[String]) -> bool {
    let Some(members) = filter.from.as_deref().and_then(sender_criterion_members) else {
        return false;
    };
    members.iter().all(|term| {
        term_domain(term)
            .is_some_and(|d| allowed_domains.iter().any(|allowed| allowed.eq_ignore_ascii_case(d)))
    })
}

/// The sender criterion a playbook writes for `domains` (`a OR b`).
pub fn sender_criterion(domains: &[String]) -> String {
    domains.join(" OR ")
}

/// Why the gate failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeViolation {
    /// The inbound address is not a confirmed forwarding address.
    InboundNotConfirmed,
    /// Global forwarding targets the inbound address.
    GlobalForwardingToInbound,
    /// No filter forwards to the inbound address.
    NoFilterForwardsToInbound,
    /// A filter forwards to the inbound address without being sender-scoped;
    /// `from` is its sender criterion (not secret).
    FilterNotSenderScoped {
        /// The criterion, if any.
        from: Option<String>,
    },
    /// The delivery probe failed.
    DeliveryProbeFailed(String),
}

impl ScopeViolation {
    /// The stable code used in reports.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InboundNotConfirmed => "inbound-not-confirmed",
            Self::GlobalForwardingToInbound => "global-forwarding-to-inbound",
            Self::NoFilterForwardsToInbound => "no-filter-forwards-to-inbound",
            Self::FilterNotSenderScoped { .. } => "filter-not-sender-scoped",
            Self::DeliveryProbeFailed(_) => "delivery-probe-failed",
        }
    }
}

impl std::fmt::Display for ScopeViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FilterNotSenderScoped { from: Some(from) } => {
                write!(f, "{} (from: {from})", self.code())
            }
            Self::DeliveryProbeFailed(why) => write!(f, "{} ({why})", self.code()),
            _ => f.write_str(self.code()),
        }
    }
}

/// What a passed gate established.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeReport {
    /// How many sender-scoped filters forward to the inbound address.
    pub scoped_filters: usize,
    /// Global forwarding is on to another address (the operator's own
    /// configuration, left unchanged; spec Decision "forward-all to another
    /// address").
    pub global_forwarding_elsewhere: bool,
    /// Whether a delivery probe ran and passed.
    pub delivery_probed: bool,
}

/// The scope gate (module documentation): every violation, or the report.
pub fn verify_scope(
    state: &ForwardingState,
    inbound: &str,
    allowed_domains: &[String],
) -> Result<ScopeReport, Vec<ScopeViolation>> {
    let mut violations = Vec::new();
    if !state.is_confirmed(inbound) {
        violations.push(ScopeViolation::InboundNotConfirmed);
    }
    if state.global_forwards_to(inbound) {
        violations.push(ScopeViolation::GlobalForwardingToInbound);
    }
    let mut scoped = 0;
    let mut any = false;
    for filter in state.filters_to(inbound) {
        any = true;
        if filter_is_sender_scoped(filter, allowed_domains) {
            scoped += 1;
        } else {
            violations.push(ScopeViolation::FilterNotSenderScoped {
                from: filter.from.clone(),
            });
        }
    }
    if !any {
        violations.push(ScopeViolation::NoFilterForwardsToInbound);
    }
    if !violations.is_empty() {
        return Err(violations);
    }
    Ok(ScopeReport {
        scoped_filters: scoped,
        global_forwarding_elsewhere: matches!(state.global, GlobalForwarding::Enabled { .. }),
        delivery_probed: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const INBOUND: &str = "owner.login-abc@mail.example.test";

    fn domains() -> Vec<String> {
        vec!["mail.anthropic.com".to_string()]
    }

    fn state(global: GlobalForwarding, filters: Vec<(Option<&str>, &str)>) -> ForwardingState {
        ForwardingState {
            addresses: vec![ForwardingAddress {
                email: INBOUND.to_string(),
                confirmed: true,
            }],
            global,
            filters: filters
                .into_iter()
                .map(|(from, to)| ForwardingFilter {
                    from: from.map(str::to_string),
                    forward_to: Some(to.to_string()),
                })
                .collect(),
        }
    }

    #[test]
    fn sender_criteria_are_parsed_strictly() {
        assert_eq!(
            sender_criterion_members("mail.anthropic.com OR @openai.com"),
            Some(vec!["mail.anthropic.com".into(), "@openai.com".into()])
        );
        assert_eq!(
            sender_criterion_members("{a.example b.example}"),
            Some(vec!["a.example".into(), "b.example".into()])
        );
        assert_eq!(
            sender_criterion_members("mail-x.example.org"),
            Some(vec!["mail-x.example.org".into()])
        );
        for refused in [
            "",
            "-mail.anthropic.com",
            "to:me",
            "\"a b\"",
            "{a (b)}",
            "a !b",
        ] {
            assert_eq!(sender_criterion_members(refused), None, "{refused:?}");
        }
    }

    #[test]
    fn the_gate_passes_only_a_sender_scoped_rule() {
        let ok = state(
            GlobalForwarding::Disabled,
            vec![(Some("mail.anthropic.com"), INBOUND)],
        );
        assert_eq!(
            verify_scope(&ok, INBOUND, &domains()),
            Ok(ScopeReport {
                scoped_filters: 1,
                global_forwarding_elsewhere: false,
                delivery_probed: false
            })
        );

        let elsewhere = state(
            GlobalForwarding::Enabled {
                to: "backup@example.org".into(),
            },
            vec![(Some("*@mail.anthropic.com"), INBOUND)],
        );
        assert!(
            verify_scope(&elsewhere, INBOUND, &domains())
                .unwrap()
                .global_forwarding_elsewhere
        );

        let global = state(
            GlobalForwarding::Enabled { to: INBOUND.into() },
            vec![(Some("mail.anthropic.com"), INBOUND)],
        );
        assert_eq!(
            verify_scope(&global, INBOUND, &domains()),
            Err(vec![ScopeViolation::GlobalForwardingToInbound])
        );

        for unscoped in [
            None,
            Some("anthropic.com"),
            Some("mail.anthropic.com OR gmail.com"),
        ] {
            let broad = state(
                GlobalForwarding::Disabled,
                vec![(Some("mail.anthropic.com"), INBOUND), (unscoped, INBOUND)],
            );
            assert_eq!(
                verify_scope(&broad, INBOUND, &domains()),
                Err(vec![ScopeViolation::FilterNotSenderScoped {
                    from: unscoped.map(str::to_string)
                }]),
                "{unscoped:?}"
            );
        }

        let mut unconfirmed = state(GlobalForwarding::Disabled, vec![]);
        unconfirmed.addresses[0].confirmed = false;
        assert_eq!(
            verify_scope(&unconfirmed, INBOUND, &domains()),
            Err(vec![
                ScopeViolation::InboundNotConfirmed,
                ScopeViolation::NoFilterForwardsToInbound
            ])
        );
        assert!(!format!("{ok:?}").contains(INBOUND));
    }
}
