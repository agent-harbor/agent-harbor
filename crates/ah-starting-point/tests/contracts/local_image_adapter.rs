// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Behaviour contracts of the local image adapters (`ah_starting_point::local_image_adapter`).
//!
//! QCOW2 publication and alias validation run against a temporary image directory. The
//! command-backed OCI, Tart and Lima adapters run against in-test [`ImageCommandRunner`]s
//! that answer with scripted output instead of running `docker`, `tart` or `limactl`, so
//! every test is deterministic and needs no container runtime or hypervisor.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use ah_domain_types::starting_point::{
    ProviderNativeArtifactRef, StartingPointArtifactKind, StartingPointRetentionClass,
};
use ah_starting_point::{
    ImageArtifactSize, ImageCommandOutput, ImageCommandRunner, ImageCreateRequest,
    ImageFinalizeRequest, LimaImageAdapter, OciImageAdapter, Qcow2ImageAdapter,
    StartingPointImageAdapter, TartImageAdapter,
};

/// A provider-native ref with no metadata.
fn native_ref(provider: &str, reference: &str) -> ProviderNativeArtifactRef {
    ProviderNativeArtifactRef {
        provider: provider.to_string(),
        reference: reference.to_string(),
        metadata: BTreeMap::new(),
    }
}

/// A command refused the way a runtime CLI refuses one: a non-zero exit status and a
/// diagnostic on stderr.
fn refused(stderr: impl Into<String>) -> ImageCommandOutput {
    ImageCommandOutput {
        status_code: 1,
        stdout: String::new(),
        stderr: stderr.into(),
    }
}

/// The number of entries in `dir` (the create intents of a command-backed adapter).
fn entries_in(dir: &Path) -> usize {
    fs::read_dir(dir).expect("read the intent directory").count()
}

/// In-memory stand-in for an OCI runtime CLI (`docker`, `podman`, `nerdctl`).
///
/// Image names point at content ids, so a test can tell what a name holds and whether a
/// staging image leaked. It answers the argv shapes of `OciImageAdapter`'s command table
/// (`images`, `image inspect`, `inspect --format`, `tag`, `rmi`), refuses a command on a
/// missing image the way `docker` does, and refuses any other command.
#[derive(Default)]
struct FakeOciRuntime {
    /// Image name (`repository:tag`) -> id of the content it points at.
    images: Mutex<BTreeMap<String, String>>,
    /// What `inspect --format '{{.Size}} {{.VirtualSize}}'` prints for a present image.
    size_report: Mutex<String>,
    /// The argv of every command run, in order.
    calls: Mutex<Vec<Vec<String>>>,
}

impl FakeOciRuntime {
    fn with_images(images: &[(&str, &str)]) -> Arc<Self> {
        let runtime = Self::default();
        for (name, content) in images {
            runtime.put_image(name, content);
        }
        Arc::new(runtime)
    }

    /// Point `name` at `content`, as a `tag` run outside the adapter would.
    fn put_image(&self, name: &str, content: &str) {
        self.images
            .lock()
            .expect("images mutex poisoned")
            .insert(name.to_string(), content.to_string());
    }

    fn content_of(&self, name: &str) -> Option<String> {
        self.images.lock().expect("images mutex poisoned").get(name).cloned()
    }

    fn image_names(&self) -> Vec<String> {
        self.images.lock().expect("images mutex poisoned").keys().cloned().collect()
    }

    fn set_size_report(&self, report: &str) {
        *self.size_report.lock().expect("size report mutex poisoned") = report.to_string();
    }

    /// How many commands run so far start with `subcommand`.
    fn count_calls(&self, subcommand: &str) -> usize {
        self.calls
            .lock()
            .expect("calls mutex poisoned")
            .iter()
            .filter(|args| args.first().is_some_and(|first| first == subcommand))
            .count()
    }
}

impl ImageCommandRunner for FakeOciRuntime {
    fn run(&self, program: &str, args: &[String]) -> anyhow::Result<ImageCommandOutput> {
        self.calls.lock().expect("calls mutex poisoned").push(args.to_vec());
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        let mut images = self.images.lock().expect("images mutex poisoned");
        let output = match argv.as_slice() {
            ["images", "--format", "{{.Repository}}:{{.Tag}}"] => {
                ImageCommandOutput::success(images.keys().cloned().collect::<Vec<_>>().join("\n"))
            }
            ["image", "inspect", name] => {
                if images.contains_key(*name) {
                    ImageCommandOutput::success("[{}]")
                } else {
                    refused(format!("Error: No such image: {name}"))
                }
            }
            ["inspect", "--format", "{{.Size}} {{.VirtualSize}}", name] => {
                if images.contains_key(*name) {
                    let report = self.size_report.lock().expect("size report mutex poisoned");
                    ImageCommandOutput::success(report.clone())
                } else {
                    refused(format!("Error: No such object: {name}"))
                }
            }
            ["tag", source, target] => match images.get(*source).cloned() {
                Some(content) => {
                    images.insert((*target).to_string(), content);
                    ImageCommandOutput::success("")
                }
                None => refused(format!(
                    "Error response from daemon: No such image: {source}"
                )),
            },
            ["rmi", name] => match images.remove(*name) {
                Some(_) => ImageCommandOutput::success(format!("Untagged: {name}\n")),
                None => refused(format!("Error response from daemon: No such image: {name}")),
            },
            _ => refused(format!(
                "fake OCI runtime: unexpected command {program} {args:?}"
            )),
        };
        Ok(output)
    }
}

/// A runner that gives canned output to the listed commands and `otherwise` to any other.
struct ScriptedRunner {
    /// `(program, argv, output)` of each answered command.
    answers: Vec<(String, Vec<String>, ImageCommandOutput)>,
    /// The output of any command not in `answers`.
    otherwise: ImageCommandOutput,
}

impl ScriptedRunner {
    /// A CLI that is installed but whose daemon or hypervisor cannot be reached: it refuses
    /// every command with `stderr`.
    fn refusing_everything(stderr: &str) -> Arc<Self> {
        Arc::new(Self {
            answers: Vec::new(),
            otherwise: refused(stderr),
        })
    }

    /// Answers `program args` with `output` and refuses everything else.
    fn answering(program: &str, args: &[&str], output: ImageCommandOutput) -> Arc<Self> {
        let args = args.iter().map(|arg| (*arg).to_owned()).collect();
        Arc::new(Self {
            answers: vec![(program.to_string(), args, output)],
            otherwise: refused("scripted runner: unexpected command"),
        })
    }
}

impl ImageCommandRunner for ScriptedRunner {
    fn run(&self, program: &str, args: &[String]) -> anyhow::Result<ImageCommandOutput> {
        let answer = self
            .answers
            .iter()
            .find(|(expected_program, expected_args, _)| {
                expected_program == program && expected_args.as_slice() == args
            })
            .map(|(_, _, output)| output.clone());
        Ok(answer.unwrap_or_else(|| self.otherwise.clone()))
    }
}

/// A native clone the runtime refuses makes `create` fail with the runtime's diagnostic.
///
/// `StartingPointImageAdapter::create` creates a pending local image. When the runtime
/// refuses the `tag` (here the source image does not exist), no pending image exists, so
/// `create` must return the refusal, carrying the runtime's stderr, instead of a
/// `PendingLocalImage` whose staging ref names nothing.
///
/// Kills: `src/local_image_adapter.rs:198:9: replace ImageCommandOutput::ensure_success -> Result<()> with Ok(())`
#[tokio::test]
async fn oci_create_fails_when_the_runtime_refuses_the_clone() {
    let intents = tempfile::tempdir().expect("temp intent dir");
    let runtime = FakeOciRuntime::with_images(&[]);
    let adapter = OciImageAdapter::new_with_intent_dir("docker", runtime.clone(), intents.path());

    let error = adapter
        .create(ImageCreateRequest {
            source: native_ref("oci", "base:missing"),
            target: native_ref("oci", "repo/app:startingpoint"),
            retention_class: StartingPointRetentionClass::Cache,
        })
        .await
        .expect_err("create must fail when the runtime refuses to tag the source");
    assert!(
        format!("{error:#}").contains("No such image: base:missing"),
        "the runtime's diagnostic must reach the caller: {error:#}"
    );
    assert!(
        runtime.image_names().is_empty(),
        "a refused clone publishes nothing: {:?}",
        runtime.image_names()
    );
}

/// A runtime that cannot list its images makes `list` fail, in every command-backed adapter.
///
/// `StartingPointImageAdapter::list` lists the local images visible to the adapter. An empty
/// listing from a runtime that refused the command would tell cleanup and reconciliation that
/// the store holds nothing, so the refusal must surface as an error with the runtime's stderr.
///
/// Kills: `src/local_image_adapter.rs:198:9: replace ImageCommandOutput::ensure_success -> Result<()> with Ok(())`
#[tokio::test]
async fn refused_listing_is_an_error_not_an_empty_store() {
    const UNREACHABLE: &str = "cannot connect to the image daemon: is it running?";
    let intents = tempfile::tempdir().expect("temp intent dir");
    let adapters: [Box<dyn StartingPointImageAdapter>; 3] = [
        Box::new(OciImageAdapter::new_with_intent_dir(
            "docker",
            ScriptedRunner::refusing_everything(UNREACHABLE),
            intents.path(),
        )),
        Box::new(TartImageAdapter::new_with_intent_dir(
            ScriptedRunner::refusing_everything(UNREACHABLE),
            intents.path(),
        )),
        Box::new(LimaImageAdapter::new_with_intent_dir(
            ScriptedRunner::refusing_everything(UNREACHABLE),
            intents.path(),
        )),
    ];

    for adapter in &adapters {
        let error = match adapter.list().await {
            Ok(listed) => panic!(
                "{}: a refused listing must not read as a store holding {listed:?}",
                adapter.provider()
            ),
            Err(error) => error,
        };
        assert!(
            format!("{error:#}").contains(UNREACHABLE),
            "{}: the runtime's diagnostic must reach the caller: {error:#}",
            adapter.provider()
        );
    }
}

/// Retrying a QCOW2 finalize after it published returns the published image.
///
/// `StartingPointImageAdapter::finalize` promises that retrying after a successful publish
/// returns the already-finalized artifact. The first finalize consumed the staging copy, so
/// the retry must recognise the published target instead of publishing the staging copy again.
///
/// Kills: `src/local_image_adapter.rs:520:32: delete ! in <impl StartingPointImageAdapter for Qcow2ImageAdapter>::finalize`
#[tokio::test]
async fn qcow2_finalize_retry_returns_the_published_image() {
    const BASE_DISK: &[u8] = b"BASE-DISK";
    let temp = tempfile::tempdir().expect("temp dir");
    let images = temp.path().join("images");
    let base = temp.path().join("base.qcow2");
    fs::write(&base, BASE_DISK).expect("write the base image");
    let adapter = Qcow2ImageAdapter::new(images.as_path());
    let target = Qcow2ImageAdapter::provider_ref("layer4-main");

    let pending = adapter
        .create(ImageCreateRequest {
            // A source outside the managed image directory is named by its path.
            source: Qcow2ImageAdapter::provider_ref(base.to_string_lossy()),
            target: target.clone(),
            retention_class: StartingPointRetentionClass::Protected,
        })
        .await
        .expect("create a pending QCOW2 image");
    let published = adapter
        .finalize(ImageFinalizeRequest {
            pending: pending.clone(),
        })
        .await
        .expect("publish the pending image");
    assert_eq!(published.provider_native_ref, target);
    assert_eq!(published.kind, StartingPointArtifactKind::LocalVmImage);
    assert_eq!(
        published.retention_class,
        StartingPointRetentionClass::Protected
    );
    assert_eq!(
        published.size.actual_bytes,
        Some(u64::try_from(BASE_DISK.len()).expect("small length")),
        "the published image holds the source's bytes"
    );

    let retried = adapter
        .finalize(ImageFinalizeRequest { pending })
        .await
        .expect("a retried finalize returns the image the first one published");
    assert_eq!(retried, published);
    assert_eq!(
        adapter.list().await.expect("list the image directory").len(),
        1,
        "exactly one image is published"
    );
}

/// A QCOW2 alias must name one file: an empty alias, `.` and `..` are refused.
///
/// An alias is one normal path component inside the managed image directory. An empty alias
/// names no image: resolving it is an error, and creating it must stage and publish nothing.
/// Accepting it would publish a hidden `.qcow2` file that `list` never reports, an image with
/// no discoverable owner (specs/Session-Starting-Points.md, "Image Artifact Cleanup").
///
/// Kills: `src/local_image_adapter.rs:1312:25: replace || with && in image_alias_file_name`
#[tokio::test]
async fn qcow2_refuses_empty_and_directory_aliases() {
    let temp = tempfile::tempdir().expect("temp dir");
    let images = temp.path().join("images");
    let base = temp.path().join("base.qcow2");
    fs::write(&base, b"BASE-DISK").expect("write the base image");
    let adapter = Qcow2ImageAdapter::new(images.as_path());

    for alias in ["", ".", ".."] {
        let reference = Qcow2ImageAdapter::provider_ref(alias);
        let resolved = adapter.resolve(&reference).await;
        assert!(
            resolved.is_err(),
            "resolving alias {alias:?} must be refused, got {resolved:?}"
        );
        let created = adapter
            .create(ImageCreateRequest {
                source: Qcow2ImageAdapter::provider_ref(base.to_string_lossy()),
                target: reference,
                retention_class: StartingPointRetentionClass::Cache,
            })
            .await;
        assert!(
            created.is_err(),
            "creating alias {alias:?} must be refused, got {created:?}"
        );
    }

    // `create` makes the image directory before it validates the target.
    let leftovers: Vec<_> = fs::read_dir(images)
        .expect("read the image directory")
        .map(|entry| entry.expect("image directory entry").file_name())
        .collect();
    assert!(
        leftovers.is_empty(),
        "a refused alias must leave nothing behind: {leftovers:?}"
    );
}

/// Finalizing after an interrupted publish still removes the staging image.
///
/// A crash between the publishing `tag <staging> <target>` and the removal of the staging
/// image leaves both names present. The retried finalize must complete the publish: remove the
/// staging image, then drop the create intent. Taking "the target exists" alone for "already
/// finalized" would drop the intent and leave the staging image with no discoverable owner
/// (specs/Session-Starting-Points.md, "Image Artifact Cleanup"). Once the publish is complete,
/// a further retry returns the published image without tagging again, as `finalize` promises.
///
/// Kills: `src/local_image_adapter.rs:823:13: replace && with || in <impl StartingPointImageAdapter for CommandBackedImageAdapter>::finalize`
#[tokio::test]
async fn oci_finalize_after_interrupted_publish_removes_the_staging_image() {
    let intents = tempfile::tempdir().expect("temp intent dir");
    let runtime = FakeOciRuntime::with_images(&[("base:latest", "sha256:base")]);
    let adapter = OciImageAdapter::new_with_intent_dir("docker", runtime.clone(), intents.path());
    let target = native_ref("oci", "repo/app:startingpoint");

    let pending = adapter
        .create(ImageCreateRequest {
            source: native_ref("oci", "base:latest"),
            target: target.clone(),
            retention_class: StartingPointRetentionClass::Protected,
        })
        .await
        .expect("create a pending OCI image");
    let staging = pending.staging_ref.reference.clone();
    assert_eq!(runtime.content_of(&staging).as_deref(), Some("sha256:base"));
    assert_eq!(entries_in(intents.path()), 1, "create records its intent");

    // The interrupted publish: the target is tagged, the staging image was not removed.
    runtime.put_image(&target.reference, "sha256:base");

    let published = adapter
        .finalize(ImageFinalizeRequest {
            pending: pending.clone(),
        })
        .await
        .expect("finalize after an interrupted publish");
    assert_eq!(published.provider_native_ref, target);
    assert_eq!(
        published.retention_class,
        StartingPointRetentionClass::Protected
    );
    assert_eq!(
        runtime.content_of(&target.reference).as_deref(),
        Some("sha256:base")
    );
    assert_eq!(
        runtime.content_of(&staging),
        None,
        "the staging image must not outlive the publish"
    );
    assert_eq!(
        entries_in(intents.path()),
        0,
        "the create intent goes once nothing is left to clean up"
    );

    let tags = runtime.count_calls("tag");
    let retried = adapter
        .finalize(ImageFinalizeRequest { pending })
        .await
        .expect("a retry after a completed publish returns the published image");
    assert_eq!(retried, published);
    assert_eq!(
        runtime.count_calls("tag"),
        tags,
        "a completed publish is not tagged again"
    );
}

/// OCI `size` reports the runtime's actual and virtual bytes, or no size when it has none.
///
/// `StartingPointImageAdapter::size` returns provider-reported size metadata. The OCI adapter
/// reads `inspect --format '{{.Size}} {{.VirtualSize}}'`: the two figures the runtime prints
/// are the actual and logical bytes, `resolve` carries the same size, a figure the runtime
/// cannot report stays unknown, and a report with no figure at all is no size rather than a
/// size of unknowns.
///
/// Kills: `src/local_image_adapter.rs:1259:5: replace parse_size_pair -> Option<ImageArtifactSize> with Some(Default::default())`
#[tokio::test]
async fn oci_size_reports_the_runtime_figures() {
    let intents = tempfile::tempdir().expect("temp intent dir");
    let runtime = FakeOciRuntime::with_images(&[("repo/app:startingpoint", "sha256:app")]);
    runtime.set_size_report("1234 5678\n");
    let adapter = OciImageAdapter::new_with_intent_dir("docker", runtime.clone(), intents.path());
    let image = native_ref("oci", "repo/app:startingpoint");
    let reported = ImageArtifactSize {
        actual_bytes: Some(1234),
        logical_bytes: Some(5678),
    };

    assert_eq!(adapter.size(&image).await.expect("size"), Some(reported));
    let resolved = adapter.resolve(&image).await.expect("resolve").expect("the image is present");
    assert_eq!(resolved.size, reported);

    runtime.set_size_report("1234 <no value>");
    assert_eq!(
        adapter.size(&image).await.expect("size with one figure"),
        Some(ImageArtifactSize {
            actual_bytes: Some(1234),
            logical_bytes: None,
        })
    );

    runtime.set_size_report("<no value> <no value>");
    assert_eq!(
        adapter.size(&image).await.expect("size without figures"),
        None
    );
}

/// Tart `list` reports the host's local VMs as `local-vm-image` artifacts.
///
/// `StartingPointImageAdapter::list` lists the local images visible to the adapter. For Tart
/// those are the `local` rows of `tart list`; an image Tart only caches from an OCI registry
/// is not a local artifact. `resolve` finds a listed VM and reports an OCI-sourced name as
/// missing.
///
/// Kills: `src/local_image_adapter.rs:1081:9: replace <impl StartingPointImageAdapter for TartImageAdapter>::list -> Result<Vec<LocalImageArtifact>> with Ok(vec![])`
#[tokio::test]
async fn tart_list_reports_local_vms() {
    const TART_LIST: &str = "Source Name                       Disk Size State\n\
                             local  ah-vm-tart-macos-1-2          40   12   running\n\
                             oci    ghcr.io/cirruslabs/ubuntu     -    -    -\n\
                             local  ah-vm-tart-linux-3-4          20   8    stopped\n";
    let intents = tempfile::tempdir().expect("temp intent dir");
    let runner =
        ScriptedRunner::answering("tart", &["list"], ImageCommandOutput::success(TART_LIST));
    let adapter = TartImageAdapter::new_with_intent_dir(runner, intents.path());

    let listed = adapter.list().await.expect("tart list");
    let names: Vec<&str> = listed
        .iter()
        .map(|artifact| artifact.provider_native_ref.reference.as_str())
        .collect();
    assert_eq!(names, ["ah-vm-tart-macos-1-2", "ah-vm-tart-linux-3-4"]);
    for artifact in &listed {
        assert_eq!(artifact.kind, StartingPointArtifactKind::LocalVmImage);
        assert_eq!(artifact.provider_native_ref.provider, "tart");
        assert_eq!(artifact.retention_class, StartingPointRetentionClass::Cache);
    }

    let linux = adapter
        .resolve(&native_ref("tart", "ah-vm-tart-linux-3-4"))
        .await
        .expect("resolve a local VM");
    assert_eq!(linux.as_ref(), listed.get(1));
    let remote = adapter
        .resolve(&native_ref("tart", "ghcr.io/cirruslabs/ubuntu"))
        .await
        .expect("resolve an OCI-sourced name");
    assert!(
        remote.is_none(),
        "an OCI-sourced Tart image is not local: {remote:?}"
    );
}
