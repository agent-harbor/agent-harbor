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
    /// Not readable on the chosen path (part B: the Outlook API path, because
    /// Microsoft Graph exposes no read of mailbox forwarding). The gate then
    /// reports rule 2 as unchecked ([`ScopeReport::global_forwarding_checked`])
    /// instead of passing it silently.
    Unreadable,
}

/// How a provider sends mail to another address, which decides rule 1 of
/// the gate (spec § 4, "Scope and delivery verification step", part B).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForwardingModel {
    /// The destination is registered and confirmed before any rule may use
    /// it (Gmail, Google Workspace, Yahoo Mail, Fastmail, Proton Mail): rule 1
    /// is "the inbound address is a confirmed forwarding address".
    RegisteredAddress,
    /// Rules send to any address without registering it (Outlook / Microsoft
    /// 365): rule 1 is "at least one **enabled** rule sends to the inbound
    /// address in a way that keeps the original message" (a redirect).
    RuleOnly,
}

/// How a rule sends a message to its destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForwardAction {
    /// The original message, sender and signature kept (Outlook "Redirect
    /// to" / Graph `redirectTo`; Gmail's and Yahoo's forwarding, which keep
    /// the original sender, are modelled as this).
    Redirect,
    /// A new message from the mailbox owner (Outlook "Forward to" / Graph
    /// `forwardTo`): the original DKIM signature and `From` are gone.
    Forward,
    /// The original as an attachment of a new message (Graph
    /// `forwardAsAttachmentTo`).
    ForwardAsAttachment,
}

impl ForwardAction {
    /// The stable identifier used in reports.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Redirect => "redirect",
            Self::Forward => "forward",
            Self::ForwardAsAttachment => "forward-as-attachment",
        }
    }
}

/// One member of a rule's sender condition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SenderCondition {
    /// A Gmail-style sender criterion (`from:` in Gmail, the API's
    /// `criteria.from`): a list of domains or addresses read by
    /// [`sender_criterion_members`].
    Criterion(String),
    /// A substring of the sender's address (Graph `senderContains`, Outlook
    /// "Sender address includes", Yahoo "From contains"). Scoped only as
    /// `@<domain>`: a bare domain also matches `x@notmail.example`.
    Contains(String),
    /// An exact sender address (Graph `fromAddresses`, Outlook "From").
    Address(String),
    /// Part C: a condition that admits mail whatever its sender, joined to a
    /// rule's sender condition by "any of" (Fastmail's and Proton's "match
    /// any"), or a sender operator that is no scope (a negation, "begins
    /// with", …). Never scoped; the text describes it for the report.
    Unscoped(String),
}

impl SenderCondition {
    /// Whether this member admits only mail from `allowed_domains`.
    fn is_scoped(&self, allowed_domains: &[String]) -> bool {
        let allowed = |domain: &str| allowed_domains.iter().any(|a| a.eq_ignore_ascii_case(domain));
        match self {
            Self::Criterion(criterion) => sender_criterion_members(criterion)
                .is_some_and(|m| m.iter().all(|term| term_domain(term).is_some_and(allowed))),
            Self::Contains(value) => value
                .trim()
                .strip_prefix('@')
                .is_some_and(|domain| !domain.contains(['@', ' ']) && allowed(domain)),
            Self::Address(address) => {
                let address = address.trim();
                match address.rsplit_once('@') {
                    Some((local, domain)) => {
                        !local.is_empty()
                            && !address.contains(char::is_whitespace)
                            && allowed(domain)
                    }
                    None => false,
                }
            }
            Self::Unscoped(_) => false,
        }
    }
}

/// A provider rule or filter that forwards mail.
#[derive(Clone, PartialEq, Eq)]
pub struct ForwardingFilter {
    /// The sender condition: every member must admit only the profile
    /// domains for the rule to be sender-scoped (rule 3). Empty when the
    /// rule has no sender condition (only other conditions, or none).
    pub sender: Vec<SenderCondition>,
    /// The forwarding destination (lowercased), if the rule forwards.
    pub forward_to: Option<String>,
    /// How it sends the message there.
    pub action: ForwardAction,
    /// Whether the rule is on. Disabled rules still count for rule 3: one can
    /// be turned on later.
    pub enabled: bool,
}

impl std::fmt::Debug for ForwardingFilter {
    // The destination may be the inbound address, a bearer routing secret.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ForwardingFilter")
            .field("sender", &self.sender)
            .field("forwards", &self.forward_to.is_some())
            .field("action", &self.action)
            .field("enabled", &self.enabled)
            .finish()
    }
}

impl ForwardingFilter {
    /// A Gmail filter: `from` is its sender criterion (if any); Gmail
    /// filters are always on, and forward the original message.
    pub fn gmail(from: Option<String>, forward_to: Option<String>) -> Self {
        Self {
            sender: from.map(SenderCondition::Criterion).into_iter().collect(),
            forward_to,
            action: ForwardAction::Redirect,
            enabled: true,
        }
    }

    /// The sender condition as a person reads it (not secret: domains and
    /// the operator's own correspondents), or `None` without one.
    pub fn sender_description(&self) -> Option<String> {
        if self.sender.is_empty() {
            return None;
        }
        if let [SenderCondition::Criterion(criterion)] = self.sender.as_slice() {
            return Some(criterion.clone());
        }
        let mut parts = Vec::new();
        for (label, values) in [
            (
                "sender contains",
                self.sender
                    .iter()
                    .filter_map(|c| match c {
                        SenderCondition::Contains(v) => Some(v.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>(),
            ),
            (
                "from",
                self.sender
                    .iter()
                    .filter_map(|c| match c {
                        SenderCondition::Address(v) | SenderCondition::Criterion(v) => {
                            Some(v.as_str())
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>(),
            ),
            (
                "or",
                self.sender
                    .iter()
                    .filter_map(|c| match c {
                        SenderCondition::Unscoped(v) => Some(v.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>(),
            ),
        ] {
            if !values.is_empty() {
                parts.push(format!("{label} {}", values.join(" or ")));
            }
        }
        Some(parts.join("; "))
    }

    /// Whether this rule forwards only mail from `allowed_domains`: it has a
    /// sender condition and every member of it is scoped (spec rule 3; when
    /// `senderContains` and `fromAddresses` are both present, both must be).
    pub fn is_sender_scoped(&self, allowed_domains: &[String]) -> bool {
        !self.sender.is_empty() && self.sender.iter().all(|c| c.is_scoped(allowed_domains))
    }

    fn sends_to(&self, email: &str) -> bool {
        self.forward_to.as_deref().is_some_and(|t| t.eq_ignore_ascii_case(email))
    }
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
                &match self.global {
                    GlobalForwarding::Disabled => "off",
                    GlobalForwarding::Enabled { .. } => "on",
                    GlobalForwarding::Unreadable => "unreadable",
                },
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

    /// The filters that forward to `email`, enabled or not.
    pub fn filters_to<'a>(&'a self, email: &'a str) -> impl Iterator<Item = &'a ForwardingFilter> {
        self.filters.iter().filter(move |f| f.sends_to(email))
    }

    /// Whether an enabled, sender-scoped filter forwards to `email`.
    pub fn has_scoped_filter(&self, email: &str, allowed_domains: &[String]) -> bool {
        self.filters_to(email).any(|f| f.enabled && f.is_sender_scoped(allowed_domains))
    }

    /// Whether an enabled, sender-scoped rule **redirects** to `email` (the
    /// rule-only providers' rule 1 with rule 3 for that rule).
    pub fn has_scoped_redirect(&self, email: &str, allowed_domains: &[String]) -> bool {
        self.filters_to(email).any(|f| {
            f.enabled && f.action == ForwardAction::Redirect && f.is_sender_scoped(allowed_domains)
        })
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
    filter.is_sender_scoped(allowed_domains)
}

/// The sender criterion a playbook writes for `domains` (`a OR b`).
pub fn sender_criterion(domains: &[String]) -> String {
    domains.join(" OR ")
}

/// The sender-address substrings a rule-only playbook writes for `domains`
/// (`@a`, `@b`): the leading `@` keeps `x@notmail.example` out.
pub fn sender_contains_values(domains: &[String]) -> Vec<String> {
    domains.iter().map(|d| format!("@{d}")).collect()
}

/// Why the gate failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeViolation {
    /// The inbound address is not a confirmed forwarding address.
    InboundNotConfirmed,
    /// Global forwarding targets the inbound address.
    GlobalForwardingToInbound,
    /// No filter forwards to the inbound address (for a rule-only provider:
    /// no enabled rule redirects to it).
    NoFilterForwardsToInbound,
    /// A filter forwards to the inbound address without being sender-scoped;
    /// `from` is its sender condition (not secret).
    FilterNotSenderScoped {
        /// The condition, if any.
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
    /// Whether mailbox-wide forwarding could be read (rule 2 was checked);
    /// `false` on the Outlook API path ([`GlobalForwarding::Unreadable`]).
    pub global_forwarding_checked: bool,
    /// Whether a delivery probe ran and passed.
    pub delivery_probed: bool,
}

/// The scope gate (module documentation): every violation, or the report.
///
/// * Rule 1, [`ForwardingModel::RegisteredAddress`]: the inbound address is a
///   confirmed forwarding address, and an enabled filter forwards to it.
///   [`ForwardingModel::RuleOnly`]: an enabled rule **redirects** to it.
/// * Rule 2: mailbox-wide forwarding does not target it (unchecked when
///   unreadable).
/// * Rule 3: every filter that sends to it, enabled or not, is
///   sender-scoped.
pub fn verify_scope(
    state: &ForwardingState,
    inbound: &str,
    allowed_domains: &[String],
    model: ForwardingModel,
) -> Result<ScopeReport, Vec<ScopeViolation>> {
    let mut violations = Vec::new();
    if model == ForwardingModel::RegisteredAddress && !state.is_confirmed(inbound) {
        violations.push(ScopeViolation::InboundNotConfirmed);
    }
    if state.global_forwards_to(inbound) {
        violations.push(ScopeViolation::GlobalForwardingToInbound);
    }
    let mut scoped = 0;
    for filter in state.filters_to(inbound) {
        if filter.is_sender_scoped(allowed_domains) {
            scoped += 1;
        } else {
            violations.push(ScopeViolation::FilterNotSenderScoped {
                from: filter.sender_description(),
            });
        }
    }
    let delivering = state.filters_to(inbound).any(|f| {
        f.enabled
            && (model == ForwardingModel::RegisteredAddress || f.action == ForwardAction::Redirect)
    });
    if !delivering {
        violations.push(ScopeViolation::NoFilterForwardsToInbound);
    }
    if !violations.is_empty() {
        return Err(violations);
    }
    Ok(ScopeReport {
        scoped_filters: scoped,
        global_forwarding_elsewhere: matches!(state.global, GlobalForwarding::Enabled { .. }),
        global_forwarding_checked: !matches!(state.global, GlobalForwarding::Unreadable),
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
                .map(|(from, to)| {
                    ForwardingFilter::gmail(from.map(str::to_string), Some(to.to_string()))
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
            verify_scope(&ok, INBOUND, &domains(), ForwardingModel::RegisteredAddress),
            Ok(ScopeReport {
                scoped_filters: 1,
                global_forwarding_elsewhere: false,
                global_forwarding_checked: true,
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
            verify_scope(
                &elsewhere,
                INBOUND,
                &domains(),
                ForwardingModel::RegisteredAddress
            )
            .unwrap()
            .global_forwarding_elsewhere
        );

        let global = state(
            GlobalForwarding::Enabled { to: INBOUND.into() },
            vec![(Some("mail.anthropic.com"), INBOUND)],
        );
        assert_eq!(
            verify_scope(
                &global,
                INBOUND,
                &domains(),
                ForwardingModel::RegisteredAddress
            ),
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
                verify_scope(
                    &broad,
                    INBOUND,
                    &domains(),
                    ForwardingModel::RegisteredAddress
                ),
                Err(vec![ScopeViolation::FilterNotSenderScoped {
                    from: unscoped.map(str::to_string)
                }]),
                "{unscoped:?}"
            );
        }

        let mut unconfirmed = state(GlobalForwarding::Disabled, vec![]);
        unconfirmed.addresses[0].confirmed = false;
        assert_eq!(
            verify_scope(
                &unconfirmed,
                INBOUND,
                &domains(),
                ForwardingModel::RegisteredAddress
            ),
            Err(vec![
                ScopeViolation::InboundNotConfirmed,
                ScopeViolation::NoFilterForwardsToInbound
            ])
        );
        assert!(!format!("{ok:?}").contains(INBOUND));
    }
}
