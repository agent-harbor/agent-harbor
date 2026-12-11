// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cloud aws audit` and `ah cloud aws reap` as library calls
//! (`specs/Cloud-VM-AWS-Account-Contract.md`, AWC-AREQ5 "Audit", AWC-AREQ7
//! and "Audit and reap"; `specs/CLI/cloud-aws.md`; AWP3).
//!
//! - [`AwsEc2Orchestrator::audit`] lists every resource tagged
//!   `<prefix>managed=true` in every allowed region (`[cloud.aws.limits]
//!   regions`), whatever its age and run, with its effective deadline and
//!   whether it is expired, and every entry the local run ledgers still hold
//!   open (created and not in the closed list), with whether the account
//!   still holds it.
//! - [`AwsEc2Orchestrator::reap`] deletes, for `--all-expired`, every managed
//!   resource past its effective deadline plus the grace, and for `--run`,
//!   every managed resource of that run whatever its deadline (L1's retry,
//!   run by hand: a session's teardown removes its run before the deadline
//!   too). Each delete goes through a session narrowed to the resource's own
//!   run ([`AwsEc2Orchestrator::for_launch`]), so a reap can change nothing a
//!   launch of that run could not, and is closed in that run's ledger (layer
//!   [`LAYER_REAP`]) or recorded there as `teardown-failed` when the ledger
//!   holds it.
//!
//! The rules are the reference reaper's
//! (`contrib/terraform/aws-session-provisioning/reaper/ah_reaper/decisions.py`,
//! the contract's "Confirmed by the manager 2026-11-25" and "The reaper's
//! order and report"), so the CLI and the account's own reaper (L3) agree:
//!
//! - Only a resource tagged `<prefix>managed=true` is ever listed or touched:
//!   the describe filter asks EC2 for it, and every answer is checked again
//!   here ([`selector`]), so an endpoint that ignored the filter cannot make
//!   the reaper touch an unmanaged resource. A region outside the allowed
//!   ones is never described.
//! - The effective deadline is the `<prefix>deadline` tag (any valid RFC
//!   3339 form), capped at the creation time plus `limits.max_deadline` when
//!   the kind reports a creation time; a missing or invalid tag falls back to
//!   that cap; with neither, the resource is **unreapable** and reported,
//!   never guessed at ([`assess`]). It is expired when `now >= deadline +
//!   grace`.
//! - Deletes run in dependency order ([`DELETE_ORDER`]): instances first
//!   (their termination releases volumes, interfaces, addresses and
//!   security-group references), waited for up to a bound, then addresses,
//!   images before the snapshots that back them, volumes, network interfaces,
//!   security groups and key pairs. A delete EC2 refuses because a
//!   dependency still holds the resource is **deferred** (re-run the reap),
//!   not failed; one AWS no longer knows is **gone**.
//!
//! The images and snapshots `CreateImage` makes are not in the ledger (its
//! response names no snapshot), so the audit and the reaper find them by tag
//! like every other kind; this closes the contract's "Known gap: images and
//! snapshots are outside the ledger" for these two commands.
//!
//! EC2 references: the `Describe*` filters
//! (<https://docs.aws.amazon.com/AWSEC2/latest/APIReference/Query-Requests-EC2.html#query-filters>),
//! pagination (`NextToken`,
//! <https://docs.aws.amazon.com/AWSEC2/latest/APIReference/Query-Requests-EC2.html#api-pagination>),
//! and the error codes
//! (<https://docs.aws.amazon.com/AWSEC2/latest/APIReference/errors-overview.html>).

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use ah_vm::VmError;
use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::aws::{AwsEc2Orchestrator, close_in_run_ledger, parse_instances};
use crate::aws_ledger::{LAYER_REAP, LedgerEvent, RunLedger, read_ledger_dir};
use crate::aws_session::AwsSessionContext;
use crate::aws_tags::{DEADLINE_TAG, MANAGED_TAG, RUN_TAG, SESSION_TAG, format_deadline};

/// The grace after a deadline before a resource is reaped, when none is
/// given: the contract's `reaper.grace` default (5 minutes).
pub const DEFAULT_GRACE: Duration = Duration::from_secs(5 * 60);

/// How long a reap waits for the instances it terminated before it deletes
/// what they held, by default (the reference reaper's bound).
pub const DEFAULT_TERMINATION_WAIT: Duration = Duration::from_secs(300);

/// Every kind the audit lists and the reaper deletes (AWC-AREQ5 L1's list),
/// in the order the reaper deletes them.
pub const DELETE_ORDER: [&str; 8] = [
    "instance",
    "address",
    "image",
    "snapshot",
    "volume",
    "network-interface",
    "security-group",
    "key-pair",
];

/// The most pages one describe follows; far beyond any account's
/// `ah:managed` resources, it only stops a misbehaving endpoint.
const MAX_PAGES: usize = 1000;

/// Error codes that mean the resource is already gone.
const GONE_CODES: &[&str] = &[
    "InvalidInstanceID.NotFound",
    "InvalidVolume.NotFound",
    "InvalidSnapshot.NotFound",
    "InvalidAMIID.NotFound",
    "InvalidAMIID.Unavailable",
    "InvalidGroup.NotFound",
    "InvalidKeyPair.NotFound",
    "InvalidNetworkInterfaceID.NotFound",
    "InvalidAllocationID.NotFound",
    "InvalidAssociationID.NotFound",
];

/// Error codes that mean "not yet": a dependency still holds the resource.
const DEFERRED_CODES: &[&str] = &[
    "DependencyViolation",
    "VolumeInUse",
    "InvalidSnapshot.InUse",
    "InvalidNetworkInterface.InUse",
    "IncorrectState",
    "IncorrectInstanceState",
    "InvalidIPAddress.InUse",
];

/// How one kind is described.
struct KindQuery {
    kind: &'static str,
    action: &'static str,
    /// Parameters besides the tag filters (`Owner.1=self` for the kinds
    /// whose describe lists other accounts' public ones too).
    extra: &'static [(&'static str, &'static str)],
    /// The response's set element; its direct `item` children are the
    /// resources.
    set: &'static str,
    /// The id element of an item.
    id: &'static str,
    /// The paths below an item whose timestamps bound its creation time; the
    /// earliest wins. `item` steps into every item of a nested set.
    created: &'static [&'static [&'static str]],
}

/// [`DELETE_ORDER`]'s kinds and how each is described.
const KINDS: [KindQuery; 8] = [
    KindQuery {
        kind: "instance",
        action: "DescribeInstances",
        extra: &[],
        set: "instancesSet",
        id: "instanceId",
        // `launchTime` is the most recent start, so a stop and a start would
        // move it forward; the primary interface's and the volumes'
        // `attachTime` survive that and are at or after the first launch, so
        // the earliest of them is the first launch or later, never earlier
        // (the reference reaper's `instance_created_at`).
        created: &[
            &["launchTime"],
            &["networkInterfaceSet", "item", "attachment", "attachTime"],
            &["blockDeviceMapping", "item", "ebs", "attachTime"],
        ],
    },
    KindQuery {
        kind: "address",
        action: "DescribeAddresses",
        extra: &[],
        set: "addressesSet",
        id: "allocationId",
        created: &[],
    },
    KindQuery {
        kind: "image",
        action: "DescribeImages",
        extra: &[("Owner.1", "self")],
        set: "imagesSet",
        id: "imageId",
        created: &[&["creationDate"]],
    },
    KindQuery {
        kind: "snapshot",
        action: "DescribeSnapshots",
        extra: &[("Owner.1", "self")],
        set: "snapshotSet",
        id: "snapshotId",
        created: &[&["startTime"]],
    },
    KindQuery {
        kind: "volume",
        action: "DescribeVolumes",
        extra: &[],
        set: "volumeSet",
        id: "volumeId",
        created: &[&["createTime"]],
    },
    KindQuery {
        kind: "network-interface",
        action: "DescribeNetworkInterfaces",
        extra: &[],
        set: "networkInterfaceSet",
        id: "networkInterfaceId",
        created: &[],
    },
    KindQuery {
        kind: "security-group",
        action: "DescribeSecurityGroups",
        extra: &[],
        set: "securityGroupInfo",
        id: "groupId",
        created: &[],
    },
    KindQuery {
        kind: "key-pair",
        action: "DescribeKeyPairs",
        extra: &[],
        set: "keySet",
        id: "keyPairId",
        created: &[&["createTime"]],
    },
];

/// The tags a resource must carry, as `(key, value)`, to be listed at all:
/// `<prefix>managed=true`, and `<prefix>run=<run>` when the scope is one
/// run. The same list is the describe's server-side filter and the check
/// every answer passes again ([`selected`]).
pub fn selector(prefix: &str, run: Option<&str>) -> Vec<(String, String)> {
    let mut tags = vec![(format!("{prefix}{MANAGED_TAG}"), "true".to_string())];
    if let Some(run) = run {
        tags.push((format!("{prefix}{RUN_TAG}"), run.to_string()));
    }
    tags
}

/// Whether `tags` carry every `(key, value)` of `selector`.
pub fn selected(tags: &BTreeMap<String, String>, selector: &[(String, String)]) -> bool {
    selector.iter().all(|(key, value)| tags.get(key) == Some(value))
}

/// The parameters the audit and the reaper apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditPolicy {
    /// The regions described (`[cloud.aws.limits] regions`).
    pub regions: Vec<String>,
    /// `tags.prefix` (`ah:` by default).
    pub tag_prefix: String,
    /// `reaper.grace`: how long after its deadline a resource is reaped.
    pub grace: Duration,
    /// `limits.max_deadline`: a resource expires at its creation time plus
    /// this at the latest.
    pub max_deadline: Duration,
}

impl AuditPolicy {
    /// The policy of `adapter`'s configuration (its regions, tag prefix and
    /// `limits.max_deadline`) with `grace`.
    pub fn for_adapter(adapter: &AwsEc2Orchestrator, grace: Duration) -> Self {
        Self {
            regions: adapter.limits().regions.clone(),
            tag_prefix: adapter.tag_prefix().to_string(),
            grace,
            max_deadline: adapter.limits().max_deadline,
        }
    }

    fn tag(&self, name: &str) -> String {
        format!("{}{name}", self.tag_prefix)
    }
}

/// One managed resource a describe returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedResource {
    /// One of [`DELETE_ORDER`].
    pub kind: String,
    /// Its id (an address's allocation id, a key pair's `key-…` id).
    pub id: String,
    /// The region it was described in.
    pub region: String,
    /// Its tags.
    pub tags: BTreeMap<String, String>,
    /// When it was created, when its kind reports it (not for addresses,
    /// network interfaces and security groups).
    pub created_at: Option<DateTime<Utc>>,
    /// An instance's state.
    pub state: Option<String>,
    /// An address's association, disassociated before it is released.
    pub association_id: Option<String>,
    /// A key pair's name, which `DeleteKeyPair` is given.
    pub key_name: Option<String>,
}

/// Whether a resource is due.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Expiry {
    /// Before its effective deadline.
    Live,
    /// Past its deadline, not yet past the grace.
    WithinGrace,
    /// Past its deadline plus the grace: `--all-expired` deletes it.
    Expired,
    /// No valid deadline tag and no creation time to cap it with.
    Unreapable,
}

/// What [`assess`] decided about one resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assessment {
    /// Whether it is due.
    pub expiry: Expiry,
    /// The deadline enforced: the tag, capped at creation plus
    /// `limits.max_deadline`.
    pub effective_deadline: Option<DateTime<Utc>>,
    /// Why, in words.
    pub reason: String,
}

/// Parse a deadline tag: any valid RFC 3339 date-time, as the reference
/// reaper accepts (the provisioner's policy requires the fixed form
/// `????-??-??T??:??:??Z` on create).
pub fn parse_deadline(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value.trim()).ok().map(|d| d.with_timezone(&Utc))
}

/// Decide whether `resource` is due at `now` under `policy` (the reference
/// reaper's `classify`, for a resource already selected as managed in an
/// allowed region).
pub fn assess(resource: &ManagedResource, policy: &AuditPolicy, now: DateTime<Utc>) -> Assessment {
    let tagged = resource.tags.get(&policy.tag(DEADLINE_TAG)).and_then(|v| parse_deadline(v));
    let cap = resource.created_at.and_then(|created| {
        chrono::Duration::from_std(policy.max_deadline)
            .ok()
            .and_then(|max| created.checked_add_signed(max))
    });
    let (deadline, source) = match (tagged, cap) {
        (Some(tag), Some(cap)) if cap < tag => (cap, "its creation time plus limits.max_deadline"),
        (Some(tag), _) => (tag, "its deadline tag"),
        (None, Some(cap)) => (
            cap,
            "its creation time plus limits.max_deadline (no valid deadline tag)",
        ),
        (None, None) => {
            return Assessment {
                expiry: Expiry::Unreapable,
                effective_deadline: None,
                reason: format!(
                    "no valid {} tag and no creation time to cap it",
                    policy.tag(DEADLINE_TAG)
                ),
            };
        }
    };
    let reaped_at = chrono::Duration::from_std(policy.grace)
        .ok()
        .and_then(|grace| deadline.checked_add_signed(grace))
        .unwrap_or(DateTime::<Utc>::MAX_UTC);
    let expiry = if now >= reaped_at {
        Expiry::Expired
    } else if now >= deadline {
        Expiry::WithinGrace
    } else {
        Expiry::Live
    };
    let state = match expiry {
        Expiry::Expired => "expired",
        Expiry::WithinGrace => "within the grace",
        _ => "before the deadline",
    };
    Assessment {
        expiry,
        effective_deadline: Some(deadline),
        reason: format!("{state}: the deadline is {source}"),
    }
}

/// A region (or the ledger) that could not be read; nothing in it is
/// listed or touched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScanError {
    /// The region; empty for the ledger.
    pub region: String,
    /// The kind whose describe failed, or `ledger`.
    pub kind: String,
    /// The error.
    pub error: String,
}

/// Whether a ledger holds a resource open or has closed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LedgerState {
    /// A `created` record and no `closed` one.
    Open,
    /// In a ledger's closed list.
    Closed,
}

/// One managed resource in a report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuditedResource {
    /// One of [`DELETE_ORDER`].
    pub kind: String,
    /// Its id.
    pub id: String,
    /// Its region.
    pub region: String,
    /// Its run tag.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    /// Its session tag.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Its deadline tag, as it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deadline: Option<String>,
    /// Its creation time (UTC, RFC 3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    /// The deadline enforced ([`assess`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_deadline: Option<String>,
    /// Whether it is due.
    pub expiry: Expiry,
    /// Why.
    pub reason: String,
    /// An instance's state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// What the local ledgers say of it; absent when none names it (the
    /// images' snapshots, and whatever another host launched).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ledger: Option<LedgerState>,
}

impl AuditedResource {
    fn new(resource: &ManagedResource, assessment: &Assessment, policy: &AuditPolicy) -> Self {
        Self {
            kind: resource.kind.clone(),
            id: resource.id.clone(),
            region: resource.region.clone(),
            run: resource.tags.get(&policy.tag(RUN_TAG)).cloned(),
            session: resource.tags.get(&policy.tag(SESSION_TAG)).cloned(),
            deadline: resource.tags.get(&policy.tag(DEADLINE_TAG)).cloned(),
            created_at: resource.created_at.map(format_deadline),
            effective_deadline: assessment.effective_deadline.map(format_deadline),
            expiry: assessment.expiry,
            reason: assessment.reason.clone(),
            state: resource.state.clone(),
            ledger: None,
        }
    }
}

/// One entry a run ledger holds open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LedgerOpenEntry {
    /// Its kind.
    pub kind: String,
    /// Its id.
    pub id: String,
    /// The region it was created in.
    pub region: String,
    /// When it was created (the record's `at`).
    pub at: String,
    /// The create call.
    pub call: String,
    /// Whether the account still holds it (as a managed resource; a
    /// terminated instance is gone); `null` when its region was not described
    /// (outside the allowed regions, or its describe failed).
    pub exists: Option<bool>,
}

/// One run ledger in a report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LedgerRun {
    /// The run (its records' `run`, else the file's name).
    pub run: String,
    /// The ledger file.
    pub file: String,
    /// Torn lines skipped.
    pub skipped_lines: usize,
    /// Why the file could not be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Every entry still open.
    pub open: Vec<LedgerOpenEntry>,
}

/// What [`AwsEc2Orchestrator::audit`] found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuditReport {
    /// When (UTC, RFC 3339).
    pub now: String,
    /// The regions described.
    pub regions: Vec<String>,
    /// The tag prefix.
    pub tag_prefix: String,
    /// The grace, in seconds.
    pub grace_secs: u64,
    /// `limits.max_deadline`, in seconds.
    pub max_deadline_secs: u64,
    /// Every managed resource, in [`DELETE_ORDER`], then by region and id.
    pub resources: Vec<AuditedResource>,
    /// How many of them are expired.
    pub expired: usize,
    /// The ledgers' directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ledger_dir: Option<String>,
    /// Every run ledger with an open entry or a torn line, or that could not
    /// be read.
    pub ledgers: Vec<LedgerRun>,
    /// What could not be read.
    pub errors: Vec<ScanError>,
}

impl AuditReport {
    /// Whether every region and the ledgers were read.
    pub fn complete(&self) -> bool {
        self.errors.is_empty() && self.ledgers.iter().all(|l| l.error.is_none())
    }
}

/// Which resources a reap deletes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReapScope {
    /// Every managed resource past its deadline plus the grace.
    AllExpired,
    /// Every managed resource of one run, whatever its deadline: L1's retry.
    Run(String),
}

/// How a reap waits for terminations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReapOptions {
    /// The longest wait for the terminated instances before their dependents
    /// are deleted; what is still held after it is deferred.
    pub termination_wait: Duration,
    /// The pause between two checks.
    pub poll: Duration,
}

impl Default for ReapOptions {
    fn default() -> Self {
        Self {
            termination_wait: DEFAULT_TERMINATION_WAIT,
            poll: Duration::from_secs(5),
        }
    }
}

/// What happened to one resource a reap chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReapResult {
    /// Deleted (an instance: its termination accepted).
    Deleted,
    /// AWS no longer knows it.
    Gone,
    /// A dependency still holds it; a later reap retries.
    Deferred,
    /// The delete failed.
    Failed,
}

/// One resource a reap chose.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReapOutcome {
    /// Its kind.
    pub kind: String,
    /// Its id.
    pub id: String,
    /// Its region.
    pub region: String,
    /// Its run.
    pub run: String,
    /// The delete call made (empty when none was).
    pub call: String,
    /// What happened.
    pub result: ReapResult,
    /// Whether it was due when chosen (`--run` deletes a `live` one too).
    pub expiry: Expiry,
    /// The deadline enforced when it was chosen (UTC, RFC 3339; [`assess`]);
    /// absent for an unreapable resource `--run` chose.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_deadline: Option<String>,
    /// The error code or message, when not deleted.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// What was appended to the run's ledger (`closed`, `teardown-failed`);
    /// absent when the ledger does not hold the resource open.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ledger: Option<LedgerEvent>,
}

/// What [`AwsEc2Orchestrator::reap`] did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReapReport {
    /// The layer that removed what is listed (AWC-AREQ7): [`LAYER_REAP`].
    pub layer: String,
    /// When (UTC, RFC 3339).
    pub now: String,
    /// `all-expired` or `run`.
    pub scope: String,
    /// The run of `--run`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    /// The regions described.
    pub regions: Vec<String>,
    /// The grace, in seconds.
    pub grace_secs: u64,
    /// `limits.max_deadline`, in seconds.
    pub max_deadline_secs: u64,
    /// Deleted.
    pub deleted: Vec<ReapOutcome>,
    /// Already gone.
    pub gone: Vec<ReapOutcome>,
    /// Held by a dependency; re-run the reap.
    pub deferred: Vec<ReapOutcome>,
    /// Failed.
    pub failed: Vec<ReapOutcome>,
    /// Managed and not due (`--all-expired`).
    pub kept: Vec<AuditedResource>,
    /// Due, or in scope, but not reapable by `ah`: no valid deadline and no
    /// creation time (`--all-expired`), or no run tag to narrow a session to.
    pub unreapable: Vec<AuditedResource>,
    /// What could not be read.
    pub errors: Vec<ScanError>,
}

impl ReapReport {
    /// Whether nothing failed and every region was read (deferred deletes do
    /// not count: a later reap retries them).
    pub fn succeeded(&self) -> bool {
        self.failed.is_empty() && self.errors.is_empty()
    }
}

/// The EC2 error code in an adapter error (`<Code>…</Code>` of the
/// response body the error carries).
pub fn error_code(error: &VmError) -> Option<String> {
    let text = error.to_string();
    let start = text.find("<Code>")? + "<Code>".len();
    let end = text[start..].find("</Code>")? + start;
    Some(text[start..end].trim().to_string())
}

fn classify_error(error: &VmError) -> (ReapResult, String) {
    match error_code(error) {
        Some(code) if GONE_CODES.contains(&code.as_str()) => (ReapResult::Gone, code),
        Some(code) if DEFERRED_CODES.contains(&code.as_str()) => (ReapResult::Deferred, code),
        Some(code) => (ReapResult::Failed, format!("{code}: {error}")),
        None => (ReapResult::Failed, error.to_string()),
    }
}

fn element_children<'a, 'input>(
    node: roxmltree::Node<'a, 'input>,
    name: &'a str,
) -> impl Iterator<Item = roxmltree::Node<'a, 'input>> + 'a {
    node.children().filter(move |c| c.is_element() && c.tag_name().name() == name)
}

fn child_text(node: roxmltree::Node<'_, '_>, name: &str) -> Option<String> {
    element_children(node, name)
        .next()
        .and_then(|c| c.text())
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

/// The texts at `path` below `node` (every match of each step).
fn texts_at(node: roxmltree::Node<'_, '_>, path: &[&str], out: &mut Vec<String>) {
    let Some((first, rest)) = path.split_first() else {
        if let Some(text) = node.text().map(str::trim).filter(|t| !t.is_empty()) {
            out.push(text.to_string());
        }
        return;
    };
    for child in element_children(node, first) {
        texts_at(child, rest, out);
    }
}

/// The managed resources of one describe page, and its `nextToken`.
fn parse_page(
    body: &str,
    query: &KindQuery,
    region: &str,
) -> Result<(Vec<ManagedResource>, Option<String>), VmError> {
    let doc = roxmltree::Document::parse(body.trim()).map_err(|e| {
        VmError::OperationFailed(format!("EC2 {} response is not XML: {e}", query.action))
    })?;
    let mut out = Vec::new();
    for set in doc.descendants().filter(|n| n.is_element() && n.tag_name().name() == query.set) {
        for item in element_children(set, "item") {
            let Some(id) = child_text(item, query.id) else {
                continue;
            };
            let mut tags = BTreeMap::new();
            for tag_set in element_children(item, "tagSet") {
                for tag in element_children(tag_set, "item") {
                    if let Some(key) = child_text(tag, "key") {
                        tags.insert(key, child_text(tag, "value").unwrap_or_default());
                    }
                }
            }
            let mut times = Vec::new();
            for path in query.created {
                texts_at(item, path, &mut times);
            }
            let created_at = times.iter().filter_map(|t| parse_deadline(t)).min();
            out.push(ManagedResource {
                kind: query.kind.to_string(),
                id,
                region: region.to_string(),
                tags,
                created_at,
                state: element_children(item, "instanceState")
                    .next()
                    .and_then(|s| child_text(s, "name")),
                association_id: child_text(item, "associationId"),
                key_name: child_text(item, "keyName"),
            });
        }
    }
    let next = doc.root_element().children().find_map(|c| {
        (c.is_element() && c.tag_name().name() == "nextToken")
            .then(|| c.text().map(str::trim).unwrap_or_default().to_string())
            .filter(|t| !t.is_empty())
    });
    Ok((out, next))
}

/// The rank of `kind` in [`DELETE_ORDER`].
fn rank(kind: &str) -> usize {
    DELETE_ORDER.iter().position(|k| *k == kind).unwrap_or(DELETE_ORDER.len())
}

impl AwsEc2Orchestrator {
    /// Every resource of every kind in `region` that carries
    /// [`selector`]`(prefix, run)`, every page; a terminated instance is
    /// gone and left out. Any describe that fails fails the region, so
    /// nothing is decided on a partial view.
    pub fn collect_managed(
        &self,
        region: &str,
        tag_prefix: &str,
        run: Option<&str>,
    ) -> Result<Vec<ManagedResource>, ScanError> {
        let selector = selector(tag_prefix, run);
        let adapter = self.in_region(region);
        let mut found = Vec::new();
        for query in &KINDS {
            let fail = |error: String| ScanError {
                region: region.to_string(),
                kind: query.kind.to_string(),
                error,
            };
            let mut token: Option<String> = None;
            for page in 0.. {
                if page == MAX_PAGES {
                    return Err(fail(format!(
                        "{} returned more than {MAX_PAGES} pages",
                        query.action
                    )));
                }
                let mut params: Vec<(String, String)> =
                    query.extra.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
                for (n, (key, value)) in selector.iter().enumerate() {
                    params.push((format!("Filter.{}.Name", n + 1), format!("tag:{key}")));
                    params.push((format!("Filter.{}.Value.1", n + 1), value.clone()));
                }
                if let Some(token) = &token {
                    params.push(("NextToken".to_string(), token.clone()));
                }
                let body = adapter.query(query.action, params).map_err(|e| fail(e.to_string()))?;
                let (resources, next) =
                    parse_page(&body, query, region).map_err(|e| fail(e.to_string()))?;
                found.extend(resources.into_iter().filter(|r| {
                    // The filter is checked again: an endpoint that ignored
                    // it must not make anything unmanaged a candidate.
                    selected(&r.tags, &selector) && r.state.as_deref() != Some("terminated")
                }));
                match next {
                    Some(next) => token = Some(next),
                    None => break,
                }
            }
        }
        found.sort_by(|a, b| {
            (rank(&a.kind), &a.region, &a.id).cmp(&(rank(&b.kind), &b.region, &b.id))
        });
        Ok(found)
    }

    /// `ah cloud aws audit` (AWC-AREQ5 "Audit"): every managed resource in
    /// every region of `policy`, assessed at `now`, and every entry the run
    /// ledgers in [`Self::ledger_dir`] hold open, with whether the account
    /// still holds it. Read-only: it makes describe calls and reads files.
    pub fn audit(&self, policy: &AuditPolicy, now: DateTime<Utc>) -> AuditReport {
        let mut errors = Vec::new();
        let mut resources = Vec::new();
        let mut described = BTreeSet::new();
        let mut present = BTreeSet::new();
        for region in &policy.regions {
            match self.collect_managed(region, &policy.tag_prefix, None) {
                Ok(found) => {
                    described.insert(region.clone());
                    for resource in found {
                        present.insert((resource.kind.clone(), resource.id.clone()));
                        let assessment = assess(&resource, policy, now);
                        resources.push(AuditedResource::new(&resource, &assessment, policy));
                    }
                }
                Err(e) => errors.push(e),
            }
        }

        let mut ledgers = Vec::new();
        let mut ledger_states: BTreeMap<(String, String), LedgerState> = BTreeMap::new();
        let ledger_dir = match self.ledger_dir() {
            Ok(dir) => Some(dir),
            Err(e) => {
                errors.push(ScanError {
                    region: String::new(),
                    kind: "ledger".to_string(),
                    error: e.to_string(),
                });
                None
            }
        };
        if let Some(dir) = &ledger_dir {
            match read_ledger_dir(dir) {
                Ok(files) => {
                    for (path, contents) in files {
                        let stem = path
                            .file_stem()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        let contents = match contents {
                            Ok(contents) => contents,
                            Err(e) => {
                                ledgers.push(LedgerRun {
                                    run: stem,
                                    file: path.display().to_string(),
                                    skipped_lines: 0,
                                    error: Some(e.to_string()),
                                    open: Vec::new(),
                                });
                                continue;
                            }
                        };
                        for record in contents.closed() {
                            ledger_states
                                .entry((record.kind.clone(), record.id.clone()))
                                .or_insert(LedgerState::Closed);
                        }
                        let open: Vec<LedgerOpenEntry> = contents
                            .open()
                            .into_iter()
                            .map(|record| {
                                ledger_states.insert(
                                    (record.kind.clone(), record.id.clone()),
                                    LedgerState::Open,
                                );
                                LedgerOpenEntry {
                                    kind: record.kind.clone(),
                                    id: record.id.clone(),
                                    region: record.region.clone(),
                                    at: record.at.clone(),
                                    call: record.call.clone(),
                                    exists: described.contains(&record.region).then(|| {
                                        present.contains(&(record.kind.clone(), record.id.clone()))
                                    }),
                                }
                            })
                            .collect();
                        if open.is_empty() && contents.skipped_lines == 0 {
                            continue;
                        }
                        ledgers.push(LedgerRun {
                            run: contents.records.first().map(|r| r.run.clone()).unwrap_or(stem),
                            file: path.display().to_string(),
                            skipped_lines: contents.skipped_lines,
                            error: None,
                            open,
                        });
                    }
                }
                Err(e) => errors.push(ScanError {
                    region: String::new(),
                    kind: "ledger".to_string(),
                    error: format!("{}: {e}", dir.display()),
                }),
            }
        }
        for resource in &mut resources {
            resource.ledger =
                ledger_states.get(&(resource.kind.clone(), resource.id.clone())).copied();
        }
        AuditReport {
            now: format_deadline(now),
            regions: policy.regions.clone(),
            tag_prefix: policy.tag_prefix.clone(),
            grace_secs: policy.grace.as_secs(),
            max_deadline_secs: policy.max_deadline.as_secs(),
            expired: resources.iter().filter(|r| r.expiry == Expiry::Expired).count(),
            resources,
            ledger_dir: ledger_dir.map(|d| d.display().to_string()),
            ledgers,
            errors,
        }
    }

    /// `ah cloud aws reap` (AWC-AREQ7): delete what `scope` chooses in every
    /// region of `policy`, in [`DELETE_ORDER`], each through a session
    /// narrowed to the resource's run, and close each in its run's ledger
    /// (layer [`LAYER_REAP`]) or record it there as `teardown-failed`.
    ///
    /// A region whose describe fails is reported and left alone. A managed
    /// resource with no run tag is reported as unreapable: no session can be
    /// narrowed to it, and the account's reaper (L3) is the layer for it.
    pub fn reap(
        &self,
        policy: &AuditPolicy,
        scope: &ReapScope,
        options: &ReapOptions,
        now: DateTime<Utc>,
    ) -> ReapReport {
        self.reap_with_plan(policy, scope, options, now, &mut |_, _| {})
    }

    /// [`Self::reap`], telling `on_plan` what it is about to delete in each
    /// region before the region's first delete: the region and every
    /// resource chosen there, in the delete order, with its expiry and
    /// effective deadline. `ah cloud aws reap` prints it, because `--run`
    /// deletes resources whose deadline has not come (the manager's decision
    /// of 2026-12-05). A region with nothing to delete is not reported.
    pub fn reap_with_plan(
        &self,
        policy: &AuditPolicy,
        scope: &ReapScope,
        options: &ReapOptions,
        now: DateTime<Utc>,
        on_plan: &mut dyn FnMut(&str, &[AuditedResource]),
    ) -> ReapReport {
        let run_scope = match scope {
            ReapScope::AllExpired => None,
            ReapScope::Run(run) => Some(run.as_str()),
        };
        let mut report = ReapReport {
            layer: LAYER_REAP.to_string(),
            now: format_deadline(now),
            scope: if run_scope.is_some() {
                "run"
            } else {
                "all-expired"
            }
            .to_string(),
            run: run_scope.map(str::to_string),
            regions: policy.regions.clone(),
            grace_secs: policy.grace.as_secs(),
            max_deadline_secs: policy.max_deadline.as_secs(),
            deleted: Vec::new(),
            gone: Vec::new(),
            deferred: Vec::new(),
            failed: Vec::new(),
            kept: Vec::new(),
            unreapable: Vec::new(),
            errors: Vec::new(),
        };
        let ledger_dir = match self.ledger_dir() {
            Ok(dir) => Some(dir),
            Err(e) => {
                report.errors.push(ScanError {
                    region: String::new(),
                    kind: "ledger".to_string(),
                    error: e.to_string(),
                });
                None
            }
        };
        let run_key = policy.tag(RUN_TAG);
        // One adapter per run, its session narrowed to the run and minted on
        // its first call.
        let mut adapters: BTreeMap<String, Result<AwsEc2Orchestrator, String>> = BTreeMap::new();

        for region in &policy.regions {
            let resources = match self.collect_managed(region, &policy.tag_prefix, run_scope) {
                Ok(resources) => resources,
                Err(e) => {
                    report.errors.push(e);
                    continue;
                }
            };
            let mut plan: Vec<(ManagedResource, Assessment, String)> = Vec::new();
            for resource in resources {
                let assessment = assess(&resource, policy, now);
                let chosen = match scope {
                    ReapScope::AllExpired => assessment.expiry == Expiry::Expired,
                    ReapScope::Run(_) => true,
                };
                let audited = AuditedResource::new(&resource, &assessment, policy);
                if run_scope.is_none() && assessment.expiry == Expiry::Unreapable {
                    report.unreapable.push(audited);
                    continue;
                }
                if !chosen {
                    report.kept.push(audited);
                    continue;
                }
                let Some(run) = resource.tags.get(&run_key).cloned() else {
                    report.unreapable.push(AuditedResource {
                        reason: format!(
                            "no {run_key} tag: no session can be narrowed to it (the account's \
                             reaper is the layer for it)"
                        ),
                        ..audited
                    });
                    continue;
                };
                plan.push((resource, assessment, run));
            }
            if !plan.is_empty() {
                let planned: Vec<AuditedResource> = plan
                    .iter()
                    .map(|(resource, assessment, _)| {
                        AuditedResource::new(resource, assessment, policy)
                    })
                    .collect();
                on_plan(region, &planned);
            }

            let record = |report: &mut ReapReport,
                          resource: &ManagedResource,
                          assessment: &Assessment,
                          run: &str,
                          call: &str,
                          outcome: Result<(), VmError>| {
                let (result, detail) = match &outcome {
                    Ok(()) => (ReapResult::Deleted, String::new()),
                    Err(e) => classify_error(e),
                };
                // The ledger's view: deleted or gone closes the entry, any
                // other outcome keeps it open as `teardown-failed`.
                let ledger_outcome = match result {
                    ReapResult::Deleted => Ok(()),
                    ReapResult::Gone => Err(VmError::NotFound(resource.id.clone())),
                    _ => Err(outcome
                        .err()
                        .unwrap_or_else(|| VmError::OperationFailed(detail.clone()))),
                };
                let ledger = if call.is_empty() {
                    None
                } else {
                    ledger_dir.as_ref().and_then(|dir| {
                        close_in_run_ledger(
                            &RunLedger::new(dir, run),
                            &resource.kind,
                            &resource.id,
                            call,
                            &ledger_outcome,
                            LAYER_REAP,
                        )
                    })
                };
                let entry = ReapOutcome {
                    kind: resource.kind.clone(),
                    id: resource.id.clone(),
                    region: resource.region.clone(),
                    run: run.to_string(),
                    call: call.to_string(),
                    result,
                    expiry: assessment.expiry,
                    effective_deadline: assessment.effective_deadline.map(format_deadline),
                    detail,
                    ledger,
                };
                match result {
                    ReapResult::Deleted => {
                        tracing::info!(
                            layer = LAYER_REAP, kind = %entry.kind, id = %entry.id,
                            run = %entry.run, region = %entry.region,
                            "{} removed a managed resource", entry.call
                        );
                        report.deleted.push(entry);
                    }
                    ReapResult::Gone => report.gone.push(entry),
                    ReapResult::Deferred => report.deferred.push(entry),
                    ReapResult::Failed => {
                        tracing::error!(
                            layer = LAYER_REAP, kind = %entry.kind, id = %entry.id,
                            run = %entry.run, error = %entry.detail,
                            "a managed resource could not be removed"
                        );
                        report.failed.push(entry);
                    }
                }
            };
            let mut adapter_for = |run: &str| -> Result<AwsEc2Orchestrator, String> {
                adapters
                    .entry(run.to_string())
                    .or_insert_with(|| {
                        AwsSessionContext::new(run, format!("reap-{run}"))
                            .map_err(|e| format!("no session can be narrowed to run {run}: {e}"))
                            .and_then(|context| self.for_launch(context).map_err(|e| e.to_string()))
                    })
                    .as_ref()
                    .map(|adapter| adapter.in_region(region))
                    .map_err(Clone::clone)
            };

            // 1. Instances, then a bounded wait for them to terminate.
            let mut terminating = Vec::new();
            for (resource, assessment, run) in plan.iter().filter(|(r, ..)| r.kind == "instance") {
                if resource.state.as_deref() == Some("shutting-down") {
                    terminating.push(resource.id.clone());
                    record(
                        &mut report,
                        resource,
                        assessment,
                        run,
                        "",
                        Err(VmError::OperationFailed(
                            "<Code>IncorrectInstanceState</Code> already shutting down".into(),
                        )),
                    );
                    continue;
                }
                let outcome = adapter_for(run).map_err(VmError::OperationFailed).and_then(|a| {
                    a.query(
                        "TerminateInstances",
                        vec![("InstanceId.1".to_string(), resource.id.clone())],
                    )
                    .map(drop)
                });
                if outcome.is_ok()
                    || outcome.as_ref().is_err_and(|e| {
                        error_code(e).is_some_and(|c| c == "InvalidInstanceID.NotFound")
                    })
                {
                    terminating.push(resource.id.clone());
                }
                record(
                    &mut report,
                    resource,
                    assessment,
                    run,
                    "TerminateInstances",
                    outcome,
                );
            }
            self.in_region(region).wait_terminated(&terminating, options);

            // 2. Everything else, in the delete order.
            for (resource, assessment, run) in plan.iter().filter(|(r, ..)| r.kind != "instance") {
                let (call, outcome) = match adapter_for(run) {
                    Ok(adapter) => adapter.delete_managed(resource),
                    Err(e) => ("", Err(VmError::OperationFailed(e))),
                };
                record(&mut report, resource, assessment, run, call, outcome);
            }
        }
        report
    }

    /// Wait, at most `options.termination_wait`, until every instance of
    /// `ids` is `terminated` (or unknown to EC2), so what they held can be
    /// deleted in the same reap. A timeout or a failed describe is no error:
    /// the dependents are then deferred.
    fn wait_terminated(&self, ids: &[String], options: &ReapOptions) {
        if ids.is_empty() {
            return;
        }
        let started = Instant::now();
        let mut pending: BTreeSet<String> = ids.iter().cloned().collect();
        loop {
            let params: Vec<(String, String)> = pending
                .iter()
                .enumerate()
                .map(|(n, id)| (format!("InstanceId.{}", n + 1), id.clone()))
                .collect();
            match self.query("DescribeInstances", params) {
                Ok(body) => match parse_instances(&body) {
                    Ok(instances) => {
                        let listed: BTreeSet<String> =
                            instances.iter().map(|i| i.instance_id.clone()).collect();
                        // Terminated, or no longer listed at all.
                        pending.retain(|id| {
                            listed.contains(id)
                                && instances
                                    .iter()
                                    .any(|i| &i.instance_id == id && i.state != "terminated")
                        });
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "the reap's wait for terminations stopped");
                        return;
                    }
                },
                Err(e) if error_code(&e).as_deref() == Some("InvalidInstanceID.NotFound") => {
                    return;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "the reap's wait for terminations stopped");
                    return;
                }
            }
            if pending.is_empty() || started.elapsed() >= options.termination_wait {
                return;
            }
            std::thread::sleep(
                options.poll.min(options.termination_wait.saturating_sub(started.elapsed())),
            );
        }
    }

    /// The delete call of one non-instance resource and its outcome (an
    /// address is disassociated first when it is associated).
    fn delete_managed(&self, resource: &ManagedResource) -> (&'static str, Result<(), VmError>) {
        let id = resource.id.clone();
        let call = |action: &'static str, key: &str, value: String| {
            (
                action,
                self.query(action, vec![(key.to_string(), value)]).map(drop),
            )
        };
        match resource.kind.as_str() {
            "address" => {
                if let Some(association) = &resource.association_id {
                    let (action, outcome) =
                        call("DisassociateAddress", "AssociationId", association.clone());
                    if let Err(e) = outcome {
                        if !error_code(&e).is_some_and(|c| GONE_CODES.contains(&c.as_str())) {
                            return (action, Err(e));
                        }
                    }
                }
                call("ReleaseAddress", "AllocationId", id)
            }
            "image" => call("DeregisterImage", "ImageId", id),
            "snapshot" => call("DeleteSnapshot", "SnapshotId", id),
            "volume" => call("DeleteVolume", "VolumeId", id),
            "network-interface" => call("DeleteNetworkInterface", "NetworkInterfaceId", id),
            "security-group" => call("DeleteSecurityGroup", "GroupId", id),
            // By name when known: `DeleteKeyPair` takes either, and the key
            // pair's ARN is `key-pair/<name>`.
            "key-pair" => match &resource.key_name {
                Some(name) => call("DeleteKeyPair", "KeyName", name.clone()),
                None => call("DeleteKeyPair", "KeyPairId", id),
            },
            other => (
                "",
                Err(VmError::OperationFailed(format!(
                    "no delete for kind {other}"
                ))),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> AuditPolicy {
        AuditPolicy {
            regions: vec!["us-east-1".into()],
            tag_prefix: "ah:".into(),
            grace: Duration::from_secs(300),
            max_deadline: Duration::from_secs(4 * 3600),
        }
    }

    fn at(text: &str) -> DateTime<Utc> {
        parse_deadline(text).unwrap()
    }

    fn resource(kind: &str, tags: &[(&str, &str)], created: Option<&str>) -> ManagedResource {
        ManagedResource {
            kind: kind.into(),
            id: format!("{kind}-1"),
            region: "us-east-1".into(),
            tags: tags.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            created_at: created.map(at),
            state: None,
            association_id: None,
            key_name: None,
        }
    }

    #[test]
    fn expiry_follows_the_deadline_the_grace_and_the_cap() {
        let p = policy();
        let now = at("2026-12-05T12:00:00Z");
        let tagged = |deadline: &str| resource("volume", &[("ah:deadline", deadline)], None);
        assert_eq!(
            assess(&tagged("2026-12-05T13:00:00Z"), &p, now).expiry,
            Expiry::Live
        );
        assert_eq!(
            assess(&tagged("2026-12-05T11:58:00Z"), &p, now).expiry,
            Expiry::WithinGrace
        );
        // Exactly at deadline plus grace is expired.
        assert_eq!(
            assess(&tagged("2026-12-05T11:55:00Z"), &p, now).expiry,
            Expiry::Expired
        );
        // Any RFC 3339 form is read.
        assert_eq!(
            assess(&tagged("2026-12-05t09:00:00+01:00"), &p, now).expiry,
            Expiry::Expired
        );
        // A tag beyond creation plus the cap is capped.
        let capped = resource(
            "volume",
            &[("ah:deadline", "2026-12-06T00:00:00Z")],
            Some("2026-12-05T07:00:00Z"),
        );
        let a = assess(&capped, &p, now);
        assert_eq!(a.expiry, Expiry::Expired, "{a:?}");
        assert_eq!(a.effective_deadline, Some(at("2026-12-05T11:00:00Z")));
        // No valid tag: the cap alone; without a creation time, unreapable.
        let untagged = resource(
            "volume",
            &[("ah:deadline", "soon")],
            Some("2026-12-05T07:00:00Z"),
        );
        assert_eq!(assess(&untagged, &p, now).expiry, Expiry::Expired);
        let neither = resource("security-group", &[], None);
        assert_eq!(assess(&neither, &p, now).expiry, Expiry::Unreapable);
    }

    #[test]
    fn the_selector_requires_the_managed_tag() {
        let sel = selector("ah:", Some("lease-1"));
        let tags = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
        };
        assert!(selected(
            &tags(&[("ah:managed", "true"), ("ah:run", "lease-1")]),
            &sel
        ));
        assert!(!selected(&tags(&[("ah:run", "lease-1")]), &sel));
        assert!(!selected(
            &tags(&[("ah:managed", "false"), ("ah:run", "lease-1")]),
            &sel
        ));
        assert!(!selected(
            &tags(&[("ah:managed", "true"), ("ah:run", "lease-2")]),
            &sel
        ));
    }

    #[test]
    fn a_page_reads_ids_tags_creation_and_the_next_token() {
        let body = "<DescribeInstancesResponse><reservationSet><item><instancesSet><item>\
            <instanceId>i-1</instanceId><instanceState><name>running</name></instanceState>\
            <launchTime>2026-12-05T10:00:00.000Z</launchTime>\
            <networkInterfaceSet><item><attachment><attachTime>2026-12-05T08:00:00.000Z\
            </attachTime></attachment></item></networkInterfaceSet>\
            <tagSet><item><key>ah:managed</key><value>true</value></item></tagSet>\
            </item></instancesSet></item></reservationSet><nextToken>t-2</nextToken>\
            </DescribeInstancesResponse>";
        let (found, next) = parse_page(body, &KINDS[0], "us-east-1").unwrap();
        assert_eq!(next.as_deref(), Some("t-2"));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "i-1");
        assert_eq!(found[0].state.as_deref(), Some("running"));
        assert_eq!(found[0].tags["ah:managed"], "true");
        // The earliest of launch and attachment: a restart cannot move it.
        assert_eq!(found[0].created_at, Some(at("2026-12-05T08:00:00Z")));
    }

    #[test]
    fn the_delete_order_puts_dependencies_last() {
        let pos = |k| rank(k);
        assert!(pos("instance") < pos("security-group"));
        assert!(pos("instance") < pos("volume"));
        assert!(pos("instance") < pos("network-interface"));
        assert!(pos("image") < pos("snapshot"));
        assert_eq!(KINDS.map(|k| k.kind), DELETE_ORDER);
    }

    #[test]
    fn error_codes_classify_as_gone_deferred_or_failed() {
        let err = |code: &str| {
            VmError::OperationFailed(format!(
                "ec2 X returned HTTP 400: <Response><Errors><Error><Code>{code}</Code>\
                 </Error></Errors></Response>"
            ))
        };
        assert_eq!(
            classify_error(&err("InvalidVolume.NotFound")).0,
            ReapResult::Gone
        );
        assert_eq!(
            classify_error(&err("DependencyViolation")).0,
            ReapResult::Deferred
        );
        assert_eq!(
            classify_error(&err("UnauthorizedOperation")).0,
            ReapResult::Failed
        );
        assert_eq!(
            classify_error(&VmError::OperationFailed("timeout".into())).0,
            ReapResult::Failed
        );
    }
}
