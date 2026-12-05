// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Teardown verification (`specs/Cloud-VM-AWS-Account-Contract.md`,
//! AWC-AREQ5 L1, "Teardown verification"; AWP2).
//!
//! After a session's instance is terminated, [`AwsEc2Orchestrator::verify_run_teardown`]
//! finishes the run's teardown and proves it through the EC2 API: it
//! deletes the run's own security group once no instance of the run remains
//! (EC2 refuses earlier, with `DependencyViolation`), then describes every
//! resource kind filtered by the run tag (`ah:run=<run id>`). An empty answer
//! for every kind is the proof; anything else is retried with backoff and
//! then reported, naming each remaining resource.
//!
//! The instance's termination is not part of this step: its result is the
//! caller's ([`ah_vm::VmOrchestrator::delete_vm`]), reported as it is. A
//! security group that cannot be deleted, or any other remaining resource,
//! is reported here, separately, and never turns the instance's teardown
//! into a failure.
//!
//! EC2 references: `DescribeInstances`, `DescribeVolumes`,
//! `DescribeNetworkInterfaces`, `DescribeAddresses`, `DescribeSnapshots`,
//! `DescribeImages`, `DescribeSecurityGroups`, `DescribeKeyPairs` (filter
//! `tag:<key>`), <https://docs.aws.amazon.com/AWSEC2/latest/APIReference/Query-Requests-EC2.html>;
//! `DeleteSecurityGroup`,
//! <https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_DeleteSecurityGroup.html>.

use std::time::Duration;

use ah_vm::VmError;
use serde::Serialize;

use crate::aws::{AwsEc2Orchestrator, parse_instances};

/// How one resource kind is described by the run tag.
struct KindQuery {
    /// Its name in the report.
    kind: &'static str,
    /// The `Describe*` action.
    action: &'static str,
    /// Parameters besides the run-tag filter.
    extra: &'static [(&'static str, &'static str)],
    /// The response's set element.
    set: &'static str,
    /// The id element of the set's items.
    id: &'static str,
}

/// Every kind teardown proves gone besides instances (AWC-AREQ5 L1's list).
const KINDS: &[KindQuery] = &[
    KindQuery {
        kind: "volume",
        action: "DescribeVolumes",
        extra: &[],
        set: "volumeSet",
        id: "volumeId",
    },
    KindQuery {
        kind: "network-interface",
        action: "DescribeNetworkInterfaces",
        extra: &[],
        set: "networkInterfaceSet",
        id: "networkInterfaceId",
    },
    KindQuery {
        kind: "address",
        action: "DescribeAddresses",
        extra: &[],
        set: "addressesSet",
        id: "allocationId",
    },
    KindQuery {
        kind: "snapshot",
        action: "DescribeSnapshots",
        extra: &[("Owner.1", "self")],
        set: "snapshotSet",
        id: "snapshotId",
    },
    KindQuery {
        kind: "image",
        action: "DescribeImages",
        extra: &[("Owner.1", "self")],
        set: "imagesSet",
        id: "imageId",
    },
    KindQuery {
        kind: "security-group",
        action: "DescribeSecurityGroups",
        extra: &[],
        set: "securityGroupInfo",
        id: "groupId",
    },
    KindQuery {
        kind: "key-pair",
        action: "DescribeKeyPairs",
        extra: &[],
        set: "keySet",
        id: "keyPairId",
    },
];

/// How teardown verification retries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TeardownPolicy {
    /// How many times the run is described before it is reported.
    pub attempts: u32,
    /// The pause after the first attempt; it doubles up to `max_backoff`.
    pub first_backoff: Duration,
    /// The longest pause.
    pub max_backoff: Duration,
}

impl Default for TeardownPolicy {
    /// Eight attempts, 2 s doubling to 30 s: about two and a half minutes,
    /// which covers EC2's usual time to finish terminating an instance and
    /// release its interface and security group.
    fn default() -> Self {
        Self {
            attempts: 8,
            first_backoff: Duration::from_secs(2),
            max_backoff: Duration::from_secs(30),
        }
    }
}

/// One resource of the run that a describe still returned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemainingResource {
    /// `instance`, `volume`, `network-interface`, `address`, `snapshot`,
    /// `image`, `security-group` or `key-pair`.
    pub kind: String,
    /// Its id.
    pub id: String,
}

impl std::fmt::Display for RemainingResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.kind, self.id)
    }
}

/// What teardown verification found: the session's end status carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TeardownReport {
    /// The run described (`ah:run`).
    pub run: String,
    /// Whether the last describe of every kind returned nothing.
    pub verified: bool,
    /// How many times the run was described.
    pub attempts: u32,
    /// What the last describe returned, when not verified.
    pub remaining: Vec<RemainingResource>,
    /// The last error of each call that failed (a security group's delete,
    /// a describe), when not verified.
    pub errors: Vec<String>,
}

impl TeardownReport {
    /// `Ok` when verified; otherwise an error naming the run and every
    /// remaining resource.
    pub fn into_result(self) -> Result<Self, VmError> {
        if self.verified {
            return Ok(self);
        }
        Err(VmError::OperationFailed(self.summary()))
    }

    /// One line for a log or an error: the run and what remains.
    pub fn summary(&self) -> String {
        if self.verified {
            return format!("teardown of run {} verified: nothing remains", self.run);
        }
        let remaining: Vec<String> = self.remaining.iter().map(ToString::to_string).collect();
        format!(
            "teardown of run {} is not verified after {} attempts: {} remain{}{}",
            self.run,
            self.attempts,
            if remaining.is_empty() {
                "unknown resources".to_string()
            } else {
                remaining.join(", ")
            },
            if self.errors.is_empty() {
                ""
            } else {
                "; errors: "
            },
            self.errors.join("; "),
        )
    }
}

impl AwsEc2Orchestrator {
    /// Finish the run's teardown and prove it (AWC-AREQ5 L1), on an adapter
    /// narrowed to the run ([`Self::for_launch`]); `None` on an adapter that
    /// mints no session, which names no run and creates nothing of the
    /// contract's. Call it after the instance's termination, whose own result
    /// it neither repeats nor changes.
    ///
    /// Each attempt describes every kind by the run tag
    /// ([`Self::describe_run`]); an attempt that finds nothing proves the
    /// teardown. Otherwise, once no instance of the run remains, the run's
    /// security groups are deleted, and after a pause (doubling, per
    /// `policy`) the run is described again. After the last attempt the
    /// report names what remains and the last errors; it is also logged as an
    /// error.
    pub fn verify_run_teardown(&self, policy: &TeardownPolicy) -> Option<TeardownReport> {
        let run = self.run_id()?.to_string();
        let mut backoff = policy.first_backoff;
        let mut errors: Vec<String> = Vec::new();
        let mut remaining = Vec::new();
        let attempts = policy.attempts.max(1);
        for attempt in 1..=attempts {
            match self.describe_run(&run) {
                Ok(found) if found.is_empty() => {
                    let report = TeardownReport {
                        run,
                        verified: true,
                        attempts: attempt,
                        remaining: Vec::new(),
                        errors: Vec::new(),
                    };
                    tracing::info!(run = %report.run, attempts = attempt, "{}", report.summary());
                    return Some(report);
                }
                Ok(found) => remaining = found,
                Err(e) => errors.push(format!("describe: {e}")),
            }
            if attempt == attempts {
                break;
            }
            // The errors reported are the last round's: the deletes below
            // and the describe after them.
            errors.clear();
            // The run's security groups go once its instances are gone.
            if !remaining.iter().any(|r| r.kind == "instance") {
                for group in remaining.iter().filter(|r| r.kind == "security-group") {
                    // Closed in the run's ledger, or recorded there as
                    // `teardown-failed` ([`Self::delete_run_security_group`]).
                    match self.delete_run_security_group(&group.id) {
                        Ok(()) | Err(VmError::NotFound(_)) => {}
                        Err(e) => errors.push(format!("DeleteSecurityGroup {}: {e}", group.id)),
                    }
                }
            }
            std::thread::sleep(backoff);
            backoff = (backoff * 2).min(policy.max_backoff);
        }
        let report = TeardownReport {
            run,
            verified: false,
            attempts,
            remaining,
            errors,
        };
        tracing::error!(run = %report.run, "{}", report.summary());
        Some(report)
    }

    /// Every resource of `run` a describe filtered by its run tag returns,
    /// across every kind teardown proves gone. A terminated instance is gone
    /// (EC2 lists it for a while after termination); one shutting down is
    /// not yet.
    pub fn describe_run(&self, run: &str) -> Result<Vec<RemainingResource>, VmError> {
        let filter = |extra: &[(&str, &str)]| {
            let mut params: Vec<(String, String)> =
                extra.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            params.push((
                "Filter.1.Name".into(),
                format!("tag:{}run", self.tag_prefix()),
            ));
            params.push(("Filter.1.Value.1".into(), run.to_string()));
            params
        };
        let mut found: Vec<RemainingResource> =
            parse_instances(&self.query("DescribeInstances", filter(&[]))?)
                .map_err(VmError::OperationFailed)?
                .into_iter()
                .filter(|i| i.state != "terminated")
                .map(|i| RemainingResource {
                    kind: "instance".into(),
                    id: i.instance_id,
                })
                .collect();
        for query in KINDS {
            let body = self.query(query.action, filter(query.extra))?;
            found.extend(
                set_item_ids(&body, query.set, query.id)?
                    .into_iter()
                    .map(|id| RemainingResource {
                        kind: query.kind.to_string(),
                        id,
                    }),
            );
        }
        Ok(found)
    }
}

/// The `id` of every `item` directly under each `set` element of an EC2
/// response. Only an item's own child is read, so an id nested deeper (a
/// group named in an instance's interface) never counts as a resource.
fn set_item_ids(body: &str, set: &str, id: &str) -> Result<Vec<String>, VmError> {
    let doc = roxmltree::Document::parse(body.trim())
        .map_err(|e| VmError::OperationFailed(format!("EC2 response is not XML: {e}")))?;
    let mut out = Vec::new();
    for node in doc.descendants().filter(|n| n.is_element() && n.tag_name().name() == set) {
        for item in node.children().filter(|c| c.is_element() && c.tag_name().name() == "item") {
            if let Some(text) = item
                .children()
                .find(|c| c.is_element() && c.tag_name().name() == id)
                .and_then(|c| c.text())
            {
                out.push(text.trim().to_string());
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_sets_own_items_count() {
        let body = "<R><securityGroupInfo><item><groupId>sg-1</groupId><ipPermissions><item>\
                    <groups><item><groupId>sg-other</groupId></item></groups></item>\
                    </ipPermissions></item></securityGroupInfo></R>";
        assert_eq!(
            set_item_ids(body, "securityGroupInfo", "groupId").unwrap(),
            ["sg-1"]
        );
    }

    #[test]
    fn an_unverified_report_names_what_remains() {
        let report = TeardownReport {
            run: "lease-1".into(),
            verified: false,
            attempts: 3,
            remaining: vec![RemainingResource {
                kind: "volume".into(),
                id: "vol-1".into(),
            }],
            errors: vec![],
        };
        let err = report.into_result().unwrap_err().to_string();
        assert!(
            err.contains("lease-1") && err.contains("volume vol-1"),
            "{err}"
        );
    }
}
