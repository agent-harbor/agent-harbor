// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The claim authority: central assignment of an account's pool members
//! through the reserve-to-consume claim path (`specs/Credentials-Management.md`
//! VAR-AREQ3 and `MAS-INV24`, gap G1; `specs/Vault-Account-Credentials.md`
//! § Pooled credentials, admission and central assignment, decisions Q122 and
//! Q84; milestones M27.3 and M27.4 of
//! `milestones/Credential-Automation.milestones.org`).
//!
//! # The claim path
//!
//! [`ClaimAuthority::claim`] assigns one usable member of an account's pool
//! to one computer:
//!
//! 1. **Authority.** Only the claim owner assigns (Q122; the planner owner of
//!    the Multi-Account Selection placement, OD-18). A site configured
//!    without the authority is refused ([`ClaimRefusal::NoClaimAuthority`])
//!    before anything is stored, so a device never assigns a member on its
//!    own.
//! 2. **Reserve.** A claim row with a fresh `redeem_request_id` is committed
//!    ([`ah_local_db::CredentialPoolClaimStore::reserve`]). The database
//!    admits one open claim per account (`MAS-INV24`; the double-claim race
//!    of gap G1 has one winner, every other claimant is told
//!    [`ClaimRefusal::ClaimAlreadyOpen`]) and one live claim per member (a
//!    member names one computer at a time). An account whose last claim has
//!    an unknown outcome is refused ([`ClaimRefusal::OutcomeUnknown`]) until
//!    [`ClaimAuthority::reconcile`] settles it or [`ClaimAuthority::clear`]
//!    clears it.
//! 3. **Send.** The claim's request goes through the [`ClaimTransport`],
//!    always after the row is committed, and with the same id on every
//!    retry of the logical claim. When every attempt ends without an answer
//!    the claim's outcome is unknown, and it blocks the account.
//! 4. **Record, then present.** An accepted request is recorded as the
//!    assignment, committed, and only then is the member handed to the
//!    [`CredentialPresenter`] (Q122: "the assignment is recorded before the
//!    member's credential is presented").
//! 5. **Release.** [`ClaimAuthority::release`] closes the assignment when the
//!    request ends.
//!
//! A claimant that dies anywhere after the reserve leaves a row a
//! reconcile finds: it asks the transport what became of the id and either
//! completes the claim (the request was delivered and accepted: the same
//! assignment, never a second one) or releases it (never delivered, or
//! refused). Nothing is ever re-sent under a new id.
//!
//! # What the request is
//!
//! The transport is the one request that consumes the reservation: the
//! claim owner's request to the member's holder (the device whose store keeps
//! its token pair, Q84) to serve the member for the computer. It must be
//! idempotent on `redeem_request_id` and answer a lookup by it. Which usable
//! member a computer gets does not matter (Q125): the caller passes the
//! usable members in any order it likes, for example least recently used.
//!
//! # Not here
//!
//! Admission (which accounts reach selection, M27.2) and dispatch (which
//! account a request gets, `specs/Remote-LLM-Proxy-Account-Selection.md`)
//! are unchanged by this module (Q120, Q121): it assigns a member of an
//! account the caller already chose. Nothing here falls back to a reusable
//! credential (Q126): a reusable credential is never a member
//! ([`crate::vault_account::pool`]). No value this module stores, returns
//! or logs is a token: a member is named by its credential id (Q124).

use std::future::Future;
use std::time::Duration;

use ah_local_db::AnyPool;
use ah_local_db::{
    CredentialPoolClaimStore, NewPoolClaim, PoolClaimRelease, PoolClaimState, ReserveOutcome,
};

/// The code of a claim refused because another claim of the account is open
/// (`MAS-INV24`, gap G1).
pub const CLAIM_ALREADY_OPEN: &str = "claim_already_open";
/// The code of a claim refused because a claim of the account has an unknown
/// outcome, or of a claim whose own outcome became unknown (`MAS-INV24`).
pub const CLAIM_OUTCOME_UNKNOWN: &str = "claim_outcome_unknown";
/// The code of a claim with no usable, unassigned member (Q124, Q126: no
/// fallback to a reusable credential).
pub const POOL_NO_USABLE_MEMBER: &str = "pool_no_usable_member";
/// The code of a claim made where the claim authority is not (Q122).
pub const CLAIM_AUTHORITY_REQUIRED: &str = "claim_authority_required";
/// The code of a claim whose request was refused.
pub const CLAIM_REJECTED: &str = "claim_rejected";
/// The code of a claim settled by someone else while it was in flight (a
/// clear or a reconcile).
pub const CLAIM_SUPERSEDED: &str = "claim_superseded";
/// The code of a claim whose member could not be presented after it was
/// assigned; the assignment is released.
pub const CLAIM_PRESENT_FAILED: &str = "claim_present_failed";

/// The request a claim sends for its member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimRequest {
    /// The claim's one id, the same on every retry.
    pub redeem_request_id: String,
    /// `<agent>:<name>`.
    pub account_id: String,
    /// The member's credential id.
    pub member_id: String,
    /// The computer it is for.
    pub computer: String,
}

/// What became of one send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendOutcome {
    /// Delivered and accepted.
    Accepted,
    /// Delivered and refused, with the refusal's code.
    Rejected { code: String },
    /// No answer (a timeout, a lost response): it may or may not have been
    /// delivered.
    Unknown,
}

/// What the transport knows of an id, for a reconcile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LookupOutcome {
    /// The request with this id was delivered and accepted.
    Accepted,
    /// It was delivered and refused.
    Rejected { code: String },
    /// No request with this id was delivered.
    NotReceived,
    /// The transport cannot tell now.
    Unknown,
}

/// The request path of a claim. Implementations must be idempotent on
/// [`ClaimRequest::redeem_request_id`]: a retry with the same id is the same
/// claim, never a second one.
pub trait ClaimTransport: Send + Sync {
    /// Send `request` once.
    fn send(&self, request: &ClaimRequest) -> impl Future<Output = SendOutcome> + Send;
    /// What became of the request `redeem_request_id`.
    fn lookup(&self, redeem_request_id: &str) -> impl Future<Output = LookupOutcome> + Send;
}

/// Hands an assigned member to the computer that asked for it. Called only
/// after the assignment is committed.
pub trait CredentialPresenter: Send + Sync {
    /// Present `assignment`'s member; an error string names a code, never a
    /// token.
    fn present(&self, assignment: &Assignment) -> impl Future<Output = Result<(), String>> + Send;
}

impl<T: ClaimTransport> ClaimTransport for std::sync::Arc<T> {
    fn send(&self, request: &ClaimRequest) -> impl Future<Output = SendOutcome> + Send {
        T::send(self, request)
    }
    fn lookup(&self, redeem_request_id: &str) -> impl Future<Output = LookupOutcome> + Send {
        T::lookup(self, redeem_request_id)
    }
}

impl<P: CredentialPresenter> CredentialPresenter for std::sync::Arc<P> {
    fn present(&self, assignment: &Assignment) -> impl Future<Output = Result<(), String>> + Send {
        P::present(self, assignment)
    }
}

/// A member assigned to a computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assignment {
    pub redeem_request_id: String,
    pub account_id: String,
    pub member_id: String,
    pub computer: String,
}

/// One pool member offered to a claim, and whether it is usable now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolCandidate {
    /// Its credential id.
    pub member_id: String,
    /// `None` when usable; otherwise the code of why it is skipped
    /// (`needs_login`, `reuse_detected`, `limited`, …).
    pub skip_reason: Option<String>,
}

impl PoolCandidate {
    /// A usable member.
    pub fn usable(member_id: impl Into<String>) -> Self {
        Self {
            member_id: member_id.into(),
            skip_reason: None,
        }
    }

    /// A member skipped for `reason`.
    pub fn skipped(member_id: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            member_id: member_id.into(),
            skip_reason: Some(reason.into()),
        }
    }
}

/// Why a claim did not assign a member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimRefusal {
    /// This site is not the claim owner (Q122).
    NoClaimAuthority { owner: Option<String> },
    /// Another claim of the account is open.
    ClaimAlreadyOpen,
    /// A claim of the account has an unknown outcome (possibly this one).
    OutcomeUnknown { redeem_request_id: String },
    /// No usable member is free; each skipped member with its reason
    /// (`assigned` for one live in another claim).
    NoUsableMember { skipped: Vec<(String, String)> },
    /// The request was refused.
    Rejected { code: String },
    /// A clear or reconcile settled the claim while it was in flight.
    Superseded,
    /// The member could not be presented; the assignment was released.
    PresentFailed { reason: String },
}

impl ClaimRefusal {
    /// The stable code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoClaimAuthority { .. } => CLAIM_AUTHORITY_REQUIRED,
            Self::ClaimAlreadyOpen => CLAIM_ALREADY_OPEN,
            Self::OutcomeUnknown { .. } => CLAIM_OUTCOME_UNKNOWN,
            Self::NoUsableMember { .. } => POOL_NO_USABLE_MEMBER,
            Self::Rejected { .. } => CLAIM_REJECTED,
            Self::Superseded => CLAIM_SUPERSEDED,
            Self::PresentFailed { .. } => CLAIM_PRESENT_FAILED,
        }
    }
}

impl std::fmt::Display for ClaimRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoClaimAuthority { owner } => write!(
                f,
                "{}: this site is not the claim owner{}; only the claim owner assigns pool members",
                self.code(),
                owner.as_deref().map(|owner| format!(" ({owner} is)")).unwrap_or_default()
            ),
            Self::ClaimAlreadyOpen => {
                write!(f, "{}: another claim of the account is open", self.code())
            }
            Self::OutcomeUnknown { redeem_request_id } => write!(
                f,
                "{}: claim {redeem_request_id} of the account has an unknown outcome; reconcile \
                 or clear it first",
                self.code()
            ),
            Self::NoUsableMember { skipped } => {
                write!(f, "{}: no usable member is free", self.code())?;
                for (member, reason) in skipped {
                    write!(f, "; {member}: {reason}")?;
                }
                Ok(())
            }
            Self::Rejected { code } => write!(f, "{}: refused ({code})", self.code()),
            Self::Superseded => write!(f, "{}: settled while in flight", self.code()),
            Self::PresentFailed { reason } => write!(f, "{}: {reason}", self.code()),
        }
    }
}

/// A claim that failed: refused, or the store failed.
#[derive(Debug, thiserror::Error)]
pub enum ClaimError {
    #[error("{0}")]
    Refused(ClaimRefusal),
    #[error("credential pool claim store: {0}")]
    Store(#[from] ah_local_db::Error),
}

impl ClaimError {
    /// The refusal, when it is one.
    pub fn refusal(&self) -> Option<&ClaimRefusal> {
        match self {
            Self::Refused(refusal) => Some(refusal),
            Self::Store(_) => None,
        }
    }
}

impl From<ClaimRefusal> for ClaimError {
    fn from(refusal: ClaimRefusal) -> Self {
        Self::Refused(refusal)
    }
}

/// Where this site stands: its id, and the claim owner it is configured
/// with. It holds the authority only when it is the claim owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimSite {
    /// This site's id (the device or server id).
    pub site_id: String,
    /// The configured claim owner; `None` when none is configured (the
    /// fail-closed shape: nobody assigns).
    pub claim_owner: Option<String>,
}

impl ClaimSite {
    /// Whether this site is the claim owner.
    pub fn has_authority(&self) -> bool {
        self.claim_owner.as_deref() == Some(self.site_id.as_str())
    }
}

/// What a reconcile did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    /// Claims whose request was delivered and accepted: recorded as assigned.
    pub completed: Vec<String>,
    /// Claims released (never delivered, or refused).
    pub released: Vec<String>,
    /// Claims the transport could not tell about; still blocking.
    pub still_unknown: Vec<String>,
}

/// The defaults of [`ClaimAuthority`].
pub const DEFAULT_SEND_ATTEMPTS: u32 = 3;
/// The pause between two sends of one claim.
pub const DEFAULT_RETRY_DELAY: Duration = Duration::from_millis(500);

/// The claim authority of one organization (see the module documentation).
pub struct ClaimAuthority<T, P> {
    pool: AnyPool,
    org_id: String,
    site: ClaimSite,
    transport: T,
    presenter: P,
    send_attempts: u32,
    retry_delay: Duration,
}

impl<T: ClaimTransport, P: CredentialPresenter> ClaimAuthority<T, P> {
    /// An authority over the claims stored in `pool`.
    pub fn new(pool: AnyPool, org_id: &str, site: ClaimSite, transport: T, presenter: P) -> Self {
        Self {
            pool,
            org_id: org_id.to_string(),
            site,
            transport,
            presenter,
            send_attempts: DEFAULT_SEND_ATTEMPTS,
            retry_delay: DEFAULT_RETRY_DELAY,
        }
    }

    /// Send each claim's request at most `attempts` times (at least once),
    /// `delay` apart.
    pub fn with_retries(mut self, attempts: u32, delay: Duration) -> Self {
        self.send_attempts = attempts.max(1);
        self.retry_delay = delay;
        self
    }

    fn store(&self) -> CredentialPoolClaimStore<'_> {
        CredentialPoolClaimStore::new(&self.pool)
    }

    fn require_authority(&self) -> Result<(), ClaimRefusal> {
        if self.site.has_authority() {
            Ok(())
        } else {
            Err(ClaimRefusal::NoClaimAuthority {
                owner: self.site.claim_owner.clone(),
            })
        }
    }

    /// Assign a usable member of `account_id` to `computer` (see the module
    /// documentation). `candidates` are the account's pool members with
    /// their usability; their order is the caller's (Q125).
    pub async fn claim(
        &self,
        account_id: &str,
        candidates: &[PoolCandidate],
        computer: &str,
    ) -> Result<Assignment, ClaimError> {
        self.require_authority()?;
        let usable: Vec<&str> = candidates
            .iter()
            .filter(|candidate| candidate.skip_reason.is_none())
            .map(|candidate| candidate.member_id.as_str())
            .collect();
        let skipped_unusable = || -> Vec<(String, String)> {
            candidates
                .iter()
                .filter_map(|candidate| {
                    candidate
                        .skip_reason
                        .as_ref()
                        .map(|reason| (candidate.member_id.clone(), reason.clone()))
                })
                .collect()
        };
        if usable.is_empty() {
            return Err(ClaimRefusal::NoUsableMember {
                skipped: skipped_unusable(),
            }
            .into());
        }

        let redeem_request_id = uuid::Uuid::new_v4().to_string();
        let member_id = match self
            .store()
            .reserve(&NewPoolClaim {
                org_id: &self.org_id,
                redeem_request_id: &redeem_request_id,
                account_id,
                candidates: &usable,
                computer,
                claim_owner: &self.site.site_id,
            })
            .await?
        {
            ReserveOutcome::Reserved { member_id } => member_id,
            ReserveOutcome::ClaimAlreadyOpen { .. } => {
                return Err(ClaimRefusal::ClaimAlreadyOpen.into());
            }
            ReserveOutcome::OutcomeUnknown { redeem_request_id } => {
                return Err(ClaimRefusal::OutcomeUnknown { redeem_request_id }.into());
            }
            ReserveOutcome::NoFreeMember { assigned } => {
                let mut skipped = skipped_unusable();
                skipped.extend(assigned.into_iter().map(|member| (member, "assigned".into())));
                return Err(ClaimRefusal::NoUsableMember { skipped }.into());
            }
        };

        // The row is committed: from here on the claim can always be found
        // again, by this claimant or by a reconcile.
        let request = ClaimRequest {
            redeem_request_id: redeem_request_id.clone(),
            account_id: account_id.to_string(),
            member_id,
            computer: computer.to_string(),
        };
        for attempt in 1..=self.send_attempts {
            if !self.store().record_send_attempt(&self.org_id, &redeem_request_id).await? {
                return Err(ClaimRefusal::Superseded.into());
            }
            match self.transport.send(&request).await {
                SendOutcome::Accepted => return self.assign_and_present(request).await,
                SendOutcome::Rejected { code } => {
                    self.store()
                        .release(&self.org_id, &redeem_request_id, PoolClaimRelease::Rejected)
                        .await?;
                    return Err(ClaimRefusal::Rejected { code }.into());
                }
                SendOutcome::Unknown => {
                    tracing::warn!(
                        redeem_request_id = %redeem_request_id,
                        account_id,
                        attempt,
                        "credential pool claim: no answer to the claim's request"
                    );
                    if attempt < self.send_attempts && !self.retry_delay.is_zero() {
                        tokio::time::sleep(self.retry_delay).await;
                    }
                }
            }
        }
        self.store().mark_unknown(&self.org_id, &redeem_request_id).await?;
        Err(ClaimRefusal::OutcomeUnknown { redeem_request_id }.into())
    }

    /// Record the accepted claim as the assignment, committed, then present
    /// it. A presenter failure releases the assignment.
    async fn assign_and_present(&self, request: ClaimRequest) -> Result<Assignment, ClaimError> {
        if !self.store().record_assignment(&self.org_id, &request.redeem_request_id).await? {
            return Err(ClaimRefusal::Superseded.into());
        }
        let assignment = Assignment {
            redeem_request_id: request.redeem_request_id,
            account_id: request.account_id,
            member_id: request.member_id,
            computer: request.computer,
        };
        if let Err(reason) = self.presenter.present(&assignment).await {
            self.store()
                .release(
                    &self.org_id,
                    &assignment.redeem_request_id,
                    PoolClaimRelease::RequestEnded,
                )
                .await?;
            return Err(ClaimRefusal::PresentFailed { reason }.into());
        }
        Ok(assignment)
    }

    /// The request that used the assignment `redeem_request_id` ended:
    /// release it. `false` when it is not an assigned claim.
    pub async fn release(&self, redeem_request_id: &str) -> Result<bool, ClaimError> {
        self.require_authority()?;
        Ok(self
            .store()
            .release(
                &self.org_id,
                redeem_request_id,
                PoolClaimRelease::RequestEnded,
            )
            .await?)
    }

    /// The operator clears the claim `redeem_request_id`, whose outcome is
    /// unknown, unblocking its account. `false` when it is not such a claim.
    pub async fn clear(&self, redeem_request_id: &str) -> Result<bool, ClaimError> {
        self.require_authority()?;
        Ok(self
            .store()
            .release(&self.org_id, redeem_request_id, PoolClaimRelease::Cleared)
            .await?)
    }

    /// Settle every `open` or `unknown` claim idle for at least `idle_secs`
    /// (database time): ask the transport what became of its id, then
    /// complete it (accepted: the same assignment, nothing re-sent) or
    /// release it (never delivered, or refused). One the transport cannot
    /// tell about stays, and blocks its account as an unknown outcome.
    pub async fn reconcile(&self, idle_secs: i64) -> Result<ReconcileReport, ClaimError> {
        self.require_authority()?;
        let mut report = ReconcileReport::default();
        for claim in self.store().unsettled(&self.org_id, idle_secs).await? {
            let id = claim.redeem_request_id;
            match self.transport.lookup(&id).await {
                LookupOutcome::Accepted => {
                    if self.store().record_assignment(&self.org_id, &id).await? {
                        report.completed.push(id);
                    }
                }
                LookupOutcome::Rejected { .. } => {
                    if self.store().release(&self.org_id, &id, PoolClaimRelease::Rejected).await? {
                        report.released.push(id);
                    }
                }
                LookupOutcome::NotReceived => {
                    if self
                        .store()
                        .release(&self.org_id, &id, PoolClaimRelease::ReconciledNotSent)
                        .await?
                    {
                        report.released.push(id);
                    }
                }
                LookupOutcome::Unknown => {
                    if claim.state == PoolClaimState::Open {
                        self.store().mark_unknown(&self.org_id, &id).await?;
                    }
                    report.still_unknown.push(id);
                }
            }
        }
        Ok(report)
    }

    /// The claim owner's view of which members of `agent`'s accounts
    /// `names` are in use: the members a live (`open`, `unknown` or
    /// `assigned`) claim names. This is the input of the pool's admission
    /// hook ([`crate::pool_admission::PoolMemberUse`], milestone M27.2), so
    /// the hook reads the assignment state where it lives, with the claim
    /// owner (Q122). A site without the authority is refused: a device never
    /// decides from its own view which members are free.
    pub async fn members_in_use(
        &self,
        agent: &str,
        names: &[&str],
    ) -> Result<PoolUseSnapshot, ClaimError> {
        self.require_authority()?;
        let mut snapshot = PoolUseSnapshot::default();
        for name in names {
            let account_id = format!("{agent}:{name}");
            let live: std::collections::HashSet<String> = self
                .store()
                .claims_of_account(&self.org_id, &account_id)
                .await?
                .into_iter()
                .filter(|claim| claim.state != PoolClaimState::Released)
                .map(|claim| claim.member_id)
                .collect();
            if !live.is_empty() {
                snapshot.in_use.insert((*name).to_string(), live);
            }
        }
        Ok(snapshot)
    }
}

/// The members in use per account name, as the claim owner read them at one
/// moment ([`ClaimAuthority::members_in_use`]). It is what a selection
/// passes to the pool's admission hook.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PoolUseSnapshot {
    in_use: std::collections::HashMap<String, std::collections::HashSet<String>>,
}

impl crate::pool_admission::PoolMemberUse for PoolUseSnapshot {
    fn members_in_use(&self, account: &str) -> std::collections::HashSet<String> {
        self.in_use.get(account).cloned().unwrap_or_default()
    }
}
