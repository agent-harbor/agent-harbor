// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The provider-neutral cloud image adapter (`cloud_image_adapter`).
//!
//! These tests pin behaviour the module documents (its rustdoc, and
//! `specs/Session-Starting-Points.md` § "Cloud Image Adapters") that its own
//! unit tests leave unchecked:
//!
//! - which replica makes an image launchable in its primary region;
//! - that a lookup which misses returns as soon as no retry follows, instead
//!   of waiting `retry_delay` once more;
//! - that an intent recorded `Ready` launches from the image it recorded,
//!   even while the provider's read API lags behind its create API.
//!
//! The fakes implement the public `CloudImageIntentStore` and
//! `CloudImageOperations` traits in memory: nothing here talks to a cloud
//! provider, sleeps, or reads a clock.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use ah_domain_types::starting_point::{
    ProviderNativeArtifactRef, StartingPointArtifactKind, StartingPointRetentionClass,
};
use ah_starting_point::{
    CloudImageAdapter, CloudImageAdapterOptions, CloudImageArtifact, CloudImageConsistencyPolicy,
    CloudImageCostMetadata, CloudImageCreateRequest, CloudImageCreateResult,
    CloudImageDeleteOutcome, CloudImageIntent, CloudImageIntentStatus, CloudImageIntentStore,
    CloudImageLaunchRequest, CloudImageNativeKind, CloudImageOperationStatus, CloudImageOperations,
    CloudImageOrphanPolicy, CloudImageQuota, CloudImageReplicaState, CloudImageReplicaStatus,
    CloudImageResolveRequest, CloudImageSource,
};
use anyhow::{Result, anyhow};
use async_trait::async_trait;

use crate::support::ContractLog;

/// Provider of every fixture. AWS EC2 supports the `CreateFromVm` flow the
/// create fixture asks for (`supported_cloud_image_provider_capabilities`).
const PROVIDER: &str = "aws-ec2";

/// Primary region of every fixture image.
const PRIMARY_REGION: &str = "us-east-1";

/// Region of a replica copy, distinct from the primary region.
const REPLICA_REGION: &str = "us-west-2";

fn replica(region: &str, state: CloudImageReplicaState) -> CloudImageReplicaStatus {
    CloudImageReplicaStatus {
        region: region.to_string(),
        state,
        provider_native_id: None,
        message: None,
    }
}

/// A resolved AMI in [`PRIMARY_REGION`] with `replicas` as the provider
/// reported them.
fn artifact(image_id: &str, replicas: Vec<CloudImageReplicaStatus>) -> CloudImageArtifact {
    CloudImageArtifact {
        kind: StartingPointArtifactKind::CloudVmImage,
        provider_native_ref: ProviderNativeArtifactRef {
            provider: PROVIDER.to_string(),
            reference: image_id.to_string(),
            metadata: BTreeMap::from([("region".to_string(), PRIMARY_REGION.to_string())]),
        },
        native_kind: CloudImageNativeKind::AwsAmi,
        primary_region: PRIMARY_REGION.to_string(),
        replicas,
        provider_native_ids: BTreeMap::from([("image_id".to_string(), image_id.to_string())]),
        cost: CloudImageCostMetadata::default(),
        size_bytes: None,
        created_at: None,
    }
}

/// A valid create request: AWS EC2, image captured from a build VM, no
/// replica regions.
fn create_request(logical_artifact_id: &str, target_name: &str) -> CloudImageCreateRequest {
    CloudImageCreateRequest {
        logical_artifact_id: logical_artifact_id.to_string(),
        provider: PROVIDER.to_string(),
        source: CloudImageSource::Vm {
            vm_id: "i-0builder".to_string(),
        },
        target_name: target_name.to_string(),
        primary_region: PRIMARY_REGION.to_string(),
        replica_regions: Vec::new(),
        architecture: "x86_64".to_string(),
        idempotency_token: format!("idem-{logical_artifact_id}"),
        tags: BTreeMap::new(),
        retention_class: StartingPointRetentionClass::Cache,
    }
}

fn options(max_resolve_attempts: usize, retry_delay: Duration) -> CloudImageAdapterOptions {
    CloudImageAdapterOptions {
        orphan_policy: CloudImageOrphanPolicy::Adopt,
        consistency: CloudImageConsistencyPolicy {
            max_resolve_attempts,
            retry_delay,
        },
    }
}

/// Poll `future` up to `polls` times with a no-op waker; return the first
/// `Ready`, or `Pending` when every poll was pending.
///
/// The runtime never gets to run its timer between these polls. A future
/// that only computes (or cooperatively yields) completes within a few
/// polls, while one parked on a timer stays pending however often it is
/// polled. That checks "returns without waiting" with no clock and no sleep.
fn poll_without_time_passing<F: Future>(future: F, polls: usize) -> Poll<F::Output> {
    let mut future = pin!(future);
    let mut cx = Context::from_waker(Waker::noop());
    for _ in 0..polls {
        if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
            return Poll::Ready(output);
        }
    }
    Poll::Pending
}

/// In-memory [`CloudImageIntentStore`]. Clones share one map, so a test
/// keeps a handle on what the adapter persisted.
#[derive(Clone, Default)]
struct MemoryIntentStore {
    intents: Arc<Mutex<BTreeMap<String, CloudImageIntent>>>,
}

impl MemoryIntentStore {
    fn intents(&self) -> MutexGuard<'_, BTreeMap<String, CloudImageIntent>> {
        self.intents.lock().expect("intent map mutex poisoned")
    }

    fn persisted(&self, logical_artifact_id: &str) -> Option<CloudImageIntent> {
        self.intents().get(logical_artifact_id).cloned()
    }
}

#[async_trait]
impl CloudImageIntentStore for MemoryIntentStore {
    async fn put_intent(&self, intent: CloudImageIntent) -> Result<()> {
        self.intents().insert(intent.logical_artifact_id.clone(), intent);
        Ok(())
    }

    async fn get_intent(&self, logical_artifact_id: &str) -> Result<Option<CloudImageIntent>> {
        Ok(self.persisted(logical_artifact_id))
    }

    async fn list_unfinished_intents(&self) -> Result<Vec<CloudImageIntent>> {
        // Ready, Deleted and Failed are terminal; every other status is
        // reconcile work.
        Ok(self
            .intents()
            .values()
            .filter(|intent| {
                !matches!(
                    intent.status,
                    CloudImageIntentStatus::Ready
                        | CloudImageIntentStatus::Deleted
                        | CloudImageIntentStatus::Failed
                )
            })
            .cloned()
            .collect())
    }
}

/// [`CloudImageOperations`] of a provider whose create API answers at once
/// while its read API has not caught up yet: the read-after-create lag that
/// `CloudImageConsistencyPolicy` exists for. `create_image` reports the
/// scripted artifact `Ready`; `resolve_image` finds nothing. Clones share
/// their state, so a test keeps a handle on the lookups the adapter made.
#[derive(Clone, Default)]
struct LaggingReadsOperations {
    state: Arc<Mutex<LaggingReadsState>>,
}

#[derive(Default)]
struct LaggingReadsState {
    /// What `create_image` reports `Ready`; `None` makes a create fail.
    created: Option<CloudImageArtifact>,
    /// Every lookup the adapter made, in order.
    resolve_calls: Vec<CloudImageResolveRequest>,
}

impl LaggingReadsOperations {
    /// Operations whose `create_image` reports `artifact` created and `Ready`.
    fn creating(artifact: CloudImageArtifact) -> Self {
        let operations = Self::default();
        operations.state().created = Some(artifact);
        operations
    }

    fn state(&self) -> MutexGuard<'_, LaggingReadsState> {
        self.state.lock().expect("operations state mutex poisoned")
    }

    fn resolve_calls(&self) -> Vec<CloudImageResolveRequest> {
        self.state().resolve_calls.clone()
    }
}

#[async_trait]
impl CloudImageOperations for LaggingReadsOperations {
    async fn check_quota(&self, _request: &CloudImageCreateRequest) -> Result<CloudImageQuota> {
        // Ample headroom: quota enforcement is not what these tests pin.
        Ok(CloudImageQuota {
            max_images: Some(100),
            current_images: Some(0),
            ..CloudImageQuota::default()
        })
    }

    async fn create_image(&self, intent: &CloudImageIntent) -> Result<CloudImageCreateResult> {
        let logical_artifact_id = &intent.logical_artifact_id;
        let scripted = self.state().created.clone();
        let artifact =
            scripted.ok_or_else(|| anyhow!("no create scripted for {logical_artifact_id}"))?;
        Ok(CloudImageCreateResult::Ready(Box::new(artifact)))
    }

    async fn resolve_image(
        &self,
        request: &CloudImageResolveRequest,
    ) -> Result<Option<CloudImageArtifact>> {
        // The read API lags: it does not show any image yet.
        self.state().resolve_calls.push(request.clone());
        Ok(None)
    }

    async fn wait_operation(&self, operation_handle: &str) -> Result<CloudImageOperationStatus> {
        Err(anyhow!(
            "unexpected wait_operation({operation_handle}): no operation is scripted"
        ))
    }

    async fn delete_image(
        &self,
        reference: &ProviderNativeArtifactRef,
    ) -> Result<CloudImageDeleteOutcome> {
        Err(anyhow!(
            "unexpected delete_image({}): no delete is scripted",
            reference.reference
        ))
    }
}

/// An image is available in its primary region once the provider reports
/// the replica *in that region* as `Available`. The replica list carries the
/// provider-reported state "for the primary region and any copies"
/// (`CloudImageReplicaStatus`), and launch selection must be driven from that
/// metadata without provider-specific code (spec § "Cloud Image Adapters").
/// A copy elsewhere that is still replicating does not hold it back.
///
/// Kills: `src/cloud_image_adapter.rs:426:9: replace CloudImageArtifact::available_in_primary_region -> bool with false`
#[test]
fn image_with_available_primary_replica_is_available_in_primary_region() {
    let image = artifact(
        "ami-0primary",
        vec![
            replica(REPLICA_REGION, CloudImageReplicaState::Replicating),
            replica(PRIMARY_REGION, CloudImageReplicaState::Available),
        ],
    );

    assert!(
        image.available_in_primary_region(),
        "the replica in {PRIMARY_REGION} is Available, so the image is launchable there: {:?}",
        image.replicas
    );
}

/// Availability is judged on the primary-region replica alone: neither a
/// copy that finished in another region nor a primary replica that is still
/// pending or has failed makes the image launchable in its primary region,
/// and neither does an empty replica report.
///
/// Kills: `src/cloud_image_adapter.rs:428:17: replace && with || in CloudImageArtifact::available_in_primary_region`
#[test]
fn image_is_not_available_in_primary_region_until_its_primary_replica_is() {
    let cases = [
        (
            "primary replica still pending while a copy elsewhere is available",
            vec![
                replica(PRIMARY_REGION, CloudImageReplicaState::Pending),
                replica(REPLICA_REGION, CloudImageReplicaState::Available),
            ],
        ),
        (
            "only a copy in another region is reported, and it is available",
            vec![replica(REPLICA_REGION, CloudImageReplicaState::Available)],
        ),
        (
            "primary replica failed",
            vec![replica(PRIMARY_REGION, CloudImageReplicaState::Failed)],
        ),
        ("provider reported no replica yet", Vec::new()),
    ];

    for (case, replicas) in cases {
        let image = artifact("ami-0copy", replicas);
        assert!(
            !image.available_in_primary_region(),
            "{case}: the image must not count as available in {PRIMARY_REGION}: {:?}",
            image.replicas
        );
    }
}

/// `retry_delay` is the pause *between* read-after-create attempts
/// (`CloudImageConsistencyPolicy`: "eventual-consistency retry settings for
/// read-after-create resolution"). Once the last allowed attempt has missed,
/// no retry follows, so `resolve` returns `Ok(None)` at once: a wait there
/// would add `retry_delay` to every unresolved launch and to every reconcile
/// pass over a still-pending intent. The one allowed attempt must still ask
/// the provider.
///
/// No clock is involved: with one attempt allowed and an hour-long
/// `retry_delay`, the miss must complete while polled with no time passing,
/// whereas a wait after the final attempt leaves the lookup parked on the
/// timer.
///
/// Kills: `src/cloud_image_adapter.rs:709:28: replace < with <= in CloudImageAdapter<S, O>::resolve`
#[tokio::test]
async fn resolve_miss_returns_without_waiting_after_final_attempt() {
    let mut log = ContractLog::new("cloud-image-resolve-miss-without-wait");
    let operations = LaggingReadsOperations::default();
    let adapter = CloudImageAdapter::new(MemoryIntentStore::default(), operations.clone())
        .with_options(options(1, Duration::from_secs(60 * 60)));
    let request = CloudImageResolveRequest {
        provider: PROVIDER.to_string(),
        target_name: "ah-not-visible-yet".to_string(),
        primary_region: PRIMARY_REGION.to_string(),
        reference: None,
    };

    let outcome = poll_without_time_passing(adapter.resolve(request), 16);
    let resolve_calls = operations.resolve_calls();
    log.record(format!(
        "outcome={outcome:?}\nresolve_calls={resolve_calls:?}"
    ));

    match outcome {
        Poll::Ready(Ok(None)) => {}
        Poll::Ready(other) => panic!("a lookup that finds nothing must return Ok(None): {other:?}"),
        Poll::Pending => panic!(
            "resolve() kept waiting after its only attempt missed: retry_delay separates \
             attempts and must not follow the last one"
        ),
    }
    assert_eq!(
        resolve_calls.len(),
        1,
        "max_resolve_attempts = 1 allows exactly one provider lookup, and it must happen"
    );
}

/// A starting-point image whose create the provider already reported `Ready`
/// launches from the image its intent recorded. The adapter "records a
/// stable AH artifact identity plus the cloud-native image reference", and
/// that metadata must drive launch selection (spec § "Cloud Image
/// Adapters"). A provider read API that has not caught up with the create
/// yet (the read-after-create lag of `CloudImageConsistencyPolicy`) must
/// neither make the `Ready` image unlaunchable nor repoint the intent.
///
/// Kills: `src/cloud_image_adapter.rs:760:31: replace match guard intent.status == CloudImageIntentStatus::Ready with false in CloudImageAdapter<S, O>::build_launch_request`
#[tokio::test]
async fn ready_intent_launches_recorded_image_while_provider_reads_lag() {
    let mut log = ContractLog::new("cloud-image-ready-intent-launch");
    let recorded = artifact(
        "ami-0ready",
        vec![replica(PRIMARY_REGION, CloudImageReplicaState::Available)],
    );
    let store = MemoryIntentStore::default();
    let operations = LaggingReadsOperations::creating(recorded.clone());
    // Several attempts and no delay: a launch that went back to the lagging
    // read API fails fast instead of sleeping.
    let adapter = CloudImageAdapter::new(store.clone(), operations.clone())
        .with_options(options(3, Duration::ZERO));
    let tags = BTreeMap::from([("ah-session".to_string(), "contract-launch".to_string())]);

    let created = adapter
        .create(create_request("sp-cloud-ready", "ah-cloud-ready"))
        .await
        .expect("create through a provider that reports the image Ready at once");
    let created_status = created.status;
    let launch = adapter
        .build_launch_request("sp-cloud-ready", PRIMARY_REGION, "c7i.large", tags.clone())
        .await;
    let persisted = store.persisted("sp-cloud-ready");
    let resolve_calls = operations.resolve_calls();
    log.record(format!(
        "create_status={created_status:?}\nlaunch={launch:?}\n\
         resolve_calls={resolve_calls:?}\npersisted={persisted:?}"
    ));

    assert_eq!(
        created_status,
        CloudImageIntentStatus::Ready,
        "precondition: create recorded the image Ready"
    );
    let launch = launch.unwrap_or_else(|err| {
        panic!(
            "a Ready intent must launch from the image it recorded, even while the \
             provider's reads lag: {err:#}"
        )
    });
    assert_eq!(
        launch,
        CloudImageLaunchRequest {
            provider: PROVIDER.to_string(),
            region: PRIMARY_REGION.to_string(),
            image_ref: recorded.provider_native_ref.clone(),
            size_class: "c7i.large".to_string(),
            tags,
        },
        "launch must use the provider-native image the intent recorded"
    );
    let persisted = persisted.expect("the intent stays persisted after launch");
    assert_eq!(
        persisted.status,
        CloudImageIntentStatus::Ready,
        "launch keeps the intent Ready"
    );
    assert_eq!(
        persisted.artifact,
        Some(recorded),
        "launch must not repoint the intent at a different image"
    );
}
