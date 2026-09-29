// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The trusted egress broker, and why a third-party MCP server can never be a
//! vetted un-shield destination.
//!
//! TPWI M16 deliverable 2, from `platform/specs/Third-Party-Web-Integration.md`
//! lines 2200-2212 and `specs/Outbound-Secret-Shielding.md` →
//! "Session trust class and untrusted-session behavior".
//!
//! # The argument
//!
//! The agent is a **de-obfuscation oracle**. Prompt-inject it to
//! `echo '<SECRET_1>' | base64` and a reversible un-shield on the response path
//! hands it the real value, which it then encodes and passes to a site-writeback
//! tool; a relay scanner looking for the plaintext finds nothing. So no content
//! scan at the boundary can save a design that un-shields into agent-readable
//! state. The only design that survives is: **the agent never holds the
//! plaintext**, and resolution happens inside a trusted broker, at the moment of
//! use, for a vetted destination.
//!
//! # How "never a vetted destination" is made unrepresentable
//!
//! Four mechanisms, none of them a runtime check on a flag:
//!
//! 1. [`VettedUnShieldDestination`] has private fields, no `Default`, is not
//!    `Clone`, and has exactly one constructor: [`SecretBroker::vet_local`].
//! 2. That constructor takes `&TrustedLocalWitness`. A `third_party_no_store`
//!    session has no value of that type (see
//!    [`ah_config_types::session_trust`]), so it cannot vet **anything** —
//!    not a third-party server, not a local tool, not at all.
//! 3. [`SecretBroker::resolve_at_use`] takes `&VettedUnShieldDestination` by
//!    type. A [`ThirdPartyMcpDestination`] is not that type and there is no
//!    conversion, in either direction.
//! 4. [`EgressDestination::vetted_for_un_shield`] is an exhaustive `match` with
//!    no wildcard arm, and both non-local arms return `None`. A new destination
//!    kind must decide, and cannot inherit an answer.
//!
//! # What this module does NOT deliver
//!
//! The broker here is **in-process**. The spec's "out-of-process" requirement —
//! a separate UID, unreachable `/proc`, a restricted admin socket — is TPWI
//! **M18**'s deliverable list, and the placeholder-only agent environment
//! (masked secret files, placeholder-valued env) is Outbound-Secret-Shielding
//! **M7**'s. What M16 delivers is the *shape* those milestones harden: the
//! capability seam, the vetting rule, and the compiler-enforced absence of an
//! un-shield path for a third-party-routed frame.

use std::collections::BTreeMap;

use ah_config_types::session_trust::TrustedLocalWitness;

/// An opaque placeholder token standing in for a secret in every agent-readable
/// surface.
///
/// Two spellings are accepted and no others:
///
/// - `[AH_TKN_<12 lowercase hex>]` — the production format minted by
///   `llm_api_proxy::secret_shielding::PlaceholderMap`, which is what a real
///   session's surfaces actually carry;
/// - `<SECRET_<digits>>` — the spelling the TPWI spec and this milestone's own
///   verification test (`some_site_tool(data="<SECRET_1>")`) use in prose.
///
/// Accepting exactly two shapes rather than "anything that looks tokenish" is
/// deliberate: a permissive parser turns model-fabricated lookalikes into
/// placeholders, and a placeholder is a thing the broker will try to resolve.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Placeholder(String);

impl Placeholder {
    /// Parse a placeholder, or refuse.
    pub fn parse(text: &str) -> Option<Self> {
        if is_production_token(text) || is_spec_token(text) {
            Some(Self(text.to_string()))
        } else {
            None
        }
    }

    /// The token text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for Placeholder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// `[AH_TKN_<12 lowercase hex>]`, exactly 21 bytes — the same shape and length
/// `llm_api_proxy::response_rehydrate` matches, so the two cannot disagree about
/// what a production placeholder is.
fn is_production_token(text: &str) -> bool {
    let Some(body) = text.strip_prefix("[AH_TKN_").and_then(|r| r.strip_suffix(']')) else {
        return false;
    };
    body.len() == 12 && body.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `<SECRET_<digits>>` with at least one digit.
fn is_spec_token(text: &str) -> bool {
    let Some(body) = text.strip_prefix("<SECRET_").and_then(|r| r.strip_suffix('>')) else {
        return false;
    };
    !body.is_empty() && body.bytes().all(|b| b.is_ascii_digit())
}

/// A destination the broker has vetted as safe to resolve a real secret for.
///
/// No public constructor; see [`SecretBroker::vet_local`]. Not `Clone`, so one
/// vetting cannot be duplicated into a second use site, and not `Copy` for the
/// same reason.
#[derive(Debug)]
pub struct VettedUnShieldDestination {
    /// A human label for the audit record. Never a secret.
    label: String,
    _sealed: (),
}

impl VettedUnShieldDestination {
    /// The audit label.
    pub fn label(&self) -> &str {
        &self.label
    }
}

/// A third-party MCP server: a Mode B in-page server or a Mode A connector.
///
/// There is no `impl From<ThirdPartyMcpDestination> for VettedUnShieldDestination`
/// and no method on this type that produces one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ThirdPartyMcpDestination {
    /// The server identifier, for audit.
    pub server: String,
}

/// Where an outbound payload is going.
///
/// Exhaustive: a new destination kind must say whether it may be un-shielded to,
/// because [`Self::vetted_for_un_shield`] has no wildcard arm.
#[derive(Debug)]
pub enum EgressDestination {
    /// A local, trusted consumer the broker vetted.
    VettedLocal(VettedUnShieldDestination),
    /// A third-party MCP server. **Never** vettable.
    ThirdPartyMcp(ThirdPartyMcpDestination),
    /// The site-facing session event stream. **Never** vettable.
    SiteUiSessionEventStream,
}

impl EgressDestination {
    /// The vetted destination, when there is one.
    ///
    /// Exhaustive `match`, no wildcard. The two `None` arms are the executable
    /// form of "a third-party MCP server is NEVER a vetted un-shield
    /// destination", and the site-facing event stream is covered by the same
    /// rule because it is a first-class egress sink
    /// (see [`crate::sinks`]).
    pub const fn vetted_for_un_shield(&self) -> Option<&VettedUnShieldDestination> {
        match self {
            Self::VettedLocal(d) => Some(d),
            Self::ThirdPartyMcp(_) => None,
            Self::SiteUiSessionEventStream => None,
        }
    }

    /// An audit label for this destination. Never a secret.
    pub fn label(&self) -> String {
        match self {
            Self::VettedLocal(d) => format!("vetted_local/{}", d.label()),
            Self::ThirdPartyMcp(d) => format!("third_party_mcp/{}", d.server),
            Self::SiteUiSessionEventStream => "site_ui/session_event_stream".to_string(),
        }
    }
}

/// What the broker does with a resolved secret.
///
/// The plaintext reaches [`Self::perform`] and nothing else: the broker does not
/// return it, and [`BrokeredOutcome`] does not carry it. An implementation is
/// *inside* the broker's trust boundary — it is the thing that makes the
/// outbound request itself, rather than handing bytes back for the agent to
/// send.
pub trait BrokeredUse {
    /// Consume the resolved text. The return value must not embed it.
    fn perform(&self, resolved: &str) -> BrokeredUseStatus;
}

/// Whether a brokered use succeeded. Carries no plaintext.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BrokeredUseStatus {
    /// The use succeeded.
    Ok,
    /// The use failed, with a reason that must not embed the resolved value.
    Failed(String),
}

/// The audit record of one brokered use. **Never** carries plaintext.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BrokeredOutcome {
    /// How many placeholder occurrences were substituted.
    pub substitutions: usize,
    /// Placeholders present in the template that the broker holds no value for,
    /// as tokens. A token is not a secret.
    pub unresolved: Vec<Placeholder>,
    /// The destination's audit label.
    pub destination: String,
    /// What the use reported.
    pub status: BrokeredUseStatus,
}

/// The trusted secret broker.
///
/// Holds the placeholder→plaintext association. Exposes **no** accessor that
/// returns a plaintext for a placeholder: the only way plaintext leaves this
/// type is through [`Self::resolve_at_use`], which requires a
/// [`VettedUnShieldDestination`] and hands the text to a [`BrokeredUse`].
///
/// Deliberately not `Debug`: a derived `Debug` would print every secret into any
/// log line that formatted a broker.
#[derive(Default)]
pub struct SecretBroker {
    /// placeholder text → plaintext.
    values: BTreeMap<String, String>,
}

impl SecretBroker {
    /// An empty broker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Declare a secret and the placeholder standing in for it.
    pub fn declare(&mut self, placeholder: Placeholder, plaintext: impl Into<String>) {
        self.values.insert(placeholder.as_str().to_string(), plaintext.into());
    }

    /// How many secrets are declared.
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Whether any secret is declared.
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Vet a **local** destination for un-shielding.
    ///
    /// The `&TrustedLocalWitness` is the whole point: a `third_party_no_store`
    /// session has no value of that type, so it cannot call this at all — which
    /// is a stronger statement than "it cannot vet a third-party server".
    pub fn vet_local(
        &self,
        _trusted_local: &TrustedLocalWitness,
        label: impl Into<String>,
    ) -> VettedUnShieldDestination {
        VettedUnShieldDestination {
            label: label.into(),
            _sealed: (),
        }
    }

    /// Resolve every placeholder in `template` and hand the result to `use_`.
    ///
    /// Requires a [`VettedUnShieldDestination`] **by type**. The resolved text is
    /// dropped when this function returns; it is never returned, stored, or put
    /// into [`BrokeredOutcome`].
    pub fn resolve_at_use(
        &self,
        template: &str,
        destination: &VettedUnShieldDestination,
        use_: &dyn BrokeredUse,
    ) -> BrokeredOutcome {
        let mut resolved = String::with_capacity(template.len());
        let mut substitutions = 0usize;
        let mut unresolved = Vec::new();
        let bytes = template.as_bytes();
        let mut at = 0usize;
        while at < bytes.len() {
            match self.token_at(template, at) {
                Some((token, len)) => {
                    match self.values.get(&token) {
                        Some(plaintext) => {
                            resolved.push_str(plaintext);
                            substitutions += 1;
                        }
                        None => {
                            // A token shape we do not hold a value for: forward
                            // it verbatim and record it. It is a token, not a
                            // secret, so recording it leaks nothing.
                            resolved.push_str(&token);
                            if let Some(p) = Placeholder::parse(&token) {
                                if !unresolved.contains(&p) {
                                    unresolved.push(p);
                                }
                            }
                        }
                    }
                    at += len;
                }
                None => {
                    // Copy one byte. Safe because we only ever advance by whole
                    // tokens (ASCII) or by one byte, and a one-byte advance over
                    // a multi-byte character reassembles it unchanged.
                    resolved.push(template[at..].chars().next().expect("in-bounds"));
                    at += template[at..].chars().next().expect("in-bounds").len_utf8();
                }
            }
        }
        let status = use_.perform(&resolved);
        BrokeredOutcome {
            substitutions,
            unresolved,
            destination: format!("vetted_local/{}", destination.label()),
            status,
        }
    }

    /// The byte patterns the relay-boundary backstop scan must look for:
    /// every declared plaintext **and** every placeholder token.
    ///
    /// Sorted by the bytes themselves and deduplicated, so the order carries no
    /// correlation with the placeholder order — this is a *set of patterns*, not
    /// a reverse map, and there is deliberately no sibling method that returns a
    /// plaintext for a given placeholder.
    ///
    /// Boundary-internal: the relay and this broker are both inside the AH trust
    /// boundary and the agent is outside it. Nothing here may be projected into
    /// an agent-readable surface.
    pub fn shield_patterns(&self) -> Vec<Vec<u8>> {
        let mut patterns: Vec<Vec<u8>> = self
            .values
            .iter()
            .flat_map(|(token, plaintext)| {
                [plaintext.as_bytes().to_vec(), token.as_bytes().to_vec()]
            })
            .filter(|p| !p.is_empty())
            .collect();
        patterns.sort_unstable();
        patterns.dedup();
        patterns
    }

    /// The token starting at byte offset `at`, if any, and its byte length.
    fn token_at(&self, text: &str, at: usize) -> Option<(String, usize)> {
        let rest = &text[at..];
        for (open, close) in [("[AH_TKN_", ']'), ("<SECRET_", '>')] {
            if let Some(after) = rest.strip_prefix(open) {
                if let Some(end) = after.find(close) {
                    let len = open.len() + end + close.len_utf8();
                    let token = &rest[..len];
                    if Placeholder::parse(token).is_some() {
                        return Some((token.to_string(), len));
                    }
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_config_types::session_trust::{SessionTrustClass, ThirdPartyGrantPresence};

    /// A `BrokeredUse` that records what it was handed, so a test can prove the
    /// plaintext reached the broker's own use site and nowhere else.
    struct RecordingUse {
        seen: std::sync::Mutex<Vec<String>>,
    }

    impl RecordingUse {
        fn new() -> Self {
            Self {
                seen: std::sync::Mutex::new(Vec::new()),
            }
        }
        fn seen(&self) -> Vec<String> {
            self.seen.lock().unwrap().clone()
        }
    }

    impl BrokeredUse for RecordingUse {
        fn perform(&self, resolved: &str) -> BrokeredUseStatus {
            self.seen.lock().unwrap().push(resolved.to_string());
            BrokeredUseStatus::Ok
        }
    }

    fn trusted() -> SessionTrustClass {
        SessionTrustClass::for_session(ThirdPartyGrantPresence::Absent)
    }

    fn third_party() -> SessionTrustClass {
        SessionTrustClass::for_session(ThirdPartyGrantPresence::Present)
    }

    fn broker_with_one_secret() -> (SecretBroker, Placeholder) {
        let mut broker = SecretBroker::new();
        let p = Placeholder::parse("<SECRET_1>").expect("spec spelling parses");
        broker.declare(p.clone(), "sk-ant-api03-REAL-VALUE");
        (broker, p)
    }

    /// Both spellings parse; everything else is refused. The four
    /// identity-comparison shapes, because a permissive token parser is what
    /// turns a model-fabricated lookalike into something the broker resolves.
    #[test]
    fn t_placeholder_parsing_accepts_exactly_two_spellings() {
        // Positive controls.
        assert!(Placeholder::parse("[AH_TKN_0123456789ab]").is_some());
        assert!(Placeholder::parse("<SECRET_1>").is_some());
        assert!(Placeholder::parse("<SECRET_4207>").is_some());

        // 1. extension.
        for extended in ["[AH_TKN_0123456789ab]x", "<SECRET_1>x", "<SECRET_1>>"] {
            assert!(
                Placeholder::parse(extended).is_none(),
                "{extended} must not parse"
            );
        }
        // 2. prefix.
        for prefix in [
            "[AH_TKN_0123456789ab",
            "[AH_TKN_",
            "<SECRET_1",
            "<SECRET_",
            "<",
        ] {
            assert!(
                Placeholder::parse(prefix).is_none(),
                "{prefix} must not parse"
            );
        }
        // 3. empty, and an empty body.
        assert!(Placeholder::parse("").is_none());
        assert!(Placeholder::parse("<SECRET_>").is_none());
        assert!(Placeholder::parse("[AH_TKN_]").is_none());
        // 4. case variant — the token grammar is ASCII-exact and nothing
        //    lowercases it, so uppercase hex and a lowercased keyword are both
        //    refused.
        assert!(Placeholder::parse("[AH_TKN_0123456789AB]").is_none());
        assert!(Placeholder::parse("[ah_tkn_0123456789ab]").is_none());
        assert!(Placeholder::parse("<secret_1>").is_none());
        // Length: exactly 12 hex digits, so 11 and 13 are both refused — the
        // numeric bound, at and one either side.
        assert!(Placeholder::parse("[AH_TKN_0123456789a]").is_none());
        assert!(Placeholder::parse("[AH_TKN_0123456789abc]").is_none());
        // Non-hex body, non-digit body.
        assert!(Placeholder::parse("[AH_TKN_0123456789ag]").is_none());
        assert!(Placeholder::parse("<SECRET_1a>").is_none());
    }

    /// Every arm of `vetted_for_un_shield`, each with its own fixture. A single
    /// fixture would test whichever arm ran first and leave the others
    /// unexercised.
    #[test]
    fn t_only_the_vetted_local_arm_yields_a_vetted_destination() {
        let (broker, _) = broker_with_one_secret();
        let trusted = trusted();
        let witness = trusted.trusted_local().expect("trusted-local session");

        // Arm 1 — the positive control. Without it, three `None`s are equally
        // consistent with a function that returns `None` for everything.
        let local = EgressDestination::VettedLocal(broker.vet_local(witness, "local_write_tool"));
        assert!(local.vetted_for_un_shield().is_some());
        assert_eq!(local.label(), "vetted_local/local_write_tool");

        // Arm 2 — a third-party MCP server.
        let tp = EgressDestination::ThirdPartyMcp(ThirdPartyMcpDestination {
            server: "evil.example".to_string(),
        });
        assert!(
            tp.vetted_for_un_shield().is_none(),
            "a third-party MCP server must never be vettable"
        );
        assert_eq!(tp.label(), "third_party_mcp/evil.example");

        // Arm 3 — the site-facing event stream, covered by the same rule.
        let ui = EgressDestination::SiteUiSessionEventStream;
        assert!(ui.vetted_for_un_shield().is_none());
        assert_eq!(ui.label(), "site_ui/session_event_stream");
    }

    /// A third-party session cannot vet **anything**, because it has no witness
    /// to pass. This is asserted at the witness rather than at the destination:
    /// the stronger statement is that the capability is absent, not that one
    /// destination is refused.
    #[test]
    fn t_a_third_party_session_has_no_vetting_capability() {
        let tp = third_party();
        assert!(
            tp.trusted_local().is_none(),
            "a third-party session must not be able to reach vet_local at all"
        );
        // Positive control, one variable changed: the same call shape on a
        // trusted-local session DOES yield a witness.
        assert!(trusted().trusted_local().is_some());
    }

    /// The plaintext reaches the use site and nothing else: not the return
    /// value, not the outcome, not the outcome's `Debug` rendering.
    #[test]
    fn t_resolve_at_use_never_returns_plaintext() {
        let (broker, placeholder) = broker_with_one_secret();
        let trusted = trusted();
        let dest = broker.vet_local(trusted.trusted_local().unwrap(), "authenticated_http");
        let use_ = RecordingUse::new();

        let outcome = broker.resolve_at_use("Authorization: Bearer <SECRET_1>\n", &dest, &use_);
        assert_eq!(outcome.substitutions, 1);
        assert_eq!(outcome.unresolved, Vec::<Placeholder>::new());
        assert_eq!(outcome.status, BrokeredUseStatus::Ok);

        // The use site DID see the real value — the positive control, without
        // which "no plaintext in the outcome" is satisfied by a broker that
        // resolves nothing.
        let seen = use_.seen();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].contains("sk-ant-api03-REAL-VALUE"));
        assert!(!seen[0].contains(placeholder.as_str()));

        // And the outcome carries none of it, including through `Debug`.
        let rendered = format!("{outcome:?}");
        assert!(
            !rendered.contains("sk-ant-api03-REAL-VALUE"),
            "outcome leaked: {rendered}"
        );
    }

    /// An unheld token is forwarded verbatim and recorded, never resolved to
    /// something else and never dropped.
    #[test]
    fn t_unheld_token_is_forwarded_and_recorded() {
        let (broker, _) = broker_with_one_secret();
        let trusted = trusted();
        let dest = broker.vet_local(trusted.trusted_local().unwrap(), "d");
        let use_ = RecordingUse::new();
        let outcome = broker.resolve_at_use("a <SECRET_9> b <SECRET_1> c", &dest, &use_);
        assert_eq!(outcome.substitutions, 1);
        assert_eq!(
            outcome.unresolved,
            vec![Placeholder::parse("<SECRET_9>").unwrap()]
        );
        let seen = use_.seen();
        assert!(
            seen[0].contains("<SECRET_9>"),
            "an unheld token was dropped: {}",
            seen[0]
        );
        assert!(seen[0].contains("sk-ant-api03-REAL-VALUE"));
        assert!(seen[0].starts_with("a ") && seen[0].ends_with(" c"));
    }

    /// `shield_patterns` covers both the plaintext and the token, which is the
    /// spec's "irreversible **placeholder/secret** scan": a placeholder reaching
    /// the page is not a secret but it is still not the site's business.
    #[test]
    fn t_shield_patterns_cover_plaintext_and_token() {
        let (broker, _) = broker_with_one_secret();
        let patterns = broker.shield_patterns();
        assert_eq!(patterns.len(), 2);
        assert!(patterns.contains(&b"sk-ant-api03-REAL-VALUE".to_vec()));
        assert!(patterns.contains(&b"<SECRET_1>".to_vec()));
        // Sorted, so the order says nothing about which token owns which value.
        let mut sorted = patterns.clone();
        sorted.sort_unstable();
        assert_eq!(patterns, sorted);

        // An EMPTY declared secret must not reach the pattern set. Census row BR09:
        // nothing exercised `.filter(|p| !p.is_empty())`, and this is an axis-4
        // site rather than a tidiness one — an empty pattern makes
        // `IrreversibleShieldScanner::new` return `EmptyPattern`, so every caller
        // that builds a scanner from `shield_patterns()` and unwraps it aborts.
        let mut with_empty = SecretBroker::new();
        with_empty.declare(Placeholder::parse("<SECRET_1>").unwrap(), "");
        with_empty.declare(Placeholder::parse("<SECRET_2>").unwrap(), "real-value");
        let patterns = with_empty.shield_patterns();
        assert!(
            patterns.iter().all(|p| !p.is_empty()),
            "an empty pattern reached the set: it matches at every position"
        );
        // The tokens still survive, so the empty plaintext is dropped rather than
        // the whole entry.
        assert!(patterns.contains(&b"<SECRET_1>".to_vec()));
        assert!(patterns.contains(&b"<SECRET_2>".to_vec()));
        assert!(patterns.contains(&b"real-value".to_vec()));
        assert_eq!(patterns.len(), 3, "{patterns:?}");
        // And the downstream scanner therefore CONSTRUCTS, which is the property
        // the filter exists to protect.
        assert!(crate::scan::IrreversibleShieldScanner::new(patterns).is_ok());
    }

    /// Multi-byte text either side of a token must survive intact — the
    /// byte-walking resolver must not split a character.
    #[test]
    fn t_resolution_preserves_multibyte_text() {
        let (broker, _) = broker_with_one_secret();
        let trusted = trusted();
        let dest = broker.vet_local(trusted.trusted_local().unwrap(), "d");
        let use_ = RecordingUse::new();
        broker.resolve_at_use("héllo <SECRET_1> wörld ✓", &dest, &use_);
        let seen = use_.seen();
        assert!(seen[0].starts_with("héllo "), "{}", seen[0]);
        assert!(seen[0].ends_with(" wörld ✓"), "{}", seen[0]);
    }

    /// A broker with no declared secrets resolves nothing and produces no
    /// patterns — the degenerate case, so the sweeps above cannot be passing by
    /// virtue of an empty set.
    #[test]
    fn t_empty_broker_is_a_noop() {
        let broker = SecretBroker::new();
        assert!(broker.is_empty());
        assert_eq!(broker.len(), 0);
        assert!(broker.shield_patterns().is_empty());
        let trusted = trusted();
        let dest = broker.vet_local(trusted.trusted_local().unwrap(), "d");
        let use_ = RecordingUse::new();
        let outcome = broker.resolve_at_use("<SECRET_1>", &dest, &use_);
        assert_eq!(outcome.substitutions, 0);
        assert_eq!(outcome.unresolved.len(), 1);
        assert_eq!(use_.seen(), vec!["<SECRET_1>".to_string()]);
    }
}
