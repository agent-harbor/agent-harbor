// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Engagement filter: pre-session gate that rejects inbound before any
//! sandbox/workspace/LLM cost is incurred. Layer 7 of the security
//! architecture (alongside the audit log for forensic traceability).
//!
//! See `specs/Delegated-Agent-Layer.md` §"Configuration model"
//! ([`EngagementFilter`]) and §"Session lifecycle" step 2.
//!
//! # Design
//!
//! The gateway evaluates a single inbound (modeled by
//! [`InboundMetadata`]) against the agent's [`EngagementFilter`] and
//! emits an [`EngagementDecision`]. On `Reject`, an `engagement_reject`
//! row is appended to `delegated_agent_audit_log` via the
//! [`AuditWriter`] trait (shared with the F.6 Tool Gateway). On
//! `Accept`, no audit row is written at this layer -- the
//! session-spawn audit row from F.4 covers that path.
//!
//! # Ordering
//!
//! Checks run in a fixed order so two configurations that overlap
//! produce a predictable rejection reason:
//!
//! 1. `block_authors` (cheapest, identifier-equality only).
//! 2. `min_author_reputation`.
//! 3. `min_author_age_days`.
//! 4. `min_followers`.
//! 5. `block_keywords` (case-insensitive substring match on `body`).
//! 6. `allowed_languages` (allowlist check).
//! 7. `spam_classifier_threshold` (numeric compare).
//! 8. `custom_rules` -- documented placeholder; per-rule expression
//!    evaluation is a future extension and is deliberately left as a
//!    no-op here.
//!
//! When optional metadata is absent (e.g. `author_reputation = None`)
//! the corresponding check is **skipped**, not failed. The host
//! adapter may not always have the data; we deliberately do not
//! reject just because we are uncertain.
//!
//! # Why this matters
//!
//! Without this gate, every inbound (including obvious spam) would
//! provision a sandbox + workspace + LLM call. The engagement filter
//! is the cheapest possible cost gate; the spec calls it out as one
//! of the load-bearing layers of the prompt-injection /
//! spam-resistance defense (verification points 13--16).

use std::sync::Arc;

use ah_domain_types::delegated_agent::{DelegatedAgent, EngagementFilter};
use chrono::Utc;

use crate::outbound::QuotaGateLike;
use crate::quota_gate::{QuotaDecision, QuotaRejectReason};
use crate::tool_gateway::AuditWriter;

// =====================================================================
// Public data types
// =====================================================================

/// Inbound metadata the engagement filter evaluates. Borrowed-data
/// struct so callers can pass references without forcing an
/// allocation per check.
#[derive(Debug, Clone, Copy)]
pub struct InboundMetadata<'a> {
    /// Free-form body the LLM would have seen (used for keyword +
    /// language + classifier checks).
    pub body: &'a str,
    /// Platform-specific author identifier (e.g. `@handle`).
    pub author_id: &'a str,
    /// Optional author reputation score (when the upstream adapter
    /// populates it). When `None`, the `min_author_reputation` check
    /// is skipped rather than failed.
    pub author_reputation: Option<i32>,
    /// Optional author account age in days. When `None`, the
    /// `min_author_age_days` check is skipped.
    pub author_age_days: Option<u32>,
    /// Optional follower count. When `None`, the `min_followers`
    /// check is skipped.
    pub author_followers: Option<u32>,
    /// Optional detected/declared language (ISO 639-1 like `"en"`,
    /// `"es"`). When `None`, the `allowed_languages` check is
    /// skipped.
    pub detected_language: Option<&'a str>,
    /// Optional spam-classifier score in `[0.0, 1.0]`; higher = more
    /// spammy. When `None`, the `spam_classifier_threshold` check is
    /// skipped.
    pub spam_classifier_score: Option<f32>,
}

/// Outcome of [`EngagementGateway::evaluate`].
#[derive(Debug, Clone, PartialEq)]
pub enum EngagementDecision {
    /// Inbound passes all configured checks; the caller may proceed
    /// to session resolution.
    Accept,
    /// Inbound failed a check. The audit row has already been
    /// written by the time `evaluate` returns this variant.
    Reject(EngagementRejectReason),
}

impl EngagementDecision {
    /// True for [`EngagementDecision::Accept`].
    pub fn is_accepted(&self) -> bool {
        matches!(self, EngagementDecision::Accept)
    }
}

/// Why an inbound was rejected. Carries enough detail for the audit
/// log to be useful forensically.
#[derive(Debug, Clone, PartialEq)]
pub enum EngagementRejectReason {
    /// Author reputation is below the configured floor.
    AuthorBelowMinReputation {
        /// Author identifier.
        author_id: String,
        /// Observed reputation.
        reputation: i32,
        /// Configured threshold.
        threshold: i32,
    },
    /// Author account age (days) is below the configured floor.
    AuthorBelowMinAgeDays {
        /// Author identifier.
        author_id: String,
        /// Observed age in days.
        age_days: u32,
        /// Configured threshold in days.
        threshold: u32,
    },
    /// Author follower count is below the configured floor.
    AuthorBelowMinFollowers {
        /// Author identifier.
        author_id: String,
        /// Observed follower count.
        followers: u32,
        /// Configured threshold.
        threshold: u32,
    },
    /// Author identifier appears in `block_authors`.
    BlockedAuthor {
        /// Author identifier.
        author_id: String,
    },
    /// Body contains a `block_keywords` substring (case-insensitive
    /// match).
    BlockedKeyword {
        /// The matched keyword (as configured).
        keyword: String,
    },
    /// Detected language is not in the `allowed_languages` list.
    LanguageNotAllowed {
        /// The detected language tag.
        detected: String,
    },
    /// Spam-classifier score is at or above the configured threshold.
    SpamClassifierExceeded {
        /// Observed score.
        score: f32,
        /// Configured threshold.
        threshold: f32,
    },
    /// A custom engagement rule rejected the inbound. (Reserved for
    /// the future custom-rule evaluator.)
    CustomRuleRejected {
        /// Rule identifier (its name).
        rule_id: String,
        /// Free-form reason supplied by the rule evaluator.
        reason: String,
    },
    /// F.13 rate-quota or cost-budget rejection.  Carried so the
    /// engagement-reject audit row records the QuotaGate reason
    /// structurally.  Closes the F.7 verification entry
    /// `engagement_filter_rate_limit_fails_closed`.
    QuotaExceeded {
        /// Structured QuotaGate reason.
        reason: QuotaRejectReason,
    },
    /// F.13 quota-store error.  FAIL-CLOSED: a storage error MUST
    /// reject the inbound rather than silently letting it through
    /// unmetered.
    QuotaStorageError {
        /// Diagnostic from the QuotaStore.
        message: String,
    },
}

impl EngagementRejectReason {
    /// Stable reason tag suitable for the audit-log payload's
    /// `reason` field. Distinct from the [`Debug`] form so future
    /// variant renames do not silently shift the on-disk tag.
    pub fn tag(&self) -> &'static str {
        match self {
            EngagementRejectReason::AuthorBelowMinReputation { .. } => {
                "author_below_min_reputation"
            }
            EngagementRejectReason::AuthorBelowMinAgeDays { .. } => "author_below_min_age_days",
            EngagementRejectReason::AuthorBelowMinFollowers { .. } => "author_below_min_followers",
            EngagementRejectReason::BlockedAuthor { .. } => "blocked_author",
            EngagementRejectReason::BlockedKeyword { .. } => "blocked_keyword",
            EngagementRejectReason::LanguageNotAllowed { .. } => "language_not_allowed",
            EngagementRejectReason::SpamClassifierExceeded { .. } => "spam_classifier_exceeded",
            EngagementRejectReason::CustomRuleRejected { .. } => "custom_rule_rejected",
            EngagementRejectReason::QuotaExceeded { .. } => "quota_exceeded",
            EngagementRejectReason::QuotaStorageError { .. } => "quota_storage_error",
        }
    }

    /// JSON payload included in the `engagement_reject` audit row.
    /// Includes the discriminating tag plus the structured fields,
    /// so an operator paging the audit log can see at a glance which
    /// rule rejected this inbound.
    pub fn audit_payload(&self) -> serde_json::Value {
        match self {
            EngagementRejectReason::AuthorBelowMinReputation {
                author_id,
                reputation,
                threshold,
            } => serde_json::json!({
                "reason": self.tag(),
                "author_id": author_id,
                "reputation": reputation,
                "threshold": threshold,
            }),
            EngagementRejectReason::AuthorBelowMinAgeDays {
                author_id,
                age_days,
                threshold,
            } => serde_json::json!({
                "reason": self.tag(),
                "author_id": author_id,
                "age_days": age_days,
                "threshold": threshold,
            }),
            EngagementRejectReason::AuthorBelowMinFollowers {
                author_id,
                followers,
                threshold,
            } => serde_json::json!({
                "reason": self.tag(),
                "author_id": author_id,
                "followers": followers,
                "threshold": threshold,
            }),
            EngagementRejectReason::BlockedAuthor { author_id } => serde_json::json!({
                "reason": self.tag(),
                "author_id": author_id,
            }),
            EngagementRejectReason::BlockedKeyword { keyword } => serde_json::json!({
                "reason": self.tag(),
                "keyword": keyword,
            }),
            EngagementRejectReason::LanguageNotAllowed { detected } => serde_json::json!({
                "reason": self.tag(),
                "detected": detected,
            }),
            EngagementRejectReason::SpamClassifierExceeded { score, threshold } => {
                serde_json::json!({
                    "reason": self.tag(),
                    "score": score,
                    "threshold": threshold,
                })
            }
            EngagementRejectReason::CustomRuleRejected { rule_id, reason } => serde_json::json!({
                "reason": self.tag(),
                "rule_id": rule_id,
                "explanation": reason,
            }),
            EngagementRejectReason::QuotaExceeded { reason } => serde_json::json!({
                "reason": self.tag(),
                "quota": reason.audit_payload(),
            }),
            EngagementRejectReason::QuotaStorageError { message } => serde_json::json!({
                "reason": self.tag(),
                "message": message,
            }),
        }
    }
}

// =====================================================================
// EngagementGateway
// =====================================================================

/// Per-agent engagement filter. Holds the filter snapshot + an
/// [`AuditWriter`] so the rejection path can persist forensic data
/// without round-tripping through the SessionManager.
///
/// `Clone`-cheap: the filter is small and the audit writer is an
/// `Arc<dyn AuditWriter>`.
#[derive(Clone)]
pub struct EngagementGateway {
    filter: EngagementFilter,
    audit_writer: Arc<dyn AuditWriter>,
    /// F.13 QuotaGate.  When wired, [`EngagementGateway::accept`]
    /// consults it after the filter chain returns Accept; a quota or
    /// cost-budget reject closes the F.7 pending verification
    /// `engagement_filter_rate_limit_fails_closed`.
    quota_gate: Option<Arc<dyn QuotaGateLike>>,
}

impl EngagementGateway {
    /// Build a gateway from a filter snapshot.
    pub fn new(filter: EngagementFilter, audit_writer: Arc<dyn AuditWriter>) -> Self {
        Self {
            filter,
            audit_writer,
            quota_gate: None,
        }
    }

    /// Builder-style: install a [`QuotaGate`].  When wired, the
    /// [`Self::accept`] entry point consults the gate after the
    /// filter chain returns Accept.
    pub fn with_quota_gate<G: QuotaGateLike + 'static>(mut self, gate: Arc<G>) -> Self {
        self.quota_gate = Some(gate);
        self
    }

    /// Evaluate an inbound. On `Reject`, an `engagement_reject` audit
    /// row is recorded. On `Accept`, no audit row is written at this
    /// layer; the session-spawn audit row (F.4) covers the
    /// post-acceptance path.
    ///
    /// Errors writing the audit row are logged via `tracing` but do
    /// NOT change the decision -- the security gate is independent
    /// of the audit-log availability.
    /// F.13: full inbound acceptance pipeline.
    ///
    /// Order:
    /// 1. F.7 filter chain via [`Self::evaluate`].  Reject short-circuits.
    /// 2. F.13 QuotaGate (`check_inbound`).  Reject short-circuits;
    ///    storage errors FAIL CLOSED.
    /// 3. On Accept: increment the inbound-hour counter so the next
    ///    inbound observes the post-acceptance state.
    ///
    /// The F.7 filter chain runs first because filter rejects are
    /// cheaper than DB consults and do not burn quota slots.
    pub async fn accept(
        &self,
        agent: &DelegatedAgent,
        inbound: &InboundMetadata<'_>,
    ) -> EngagementDecision {
        let decision = self.evaluate(&agent.id, inbound).await;
        if !decision.is_accepted() {
            return decision;
        }
        let Some(gate) = &self.quota_gate else {
            // No quota gate wired -- fall back to the F.7 surface.
            return decision;
        };
        let now = Utc::now();
        match gate.check_inbound(agent, &agent.org_id, now).await {
            Ok(QuotaDecision::Allow) => {
                // Best-effort increment.  Failure here does NOT change
                // the decision (we already chose Accept) but is
                // logged.
                if let Err(err) = gate.record_inbound_accepted(agent, &agent.org_id, now).await {
                    tracing::warn!(
                        target: "ah_delegated_agent_session::engagement",
                        error = %err,
                        delegated_agent_id = %agent.id,
                        "post-acceptance inbound counter increment failed",
                    );
                }
                EngagementDecision::Accept
            }
            Ok(QuotaDecision::Reject { reason }) => {
                let reject = EngagementRejectReason::QuotaExceeded { reason };
                self.record_quota_reject(&agent.id, inbound, &reject).await;
                EngagementDecision::Reject(reject)
            }
            Err(err) => {
                let reject = EngagementRejectReason::QuotaStorageError {
                    message: err.to_string(),
                };
                self.record_quota_reject(&agent.id, inbound, &reject).await;
                EngagementDecision::Reject(reject)
            }
        }
    }

    async fn record_quota_reject(
        &self,
        delegated_agent_id: &str,
        inbound: &InboundMetadata<'_>,
        reason: &EngagementRejectReason,
    ) {
        if let Err(err) = self
            .audit_writer
            .record_engagement_reject(
                delegated_agent_id,
                inbound.author_id,
                reason.tag(),
                reason.audit_payload(),
            )
            .await
        {
            tracing::error!(
                target: "ah_delegated_agent_session::engagement",
                error = %err,
                delegated_agent_id = %delegated_agent_id,
                author_id = %inbound.author_id,
                reason = %reason.tag(),
                "failed to record quota-exceeded engagement_reject audit entry",
            );
        }
    }

    /// Evaluate the F.7 filter chain on an inbound.  Existing F.7
    /// entry point; preserved for callers that don't want the F.13
    /// quota gate (e.g. the unit tests that focus on filter logic).
    pub async fn evaluate(
        &self,
        delegated_agent_id: &str,
        inbound: &InboundMetadata<'_>,
    ) -> EngagementDecision {
        let decision = self.decide(inbound);
        if let EngagementDecision::Reject(reason) = &decision {
            if let Err(err) = self
                .audit_writer
                .record_engagement_reject(
                    delegated_agent_id,
                    inbound.author_id,
                    reason.tag(),
                    reason.audit_payload(),
                )
                .await
            {
                tracing::error!(
                    target: "ah_delegated_agent_session::engagement",
                    error = %err,
                    delegated_agent_id = %delegated_agent_id,
                    author_id = %inbound.author_id,
                    reason = %reason.tag(),
                    "failed to record engagement_reject audit entry",
                );
            }
        }
        decision
    }

    // -----------------------------------------------------------------
    // Internals
    // -----------------------------------------------------------------

    fn decide(&self, inbound: &InboundMetadata<'_>) -> EngagementDecision {
        // 1. block_authors -- exact identifier match.
        if self.filter.block_authors.iter().any(|a| a == inbound.author_id) {
            return EngagementDecision::Reject(EngagementRejectReason::BlockedAuthor {
                author_id: inbound.author_id.to_string(),
            });
        }

        // 2. min_author_reputation.
        if let Some(threshold) = self.filter.min_author_reputation {
            if let Some(score) = inbound.author_reputation {
                if score < threshold {
                    return EngagementDecision::Reject(
                        EngagementRejectReason::AuthorBelowMinReputation {
                            author_id: inbound.author_id.to_string(),
                            reputation: score,
                            threshold,
                        },
                    );
                }
            }
        }

        // 3. min_author_age_days.
        if let Some(threshold) = self.filter.min_author_age_days {
            if let Some(age) = inbound.author_age_days {
                if age < threshold {
                    return EngagementDecision::Reject(
                        EngagementRejectReason::AuthorBelowMinAgeDays {
                            author_id: inbound.author_id.to_string(),
                            age_days: age,
                            threshold,
                        },
                    );
                }
            }
        }

        // 4. min_followers.
        if let Some(threshold) = self.filter.min_followers {
            if let Some(count) = inbound.author_followers {
                if count < threshold {
                    return EngagementDecision::Reject(
                        EngagementRejectReason::AuthorBelowMinFollowers {
                            author_id: inbound.author_id.to_string(),
                            followers: count,
                            threshold,
                        },
                    );
                }
            }
        }

        // 5. block_keywords -- case-insensitive substring match.
        if !self.filter.block_keywords.is_empty() {
            let body_lc = inbound.body.to_lowercase();
            for kw in &self.filter.block_keywords {
                if kw.is_empty() {
                    continue;
                }
                let kw_lc = kw.to_lowercase();
                if body_lc.contains(&kw_lc) {
                    return EngagementDecision::Reject(EngagementRejectReason::BlockedKeyword {
                        keyword: kw.clone(),
                    });
                }
            }
        }

        // 6. allowed_languages -- allowlist check.
        if let Some(list) = self.filter.allowed_languages.as_ref() {
            if let Some(lang) = inbound.detected_language {
                if !list.iter().any(|l| l.eq_ignore_ascii_case(lang)) {
                    return EngagementDecision::Reject(
                        EngagementRejectReason::LanguageNotAllowed {
                            detected: lang.to_string(),
                        },
                    );
                }
            }
        }

        // 7. spam_classifier_threshold.
        if let Some(threshold) = self.filter.spam_classifier_threshold {
            if let Some(score) = inbound.spam_classifier_score {
                if score >= threshold {
                    return EngagementDecision::Reject(
                        EngagementRejectReason::SpamClassifierExceeded { score, threshold },
                    );
                }
            }
        }

        // 8. custom_rules -- documented placeholder. The
        //    EngagementRule type only carries an opaque expression
        //    string; an actual rule evaluator (mini-DSL or sandboxed
        //    expression engine) is out of scope for F.7 and tracked
        //    as a future extension. We deliberately accept here
        //    rather than reject so existing presets that include
        //    placeholder rules do not silently block all inbound.
        let _ = &self.filter.custom_rules;

        EngagementDecision::Accept
    }
}

// =====================================================================
// AuditWriter extension
// =====================================================================

/// Internal helper used by [`AuditWriter`] implementors that do not
/// override [`AuditWriter::record_engagement_reject`]. Defined here
/// so the trait can live next to its primary consumer (F.6) while
/// F.7 wires the engagement-specific recording method.
#[allow(dead_code)]
pub(crate) fn engagement_reject_kind() -> &'static str {
    "engagement_reject"
}

// =====================================================================
// Tests
// =====================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool_gateway::{AuditWriterError, TestAuditWriter};
    use ah_domain_types::delegated_agent::{EngagementFilter, EngagementRule};

    fn writer() -> Arc<TestAuditWriter> {
        Arc::new(TestAuditWriter::new())
    }

    fn empty_inbound<'a>(body: &'a str, author: &'a str) -> InboundMetadata<'a> {
        InboundMetadata {
            body,
            author_id: author,
            author_reputation: None,
            author_age_days: None,
            author_followers: None,
            detected_language: None,
            spam_classifier_score: None,
        }
    }

    // --- block_authors ------------------------------------------------

    #[tokio::test]
    async fn engagement_filter_blocks_author_in_block_list() {
        let filter = EngagementFilter {
            block_authors: vec!["@spammer".into()],
            ..EngagementFilter::default()
        };
        let w = writer();
        let gw = EngagementGateway::new(filter, w.clone());
        let inbound = empty_inbound("hello", "@spammer");
        let decision = gw.evaluate("agent-1", &inbound).await;
        match decision {
            EngagementDecision::Reject(EngagementRejectReason::BlockedAuthor { author_id }) => {
                assert_eq!(author_id, "@spammer");
            }
            other => panic!("expected BlockedAuthor reject, got {other:?}"),
        }
        let entries = w.engagement_entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].delegated_agent_id, "agent-1");
        assert_eq!(entries[0].author_id, "@spammer");
        assert_eq!(entries[0].reason_tag, "blocked_author");
    }

    // --- empty filter -------------------------------------------------

    #[tokio::test]
    async fn engagement_filter_accepts_when_no_filter_matches() {
        let filter = EngagementFilter::default();
        let w = writer();
        let gw = EngagementGateway::new(filter, w.clone());
        let inbound = empty_inbound("hello", "@alice");
        let decision = gw.evaluate("agent-1", &inbound).await;
        assert!(decision.is_accepted(), "empty filter must accept");
        assert!(
            w.engagement_entries().is_empty(),
            "accept must not write engagement audit row"
        );
    }

    // --- reputation ---------------------------------------------------

    #[tokio::test]
    async fn engagement_filter_rejects_low_reputation() {
        let filter = EngagementFilter {
            min_author_reputation: Some(50),
            ..EngagementFilter::default()
        };
        let w = writer();
        let gw = EngagementGateway::new(filter, w.clone());
        let mut inbound = empty_inbound("hello", "@alice");
        inbound.author_reputation = Some(10);
        let decision = gw.evaluate("agent-1", &inbound).await;
        match decision {
            EngagementDecision::Reject(EngagementRejectReason::AuthorBelowMinReputation {
                author_id,
                reputation,
                threshold,
            }) => {
                assert_eq!(author_id, "@alice");
                assert_eq!(reputation, 10);
                assert_eq!(threshold, 50);
            }
            other => panic!("expected AuthorBelowMinReputation, got {other:?}"),
        }
        assert_eq!(w.engagement_entries().len(), 1);
    }

    #[tokio::test]
    async fn engagement_filter_skips_unknown_reputation() {
        let filter = EngagementFilter {
            min_author_reputation: Some(50),
            ..EngagementFilter::default()
        };
        let w = writer();
        let gw = EngagementGateway::new(filter, w.clone());
        let inbound = empty_inbound("hello", "@alice"); // reputation = None
        let decision = gw.evaluate("agent-1", &inbound).await;
        assert!(
            decision.is_accepted(),
            "absent reputation must skip check, not reject"
        );
        assert!(w.engagement_entries().is_empty());
    }

    // --- age ----------------------------------------------------------

    #[tokio::test]
    async fn engagement_filter_rejects_low_account_age() {
        let filter = EngagementFilter {
            min_author_age_days: Some(30),
            ..EngagementFilter::default()
        };
        let w = writer();
        let gw = EngagementGateway::new(filter, w.clone());
        let mut inbound = empty_inbound("hello", "@alice");
        inbound.author_age_days = Some(2);
        let decision = gw.evaluate("agent-1", &inbound).await;
        match decision {
            EngagementDecision::Reject(EngagementRejectReason::AuthorBelowMinAgeDays {
                author_id,
                age_days,
                threshold,
            }) => {
                assert_eq!(author_id, "@alice");
                assert_eq!(age_days, 2);
                assert_eq!(threshold, 30);
            }
            other => panic!("expected AuthorBelowMinAgeDays, got {other:?}"),
        }
        let entries = w.engagement_entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].reason_tag, "author_below_min_age_days");
    }

    // --- followers ----------------------------------------------------

    #[tokio::test]
    async fn engagement_filter_rejects_low_followers() {
        let filter = EngagementFilter {
            min_followers: Some(100),
            ..EngagementFilter::default()
        };
        let w = writer();
        let gw = EngagementGateway::new(filter, w.clone());
        let mut inbound = empty_inbound("hello", "@alice");
        inbound.author_followers = Some(3);
        let decision = gw.evaluate("agent-1", &inbound).await;
        match decision {
            EngagementDecision::Reject(EngagementRejectReason::AuthorBelowMinFollowers {
                author_id,
                followers,
                threshold,
            }) => {
                assert_eq!(author_id, "@alice");
                assert_eq!(followers, 3);
                assert_eq!(threshold, 100);
            }
            other => panic!("expected AuthorBelowMinFollowers, got {other:?}"),
        }
        let entries = w.engagement_entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].reason_tag, "author_below_min_followers");
    }

    // --- block_keywords -----------------------------------------------

    #[tokio::test]
    async fn engagement_filter_rejects_blocked_keyword_case_insensitive() {
        let filter = EngagementFilter {
            block_keywords: vec!["spam".into()],
            ..EngagementFilter::default()
        };
        let w = writer();
        let gw = EngagementGateway::new(filter, w.clone());
        let inbound = empty_inbound("This is SpAM!", "@alice");
        let decision = gw.evaluate("agent-1", &inbound).await;
        match decision {
            EngagementDecision::Reject(EngagementRejectReason::BlockedKeyword { keyword }) => {
                // We persist the keyword as configured (lowercase
                // here), not as matched in the body -- the audit-log
                // operator wants to know which rule triggered.
                assert_eq!(keyword, "spam");
            }
            other => panic!("expected BlockedKeyword, got {other:?}"),
        }
        let entries = w.engagement_entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].reason_tag, "blocked_keyword");
    }

    // --- language allowlist -------------------------------------------

    #[tokio::test]
    async fn engagement_filter_rejects_disallowed_language() {
        let filter = EngagementFilter {
            allowed_languages: Some(vec!["en".into()]),
            ..EngagementFilter::default()
        };
        let w = writer();
        let gw = EngagementGateway::new(filter, w.clone());
        let mut inbound = empty_inbound("Привет!", "@alice");
        inbound.detected_language = Some("ru");
        let decision = gw.evaluate("agent-1", &inbound).await;
        match decision {
            EngagementDecision::Reject(EngagementRejectReason::LanguageNotAllowed { detected }) => {
                assert_eq!(detected, "ru");
            }
            other => panic!("expected LanguageNotAllowed, got {other:?}"),
        }
        let entries = w.engagement_entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].reason_tag, "language_not_allowed");
    }

    #[tokio::test]
    async fn engagement_filter_skips_unknown_language() {
        let filter = EngagementFilter {
            allowed_languages: Some(vec!["en".into()]),
            ..EngagementFilter::default()
        };
        let w = writer();
        let gw = EngagementGateway::new(filter, w.clone());
        let inbound = empty_inbound("hello", "@alice"); // detected_language = None
        let decision = gw.evaluate("agent-1", &inbound).await;
        assert!(
            decision.is_accepted(),
            "absent language must skip check, not reject"
        );
        assert!(w.engagement_entries().is_empty());
    }

    // --- spam classifier ----------------------------------------------

    #[tokio::test]
    async fn engagement_filter_rejects_high_spam_score() {
        let filter = EngagementFilter {
            spam_classifier_threshold: Some(0.75),
            ..EngagementFilter::default()
        };
        let w = writer();
        let gw = EngagementGateway::new(filter, w.clone());
        let mut inbound = empty_inbound("hello", "@alice");
        inbound.spam_classifier_score = Some(0.9);
        let decision = gw.evaluate("agent-1", &inbound).await;
        match decision {
            EngagementDecision::Reject(EngagementRejectReason::SpamClassifierExceeded {
                score,
                threshold,
            }) => {
                assert!((score - 0.9).abs() < f32::EPSILON);
                assert!((threshold - 0.75).abs() < f32::EPSILON);
            }
            other => panic!("expected SpamClassifierExceeded, got {other:?}"),
        }
        let entries = w.engagement_entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].reason_tag, "spam_classifier_exceeded");
    }

    #[tokio::test]
    async fn engagement_filter_accepts_low_spam_score() {
        let filter = EngagementFilter {
            spam_classifier_threshold: Some(0.75),
            ..EngagementFilter::default()
        };
        let w = writer();
        let gw = EngagementGateway::new(filter, w.clone());
        let mut inbound = empty_inbound("hello", "@alice");
        inbound.spam_classifier_score = Some(0.5);
        let decision = gw.evaluate("agent-1", &inbound).await;
        assert!(decision.is_accepted(), "below-threshold score must accept");
        assert!(w.engagement_entries().is_empty());
    }

    // --- ordering -----------------------------------------------------

    #[tokio::test]
    async fn engagement_filter_multiple_rules_first_match_wins() {
        // Author is BOTH in block_authors AND has low reputation.
        // Per the documented ordering, block_authors fires first.
        let filter = EngagementFilter {
            block_authors: vec!["@spammer".into()],
            min_author_reputation: Some(50),
            ..EngagementFilter::default()
        };
        let w = writer();
        let gw = EngagementGateway::new(filter, w.clone());
        let mut inbound = empty_inbound("hello", "@spammer");
        inbound.author_reputation = Some(0); // would also fail rep check
        let decision = gw.evaluate("agent-1", &inbound).await;
        match decision {
            EngagementDecision::Reject(EngagementRejectReason::BlockedAuthor { .. }) => {}
            other => panic!("expected BlockedAuthor (block_authors fires first), got {other:?}"),
        }
        let entries = w.engagement_entries();
        assert_eq!(
            entries.len(),
            1,
            "exactly one audit row even when multiple rules match"
        );
        assert_eq!(entries[0].reason_tag, "blocked_author");
    }

    // --- custom_rules placeholder -------------------------------------

    #[tokio::test]
    async fn engagement_filter_custom_rules_are_no_op() {
        // Document the placeholder behavior: even with a non-empty
        // custom_rules list, the gateway accepts. This is intentional
        // -- a future milestone will wire the real expression
        // evaluator. Until then, custom_rules ride along on the
        // config surface without silently blocking inbound.
        let filter = EngagementFilter {
            custom_rules: vec![EngagementRule {
                name: "noop".into(),
                expression: "false".into(),
            }],
            ..EngagementFilter::default()
        };
        let w = writer();
        let gw = EngagementGateway::new(filter, w.clone());
        let inbound = empty_inbound("hello", "@alice");
        let decision = gw.evaluate("agent-1", &inbound).await;
        assert!(decision.is_accepted());
        assert!(w.engagement_entries().is_empty());
    }

    // --- AuditWriter Error path ---------------------------------------

    #[tokio::test]
    async fn engagement_audit_writer_failure_does_not_change_decision() {
        // A writer that always errors must NOT cause the gateway to
        // change the security outcome.
        struct FailingWriter;
        #[async_trait::async_trait]
        impl AuditWriter for FailingWriter {
            async fn record_tool_call(
                &self,
                _: &str,
                _: &str,
                _: &str,
                _: bool,
                _: Option<&str>,
            ) -> Result<(), AuditWriterError> {
                Err(AuditWriterError::Store("nope".into()))
            }
            async fn record_engagement_reject(
                &self,
                _: &str,
                _: &str,
                _: &str,
                _: serde_json::Value,
            ) -> Result<(), AuditWriterError> {
                Err(AuditWriterError::Store("nope".into()))
            }
        }
        let filter = EngagementFilter {
            block_authors: vec!["@spammer".into()],
            ..EngagementFilter::default()
        };
        let gw = EngagementGateway::new(filter, Arc::new(FailingWriter));
        let inbound = empty_inbound("hello", "@spammer");
        let decision = gw.evaluate("agent-1", &inbound).await;
        assert!(matches!(
            decision,
            EngagementDecision::Reject(EngagementRejectReason::BlockedAuthor { .. })
        ));
    }

    // --- accept(): the filter chain runs before the quota gate ---------

    /// A gateway with a quota gate wired whose ledger and counters are
    /// empty, so every quota check has headroom.
    fn gateway_with_quota_gate(
        filter: EngagementFilter,
        w: Arc<TestAuditWriter>,
    ) -> (
        EngagementGateway,
        Arc<crate::quota_gate::InMemoryQuotaStore>,
    ) {
        let store = Arc::new(crate::quota_gate::InMemoryQuotaStore::new());
        let gate = Arc::new(crate::quota_gate::QuotaGate::new(store.clone()));
        (
            EngagementGateway::new(filter, w).with_quota_gate(gate),
            store,
        )
    }

    /// The inbound-hour counter the quota gate keeps for `agent`, summed
    /// over the hour buckets between `before` and `after` (one bucket
    /// unless the call straddled an hour boundary).
    fn inbound_count(
        store: &crate::quota_gate::InMemoryQuotaStore,
        agent: &DelegatedAgent,
        before: String,
        after: String,
    ) -> u64 {
        let mut hours = vec![before];
        if after != hours[0] {
            hours.push(after);
        }
        hours
            .iter()
            .map(|hour| {
                store.raw_counter(
                    &agent.org_id,
                    &agent.id,
                    crate::quota_gate::BucketKind::InboundHour,
                    hour,
                )
            })
            .sum()
    }

    /// `accept` runs the filter chain first and a filter reject
    /// short-circuits it (module docs, `accept` "Order" step 1): even
    /// with a quota gate that has headroom wired, the inbound stays
    /// rejected for the filter's reason and burns no inbound-hour slot.
    #[tokio::test]
    async fn accept_keeps_a_filter_reject_when_the_quota_gate_has_headroom() {
        let mut agent = crate::test_support::sample_agent_with_scope(
            ah_domain_types::delegated_agent::SessionScope::Thread,
        );
        agent.engagement_filter = EngagementFilter {
            block_authors: vec!["@spammer".into()],
            ..EngagementFilter::default()
        };
        let w = writer();
        let (gw, store) = gateway_with_quota_gate(agent.engagement_filter.clone(), w.clone());

        let before = crate::quota_gate::hour_bucket_key(Utc::now());
        let decision = gw.accept(&agent, &empty_inbound("hello", "@spammer")).await;
        let after = crate::quota_gate::hour_bucket_key(Utc::now());

        match decision {
            EngagementDecision::Reject(EngagementRejectReason::BlockedAuthor { author_id }) => {
                assert_eq!(author_id, "@spammer");
            }
            other => panic!("a blocked author must stay rejected, got {other:?}"),
        }
        assert_eq!(
            inbound_count(&store, &agent, before, after),
            0,
            "a filter reject must not consume an inbound-hour quota slot"
        );
        let entries = w.engagement_entries();
        assert_eq!(
            entries.len(),
            1,
            "exactly the filter's engagement_reject row"
        );
        assert_eq!(entries[0].reason_tag, "blocked_author");
    }
}
