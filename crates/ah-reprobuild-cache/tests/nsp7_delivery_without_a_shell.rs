// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP7: the Reprobuild backend refuses a delivery of a workspace that
//! declares no development shell with `delivery-unsupported`, before it
//! builds or runs anything (`specs/Named-Starting-Points.md` § "The
//! Reprobuild backend's delivery" → "Software": "`repro bundle create` needs a
//! shell to carry, so a workspace that declares none is refused
//! (`delivery-unsupported`) before anything is built").
//!
//! The backend under test is what `ah_reprobuild_cache::open` returns, over a
//! real store, a real layout of Git checkouts and the real wire form. No VM
//! and no `repro` are needed: the refusal comes before either.
//!
//! # Mocks
//!
//! - `allowed_mocks`: the `repro` program is a shell script that records
//!   that it ran. Justification: the property is that nothing of Reprobuild
//!   runs before the refusal, so the program must be one whose every run is
//!   observable; a real `repro` would leave no reliable trace of an
//!   invocation. It is also not a Nix package, which the negative controls
//!   use: past the shell check the backend refuses it for that, naming it,
//!   which shows the shell check is what refused the workspace without one.
//! - `allowed_mocks`: the artifact in the backend's store was built by the
//!   reference store backend's synthetic builder under the Reprobuild
//!   backend's name and imported through the backend's own `import`.
//!   Justification: what the refusal reads of an artifact is its tenant,
//!   members and revisions in the store, which a `repro build` would add
//!   nothing to; building with Reprobuild costs a toolchain realization this
//!   property does not need. The import runs the backend's own validity
//!   check, so the store holds exactly what a backend of this name accepts.

// Unix only: the fake `repro` the fixture writes is a `#!/bin/sh` script
// made executable with POSIX permission bits, which Windows has neither of.
#![cfg(unix)]
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use ah_cache_algebra::CacheBackend;
use ah_cache_algebra::client::{InProcessTransport, WireBackend};
use ah_cache_algebra::protocol::{
    CacheMode, DeliveryParams, ErrorCode, ExportParams, ImportParams, Member, ProduceParams,
    ProtocolError,
};
use ah_cache_algebra::reference::{StoreBackend, SyntheticBuilder};
use ah_named_starting_points::delivery::{DeliveryError, SessionDelivery, export_delivery};
use ah_process_output::ReliableOutput as _;
use ah_reprobuild_cache::builder::NAME;
use ah_reprobuild_cache::delivery::ReprobuildBackend;
use ah_reprobuild_cache::{BackendConfig, open};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

const TENANT: &str = "acme";
/// The refusal's words for a workspace without a shell.
const NO_SHELL: &str = "declares no development shell";
/// The refusal's words for a `repro` that is not a Nix package, which the
/// backend checks right after the shell.
const NOT_PACKAGED: &str = "is not a Nix package";

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env("GIT_AUTHOR_NAME", "nsp7")
        .env("GIT_AUTHOR_EMAIL", "nsp7@example.invalid")
        .env("GIT_COMMITTER_NAME", "nsp7")
        .env("GIT_COMMITTER_EMAIL", "nsp7@example.invalid")
        .reliable_output()
        .expect("git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// A layout of the workspace metadata (`repos/<id>.toml`) and the Git
/// checkouts `alpha` (delivered) and `beta` (in the layout, not delivered),
/// with no `flake.nix` anywhere unless a case adds one.
struct Fixture {
    dir: tempfile::TempDir,
    workspace: PathBuf,
    /// The Reprobuild backend under test.
    backend: ReprobuildBackend,
    /// How it was opened, to open it again over the same store.
    config: BackendConfig,
    store: PathBuf,
    /// The fake `repro` writes this file when it runs.
    repro_ran: PathBuf,
    artifact: String,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("dir");
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(workspace.join("repos")).unwrap();
    let mut revisions = BTreeMap::new();
    for id in ["alpha", "beta"] {
        std::fs::write(
            workspace.join("repos").join(format!("{id}.toml")),
            format!("name = \"{id}\"\npath = \"{id}\"\n"),
        )
        .unwrap();
        let repo = workspace.join(id);
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(
            repo.join("src/main.c"),
            format!("int {id}(void) {{ return 1; }}\n"),
        )
        .unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", id]);
        revisions.insert(id, git(&repo, &["rev-parse", "HEAD"]));
    }
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let repro_ran = dir.path().join("repro-ran");
    let repro = bin.join("repro");
    std::fs::write(
        &repro,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\nexit 1\n",
            repro_ran.display()
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&repro, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    // The artifact over `alpha`, built under the Reprobuild backend's name
    // and imported into the backend under test.
    let exporter = StoreBackend::whole_workspace(
        dir.path().join("exporter-store"),
        Box::new(SyntheticBuilder),
    )
    .unwrap()
    .with_name(NAME);
    let produced = exporter
        .produce(ProduceParams {
            tenant: TENANT.to_string(),
            members: BTreeMap::from([(
                "alpha".to_string(),
                Member {
                    revision: revisions["alpha"].clone(),
                    path: "alpha".to_string(),
                },
            )]),
            configuration: serde_json::Map::new(),
            toolchain: BTreeMap::new(),
            workspace_root: workspace.display().to_string(),
        })
        .expect("produce");
    let bundle = dir.path().join("alpha.bundle");
    let exported = exporter
        .export(ExportParams {
            artifacts: vec![produced.identity.clone()],
            destination: bundle.display().to_string(),
            delivery: None,
        })
        .expect("export");
    let store = dir.path().join("store");
    let config = BackendConfig {
        repro: repro.display().to_string(),
        ..BackendConfig::default()
    };
    let backend =
        open(&config, &store, CacheMode::WholeWorkspace).expect("open the Reprobuild backend");
    let imported = backend
        .import(ImportParams {
            bundle: exported.bundle,
            digest: exported.digest,
        })
        .expect("the Reprobuild backend imports the artifact");
    assert_eq!(imported.artifacts, vec![produced.clone()]);
    Fixture {
        dir,
        workspace,
        backend,
        config,
        store,
        repro_ran,
        artifact: produced.identity,
    }
}

/// `export` with `delivery` of the fixture's artifact, through the wire
/// form (the backend opened again over the same store, as a backend process
/// is for every request), to a fresh destination; the refusal and that
/// destination.
fn deliver(fixture: &Fixture, name: &str) -> (ProtocolError, PathBuf) {
    let destination = fixture.dir.path().join(name);
    let backend =
        open(&fixture.config, &fixture.store, CacheMode::WholeWorkspace).expect("open again");
    let wire = WireBackend::new(InProcessTransport::new(backend));
    let refused = wire
        .export(ExportParams {
            artifacts: vec![fixture.artifact.clone()],
            destination: destination.display().to_string(),
            delivery: Some(DeliveryParams {
                workspace_root: fixture.workspace.display().to_string(),
            }),
        })
        .expect_err("refused");
    (refused, destination)
}

/// Nothing of a delivery happened: no bundle, no delivery scratch or home in
/// the store, and `repro` never ran.
fn assert_nothing_done(fixture: &Fixture, destination: &Path, case: &str) {
    assert!(!destination.exists(), "{case}: the bundle was written");
    assert!(
        !fixture.store.join("delivery").exists(),
        "{case}: the delivery's scratch or home was created"
    );
    assert!(
        !fixture.repro_ran.exists(),
        "{case}: repro ran: {:?}",
        std::fs::read_to_string(&fixture.repro_ran)
    );
}

/// A workspace that declares no development shell (no `flake.nix` at its
/// root or in a delivered repository; one in a repository that is not
/// delivered does not count) is refused with `delivery-unsupported` naming
/// the workspace, before anything is built or `repro` runs; Agent Harbor's
/// `export_delivery` reports it as a backend that cannot deliver. Negative
/// controls: with a `flake.nix` at the workspace's root, or in the delivered
/// repository, the same export passes the shell check and stops at the next
/// one (the `repro` is not a Nix package), still before anything is built.
/// @tag nsp7
/// @tag delivery
#[test]
fn test_nsp7_delivery_of_a_workspace_without_a_shell_is_refused() {
    let fixture = fixture();
    // `beta` is in the layout and declares a shell, but is not delivered.
    std::fs::write(fixture.workspace.join("beta/flake.nix"), "{ }\n").unwrap();

    let (refused, destination) = deliver(&fixture, "no-shell.bundle");
    assert_eq!(refused.code, ErrorCode::DeliveryUnsupported, "{refused}");
    assert!(refused.message.contains(NO_SHELL), "{refused}");
    assert!(
        refused.message.contains(&fixture.workspace.display().to_string()),
        "the refusal names the workspace: {refused}"
    );
    assert_nothing_done(&fixture, &destination, "no shell");

    // Agent Harbor's side: the backend cannot deliver, named, with its
    // reason; nothing written.
    let described = fixture.backend.describe().expect("describe");
    let session = SessionDelivery {
        tenant: TENANT.to_string(),
        backend: ah_cache_algebra::protocol::BundleBackend {
            name: described.name.clone(),
            version: described.version.clone(),
            mode: described.mode,
        },
        publication_artifact: fixture.artifact.clone(),
        session_artifact: fixture.artifact.clone(),
        workspace_root: fixture.workspace.clone(),
    };
    let through = fixture.dir.path().join("through-export-delivery.bundle");
    match export_delivery(&fixture.backend, &session, &through) {
        Err(DeliveryError::BackendCannotDeliver { backend, reason }) => {
            assert_eq!(backend, NAME);
            assert!(reason.contains(NO_SHELL), "{reason}");
        }
        other => panic!("export_delivery answered {other:?}"),
    }
    assert_nothing_done(&fixture, &through, "export_delivery");

    // Negative controls: a shell at the workspace's root, then only in the
    // delivered repository. The export gets past the shell check: what
    // refuses it now is the next check, which names the `repro`.
    for (case, flake) in [
        ("a shell at the root", fixture.workspace.join("flake.nix")),
        (
            "a shell in the delivered repository",
            fixture.workspace.join("alpha/flake.nix"),
        ),
    ] {
        std::fs::write(&flake, "{ }\n").unwrap();
        let (refused, destination) =
            deliver(&fixture, &format!("{}.bundle", case.replace(' ', "-")));
        assert_eq!(
            refused.code,
            ErrorCode::DeliveryUnsupported,
            "{case}: {refused}"
        );
        assert!(
            !refused.message.contains(NO_SHELL),
            "{case}: still refused as shell-less: {refused}"
        );
        assert!(refused.message.contains(NOT_PACKAGED), "{case}: {refused}");
        assert_nothing_done(&fixture, &destination, case);
        std::fs::remove_file(&flake).unwrap();
    }
}
