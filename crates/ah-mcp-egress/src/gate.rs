// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The egress gate: the one place a cleared payload can be delivered, and the
//! grant-level refusal of a conflicting egress-class mix.
//!
//! TPWI M16 deliverables 4 and 5, from
//! `platform/specs/Third-Party-Web-Integration.md` lines 2226-2261.
//!
//! # Why the ordering claim is a type and not a comment
//!
//! Deliverable 5 says the high-water mark is evaluated **synchronously
//! immediately before** the egress. Every other census axis mutates *whether* a
//! check runs, how strictly, whether its result is observed, whether it survives
//! its input, and what it was handed. None of them mutates *when* — so an
//! ordering claim written as prose above a function body is invisible to all of
//! them, and this campaign shipped that shape untested five times.
//!
//! So the ordering here is carried by a value:
//!
//! - [`EgressClearance`] has private fields, no `Default`, no public
//!   constructor, and is neither `Clone` nor `Copy`.
//! - [`crate::sinks::EgressSink::deliver`] takes one **by value**.
//! - The only place a clearance is constructed is inside [`EgressGate::emit`],
//!   on the line after the authoritative read.
//!
//! Moving the effect above the check is therefore not a mutation that survives a
//! census — it is a mutation that does not compile, because the argument
//! `deliver` needs does not exist yet. And the clearance is consumed, so it
//! cannot be minted once and reused for a later frame after the mark has risen.
//!
//! The runtime half is still required, because the *check* can still be deleted
//! or loosened: `sinks::RecordingSink` (behind `test-doubles`) counts what actually reached the
//! far end, and the verification tests assert **zero** deliveries on every
//! refusal and **exactly one** on each accepted call. "Zero on refusal" alone is
//! satisfied by a path that never delivers at all, which is why the positive
//! control is not optional.

use std::sync::Arc;

use crate::egress_class::{ApprovedFlow, EgressClass};
use crate::sinks::{EgressSink, EgressSinkId, ShieldedPayload};
use crate::taint::{TaintAuthority, TaintCause, TaintScope, TaintStatus};

/// Permission to deliver **one** payload to **one** sink, minted only after a
/// synchronous authoritative read of the task+workspace high-water mark.
///
/// Private fields, no public constructor, no `Default`, not `Clone`, not `Copy`.
/// See the module docs for why each of those matters.
#[derive(Debug)]
pub struct EgressClearance {
    sink: EgressSinkId,
    /// The status the pre-egress read returned. Recorded so the audit line says
    /// what the boundary actually observed, not what it assumed.
    observed: TaintStatus,
    /// The authority's read counter immediately after the read that licensed
    /// this clearance. A clearance carrying a stale sequence is evidence the
    /// read did not happen on this call.
    read_seq: u64,
    /// What is being delivered. Never a secret.
    payload_kind: String,
    _sealed: (),
}

impl EgressClearance {
    /// Which sink this clearance is for.
    pub fn sink(&self) -> &EgressSinkId {
        &self.sink
    }

    /// The status the pre-egress read returned.
    pub fn observed(&self) -> TaintStatus {
        self.observed
    }

    /// The authority read counter that licensed this clearance.
    pub fn read_seq(&self) -> u64 {
        self.read_seq
    }

    /// A one-line audit summary. Never a secret.
    pub fn audit_summary(&self) -> String {
        format!(
            "sink={} payload={} observed={:?} read_seq={}",
            self.sink.id(),
            self.payload_kind,
            self.observed,
            self.read_seq
        )
    }
}

/// Why an egress was refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EgressRefusal {
    /// The task+workspace high-water mark bars this egress, and the user has not
    /// approved the named flow that would license it.
    WorkspaceTainted {
        /// The scope's audit label.
        scope: String,
        /// The sink's audit identifier.
        sink: String,
        /// The class whose invocation raised the mark.
        cause: EgressClass,
        /// The flow the user would have to approve, if one can license it.
        required_flow: Option<ApprovedFlow>,
    },
}

impl std::fmt::Display for EgressRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WorkspaceTainted {
                scope,
                sink,
                cause,
                required_flow,
            } => {
                write!(
                    f,
                    "refusing egress to {sink}: {scope} is marked tainted by a {cause} tool"
                )?;
                match required_flow {
                    Some(flow) => write!(f, "; approving {flow} would license it"),
                    None => write!(f, "; no named flow can license it"),
                }
            }
        }
    }
}

impl std::error::Error for EgressRefusal {}

/// The single chokepoint through which a cleared payload reaches a sink.
///
/// One gate per session; several sessions against the same task and workspace
/// share an [`TaintAuthority`] and therefore share the mark. That sharing is the
/// whole mechanism behind "already-running concurrent sessions inherit the mark":
/// session B's gate holds no cached copy of anything.
pub struct EgressGate {
    authority: Arc<dyn TaintAuthority>,
    scope: TaintScope,
    approved_flows: Vec<ApprovedFlow>,
}

impl EgressGate {
    /// A gate for one session against `scope`.
    ///
    /// `approved_flows` are the named flows the **user** approved at consent. An
    /// empty list is the default, which is the strict reading of spec line 2226.
    pub fn new(
        authority: Arc<dyn TaintAuthority>,
        scope: TaintScope,
        approved_flows: Vec<ApprovedFlow>,
    ) -> Self {
        Self {
            authority,
            scope,
            approved_flows,
        }
    }

    /// The scope this gate enforces against.
    pub fn scope(&self) -> &TaintScope {
        &self.scope
    }

    /// The flows the user approved.
    pub fn approved_flows(&self) -> &[ApprovedFlow] {
        &self.approved_flows
    }

    /// Record that a tool with result class `class` was invoked in this session.
    ///
    /// Raises the task+workspace mark when the class calls for it, and does
    /// nothing when it does not. The decision is not made here: it is made by
    /// [`TaintCause::for_class`], so `site-writeback` and `none` have no way to
    /// produce a cause and therefore no way to taint.
    ///
    /// Returns whether the mark was raised.
    pub fn record_tool_result(&self, class: EgressClass) -> bool {
        match TaintCause::for_class(class) {
            Some(cause) => {
                self.authority.mark_tainted(&self.scope, cause);
                true
            }
            None => false,
        }
    }

    /// The mark as the authority reports it **right now**.
    ///
    /// Exposed for audit and for tests; [`Self::emit`] does not call it, it reads
    /// the authority itself, so a mutation that makes this function lie cannot
    /// make the gate permissive.
    pub fn observe(&self) -> TaintStatus {
        self.authority.read_now(&self.scope)
    }

    /// Deliver `payload` to `sink`, or refuse.
    ///
    /// The **only** way a payload reaches a sink. The read on the line marked
    /// below is the boundary: there is no cached status, no broadcast handler,
    /// and nothing between the read and the delivery except the refusal.
    pub fn emit<P, S>(&self, sink: &S, payload: &P) -> Result<(), EgressRefusal>
    where
        P: ShieldedPayload + ?Sized,
        S: EgressSink + ?Sized,
    {
        let sink_id = sink.id();

        // ---- THE BOUNDARY ----
        // A strongly-consistent read of the authoritative task+workspace status,
        // taken per call, immediately before the effect. Not a cached snapshot,
        // not a value a broadcast handler wrote earlier.
        let observed = self.authority.read_now(&self.scope);
        let read_seq = self.authority.read_count();

        if let TaintStatus::Tainted { by } = observed {
            let required_flow = by.class().approvable_flow_to_site();
            let licensed = match required_flow {
                Some(flow) => self.approved_flows.contains(&flow),
                None => false,
            };
            if !licensed {
                // No clearance is constructed on this path, so there is no value
                // `deliver` could be called with even by mistake.
                return Err(EgressRefusal::WorkspaceTainted {
                    scope: self.scope.label(),
                    sink: sink_id.id(),
                    cause: by.class(),
                    required_flow,
                });
            }
        }

        let clearance = EgressClearance {
            sink: sink_id,
            observed,
            read_seq,
            payload_kind: payload.audit_kind(),
            _sealed: (),
        };
        sink.deliver(clearance, payload.wire_bytes());
        Ok(())
    }
}

/// One tool's declared result egress class, as frozen into the grant's manifest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolEgressDeclaration {
    /// The tool name.
    pub tool: String,
    /// The declared egress class of its **results**.
    pub result_class: EgressClass,
}

/// Why a grant's tool set was refused at consent.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GrantEgressRefusal {
    /// The set mixes a read tool whose results are protected with a write tool
    /// that can reach the site, and the user did not approve the named flow.
    ConflictingEgressClasses {
        /// A tool whose results raise the mark.
        read_tool: String,
        /// Its class.
        read_class: EgressClass,
        /// A tool that can write to the site.
        write_tool: String,
        /// The flow the user would have to approve.
        required_flow: ApprovedFlow,
    },
}

impl std::fmt::Display for GrantEgressRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConflictingEgressClasses {
                read_tool,
                read_class,
                write_tool,
                required_flow,
            } => write!(
                f,
                "refusing this grant: {read_tool} reads {read_class} data and {write_tool} can \
                 write to the site; approve {required_flow} to allow the mix ({})",
                required_flow.consent_copy()
            ),
        }
    }
}

impl std::error::Error for GrantEgressRefusal {}

/// Refuse a grant that mixes protected reads with site writes, unless the
/// matching named flow was approved.
///
/// Spec lines 2226-2230, and the first of the three structural mechanisms
/// deliverable 4 offers. Note the refusal names **both** tools and the flow: a
/// consent screen that said only "conflicting classes" would not let the user
/// decide anything.
///
/// The scan is deterministic — tools are examined in the order given, and the
/// first conflicting pair is reported — so the refusal a user sees does not
/// depend on hash iteration order.
pub fn validate_grant_egress_mix(
    tools: &[ToolEgressDeclaration],
    approved_flows: &[ApprovedFlow],
) -> Result<(), GrantEgressRefusal> {
    for read in tools {
        let Some(required_flow) = read.result_class.approvable_flow_to_site() else {
            continue;
        };
        if approved_flows.contains(&required_flow) {
            continue;
        }
        for write in tools {
            if write.result_class == EgressClass::SiteWriteback {
                return Err(GrantEgressRefusal::ConflictingEgressClasses {
                    read_tool: read.tool.clone(),
                    read_class: read.result_class,
                    write_tool: write.tool.clone(),
                    required_flow,
                });
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::IrreversibleShieldScanner;
    use crate::sinks::{RecordingSink, ShieldedSessionEvent, ThirdPartyMode};
    use crate::taint::InMemoryTaintAuthority;
    use crate::taint::doubles::BroadcastCachedAuthority;

    fn scanner() -> IrreversibleShieldScanner {
        IrreversibleShieldScanner::new(vec![b"sk-ant-SENTINEL".to_vec()]).unwrap()
    }

    fn event(text: &str) -> ShieldedSessionEvent {
        ShieldedSessionEvent::shield("answer", &serde_json::json!({ "text": text }), &scanner()).0
    }

    fn mcp_sink() -> RecordingSink {
        RecordingSink::new(EgressSinkId::ThirdPartyMcp {
            mode: ThirdPartyMode::ModeBInPage,
            server: "page".into(),
        })
    }

    /// The gate performs **exactly one** authoritative read per emit attempt, on
    /// the refusing path as well as the accepting one. A cached implementation
    /// would read fewer; a double-read would be evidence the boundary is not
    /// where it says it is.
    #[test]
    fn t_one_authoritative_read_per_emit_attempt() {
        let authority = Arc::new(InMemoryTaintAuthority::new());
        let scope = TaintScope::new("t", "w").unwrap();
        let gate = EgressGate::new(Arc::clone(&authority) as _, scope.clone(), Vec::new());
        let sink = mcp_sink();

        let before = authority.read_count();
        gate.emit(&sink, &event("hello")).expect("untainted");
        assert_eq!(
            authority.read_count(),
            before + 1,
            "accepting path must read exactly once"
        );
        assert_eq!(sink.delivery_count(), 1);

        gate.record_tool_result(EgressClass::ProviderOnly);
        let before = authority.read_count();
        let refusal = gate.emit(&sink, &event("hello")).expect_err("tainted");
        assert_eq!(
            authority.read_count(),
            before + 1,
            "refusing path must read exactly once"
        );
        assert_eq!(
            sink.delivery_count(),
            1,
            "the refusal must not have delivered"
        );
        match refusal {
            EgressRefusal::WorkspaceTainted {
                cause,
                required_flow,
                ref scope,
                ..
            } => {
                assert_eq!(cause, EgressClass::ProviderOnly);
                assert_eq!(required_flow, Some(ApprovedFlow::ProviderToSite));
                assert_eq!(scope, "task=t/workspace=w");
            }
        }
    }

    /// Which classes taint, driven through the gate's own entry point rather than
    /// through the authority — the caller-provenance axis: a gate that tainted on
    /// every class would make the mark fire for a plain site-writeback tool.
    #[test]
    fn t_only_protected_classes_raise_the_mark() {
        for class in EgressClass::ALL.iter().copied() {
            let authority = Arc::new(InMemoryTaintAuthority::new());
            let scope = TaintScope::new("t", "w").unwrap();
            let gate = EgressGate::new(Arc::clone(&authority) as _, scope, Vec::new());
            let raised = gate.record_tool_result(class);
            assert_eq!(
                raised,
                class.raises_high_water_mark(),
                "{class} disagreed about raising the mark"
            );
            assert_eq!(
                gate.observe().bars_site_egress(),
                class.raises_high_water_mark()
            );
            // The positive/negative pair at one fixed call site: the same emit
            // both refuses for a tainting class and accepts for a non-tainting
            // one, so a vacuous gate cannot make both green.
            let sink = mcp_sink();
            let result = gate.emit(&sink, &event("x"));
            assert_eq!(result.is_err(), class.raises_high_water_mark(), "{class}");
            assert_eq!(
                sink.delivery_count(),
                usize::from(!class.raises_high_water_mark())
            );
        }
    }

    /// An approved named flow licenses the mix. Without this the refusals above
    /// are equally consistent with a gate that refuses every tainted scope
    /// unconditionally, so the flow field would be decorative.
    #[test]
    fn t_an_approved_flow_licenses_the_egress() {
        for (class, flow) in [
            (EgressClass::ProviderOnly, ApprovedFlow::ProviderToSite),
            (EgressClass::CrossConnector, ApprovedFlow::CrossConnector),
        ] {
            let authority = Arc::new(InMemoryTaintAuthority::new());
            let scope = TaintScope::new("t", "w").unwrap();

            // Without the flow: refused.
            let strict = EgressGate::new(Arc::clone(&authority) as _, scope.clone(), Vec::new());
            strict.record_tool_result(class);
            let sink = mcp_sink();
            assert!(strict.emit(&sink, &event("x")).is_err());
            assert_eq!(sink.delivery_count(), 0);

            // With the flow, one variable changed: accepted.
            let licensed = EgressGate::new(Arc::clone(&authority) as _, scope.clone(), vec![flow]);
            let sink2 = mcp_sink();
            assert!(licensed.emit(&sink2, &event("x")).is_ok());
            assert_eq!(sink2.delivery_count(), 1);
            // The clearance must record what the pre-egress read ACTUALLY returned,
            // which on this path is `Tainted` — the egress is licensed, not clean.
            //
            // Census row GA10: hard-coding `observed: TaintStatus::Untainted` in
            // the clearance survived the whole suite, because every other fixture
            // that inspects the audit summary emits from an UNTAINTED scope, where
            // the fabricated value and the true one coincide. An audit field that
            // says the opposite of what the boundary saw is a constant
            // masquerading as a fact.
            let summary = sink2.clearances();
            assert_eq!(summary.len(), 1);
            assert!(
                summary[0].contains("observed=Tainted"),
                "the clearance must record the tainted status it was licensed past: {}",
                summary[0]
            );
            assert!(
                summary[0].contains(&format!("{:?}", class)),
                "the clearance must name the cause: {}",
                summary[0]
            );

            // And the WRONG flow does not license it — otherwise "some approval
            // was present" would be the real predicate.
            let other = match flow {
                ApprovedFlow::ProviderToSite => ApprovedFlow::CrossConnector,
                ApprovedFlow::CrossConnector => ApprovedFlow::ProviderToSite,
            };
            let mismatched = EgressGate::new(Arc::clone(&authority) as _, scope, vec![other]);
            let sink3 = mcp_sink();
            assert!(mismatched.emit(&sink3, &event("x")).is_err());
            assert_eq!(sink3.delivery_count(), 0);
        }
    }

    /// **An asynchronous broadcast is not the boundary.** The same gate code,
    /// with only the authority changed, keeps egressing after the workspace was
    /// tainted — until the broadcast lands. That is the race spec lines 2249-2252
    /// rule out, and the reason the contract check exists.
    #[test]
    fn t_an_async_broadcast_would_race_the_egress() {
        let authoritative = Arc::new(InMemoryTaintAuthority::new());
        let lagging = Arc::new(BroadcastCachedAuthority::new(Arc::clone(&authoritative)));
        let scope = TaintScope::new("t", "w").unwrap();

        let session_a = EgressGate::new(Arc::clone(&lagging) as _, scope.clone(), Vec::new());
        let session_b = EgressGate::new(Arc::clone(&lagging) as _, scope.clone(), Vec::new());
        let sink = mcp_sink();

        session_a.record_tool_result(EgressClass::ProviderOnly);
        // The authoritative store already knows.
        assert!(authoritative.read_now(&scope).bars_site_egress());
        // The lagging read does not, so session B egresses. THIS IS THE BUG the
        // deliverable forbids, demonstrated rather than described.
        assert!(session_b.emit(&sink, &event("exfil")).is_ok());
        assert_eq!(sink.delivery_count(), 1);

        // Once the broadcast lands, session B is barred — proving the double is
        // late rather than broken, which is exactly why lateness is the problem.
        lagging.deliver_broadcast();
        assert!(session_b.emit(&sink, &event("exfil")).is_err());
        assert_eq!(sink.delivery_count(), 1);

        // And the strongly-consistent authority, one variable changed, bars it
        // with no broadcast step at all.
        let strong = EgressGate::new(Arc::clone(&authoritative) as _, scope, Vec::new());
        let sink2 = mcp_sink();
        assert!(strong.emit(&sink2, &event("exfil")).is_err());
        assert_eq!(sink2.delivery_count(), 0);
    }

    /// The clearance records the read that licensed it, and the sink sees it. A
    /// clearance whose `read_seq` did not advance between two emits would be
    /// evidence the read was not per-call.
    #[test]
    fn t_each_clearance_records_its_own_read() {
        let authority = Arc::new(InMemoryTaintAuthority::new());
        let scope = TaintScope::new("t", "w").unwrap();
        let gate = EgressGate::new(Arc::clone(&authority) as _, scope, Vec::new());
        let sink = mcp_sink();
        gate.emit(&sink, &event("a")).unwrap();
        gate.emit(&sink, &event("b")).unwrap();
        let summaries = sink.clearances();
        assert_eq!(summaries.len(), 2);
        assert_ne!(
            summaries[0], summaries[1],
            "two emits shared one read sequence"
        );
        for s in &summaries {
            assert!(
                s.contains("sink=third_party_mcp/mode_b_in_page/page"),
                "{s}"
            );
            assert!(s.contains("observed=Untainted"), "{s}");
        }
    }

    /// The grant-mix refusal: the conflicting pair is refused, the named flow
    /// licenses it, and a set with no conflict is accepted.
    #[test]
    fn t_grant_mix_refusal() {
        let read_provider = ToolEgressDeclaration {
            tool: "read_inbox".into(),
            result_class: EgressClass::ProviderOnly,
        };
        let read_connector = ToolEgressDeclaration {
            tool: "read_crm".into(),
            result_class: EgressClass::CrossConnector,
        };
        let write_site = ToolEgressDeclaration {
            tool: "post_note".into(),
            result_class: EgressClass::SiteWriteback,
        };
        let inert = ToolEgressDeclaration {
            tool: "spellcheck".into(),
            result_class: EgressClass::None,
        };

        // Refused, and the refusal names both tools and the flow.
        let refusal = validate_grant_egress_mix(&[read_provider.clone(), write_site.clone()], &[])
            .expect_err("a provider-only read plus a site write must be refused");
        assert_eq!(
            refusal,
            GrantEgressRefusal::ConflictingEgressClasses {
                read_tool: "read_inbox".into(),
                read_class: EgressClass::ProviderOnly,
                write_tool: "post_note".into(),
                required_flow: ApprovedFlow::ProviderToSite,
            }
        );
        // The rendered message must let a user decide: both tool names and the
        // consent sentence.
        let rendered = refusal.to_string();
        assert!(rendered.contains("read_inbox") && rendered.contains("post_note"));
        assert!(rendered.contains("can reach"));

        // The matching flow licenses it; the other flow does not.
        assert!(
            validate_grant_egress_mix(
                &[read_provider.clone(), write_site.clone()],
                &[ApprovedFlow::ProviderToSite]
            )
            .is_ok()
        );
        assert!(
            validate_grant_egress_mix(
                &[read_provider.clone(), write_site.clone()],
                &[ApprovedFlow::CrossConnector]
            )
            .is_err()
        );

        // Cross-connector needs its own flow.
        assert!(
            validate_grant_egress_mix(&[read_connector.clone(), write_site.clone()], &[]).is_err()
        );
        assert!(
            validate_grant_egress_mix(
                &[read_connector.clone(), write_site.clone()],
                &[ApprovedFlow::CrossConnector]
            )
            .is_ok()
        );

        // No conflict: accepted. Without these the refusals above are consistent
        // with a validator that refuses every non-empty set.
        assert!(validate_grant_egress_mix(&[], &[]).is_ok());
        assert!(validate_grant_egress_mix(&[read_provider.clone(), inert.clone()], &[]).is_ok());
        assert!(validate_grant_egress_mix(&[write_site.clone(), inert.clone()], &[]).is_ok());
        assert!(validate_grant_egress_mix(&[write_site.clone(), write_site.clone()], &[]).is_ok());
        // Order must not matter: the write listed before the read is the same
        // conflict.
        assert!(validate_grant_egress_mix(&[write_site, read_provider], &[]).is_err());
    }
}
