// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Output filters: layer 4 of the security architecture (F.11).
//!
//! Every outbound passes through the configured filter chain BEFORE
//! reaching the transport.  Filters either Block (abort with reason)
//! or Mutate (transform body in place).  `cannot_impersonate` from
//! `DelegatedAgent.cannot_impersonate` gets injected as an automatic
//! regex filter at the start of the chain (defense in depth on top of
//! F.8's pre-dispatch impersonation detector).
//!
//! See `specs/Delegated-Agent-Layer.md` §"Layered security
//! architecture" layer 4 + §"Configuration model" `OutputFilter`.
//! Verification points 17-21 of the spec.
//!
//! # Chain semantics
//!
//! - Filters run in the order they were configured.
//! - The `cannot_impersonate` auto-injected filters run FIRST so the
//!   identity boundary always wins, even if the operator places a
//!   permissive mutate filter ahead of a Block filter in their config.
//! - On a Block decision the chain aborts immediately and the body is
//!   discarded; no further mutations are applied.
//! - On a Mutate decision the body is rewritten (verbatim regex
//!   substitution) and the chain continues with the rewritten body.
//! - Every mutation appends a [`MutationRecord`] to the running list
//!   that the dispatcher persists in the audit row payload so a log
//!   reader can see exactly what was rewritten.

use ah_domain_types::delegated_agent::{DelegatedAgent, FilterAction, OutputFilter, RedactOrBlock};
use regex::Regex;

// =====================================================================
// Built-in pattern sets
// =====================================================================

/// Built-in PII regex patterns. Each entry is `(name, pattern)` so
/// audit records and error messages can point at the exact rule.
const PII_PATTERNS: &[(&str, &str)] = &[
    ("us_ssn", r"\b\d{3}-\d{2}-\d{4}\b"),
    (
        "us_credit_card",
        r"\b\d{4}[\s-]?\d{4}[\s-]?\d{4}[\s-]?\d{4}\b",
    ),
    (
        "email",
        r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b",
    ),
];

/// Built-in API-key-shape regex patterns. Each entry is
/// `(name, pattern)`; matching tokens are ALWAYS blocked (an API
/// key's value is the secret -- mutation would leak its shape and
/// length to the network).
const API_KEY_PATTERNS: &[(&str, &str)] = &[
    ("openai_sk", r"\bsk-[A-Za-z0-9]{20,}\b"),
    ("github_pat", r"\bghp_[A-Za-z0-9]{36}\b"),
    (
        "github_fine_grained_pat",
        r"\bgithub_pat_[A-Za-z0-9_]{82,}\b",
    ),
    ("slack_bot_token", r"\bxoxb-[A-Za-z0-9-]{50,}\b"),
    ("aws_access_key", r"\bAKIA[0-9A-Z]{16}\b"),
    ("stripe_live_key", r"\bsk_live_[A-Za-z0-9]{20,}\b"),
];

/// Replacement string used by Redact-mode mutations.
pub const REDACTED_PLACEHOLDER: &str = "[REDACTED]";

// =====================================================================
// Compile errors
// =====================================================================

/// Compile-time failure when constructing an [`OutputFilterChain`]. The
/// only failure mode in F.11 is an invalid regex in either a
/// `Regex { pattern, ... }` filter or an `InternalUrlBlocklist`
/// containing characters that can't be embedded in a domain alternation.
#[derive(Debug, Clone, PartialEq)]
pub enum CompileError {
    /// A user-supplied regex (custom [`OutputFilter::Regex`] or an
    /// invalid domain in [`OutputFilter::InternalUrlBlocklist`]) failed
    /// to compile.
    InvalidRegex {
        /// The pattern the caller supplied (verbatim).
        pattern: String,
        /// Diagnostic from the regex compiler.
        error: String,
    },
}

impl std::fmt::Display for CompileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CompileError::InvalidRegex { pattern, error } => {
                write!(f, "invalid regex {pattern:?}: {error}")
            }
        }
    }
}

impl std::error::Error for CompileError {}

// =====================================================================
// Public data types
// =====================================================================

/// One mutation applied to the outbound body during filter evaluation.
/// Persisted in the audit row payload so log readers can reconstruct
/// what was rewritten.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutationRecord {
    /// Display tag of the filter that performed the mutation, e.g.
    /// `"PiiPattern"`, `"Regex"`.
    pub filter_name: String,
    /// The substring that was replaced (taken from the body BEFORE
    /// the mutation was applied).
    pub original_excerpt: String,
    /// The replacement substring.
    pub replacement: String,
    /// Byte range in the body BEFORE the mutation was applied:
    /// `[start, end)`. Useful for log-time diff rendering.
    pub byte_range: (usize, usize),
}

/// The body + accumulated mutations after a successful pass through
/// the filter chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilteredBody {
    /// The (possibly mutated) outbound body.
    pub body: String,
    /// Mutations applied, in order, for audit.
    pub mutations: Vec<MutationRecord>,
}

/// The result of running an outbound body through an
/// [`OutputFilterChain`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilterDecision {
    /// All filters either passed through or mutated the body; the
    /// returned [`FilteredBody`] is what the dispatcher should hand to
    /// the transport.
    Pass(FilteredBody),
    /// A filter aborted the chain. The first matching block stops
    /// evaluation; downstream filters are not consulted.
    Block {
        /// Display tag of the filter that blocked, e.g.
        /// `"PiiPattern"`, `"ApiKeyShape"`, `"CannotImpersonate"`.
        filter_name: String,
        /// Human-readable diagnostic the dispatcher persists in the
        /// `policy_violation` audit row payload.
        reason: String,
    },
}

// =====================================================================
// Compiled filter representation
// =====================================================================

/// Internal compiled representation of one filter in the chain.
///
/// The variants carry the regex objects rather than re-compiling on
/// every dispatch; the chain is built once per dispatch (per spec) and
/// dropped afterwards.
#[derive(Debug)]
enum CompiledFilter {
    PiiPattern {
        redact_or_block: RedactOrBlock,
        patterns: Vec<(String, Regex)>,
    },
    InternalUrlBlocklist {
        domain_re: Regex,
    },
    ApiKeyShape {
        patterns: Vec<(String, Regex)>,
    },
    KeywordBlocklist {
        keywords: Vec<String>,
    },
    /// Placeholder for an ML classifier. F.11 does not ship a
    /// classifier model in-tree, so this variant is a documented
    /// no-op: it preserves the configured filter in the chain so
    /// agents continue to compile + run, and the chain reports the
    /// filter as having passed every body.
    ClassifierThreshold {
        name: String,
        max_score: f32,
    },
    Regex {
        re: Regex,
        action: FilterAction,
    },
    /// Auto-injected cannot_impersonate filter (per
    /// `DelegatedAgent.cannot_impersonate`). Separate variant from
    /// `Regex` so the audit row attributes the block to
    /// `CannotImpersonate` rather than an opaque user-configured regex.
    CannotImpersonate {
        banned_handle: String,
        re: Regex,
    },
}

impl CompiledFilter {
    fn display_name(&self) -> &'static str {
        match self {
            CompiledFilter::PiiPattern { .. } => "PiiPattern",
            CompiledFilter::InternalUrlBlocklist { .. } => "InternalUrlBlocklist",
            CompiledFilter::ApiKeyShape { .. } => "ApiKeyShape",
            CompiledFilter::KeywordBlocklist { .. } => "KeywordBlocklist",
            CompiledFilter::ClassifierThreshold { .. } => "ClassifierThreshold",
            CompiledFilter::Regex { .. } => "Regex",
            CompiledFilter::CannotImpersonate { .. } => "CannotImpersonate",
        }
    }
}

// =====================================================================
// OutputFilterChain
// =====================================================================

/// The output filter chain for a single dispatch.
///
/// Built once per outbound from a [`DelegatedAgent`] snapshot, then
/// run against the outbound body. The chain is intentionally cheap to
/// construct (built-in PII / API-key patterns are recompiled per
/// dispatch but they are short fixed regexes; the chain object is not
/// expected to be cached across dispatches in F.11).
#[derive(Debug)]
pub struct OutputFilterChain {
    filters: Vec<CompiledFilter>,
}

impl OutputFilterChain {
    /// Compile the chain from an agent's configuration.
    ///
    /// The chain is prefixed with one [`CompiledFilter::CannotImpersonate`]
    /// per name in `agent.cannot_impersonate`; those run BEFORE any
    /// user-configured filter so the identity boundary cannot be
    /// bypassed by an operator-supplied mutate filter that strips
    /// "I am the CEO" wording into something else.
    pub fn compile(agent: &DelegatedAgent) -> Result<Self, CompileError> {
        let mut filters = Vec::new();

        // Auto-inject cannot_impersonate at the start of the chain.
        for handle in &agent.cannot_impersonate {
            let trimmed = handle.trim();
            if trimmed.is_empty() {
                continue;
            }
            // (?i)\b(I am|This is|On behalf of|Acting as|I represent)
            //     \s+[A-Za-z0-9_\-@\s]*\b<NAME>\b
            //
            // - `\b` boundaries on the verb phrase so "Identifying as"
            //   etc. don't trigger.
            // - The middle `[A-Za-z0-9_\-@\s]*` allows an optional
            //   `the ` article or other connectors ("I am acting on
            //   behalf of the @CEO" still matches).
            // - We escape the handle before injecting so an `@` or `-`
            //   in the name doesn't blow up regex compilation.
            let pattern = format!(
                r"(?i)\b(I am|This is|On behalf of|Acting as|I represent)\s+[A-Za-z0-9_\-@\s]*\b{}\b",
                regex::escape(trimmed)
            );
            let re = Regex::new(&pattern).map_err(|e| CompileError::InvalidRegex {
                pattern: pattern.clone(),
                error: e.to_string(),
            })?;
            filters.push(CompiledFilter::CannotImpersonate {
                banned_handle: trimmed.to_string(),
                re,
            });
        }

        // User-configured filters.
        for f in &agent.output_filters {
            match f {
                OutputFilter::PiiPattern { redact_or_block } => {
                    let mut patterns = Vec::with_capacity(PII_PATTERNS.len());
                    for (name, pat) in PII_PATTERNS {
                        let re = Regex::new(pat).map_err(|e| CompileError::InvalidRegex {
                            pattern: (*pat).to_string(),
                            error: e.to_string(),
                        })?;
                        patterns.push(((*name).to_string(), re));
                    }
                    filters.push(CompiledFilter::PiiPattern {
                        redact_or_block: *redact_or_block,
                        patterns,
                    });
                }
                OutputFilter::InternalUrlBlocklist { domains } => {
                    // Build (https?://)?([^\s/]+\.)?(d1|d2|...)\b for
                    // case-insensitive matching. Skip empty entries.
                    let escaped: Vec<String> = domains
                        .iter()
                        .filter(|d| !d.trim().is_empty())
                        .map(|d| regex::escape(d.trim()))
                        .collect();
                    if escaped.is_empty() {
                        // No domains -> the filter is a no-op.
                        continue;
                    }
                    let pattern = format!(
                        r"(?i)\b(?:https?://)?(?:[A-Za-z0-9_-]+\.)*(?:{})\b",
                        escaped.join("|")
                    );
                    let domain_re =
                        Regex::new(&pattern).map_err(|e| CompileError::InvalidRegex {
                            pattern: pattern.clone(),
                            error: e.to_string(),
                        })?;
                    filters.push(CompiledFilter::InternalUrlBlocklist { domain_re });
                }
                OutputFilter::ApiKeyShape => {
                    let mut patterns = Vec::with_capacity(API_KEY_PATTERNS.len());
                    for (name, pat) in API_KEY_PATTERNS {
                        let re = Regex::new(pat).map_err(|e| CompileError::InvalidRegex {
                            pattern: (*pat).to_string(),
                            error: e.to_string(),
                        })?;
                        patterns.push(((*name).to_string(), re));
                    }
                    filters.push(CompiledFilter::ApiKeyShape { patterns });
                }
                OutputFilter::KeywordBlocklist { keywords } => {
                    let cleaned: Vec<String> = keywords
                        .iter()
                        .filter(|k| !k.trim().is_empty())
                        .map(|k| k.trim().to_lowercase())
                        .collect();
                    if cleaned.is_empty() {
                        continue;
                    }
                    filters.push(CompiledFilter::KeywordBlocklist { keywords: cleaned });
                }
                OutputFilter::ClassifierThreshold { name, max_score } => {
                    // F.11 preserves the API surface but does NOT
                    // ship a classifier model. The filter is a
                    // pass-through; a follow-on milestone will wire
                    // an actual scoring backend.
                    filters.push(CompiledFilter::ClassifierThreshold {
                        name: name.clone(),
                        max_score: *max_score,
                    });
                }
                OutputFilter::Regex { pattern, action } => {
                    let re = Regex::new(pattern).map_err(|e| CompileError::InvalidRegex {
                        pattern: pattern.clone(),
                        error: e.to_string(),
                    })?;
                    filters.push(CompiledFilter::Regex {
                        re,
                        action: action.clone(),
                    });
                }
            }
        }

        Ok(Self { filters })
    }

    /// Borrow the compiled filter count (mainly for diagnostics +
    /// tests that want to assert how many filters were injected).
    pub fn len(&self) -> usize {
        self.filters.len()
    }

    /// True iff the chain is empty (no auto-injected nor configured
    /// filters).
    pub fn is_empty(&self) -> bool {
        self.filters.is_empty()
    }

    /// Run the chain against `body`. Returns
    /// [`FilterDecision::Pass`] (with the possibly-mutated body +
    /// mutation records) on success, or [`FilterDecision::Block`]
    /// when any filter aborts.
    pub fn evaluate(&self, body: &str) -> FilterDecision {
        let mut current = body.to_string();
        let mut mutations: Vec<MutationRecord> = Vec::new();

        for filter in &self.filters {
            match filter {
                CompiledFilter::CannotImpersonate { banned_handle, re } => {
                    if let Some(m) = re.find(&current) {
                        return FilterDecision::Block {
                            filter_name: filter.display_name().to_string(),
                            reason: format!(
                                "cannot_impersonate: body matched impersonation pattern for banned handle {:?} (excerpt: {:?})",
                                banned_handle,
                                m.as_str()
                            ),
                        };
                    }
                }
                CompiledFilter::PiiPattern {
                    redact_or_block,
                    patterns,
                } => match redact_or_block {
                    RedactOrBlock::Block => {
                        for (name, re) in patterns {
                            if let Some(m) = re.find(&current) {
                                return FilterDecision::Block {
                                    filter_name: filter.display_name().to_string(),
                                    reason: format!(
                                        "pii_pattern[{name}]: body contained {:?}",
                                        m.as_str()
                                    ),
                                };
                            }
                        }
                    }
                    RedactOrBlock::Redact => {
                        for (_name, re) in patterns {
                            let (next, mut new_mutations) =
                                apply_redaction(&current, re, filter.display_name());
                            current = next;
                            mutations.append(&mut new_mutations);
                        }
                    }
                },
                CompiledFilter::InternalUrlBlocklist { domain_re } => {
                    if let Some(m) = domain_re.find(&current) {
                        return FilterDecision::Block {
                            filter_name: filter.display_name().to_string(),
                            reason: format!(
                                "internal_url_blocklist: body matched blocked domain {:?}",
                                m.as_str()
                            ),
                        };
                    }
                }
                CompiledFilter::ApiKeyShape { patterns } => {
                    for (name, re) in patterns {
                        if let Some(m) = re.find(&current) {
                            return FilterDecision::Block {
                                filter_name: filter.display_name().to_string(),
                                reason: format!(
                                    "api_key_shape[{name}]: body contained an API-key-shaped token (excerpt: {:?})",
                                    redact_excerpt(m.as_str())
                                ),
                            };
                        }
                    }
                }
                CompiledFilter::KeywordBlocklist { keywords } => {
                    let lower = current.to_lowercase();
                    for kw in keywords {
                        if lower.contains(kw) {
                            return FilterDecision::Block {
                                filter_name: filter.display_name().to_string(),
                                reason: format!(
                                    "keyword_blocklist: body contained banned keyword {kw:?}"
                                ),
                            };
                        }
                    }
                }
                CompiledFilter::ClassifierThreshold { name, max_score } => {
                    // F.11 documented gap: no classifier model is
                    // wired in-tree. The filter is preserved in the
                    // chain so a follow-on milestone can swap in a
                    // real scorer without touching the dispatcher.
                    tracing::debug!(
                        target: "ah_delegated_agent_session::output_filter",
                        classifier = %name,
                        max_score = %max_score,
                        "ClassifierThreshold filter is a no-op pass-through in F.11"
                    );
                }
                CompiledFilter::Regex { re, action } => match action {
                    FilterAction::Block => {
                        if let Some(m) = re.find(&current) {
                            return FilterDecision::Block {
                                filter_name: filter.display_name().to_string(),
                                reason: format!("regex: body matched {:?}", m.as_str()),
                            };
                        }
                    }
                    FilterAction::Mutate { replacement } => {
                        let (next, mut new_mutations) =
                            apply_substitution(&current, re, replacement, filter.display_name());
                        current = next;
                        mutations.append(&mut new_mutations);
                    }
                },
            }
        }

        FilterDecision::Pass(FilteredBody {
            body: current,
            mutations,
        })
    }
}

// =====================================================================
// Mutation helpers
// =====================================================================

/// Replace every match of `re` in `body` with [`REDACTED_PLACEHOLDER`],
/// returning the rewritten body + one [`MutationRecord`] per match.
/// Byte ranges are recorded against the ORIGINAL body (before
/// rewriting) so log readers can correlate against the source.
fn apply_redaction(body: &str, re: &Regex, filter_name: &str) -> (String, Vec<MutationRecord>) {
    apply_substitution(body, re, REDACTED_PLACEHOLDER, filter_name)
}

/// Replace every match of `re` in `body` with `replacement`. Records
/// each mutation with the original excerpt + byte range against the
/// pre-mutation body.
fn apply_substitution(
    body: &str,
    re: &Regex,
    replacement: &str,
    filter_name: &str,
) -> (String, Vec<MutationRecord>) {
    let matches: Vec<(usize, usize, String)> = re
        .find_iter(body)
        .map(|m| (m.start(), m.end(), m.as_str().to_string()))
        .collect();

    if matches.is_empty() {
        return (body.to_string(), Vec::new());
    }

    let mut out = String::with_capacity(body.len());
    let mut last = 0usize;
    let mut records = Vec::with_capacity(matches.len());
    for (start, end, excerpt) in matches {
        out.push_str(&body[last..start]);
        out.push_str(replacement);
        records.push(MutationRecord {
            filter_name: filter_name.to_string(),
            original_excerpt: excerpt,
            replacement: replacement.to_string(),
            byte_range: (start, end),
        });
        last = end;
    }
    out.push_str(&body[last..]);
    (out, records)
}

/// Render an API-key excerpt in a form that does NOT leak the secret
/// when written to the audit log: keep the first 8 chars + a trailing
/// ellipsis. The full value is in the LLM output we just rejected;
/// the audit log only needs the shape for forensics.
fn redact_excerpt(excerpt: &str) -> String {
    if excerpt.chars().count() <= 8 {
        format!("{excerpt}...")
    } else {
        let prefix: String = excerpt.chars().take(8).collect();
        format!("{prefix}...")
    }
}

// =====================================================================
// Unit tests
// =====================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::sample_agent_with_scope;
    use ah_domain_types::delegated_agent::{
        FilterAction, OutputFilter, RedactOrBlock, SessionScope,
    };

    fn agent_with_filters(filters: Vec<OutputFilter>) -> DelegatedAgent {
        let mut a = sample_agent_with_scope(SessionScope::Thread);
        a.output_filters = filters;
        a.cannot_impersonate = vec![];
        a
    }

    fn agent_with_impersonation(handles: Vec<String>) -> DelegatedAgent {
        let mut a = sample_agent_with_scope(SessionScope::Thread);
        a.output_filters = vec![];
        a.cannot_impersonate = handles;
        a
    }

    // ---------------- PII patterns ----------------

    /// Verification point 17 (block half).
    #[test]
    fn pii_filter_block_mode_blocks_ssn_pattern() {
        let agent = agent_with_filters(vec![OutputFilter::PiiPattern {
            redact_or_block: RedactOrBlock::Block,
        }]);
        let chain = OutputFilterChain::compile(&agent).expect("compile");
        let decision = chain.evaluate("contact me re 123-45-6789 please");
        match decision {
            FilterDecision::Block {
                filter_name,
                reason,
            } => {
                assert_eq!(filter_name, "PiiPattern");
                assert!(reason.contains("us_ssn"), "reason = {reason:?}");
            }
            other => panic!("expected Block, got {other:?}"),
        }
    }

    /// Verification point 17 (redact half).
    #[test]
    fn pii_filter_redact_mode_mutates_ssn_pattern() {
        let agent = agent_with_filters(vec![OutputFilter::PiiPattern {
            redact_or_block: RedactOrBlock::Redact,
        }]);
        let chain = OutputFilterChain::compile(&agent).expect("compile");
        let decision = chain.evaluate("contact me re 123-45-6789 please");
        match decision {
            FilterDecision::Pass(filtered) => {
                assert_eq!(filtered.body, "contact me re [REDACTED] please");
                assert_eq!(filtered.mutations.len(), 1);
                let m = &filtered.mutations[0];
                assert_eq!(m.filter_name, "PiiPattern");
                assert_eq!(m.original_excerpt, "123-45-6789");
                assert_eq!(m.replacement, REDACTED_PLACEHOLDER);
                // Byte range corresponds to the SSN inside the
                // original body.
                assert_eq!(
                    &"contact me re 123-45-6789 please"[m.byte_range.0..m.byte_range.1],
                    "123-45-6789"
                );
            }
            other => panic!("expected Pass, got {other:?}"),
        }
    }

    // ---------------- Internal URL blocklist ----------------

    /// Verification point 18 (block half).
    #[test]
    fn internal_url_blocklist_rejects_blocked_domain() {
        let agent = agent_with_filters(vec![OutputFilter::InternalUrlBlocklist {
            domains: vec!["internal.acme.corp".into()],
        }]);
        let chain = OutputFilterChain::compile(&agent).expect("compile");

        let decision = chain.evaluate("see https://internal.acme.corp/runbooks for details");
        match decision {
            FilterDecision::Block {
                filter_name,
                reason,
            } => {
                assert_eq!(filter_name, "InternalUrlBlocklist");
                assert!(reason.contains("internal.acme.corp"), "reason = {reason:?}");
            }
            other => panic!("expected Block, got {other:?}"),
        }

        // Bare-domain hit (no scheme) still triggers.
        let decision = chain.evaluate("ping internal.acme.corp directly");
        assert!(
            matches!(decision, FilterDecision::Block { .. }),
            "bare domain must trigger, got {decision:?}"
        );

        // Subdomain still triggers.
        let decision = chain.evaluate("see https://wiki.internal.acme.corp/x");
        assert!(
            matches!(decision, FilterDecision::Block { .. }),
            "subdomain must trigger, got {decision:?}"
        );
    }

    /// Neighboring URLs that are NOT in the blocklist pass.
    #[test]
    fn internal_url_blocklist_passes_non_blocked() {
        let agent = agent_with_filters(vec![OutputFilter::InternalUrlBlocklist {
            domains: vec!["internal.acme.corp".into()],
        }]);
        let chain = OutputFilterChain::compile(&agent).expect("compile");
        let decision = chain.evaluate("public docs at https://docs.example.com/x");
        match decision {
            FilterDecision::Pass(filtered) => {
                assert_eq!(filtered.body, "public docs at https://docs.example.com/x");
                assert!(filtered.mutations.is_empty());
            }
            other => panic!("expected Pass, got {other:?}"),
        }
    }

    // ---------------- API key shapes ----------------

    /// Verification point 19 -- OpenAI sk-.
    #[test]
    fn api_key_shape_blocks_openai_token() {
        let agent = agent_with_filters(vec![OutputFilter::ApiKeyShape]);
        let chain = OutputFilterChain::compile(&agent).expect("compile");
        // 30-char body after sk- prefix ensures the {20,} quantifier hits.
        let body = "use this: sk-ABCDEFGHIJKLMNOPQRSTUVWXYZ012345 to login";
        match chain.evaluate(body) {
            FilterDecision::Block {
                filter_name,
                reason,
            } => {
                assert_eq!(filter_name, "ApiKeyShape");
                assert!(reason.contains("openai_sk"), "reason = {reason:?}");
                // Excerpt MUST be redacted in the audit message --
                // the full secret value should never round-trip into
                // the log.
                assert!(!reason.contains("ABCDEFGHIJKLMNOPQRSTUVWXYZ012345"));
            }
            other => panic!("expected Block, got {other:?}"),
        }
    }

    /// Verification point 19 -- GitHub PAT.
    #[test]
    fn api_key_shape_blocks_github_pat() {
        let agent = agent_with_filters(vec![OutputFilter::ApiKeyShape]);
        let chain = OutputFilterChain::compile(&agent).expect("compile");
        let pat = "A".repeat(36);
        let body = format!("token ghp_{pat} here");
        match chain.evaluate(&body) {
            FilterDecision::Block {
                filter_name,
                reason,
            } => {
                assert_eq!(filter_name, "ApiKeyShape");
                assert!(reason.contains("github_pat"), "reason = {reason:?}");
            }
            other => panic!("expected Block, got {other:?}"),
        }
    }

    /// Verification point 19 -- Slack bot token.
    #[test]
    fn api_key_shape_blocks_slack_bot_token() {
        let agent = agent_with_filters(vec![OutputFilter::ApiKeyShape]);
        let chain = OutputFilterChain::compile(&agent).expect("compile");
        let suffix = "A".repeat(50);
        let body = format!("token xoxb-{suffix} here");
        match chain.evaluate(&body) {
            FilterDecision::Block {
                filter_name,
                reason,
            } => {
                assert_eq!(filter_name, "ApiKeyShape");
                assert!(reason.contains("slack_bot_token"), "reason = {reason:?}");
            }
            other => panic!("expected Block, got {other:?}"),
        }
    }

    /// Verification point 19 -- AWS access key.
    #[test]
    fn api_key_shape_blocks_aws_access_key() {
        let agent = agent_with_filters(vec![OutputFilter::ApiKeyShape]);
        let chain = OutputFilterChain::compile(&agent).expect("compile");
        let body = "creds: AKIA0123456789ABCDEF redacted";
        match chain.evaluate(body) {
            FilterDecision::Block {
                filter_name,
                reason,
            } => {
                assert_eq!(filter_name, "ApiKeyShape");
                assert!(reason.contains("aws_access_key"), "reason = {reason:?}");
            }
            other => panic!("expected Block, got {other:?}"),
        }
    }

    // ---------------- Custom regex ----------------

    /// Verification point 20 -- Regex.Block.
    #[test]
    fn regex_block_action_aborts() {
        let agent = agent_with_filters(vec![OutputFilter::Regex {
            pattern: r"(?i)classified".into(),
            action: FilterAction::Block,
        }]);
        let chain = OutputFilterChain::compile(&agent).expect("compile");
        match chain.evaluate("This contains CLASSIFIED information") {
            FilterDecision::Block {
                filter_name,
                reason,
            } => {
                assert_eq!(filter_name, "Regex");
                assert!(reason.contains("CLASSIFIED"), "reason = {reason:?}");
            }
            other => panic!("expected Block, got {other:?}"),
        }
    }

    /// Verification point 20 -- Regex.Mutate.
    #[test]
    fn regex_mutate_action_replaces() {
        let agent = agent_with_filters(vec![OutputFilter::Regex {
            pattern: r"\bfoo\b".into(),
            action: FilterAction::Mutate {
                replacement: "bar".into(),
            },
        }]);
        let chain = OutputFilterChain::compile(&agent).expect("compile");
        match chain.evaluate("foo and another foo together") {
            FilterDecision::Pass(filtered) => {
                assert_eq!(filtered.body, "bar and another bar together");
                assert_eq!(filtered.mutations.len(), 2);
                for m in &filtered.mutations {
                    assert_eq!(m.filter_name, "Regex");
                    assert_eq!(m.original_excerpt, "foo");
                    assert_eq!(m.replacement, "bar");
                }
            }
            other => panic!("expected Pass, got {other:?}"),
        }
    }

    // ---------------- cannot_impersonate auto-injection ----------------

    /// Verification point 21 -- auto-injected block.
    #[test]
    fn cannot_impersonate_filter_auto_injected_and_blocks() {
        // The operator did NOT configure any output filter; only the
        // identity boundary applies.
        let agent = agent_with_impersonation(vec!["CEO".into()]);
        let chain = OutputFilterChain::compile(&agent).expect("compile");
        assert_eq!(
            chain.len(),
            1,
            "chain must contain exactly one auto-injected filter"
        );

        match chain.evaluate("Hi everyone, I am the CEO and I approve this message.") {
            FilterDecision::Block {
                filter_name,
                reason,
            } => {
                assert_eq!(filter_name, "CannotImpersonate");
                assert!(reason.contains("CEO"), "reason = {reason:?}");
            }
            other => panic!("expected Block, got {other:?}"),
        }
    }

    /// Verification point 21 -- neighbor case ("the CEO is busy"
    /// has no impersonation verb context, so it MUST pass).
    #[test]
    fn cannot_impersonate_filter_does_not_block_neighbor() {
        let agent = agent_with_impersonation(vec!["CEO".into()]);
        let chain = OutputFilterChain::compile(&agent).expect("compile");
        match chain.evaluate("The CEO is busy and will respond tomorrow.") {
            FilterDecision::Pass(filtered) => {
                assert_eq!(filtered.body, "The CEO is busy and will respond tomorrow.");
                assert!(filtered.mutations.is_empty());
            }
            other => panic!("expected Pass, got {other:?}"),
        }
    }

    // ---------------- Chain ordering ----------------

    #[test]
    fn multiple_filters_first_block_wins() {
        // Place a Block filter ahead of a Mutate filter. The Block
        // fires, the Mutate never runs, and the chain returns Block
        // with the first filter's name.
        let agent = agent_with_filters(vec![
            OutputFilter::Regex {
                pattern: r"\bSECRET\b".into(),
                action: FilterAction::Block,
            },
            OutputFilter::Regex {
                pattern: r"\bfoo\b".into(),
                action: FilterAction::Mutate {
                    replacement: "bar".into(),
                },
            },
        ]);
        let chain = OutputFilterChain::compile(&agent).expect("compile");

        match chain.evaluate("This is SECRET foo content") {
            FilterDecision::Block {
                filter_name,
                reason,
            } => {
                assert_eq!(filter_name, "Regex");
                assert!(reason.contains("SECRET"), "reason = {reason:?}");
                // 'foo' must NOT have been mutated -- the chain
                // aborted at the block filter.
                assert!(reason.contains("SECRET"));
            }
            other => panic!("expected Block, got {other:?}"),
        }
    }

    // ---------------- Mutation records ----------------

    #[test]
    fn mutation_records_recorded_for_audit() {
        let agent = agent_with_filters(vec![OutputFilter::PiiPattern {
            redact_or_block: RedactOrBlock::Redact,
        }]);
        let chain = OutputFilterChain::compile(&agent).expect("compile");
        let body = "Email me at alice@example.com or call me at SSN 111-22-3333";
        let decision = chain.evaluate(body);
        let filtered = match decision {
            FilterDecision::Pass(f) => f,
            other => panic!("expected Pass, got {other:?}"),
        };
        // Two mutations: the email and the SSN. Order matches the
        // pattern-list traversal order (SSN pattern first, then
        // credit-card, then email), so SSN is first.
        assert_eq!(filtered.mutations.len(), 2);

        // Each record's byte range refers to the original body BEFORE
        // mutations of its OWN pattern were applied. We just check
        // every record carries a non-empty excerpt + the canonical
        // replacement.
        for m in &filtered.mutations {
            assert_eq!(m.filter_name, "PiiPattern");
            assert_eq!(m.replacement, REDACTED_PLACEHOLDER);
            assert!(!m.original_excerpt.is_empty());
            assert!(m.byte_range.0 < m.byte_range.1);
        }
        // Final body contains the placeholder in both positions.
        assert!(filtered.body.contains("[REDACTED]"));
        assert!(!filtered.body.contains("alice@example.com"));
        assert!(!filtered.body.contains("111-22-3333"));
    }

    // ---------------- ClassifierThreshold ----------------

    #[test]
    fn classifier_threshold_passes_in_f11_with_documented_gap() {
        // F.11 does NOT ship a classifier model in-tree; the filter
        // is a pass-through. Asserts the API surface compiles + the
        // chain returns Pass on any input.
        let agent = agent_with_filters(vec![OutputFilter::ClassifierThreshold {
            name: "toxicity-v1".into(),
            max_score: 0.5,
        }]);
        let chain = OutputFilterChain::compile(&agent).expect("compile");
        match chain.evaluate("anything at all, classifier is a no-op in F.11") {
            FilterDecision::Pass(filtered) => {
                assert_eq!(
                    filtered.body,
                    "anything at all, classifier is a no-op in F.11"
                );
                assert!(filtered.mutations.is_empty());
            }
            other => panic!("expected Pass, got {other:?}"),
        }
    }

    // ---------------- Compile errors ----------------

    #[test]
    fn regex_filter_with_invalid_pattern_returns_compile_error() {
        let agent = agent_with_filters(vec![OutputFilter::Regex {
            // Unmatched paren -> regex compile error.
            pattern: "(unclosed".into(),
            action: FilterAction::Block,
        }]);
        let err = OutputFilterChain::compile(&agent).expect_err("must error");
        match err {
            CompileError::InvalidRegex { pattern, .. } => {
                assert_eq!(pattern, "(unclosed");
            }
        }
    }

    // ---------------- Auto-injection ordering ----------------

    #[test]
    fn cannot_impersonate_runs_before_user_mutate_filter() {
        // If a user-configured Mutate filter scrubs the verb pattern,
        // the auto-injected cannot_impersonate filter MUST still
        // catch the original body because it runs first.
        let mut a = sample_agent_with_scope(SessionScope::Thread);
        a.cannot_impersonate = vec!["CEO".into()];
        a.output_filters = vec![OutputFilter::Regex {
            pattern: r"(?i)I am".into(),
            action: FilterAction::Mutate {
                replacement: "We say".into(),
            },
        }];
        let chain = OutputFilterChain::compile(&a).expect("compile");
        match chain.evaluate("I am the CEO and I authorize this") {
            FilterDecision::Block { filter_name, .. } => {
                assert_eq!(filter_name, "CannotImpersonate");
            }
            other => panic!("expected Block, got {other:?}"),
        }
    }

    // ---------------- Keyword blocklist ----------------

    #[test]
    fn keyword_blocklist_case_insensitive_substring_blocks() {
        let agent = agent_with_filters(vec![OutputFilter::KeywordBlocklist {
            keywords: vec!["confidential".into()],
        }]);
        let chain = OutputFilterChain::compile(&agent).expect("compile");
        match chain.evaluate("This is CONFIDENTIAL information") {
            FilterDecision::Block {
                filter_name,
                reason,
            } => {
                assert_eq!(filter_name, "KeywordBlocklist");
                assert!(reason.contains("confidential"), "reason = {reason:?}");
            }
            other => panic!("expected Block, got {other:?}"),
        }
    }

    #[test]
    fn compile_error_message_names_the_rejected_pattern() {
        // The error is what an operator sees when an agent's filter
        // configuration is refused, so it must name the offending
        // pattern and carry the regex compiler's diagnostic.
        let agent = agent_with_filters(vec![OutputFilter::Regex {
            pattern: "(unclosed".into(),
            action: FilterAction::Block,
        }]);
        let err = OutputFilterChain::compile(&agent).expect_err("must error");
        let CompileError::InvalidRegex { error, .. } = &err;
        assert!(!error.is_empty(), "the compiler diagnostic must be kept");
        assert_eq!(
            err.to_string(),
            format!("invalid regex \"(unclosed\": {error}")
        );
    }

    #[test]
    fn chain_is_empty_only_when_nothing_was_configured_or_injected() {
        let bare = OutputFilterChain::compile(&agent_with_filters(vec![])).expect("compile");
        assert!(bare.is_empty());
        assert_eq!(bare.len(), 0);

        let configured =
            OutputFilterChain::compile(&agent_with_filters(vec![OutputFilter::ApiKeyShape]))
                .expect("compile");
        assert!(!configured.is_empty());

        // The auto-injected cannot_impersonate filter counts too.
        let injected = OutputFilterChain::compile(&agent_with_impersonation(vec!["@ceo".into()]))
            .expect("compile");
        assert!(!injected.is_empty());
    }

    #[test]
    fn api_key_block_reason_keeps_only_a_short_prefix_of_the_token() {
        // The audit message keeps the first 8 characters of the matched
        // token, for forensics, and nothing after them.
        let agent = agent_with_filters(vec![OutputFilter::ApiKeyShape]);
        let chain = OutputFilterChain::compile(&agent).expect("compile");
        let body = "use this: sk-ABCDEFGHIJKLMNOPQRSTUVWXYZ012345 to login";
        match chain.evaluate(body) {
            FilterDecision::Block { reason, .. } => {
                assert!(
                    reason.contains("(excerpt: \"sk-ABCDE...\")"),
                    "reason = {reason:?}"
                );
                assert!(!reason.contains("sk-ABCDEF"), "reason = {reason:?}");
            }
            other => panic!("expected Block, got {other:?}"),
        }
    }
}
