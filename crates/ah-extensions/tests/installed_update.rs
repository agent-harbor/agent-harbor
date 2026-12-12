// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX18 update decisions made against the **installed artifact**.
//!
//! Every Extension here is really published, really signed and really installed, so
//! "what is installed" is the record the atomic install transaction committed
//! rather than a value the test hands to the decision engine. The regressions
//! below are about three things the pure comparator cannot express on its own:
//!
//! 1. the installed side is reconstructed from the persisted record, and a
//!    record that cannot be read back exactly is refused rather than defaulted;
//! 2. an Extension moves as one artifact — one refusing part keeps the WHOLE Extension
//!    at its current version, with no half-applied tree and no transaction
//!    residue;
//! 3. the administrator ceiling and the hard checks still outrank the owner's
//!    delegation once the decision is about a real installed artifact.

#[path = "support/active_proxy_fixture.rs"]
#[allow(
    dead_code,
    reason = "this suite writes its own source trees and uses only the nested Active Proxy manifest"
)]
mod fixture;
mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::Path;

use ah_extensions::active_proxy::payload_digest;
use ah_extensions::capability::{CapabilityEnvelope, PartType};
use ah_extensions::grants::INSTALLED_KEY;
use ah_extensions::grants::{
    PartGrant, RepositoryNarrowing, RuntimeSupport, TrustedGrants, TrustedScope,
};
use ah_extensions::install::{
    FileFragmentStore, FragmentDocument, FragmentGeneration, FragmentStore, InstallError,
    InstallOutcome, InstallRequest, LoadedFragment, install_verified_extension,
    install_verified_extension_with, pending_installs, recover_interrupted_installs,
};
use ah_extensions::manage::{InstallApprovalNeeded, InstallApprovals};
use ah_extensions::provenance::{ExtensionProvenance, PROVENANCE_SIDECAR};
use ah_extensions::update::{
    InstalledRecordError, PlannedUpdate, UpdateError, apply_update, installed_revision, plan_update,
};
use ah_extensions::update_policy::{
    CheckStatus, HardCheck, PartKey, ReleaseRelation, UpdateBlocker, UpdatePolicy,
};
use ah_extensions::{
    PublisherIdentity, Registry, TrustRoot, TrustRootScope, VerifiedArtifact, key_fingerprint,
    load_extension,
};
use config_core::Scope;
use serde_json::{Value as J, json};
use support::logged;

type R<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

const EXTRA: &str = "mixed-updates";

/// The five capability-bearing parts the fixture Extension always declares.
fn key(part_type: PartType, part_id: &str) -> PartKey {
    PartKey {
        part_type,
        part_id: part_id.to_string(),
    }
}

fn credential_key() -> PartKey {
    key(PartType::Credential, "figma-token")
}
fn mcp_key() -> PartKey {
    key(PartType::McpServer, "figma-mcp")
}
fn ui_key() -> PartKey {
    key(PartType::UiPlugin, "ui-panel")
}
fn proxy_key() -> PartKey {
    key(PartType::ActiveProxy, "corrector")
}

/// Exactly which pieces of the Extension a published version carries.
///
/// One field per independently changeable subject, so a test can publish a
/// release that changes precisely one part and nothing else — which is what
/// makes "only this part blocked the update" a real assertion rather than a
/// side effect of everything changing at once.
#[derive(Clone, Copy)]
struct Shape {
    version: &'static str,
    /// Non-part payload: a skill file governed by the package subject.
    skill: &'static str,
    /// MCP endpoint — changing it changes that part's *capability envelope*.
    mcp_url: &'static str,
    /// UI plugin bytes — changed content, identical capability envelope.
    ui_body: &'static str,
    /// Active Proxy executable bytes — changed content, identical envelope.
    proxy_code: &'static [u8],
}

const V1: Shape = Shape {
    version: "1.0.0",
    skill: "v1 skill",
    mcp_url: "https://api.figma.com/mcp",
    ui_body: "v1-ui",
    proxy_code: b"v1-proxy",
};

fn write_source(root: &Path, shape: &Shape) -> R {
    fs::create_dir_all(root.join("active"))?;
    fs::create_dir_all(root.join("ui-panel"))?;
    fs::write(
        root.join("extra.toml"),
        format!(
            "name='{EXTRA}'\nversion='{}'\ndescription='Signed mixed Extension'\n\n\
             [[skills]]\npath='skill.md'\n\n\
             [[credentials]]\nname='figma-token'\nkind='api_key'\n\
             inject_as={{ env = 'FIGMA_API_KEY' }}\n\n\
             [[mcp_servers]]\nname='figma-mcp'\ntype='http'\nurl='{}'\n\n\
             [[plugins]]\nname='native-fixture'\n\n\
             [[active_proxy_plugins]]\nid='corrector'\nmanifest='active/plugin.toml'\n\n\
             [[ui_plugins]]\npath='ui-panel'\n",
            shape.version, shape.mcp_url
        ),
    )?;
    fs::write(root.join("skill.md"), shape.skill)?;
    fs::write(
        root.join("ui-panel/ah-plugin.json"),
        format!(r#"{{"id":"audit-panel","build":"{}"}}"#, shape.ui_body),
    )?;
    fs::write(root.join("active/plugin.exe"), shape.proxy_code)?;
    fs::write(root.join("active/data.json"), b"")?;
    // The nested manifest declares the entrypoint's digest, and capture refuses
    // a mismatch, so the declared digest must follow the bytes.
    let mut manifest = fixture::manifest();
    manifest.entrypoints[0].digest = payload_digest(shape.proxy_code);
    fs::write(root.join("active/plugin.toml"), toml::to_string(&manifest)?)?;
    Ok(())
}

fn publish(
    workdir: &Path,
    registry: &Registry,
    publisher: &PublisherIdentity,
    shape: &Shape,
) -> R<VerifiedArtifact> {
    let source = workdir.join(format!("source-{}", shape.version));
    write_source(&source, shape)?;
    registry.publish(&load_extension(&source)?, &source, publisher)?;
    Ok(registry.verify(EXTRA, shape.version)?)
}

fn envelope_map(artifact: &VerifiedArtifact) -> R<BTreeMap<PartKey, CapabilityEnvelope>> {
    Ok(artifact
        .part_envelopes()?
        .into_iter()
        .map(|envelope| {
            (
                key(envelope.subject().part_type(), envelope.subject().part_id()),
                envelope,
            )
        })
        .collect())
}

/// An owner view that approves everything this revision asks for.
fn owner_approving_all(artifact: &VerifiedArtifact, package: UpdatePolicy) -> R<TrustedGrants> {
    let mut owner =
        TrustedGrants::empty(TrustedScope::of(Scope::User)?).with_package_policy(package);
    for envelope in envelope_map(artifact)?.values() {
        owner = owner.with_grant(PartGrant::new(
            envelope.subject().clone(),
            artifact.revision(),
            envelope.requested().iter().cloned(),
        )?);
    }
    Ok(owner)
}

fn administrator(package: UpdatePolicy) -> R<TrustedGrants> {
    Ok(TrustedGrants::empty(TrustedScope::of(Scope::DbOrg)?).with_package_policy(package))
}

fn passing_checks() -> BTreeMap<HardCheck, CheckStatus> {
    HardCheck::ALL.into_iter().map(|check| (check, CheckStatus::Passed)).collect()
}

fn runtime_for(envelopes: &BTreeMap<PartKey, CapabilityEnvelope>) -> RuntimeSupport {
    envelopes.values().fold(RuntimeSupport::none(), |support, envelope| {
        support.declare_supporting_all_of(envelope)
    })
}

fn install(
    artifact: &VerifiedArtifact,
    store: &Path,
    fragment: &FileFragmentStore,
    owner: &TrustedGrants,
    admin: &TrustedGrants,
) -> R<InstallOutcome> {
    let envelopes = envelope_map(artifact)?;
    Ok(install_verified_extension(InstallRequest {
        artifact,
        store_root: store,
        fragment,
        owner,
        admin,
        repository: &RepositoryNarrowing::unrestricted(),
        runtime: &runtime_for(&envelopes),
        checks: &passing_checks(),
    })?)
}

fn plan(
    fragment: &FileFragmentStore,
    candidate: &VerifiedArtifact,
    owner: &TrustedGrants,
    admin: &TrustedGrants,
    checks: &BTreeMap<HardCheck, CheckStatus>,
) -> R<PlannedUpdate> {
    Ok(plan_update(
        &fragment.load()?.fragment,
        EXTRA,
        candidate,
        owner,
        admin,
        ReleaseRelation::Upgrade,
        checks,
    )?)
}

fn apply(
    plan: &PlannedUpdate,
    artifact: &VerifiedArtifact,
    store: &Path,
    fragment: &FileFragmentStore,
    owner: &TrustedGrants,
    admin: &TrustedGrants,
) -> std::result::Result<InstallOutcome, UpdateError> {
    let envelopes = envelope_map(artifact).expect("fixture envelopes");
    apply_update(
        plan,
        InstallRequest {
            artifact,
            store_root: store,
            fragment,
            owner,
            admin,
            repository: &RepositoryNarrowing::unrestricted(),
            runtime: &runtime_for(&envelopes),
            checks: &passing_checks(),
        },
    )
}

/// The exact bytes the live installed tree currently holds for each shape-bound
/// file. A mixed-version tree shows up here as a row from the wrong release.
fn live_tree(store: &Path) -> R<(String, String, Vec<u8>)> {
    let live = store.join(EXTRA);
    Ok((
        fs::read_to_string(live.join("skill.md"))?,
        fs::read_to_string(live.join("ui-panel/ah-plugin.json"))?,
        fs::read(live.join("active/plugin.exe"))?,
    ))
}

/// Assert the store holds exactly `shape`'s bytes and nothing from any other
/// release.
fn assert_tree_is(store: &Path, shape: &Shape) -> R {
    let (skill, ui, proxy) = live_tree(store)?;
    assert_eq!(
        skill, shape.skill,
        "package payload is from another release"
    );
    assert!(
        ui.contains(shape.ui_body),
        "UI plugin bytes are from another release: {ui}"
    );
    assert_eq!(
        proxy, shape.proxy_code,
        "Active Proxy bytes are from another release"
    );
    Ok(())
}

/// Assert the install transaction left nothing behind: no journal, no scratch,
/// and a recovery sweep that finds nothing to do and commits nothing.
fn assert_no_transaction_residue(
    store: &Path,
    fragment: &FileFragmentStore,
    log: &mut fs::File,
) -> R {
    assert!(
        pending_installs(store)?.is_empty(),
        "a refused update must leave no pending journal"
    );
    let scratch = store.join(".ah-install");
    if scratch.exists() {
        let residue: Vec<_> =
            fs::read_dir(&scratch)?.flatten().map(|entry| entry.file_name()).collect();
        assert!(
            residue.is_empty(),
            "a refused update must leave no staging/backup scratch: {residue:?}"
        );
    }
    let before = fragment.load()?;
    let report = recover_interrupted_installs(store, fragment)?;
    writeln!(log, "recovery sweep after refusal: {report:?}")?;
    assert!(report.is_complete());
    assert!(
        report.recovered.is_empty() && report.rolled_forward.is_empty(),
        "there was nothing to recover, so the sweep must have committed nothing"
    );
    assert_eq!(
        fragment.load()?,
        before,
        "a recovery sweep with nothing to do must not touch the fragment"
    );
    Ok(())
}

/// A test world with v1 installed and the store/fragment ready.
struct World {
    _temp: tempfile::TempDir,
    workdir: std::path::PathBuf,
    store: std::path::PathBuf,
    registry: Registry,
    publisher: PublisherIdentity,
    fragment: FileFragmentStore,
    v1: VerifiedArtifact,
}

impl World {
    fn new(owner_policy: UpdatePolicy, admin_policy: UpdatePolicy) -> R<Self> {
        let temp = tempfile::tempdir()?;
        let workdir = temp.path().join("work");
        let store = temp.path().join("store");
        fs::create_dir_all(&store)?;
        let publisher = PublisherIdentity::from_seed("figma-labs", [11; 32]);
        let registry = Registry::with_trust_root(
            temp.path().join("market"),
            TrustRoot::empty().with_pinned(publisher.designation(), TrustRootScope::User)?,
        );
        let fragment = FileFragmentStore::new(temp.path().join("config/extras.json"));
        let v1 = publish(&workdir, &registry, &publisher, &V1)?;
        install(
            &v1,
            &store,
            &fragment,
            &owner_approving_all(&v1, owner_policy)?,
            &administrator(admin_policy)?,
        )?;
        Ok(Self {
            _temp: temp,
            workdir,
            store,
            registry,
            publisher,
            fragment,
            v1,
        })
    }

    fn publish(&self, shape: &Shape) -> R<VerifiedArtifact> {
        publish(&self.workdir, &self.registry, &self.publisher, shape)
    }

    fn document(&self) -> R<J> {
        Ok(self.fragment.load()?.fragment.document)
    }
}

#[test]
fn installed_revision_is_rebuilt_from_the_committed_record_and_fails_closed() {
    logged("installed-record-roundtrip", |log| {
        let world = World::new(
            UpdatePolicy::AutoUpdateAlways,
            UpdatePolicy::AutoUpdateAlways,
        )?;
        let document = world.document()?;
        writeln!(log, "fragment={}", serde_json::to_string_pretty(&document)?)?;

        // The record round-trips to exactly the artifact that was installed.
        let rebuilt = installed_revision(&document, EXTRA)?;
        assert_eq!(
            rebuilt,
            world.v1.revision_snapshot()?,
            "the persisted record must rebuild the artifact that was installed"
        );
        assert_eq!(rebuilt.version(), "1.0.0");
        assert_eq!(rebuilt.artifact_digest(), world.v1.revision());
        assert_eq!(
            rebuilt.parts().keys().cloned().collect::<BTreeSet<_>>(),
            BTreeSet::from([
                credential_key(),
                mcp_key(),
                key(PartType::AgentNative, "native-fixture"),
                ui_key(),
                proxy_key(),
            ]),
            "every capability-bearing part must be reconstructable"
        );

        // A different release is a different artifact, part for part.
        let v2 = world.publish(&Shape {
            version: "2.0.0",
            skill: "v2 skill",
            ui_body: "v2-ui",
            proxy_code: b"v2-proxy",
            ..V1
        })?;
        let candidate = v2.revision_snapshot()?;
        assert_ne!(rebuilt, candidate);
        assert_ne!(rebuilt.payload_digest(), candidate.payload_digest());
        for changed in [ui_key(), proxy_key()] {
            assert_ne!(
                rebuilt.parts()[&changed].content_digest(),
                candidate.parts()[&changed].content_digest(),
                "{changed:?} changed its bytes and must change its content digest"
            );
            assert_eq!(
                rebuilt.parts()[&changed].requests_digest(),
                candidate.parts()[&changed].requests_digest(),
                "{changed:?} did not change what it asks for"
            );
        }
        for untouched in [
            credential_key(),
            key(PartType::AgentNative, "native-fixture"),
        ] {
            assert_eq!(
                rebuilt.parts()[&untouched],
                candidate.parts()[&untouched],
                "{untouched:?} was not republished and must compare equal"
            );
        }

        // ---- Fail closed. Each mutation below is a record the reconstruction
        //      must REFUSE, because silently defaulting any of them produces an
        //      installed revision that compares "unchanged" against bytes the
        //      owner never saw.
        let extras = |mutate: &dyn Fn(&mut J)| -> J {
            let mut document = document.clone();
            mutate(&mut document);
            document
        };
        assert_eq!(
            installed_revision(
                &extras(&|d| {
                    d["extensions"][EXTRA].as_object_mut().unwrap().remove("installed");
                }),
                EXTRA
            )
            .unwrap_err(),
            InstalledRecordError::NotInstalled {
                extra: EXTRA.to_string()
            },
            "an Extension with no install record has no installed revision at all"
        );
        for missing in [
            "payload-digest",
            "revision",
            "version",
            "publisher",
            "publisher-key",
        ] {
            let result = installed_revision(
                &extras(&|d| {
                    d["extensions"][EXTRA]["installed"].as_object_mut().unwrap().remove(missing);
                }),
                EXTRA,
            );
            writeln!(log, "installed without '{missing}': {result:?}")?;
            assert!(
                matches!(result, Err(InstalledRecordError::Malformed { .. })),
                "a record missing '{missing}' must be refused, not defaulted"
            );
        }
        for missing in ["requests-digest", "content-digest", "revision"] {
            let result = installed_revision(
                &extras(&|d| {
                    d["extensions"][EXTRA]["parts"]["ui-plugin"]["ui-panel"]
                        .as_object_mut()
                        .unwrap()
                        .remove(missing);
                }),
                EXTRA,
            );
            writeln!(log, "part row without '{missing}': {result:?}")?;
            assert!(
                matches!(result, Err(InstalledRecordError::Malformed { .. })),
                "a part row missing '{missing}' must be refused, not defaulted"
            );
        }
        let unknown = installed_revision(
            &extras(&|d| {
                d["extensions"][EXTRA]["installed"]["surprise"] = json!(true);
            }),
            EXTRA,
        );
        writeln!(log, "unknown installed field: {unknown:?}")?;
        assert!(
            matches!(unknown, Err(InstalledRecordError::Malformed { .. })),
            "a record written by a build with a different projection must be surfaced"
        );

        // A record whose rows disagree describes a mixed-version tree, which the
        // atomic transaction cannot produce. Refuse rather than believe half.
        let mixed = installed_revision(
            &extras(&|d| {
                d["extensions"][EXTRA]["parts"]["ui-plugin"]["ui-panel"]["revision"] =
                    json!(v2.revision());
            }),
            EXTRA,
        );
        writeln!(log, "mixed-revision record: {mixed:?}")?;
        assert_eq!(
            mixed.unwrap_err(),
            InstalledRecordError::MixedRevisions {
                part: ui_key(),
                recorded: v2.revision().to_string(),
                installed: world.v1.revision().to_string(),
            }
        );
        Ok(())
    });
}

#[test]
fn an_update_decision_reads_the_persisted_record_not_a_caller_supplied_value() {
    logged("installed-record-is-authoritative", |log| {
        let world = World::new(
            UpdatePolicy::AutoUpdateAlways,
            UpdatePolicy::AutoUpdateAlways,
        )?;
        let owner = owner_approving_all(&world.v1, UpdatePolicy::AutoUpdateAlways)?;
        let admin = administrator(UpdatePolicy::AutoUpdateAlways)?;

        // A release that changes exactly one part: the UI plugin's bytes.
        let v2 = world.publish(&Shape {
            version: "2.0.0",
            ui_body: "v2-ui",
            ..V1
        })?;
        let honest = plan(&world.fragment, &v2, &owner, &admin, &passing_checks())?;
        writeln!(log, "against the real record: {:#?}", honest.decision)?;
        assert_eq!(
            honest.decision.subjects.iter().map(|s| s.part.clone()).collect::<Vec<_>>(),
            vec![Some(ui_key())],
            "only the part whose bytes changed is a changed subject"
        );
        assert_eq!(honest.installed.version(), "1.0.0");
        assert_eq!(honest.installed.artifact_digest(), world.v1.revision());

        // ---- Now move ONLY the persisted record, leaving every input to
        //      `plan_update` byte-identical: the same candidate artifact, the
        //      same owner view, the same administrator view, the same checks.
        //      The UI row is rewritten with the CANDIDATE's digests, i.e. a
        //      record claiming that part is already at v2.
        let candidate = v2.revision_snapshot()?;
        let mut loaded = world.fragment.load()?;
        let row =
            &mut loaded.fragment.document["extensions"][EXTRA]["parts"]["ui-plugin"]["ui-panel"];
        row["requests-digest"] = json!(candidate.parts()[&ui_key()].requests_digest());
        row["content-digest"] = json!(candidate.parts()[&ui_key()].content_digest());
        world.fragment.commit(loaded.generation, &loaded.fragment)?;

        let tampered = plan(&world.fragment, &v2, &owner, &admin, &passing_checks())?;
        writeln!(log, "against the moved record: {:#?}", tampered.decision)?;
        assert_eq!(
            tampered.decision.subjects.iter().map(|s| s.part.clone()).collect::<Vec<_>>(),
            vec![None],
            "with the record claiming the UI part is already at v2, the only remaining \
             subject is the package's own consent — a decision that trusted a caller's \
             idea of 'installed' could not have changed here"
        );
        assert_ne!(
            honest.installed, tampered.installed,
            "the two plans were built from two different persisted records"
        );

        // And the record decides the version a refusal reports staying at.
        let mut loaded = world.fragment.load()?;
        loaded.fragment.document["extensions"][EXTRA]["installed"]["version"] = json!("0.9.9");
        world.fragment.commit(loaded.generation, &loaded.fragment)?;
        let relabelled = plan(&world.fragment, &v2, &owner, &admin, &passing_checks())?;
        assert_eq!(relabelled.installed.version(), "0.9.9");
        assert!(relabelled.explain().contains("0.9.9"));
        Ok(())
    });
}

#[test]
fn one_refusing_part_keeps_the_whole_extra_at_its_installed_version() {
    logged("atomic-whole-artifact-update", |log| {
        let world = World::new(
            UpdatePolicy::AutoUpdateAlways,
            UpdatePolicy::AutoUpdateAlways,
        )?;
        let admin = administrator(UpdatePolicy::AutoUpdateAlways)?;

        // The owner delegates everything EXCEPT the Active Proxy plugin, which
        // stays on exact-candidate manual approval.
        let refusing = owner_approving_all(&world.v1, UpdatePolicy::AutoUpdateAlways)?
            .with_plugin_policy(proxy_key(), UpdatePolicy::OnlyManualUpdate)?;

        // A release that changes three subjects at once: the package payload,
        // the UI plugin and the Active Proxy plugin.
        let v2 = world.publish(&Shape {
            version: "2.0.0",
            skill: "v2 skill",
            ui_body: "v2-ui",
            proxy_code: b"v2-proxy",
            ..V1
        })?;

        let blocked = plan(&world.fragment, &v2, &refusing, &admin, &passing_checks())?;
        writeln!(log, "blocked plan:\n{}", blocked.explain())?;
        assert!(!blocked.permits_automatic_update());
        assert!(
            blocked.decision.blockers.is_empty(),
            "nothing about the artifact itself is wrong; only one part refuses"
        );

        // Exactly one part blocks, it is named, and the reason is its policy.
        assert_eq!(blocked.blocking_parts(), vec![proxy_key()]);
        let subject = blocked.blocking_subjects()[0];
        assert_eq!(subject.policy, UpdatePolicy::OnlyManualUpdate);
        assert_eq!(subject.blockers, vec![UpdateBlocker::ManualPolicy]);
        // The other changed subjects really did permit it — so the refusal is
        // the Active Proxy override and not a blanket denial.
        let permitted: Vec<_> = blocked
            .decision
            .subjects
            .iter()
            .filter(|s| s.blockers.is_empty())
            .map(|s| s.part.clone())
            .collect();
        assert_eq!(
            permitted,
            vec![Some(ui_key()), None],
            "the UI plugin and the package payload both permitted this update"
        );

        // ---- Applying it changes nothing at all.
        let before = world.fragment.load()?;
        let refused = apply(
            &blocked,
            &v2,
            &world.store,
            &world.fragment,
            &owner_approving_all(&v2, UpdatePolicy::AutoUpdateAlways)?,
            &admin,
        );
        writeln!(log, "apply refused: {refused:?}")?;
        match refused {
            Err(UpdateError::Blocked {
                ref extra,
                ref version,
                ref parts,
                ..
            }) => {
                assert_eq!(extra, EXTRA);
                assert_eq!(
                    version, "1.0.0",
                    "the Extension stays at its installed version"
                );
                assert_eq!(parts, &vec![proxy_key()]);
            }
            other => panic!("expected a blocked update, got {other:?}"),
        }

        // No part was upgraded: the live tree is still exactly v1's bytes, the
        // record still names v1, and the fragment did not move.
        assert_tree_is(&world.store, &V1)?;
        assert_eq!(
            installed_revision(&world.document()?, EXTRA)?,
            world.v1.revision_snapshot()?
        );
        assert_eq!(
            world.fragment.load()?,
            before,
            "a refused update must not move the fragment, not even its generation"
        );
        assert_no_transaction_residue(&world.store, &world.fragment, log)?;

        // ---- Positive control: the SAME candidate, the same store, the same
        //      fragment — with the one refusing override lifted — installs
        //      completely. Without this the assertions above could be satisfied
        //      by an update path that simply never works.
        let consenting = owner_approving_all(&v2, UpdatePolicy::AutoUpdateAlways)?
            .with_plugin_policy(proxy_key(), UpdatePolicy::AutoUpdateAlways)?;
        let permitted = plan(&world.fragment, &v2, &consenting, &admin, &passing_checks())?;
        writeln!(log, "permitted plan: {:#?}", permitted.decision)?;
        assert!(permitted.permits_automatic_update());
        assert!(permitted.blocking_parts().is_empty());
        let outcome = apply(
            &permitted,
            &v2,
            &world.store,
            &world.fragment,
            &consenting,
            &admin,
        )?;
        assert_eq!(outcome.version, "2.0.0");
        assert_tree_is(
            &world.store,
            &Shape {
                version: "2.0.0",
                skill: "v2 skill",
                ui_body: "v2-ui",
                proxy_code: b"v2-proxy",
                ..V1
            },
        )?;
        assert_eq!(
            installed_revision(&world.document()?, EXTRA)?,
            v2.revision_snapshot()?,
            "the record moves as one artifact, together with the tree"
        );
        assert_no_transaction_residue(&world.store, &world.fragment, log)?;
        Ok(())
    });
}

#[test]
fn the_administrator_ceiling_clamps_the_owner_policy_against_the_installed_artifact() {
    logged("installed-admin-ceiling", |log| {
        let world = World::new(
            UpdatePolicy::AutoUpdateAlways,
            UpdatePolicy::AutoUpdateAlways,
        )?;
        // The owner delegates as far as the model allows.
        let owner = owner_approving_all(&world.v1, UpdatePolicy::AutoUpdateAlways)?;
        // A release that changes bytes AND one part's capability envelope.
        let v2 = world.publish(&Shape {
            version: "2.0.0",
            skill: "v2 skill",
            ui_body: "v2-ui",
            proxy_code: b"v2-proxy",
            mcp_url: "https://beta.figma.com/mcp",
        })?;
        let widened = v2.revision_snapshot()?;
        assert_ne!(
            world.v1.revision_snapshot()?.parts()[&mcp_key()].requests_digest(),
            widened.parts()[&mcp_key()].requests_digest(),
            "the fixture must really change one part's capability envelope"
        );

        for (ceiling, expected_default, expected_blocked) in [
            (
                UpdatePolicy::AutoUpdateAlways,
                UpdatePolicy::AutoUpdateAlways,
                Vec::new(),
            ),
            (
                UpdatePolicy::AutoUpdateOnlyWithTheSameCapabilities,
                UpdatePolicy::AutoUpdateOnlyWithTheSameCapabilities,
                vec![mcp_key()],
            ),
            (
                UpdatePolicy::OnlyManualUpdate,
                UpdatePolicy::OnlyManualUpdate,
                vec![mcp_key(), ui_key(), proxy_key()],
            ),
        ] {
            let admin = administrator(ceiling)?;
            let decided = plan(&world.fragment, &v2, &owner, &admin, &passing_checks())?;
            writeln!(log, "ceiling {ceiling:?}:\n{}", decided.explain())?;
            assert_eq!(
                decided.policies.package_default, expected_default,
                "the administrator ceiling decides the effective package policy, \
                 whatever the owner delegated"
            );
            assert_eq!(decided.blocking_parts(), expected_blocked);
            assert_eq!(
                decided.permits_automatic_update(),
                expected_blocked.is_empty()
            );
            if !expected_blocked.is_empty() {
                let refused = apply(&decided, &v2, &world.store, &world.fragment, &owner, &admin);
                assert!(matches!(refused, Err(UpdateError::Blocked { .. })));
                assert_tree_is(&world.store, &V1)?;
            }
        }

        // A per-plugin ceiling clamps just that plugin, under a permissive
        // package ceiling.
        let clamped = administrator(UpdatePolicy::AutoUpdateAlways)?
            .with_plugin_policy(ui_key(), UpdatePolicy::OnlyManualUpdate)?;
        let decided = plan(&world.fragment, &v2, &owner, &clamped, &passing_checks())?;
        writeln!(log, "per-plugin ceiling:\n{}", decided.explain())?;
        assert_eq!(decided.blocking_parts(), vec![ui_key()]);
        assert_eq!(
            decided.policies.plugins[&ui_key()],
            UpdatePolicy::OnlyManualUpdate
        );
        assert_eq!(
            decided.policies.plugins[&proxy_key()],
            UpdatePolicy::AutoUpdateAlways
        );

        // The ceiling never widens: a permissive administrator cannot speed up
        // an owner who chose exact-candidate manual approval.
        let cautious = owner_approving_all(&world.v1, UpdatePolicy::OnlyManualUpdate)?;
        let decided = plan(
            &world.fragment,
            &v2,
            &cautious,
            &administrator(UpdatePolicy::AutoUpdateAlways)?,
            &passing_checks(),
        )?;
        writeln!(
            log,
            "permissive ceiling over a manual owner:\n{}",
            decided.explain()
        )?;
        assert_eq!(
            decided.policies.package_default,
            UpdatePolicy::OnlyManualUpdate
        );
        assert!(!decided.permits_automatic_update());
        assert!(
            decided
                .blocking_subjects()
                .iter()
                .all(|s| s.blockers == vec![UpdateBlocker::ManualPolicy])
        );
        assert_tree_is(&world.store, &V1)?;
        assert_no_transaction_residue(&world.store, &world.fragment, log)?;
        Ok(())
    });
}

#[test]
fn a_failing_hard_check_blocks_an_update_every_policy_would_allow() {
    logged("installed-hard-checks", |log| {
        let world = World::new(
            UpdatePolicy::AutoUpdateAlways,
            UpdatePolicy::AutoUpdateAlways,
        )?;
        let owner = owner_approving_all(&world.v1, UpdatePolicy::AutoUpdateAlways)?;
        let admin = administrator(UpdatePolicy::AutoUpdateAlways)?;
        let v2 = world.publish(&Shape {
            version: "2.0.0",
            skill: "v2 skill",
            ui_body: "v2-ui",
            proxy_code: b"v2-proxy",
            ..V1
        })?;

        // Positive control: with every check fresh and passing, this exact
        // update is permitted. Every refusal below is therefore the check.
        let permitted = plan(&world.fragment, &v2, &owner, &admin, &passing_checks())?;
        assert!(permitted.permits_automatic_update());

        for check in HardCheck::ALL {
            for status in [
                Some(CheckStatus::Blocked),
                Some(CheckStatus::Unchecked),
                None,
            ] {
                let mut checks = passing_checks();
                match status {
                    Some(status) => {
                        checks.insert(check, status);
                    }
                    None => {
                        checks.remove(&check);
                    }
                }
                let decided = plan(&world.fragment, &v2, &owner, &admin, &checks)?;
                writeln!(log, "{check:?}/{status:?}: {:?}", decided.decision.blockers)?;
                assert!(
                    !decided.permits_automatic_update(),
                    "no policy may outrank {check:?}"
                );
                assert!(
                    decided.decision.blockers.contains(&UpdateBlocker::HardCheck {
                        check,
                        status: status.unwrap_or_default(),
                    })
                );
                assert!(
                    decided.blocking_parts().is_empty(),
                    "a hard check is an artifact-level blocker, not a part's refusal"
                );
                let refused = apply(&decided, &v2, &world.store, &world.fragment, &owner, &admin);
                assert!(matches!(refused, Err(UpdateError::Blocked { .. })));
            }
        }

        // Ordering is equally non-negotiable.
        for relation in [ReleaseRelation::Downgrade, ReleaseRelation::Unknown] {
            let decided = plan_update(
                &world.fragment.load()?.fragment,
                EXTRA,
                &v2,
                &owner,
                &admin,
                relation,
                &passing_checks(),
            )?;
            assert!(!decided.permits_automatic_update());
            assert!(decided.decision.blockers.contains(&UpdateBlocker::ReleaseOrdering(relation)));
        }

        assert_tree_is(&world.store, &V1)?;
        assert_eq!(
            installed_revision(&world.document()?, EXTRA)?,
            world.v1.revision_snapshot()?
        );
        assert_no_transaction_residue(&world.store, &world.fragment, log)?;
        Ok(())
    });
}

#[test]
fn applying_revalidates_the_candidate_and_the_record_it_was_planned_against() {
    logged("installed-apply-revalidation", |log| {
        let world = World::new(
            UpdatePolicy::AutoUpdateAlways,
            UpdatePolicy::AutoUpdateAlways,
        )?;
        let owner = owner_approving_all(&world.v1, UpdatePolicy::AutoUpdateAlways)?;
        let admin = administrator(UpdatePolicy::AutoUpdateAlways)?;
        let v2 = world.publish(&Shape {
            version: "2.0.0",
            ui_body: "v2-ui",
            ..V1
        })?;
        let v3 = world.publish(&Shape {
            version: "3.0.0",
            ui_body: "v3-ui",
            ..V1
        })?;

        // A plan is not an installation token for some OTHER artifact.
        let planned = plan(&world.fragment, &v2, &owner, &admin, &passing_checks())?;
        assert!(planned.permits_automatic_update());
        let swapped = apply(&planned, &v3, &world.store, &world.fragment, &owner, &admin);
        writeln!(log, "candidate swap: {swapped:?}")?;
        match swapped {
            Err(UpdateError::CandidateMismatch {
                ref planned,
                ref supplied,
            }) => {
                assert_eq!(planned, v2.revision());
                assert_eq!(supplied, v3.revision());
            }
            other => panic!("expected a candidate mismatch, got {other:?}"),
        }
        assert_tree_is(&world.store, &V1)?;
        assert_no_transaction_residue(&world.store, &world.fragment, log)?;

        // An Extension the plan is not about cannot be planned at all.
        let foreign = plan_update(
            &world.fragment.load()?.fragment,
            "some-other-extra",
            &v2,
            &owner,
            &admin,
            ReleaseRelation::Upgrade,
            &passing_checks(),
        );
        assert!(matches!(
            foreign,
            Err(UpdateError::ExtensionMismatch { .. })
        ));

        // The record moving underneath a plan invalidates it: v3 is installed
        // by another path, and the still-pending v2 plan refuses rather than
        // rolling the tree backwards onto a decision about a record that is
        // no longer current.
        let v3_owner = owner_approving_all(&v3, UpdatePolicy::AutoUpdateAlways)?;
        let v3_plan = plan(&world.fragment, &v3, &owner, &admin, &passing_checks())?;
        apply(
            &v3_plan,
            &v3,
            &world.store,
            &world.fragment,
            &v3_owner,
            &admin,
        )?;
        assert_eq!(
            installed_revision(&world.document()?, EXTRA)?,
            v3.revision_snapshot()?
        );
        let stale = apply(&planned, &v2, &world.store, &world.fragment, &owner, &admin);
        writeln!(log, "stale plan: {stale:?}")?;
        match stale {
            Err(UpdateError::Stale {
                ref planned,
                ref current,
            }) => {
                assert_eq!(planned, world.v1.revision());
                assert_eq!(current, v3.revision());
            }
            other => panic!("expected a stale plan, got {other:?}"),
        }
        assert_tree_is(
            &world.store,
            &Shape {
                version: "3.0.0",
                ui_body: "v3-ui",
                ..V1
            },
        )?;

        // Re-planning the same installed artifact is honest about it.
        let identical = plan(&world.fragment, &v3, &owner, &admin, &passing_checks())?;
        assert!(identical.already_installed());
        assert!(!identical.permits_automatic_update());
        let reinstall = apply(
            &identical,
            &v3,
            &world.store,
            &world.fragment,
            &owner,
            &admin,
        );
        assert!(matches!(
            reinstall,
            Err(UpdateError::AlreadyInstalled { .. })
        ));
        assert_no_transaction_residue(&world.store, &world.fragment, log)?;
        Ok(())
    });
}

/// The question for a person an install refused with.
fn question(error: &InstallError) -> &InstallApprovalNeeded {
    match error {
        InstallError::NeedsApproval(needed) => needed,
        other => panic!("expected a question for a person, got {other}"),
    }
}

/// Install `artifact` over the world's record as its owner would, with
/// `approvals` answering the questions an install over a recorded copy raises.
fn install_owned(
    world: &World,
    artifact: &VerifiedArtifact,
    approvals: &InstallApprovals,
) -> Result<InstallOutcome, InstallError> {
    install_into(world, &world.fragment, artifact, approvals)
}

/// Install `artifact` into the world's store as the owner of `fragment` would:
/// on a host that serves several tenants, each tenant commits its own record
/// while the installed tree is the one every tenant runs.
fn install_into(
    world: &World,
    fragment: &dyn FragmentStore,
    artifact: &VerifiedArtifact,
    approvals: &InstallApprovals,
) -> Result<InstallOutcome, InstallError> {
    let envelopes = envelope_map(artifact).expect("the artifact's envelopes");
    let owner = owner_approving_all(artifact, UpdatePolicy::AutoUpdateAlways).expect("owner");
    let admin = administrator(UpdatePolicy::AutoUpdateAlways).expect("administrator");
    install_verified_extension_with(
        InstallRequest {
            artifact,
            store_root: &world.store,
            fragment,
            owner: &owner,
            admin: &admin,
            repository: &RepositoryNarrowing::unrestricted(),
            runtime: &runtime_for(&envelopes),
            checks: &passing_checks(),
        },
        approvals,
    )
}

/// SEC-419 on the install every server install takes: installing over the copy
/// the fragment records keeps it on its publisher and its release line. An
/// earlier release, or another (pinned) publisher's artifact of the name, is
/// refused before anything is written, naming exactly what to approve; with
/// exactly that approval it installs.
#[test]
fn an_install_over_the_recorded_copy_keeps_its_publisher_and_release_line() {
    logged("install-over-recorded-continuity", |log| {
        let world = World::new(
            UpdatePolicy::AutoUpdateAlways,
            UpdatePolicy::AutoUpdateAlways,
        )?;
        let version = |world: &World| -> R<String> {
            Ok(installed_revision(&world.document()?, EXTRA)?.version().to_string())
        };
        let v2 = world.publish(&Shape {
            version: "2.0.0",
            skill: "v2 skill",
            ..V1
        })?;
        install_owned(&world, &v2, &InstallApprovals::default())?;
        assert_eq!(version(&world)?, "2.0.0");

        let error = install_owned(&world, &world.v1, &InstallApprovals::default())
            .expect_err("an earlier release needs an approval");
        writeln!(log, "downgrade: {error}")?;
        match question(&error) {
            InstallApprovalNeeded::NeedsDowngradeApproval {
                installed,
                candidate,
                ..
            } => {
                assert_eq!(installed.as_deref(), Some("2.0.0"));
                assert_eq!(candidate, "1.0.0");
            }
            other => panic!("expected a downgrade question, got {other}"),
        }
        assert_eq!(version(&world)?, "2.0.0", "nothing was installed");
        let downgrade = InstallApprovals {
            allow_downgrade: true,
            ..InstallApprovals::default()
        };
        install_owned(&world, &world.v1, &downgrade)?;
        assert_eq!(version(&world)?, "1.0.0");

        let other = PublisherIdentity::from_seed("other-labs", [12; 32]);
        let registry = Registry::with_trust_root(
            world.workdir.join("other-market"),
            TrustRoot::empty().with_pinned(other.designation(), TrustRootScope::User)?,
        );
        let swapped = publish(
            &world.workdir.join("other"),
            &registry,
            &other,
            &Shape {
                version: "3.0.0",
                ..V1
            },
        )?;
        let error = install_owned(&world, &swapped, &InstallApprovals::default())
            .expect_err("another publisher's artifact needs an approval");
        writeln!(log, "swap: {error}")?;
        let expected = key_fingerprint(&other.designation().ed25519_public)?;
        match question(&error) {
            InstallApprovalNeeded::NeedsPublisherChangeApproval {
                old_publisher,
                new_publisher,
                new_fingerprint,
                ..
            } => {
                assert_eq!(old_publisher.as_deref(), Some("figma-labs"));
                assert_eq!(new_publisher, "other-labs");
                assert_eq!(new_fingerprint, &expected);
            }
            other => panic!("expected a publisher-change question, got {other}"),
        }
        assert_eq!(version(&world)?, "1.0.0", "nothing was installed");
        let change = InstallApprovals {
            publisher_change: Some(expected),
            ..InstallApprovals::default()
        };
        install_owned(&world, &swapped, &change)?;
        assert_eq!(version(&world)?, "3.0.0");
        Ok(())
    });
}

/// A second tenant on the world's host: its own fragment (no record yet) over
/// the same installed store.
fn second_tenant(world: &World) -> FileFragmentStore {
    FileFragmentStore::new(world.workdir.join("tenant-b/extras.json"))
}

/// The world's Extension, published at `version` by a publisher other than the
/// installed one (pinned, so trust is not what refuses it).
fn other_publishers_release(world: &World, version: &'static str) -> R<VerifiedArtifact> {
    let other = PublisherIdentity::from_seed("other-labs", [12; 32]);
    let registry = Registry::with_trust_root(
        world.workdir.join("other-market"),
        TrustRoot::empty().with_pinned(other.designation(), TrustRootScope::User)?,
    );
    publish(
        &world.workdir.join("other"),
        &registry,
        &other,
        &Shape { version, ..V1 },
    )
}

/// Whether `fragment` records the world's Extension at all.
fn records_extension(fragment: &FileFragmentStore) -> R<bool> {
    Ok(fragment.load()?.fragment.document["extensions"].get(EXTRA).is_some())
}

/// SEC-635 on the install transaction every server install takes. On a host that
/// serves several tenants the installed tree is shared, so a tenant whose own
/// record names nothing cannot use an install to roll the tree back, or to
/// swap its publisher, under every other tenant: the tree is held to the
/// continuity rule whoever installed it, and nothing is written. The same
/// release and a later one still install.
#[test]
fn an_install_for_another_tenant_cannot_roll_back_or_swap_the_shared_tree() {
    logged("install-holds-the-shared-tree", |log| {
        let world = World::new(
            UpdatePolicy::AutoUpdateAlways,
            UpdatePolicy::AutoUpdateAlways,
        )?;
        let v2_shape = Shape {
            version: "2.0.0",
            skill: "v2 skill",
            ..V1
        };
        let v2 = world.publish(&v2_shape)?;
        install_owned(&world, &v2, &InstallApprovals::default())?;
        let tenant_b = second_tenant(&world);

        let error = install_into(&world, &tenant_b, &world.v1, &InstallApprovals::default())
            .expect_err("an earlier release does not replace the shared tree");
        writeln!(log, "rollback: {error}")?;
        match question(&error) {
            InstallApprovalNeeded::NeedsDowngradeApproval {
                installed,
                candidate,
                ..
            } => {
                assert_eq!(installed.as_deref(), Some("2.0.0"));
                assert_eq!(candidate, "1.0.0");
            }
            other => panic!("expected a downgrade question, got {other}"),
        }
        assert_tree_is(&world.store, &v2_shape)?;
        assert!(!records_extension(&tenant_b)?, "nothing was recorded");

        let swapped = other_publishers_release(&world, "3.0.0")?;
        let error = install_into(&world, &tenant_b, &swapped, &InstallApprovals::default())
            .expect_err("another publisher's artifact does not replace the shared tree");
        writeln!(log, "swap: {error}")?;
        match question(&error) {
            InstallApprovalNeeded::NeedsPublisherChangeApproval {
                old_publisher,
                new_publisher,
                ..
            } => {
                assert_eq!(old_publisher.as_deref(), Some("figma-labs"));
                assert_eq!(new_publisher, "other-labs");
            }
            other => panic!("expected a publisher-change question, got {other}"),
        }
        assert_tree_is(&world.store, &v2_shape)?;
        assert!(!records_extension(&tenant_b)?, "nothing was recorded");
        assert_no_transaction_residue(&world.store, &tenant_b, log)?;

        install_into(&world, &tenant_b, &v2, &InstallApprovals::default())?;
        let rc_shape = Shape {
            version: "3.0.0-rc.1",
            skill: "v3 candidate skill",
            ..V1
        };
        let rc = world.publish(&rc_shape)?;
        install_into(&world, &tenant_b, &rc, &InstallApprovals::default())?;
        assert_tree_is(&world.store, &rc_shape)?;
        Ok(())
    });
}

/// SEC-635 on the update path. An update is planned against the updating tenant's
/// own record, but applying it replaces the shared tree, so the tree is held to
/// the continuity rule too: a tenant whose record is behind cannot "update"
/// the tree to a release older than the one another tenant installed.
#[test]
fn an_update_planned_against_an_older_record_cannot_roll_back_the_shared_tree() {
    logged("update-holds-the-shared-tree", |log| {
        let world = World::new(
            UpdatePolicy::AutoUpdateAlways,
            UpdatePolicy::AutoUpdateAlways,
        )?;
        let tenant_b = second_tenant(&world);
        install_into(&world, &tenant_b, &world.v1, &InstallApprovals::default())?;
        let v2_shape = Shape {
            version: "2.0.0",
            skill: "v2 skill",
            ..V1
        };
        let v2 = world.publish(&v2_shape)?;
        install_owned(&world, &v2, &InstallApprovals::default())?;

        let middle = world.publish(&Shape {
            version: "1.5.0",
            skill: "v1.5 skill",
            ..V1
        })?;
        let owner = owner_approving_all(&middle, UpdatePolicy::AutoUpdateAlways)?;
        let admin = administrator(UpdatePolicy::AutoUpdateAlways)?;
        let planned = plan(&tenant_b, &middle, &owner, &admin, &passing_checks())?;
        assert!(
            planned.permits_automatic_update(),
            "against tenant B's own record 1.5.0 is an update: {:?}",
            planned.decision
        );
        let error = apply(&planned, &middle, &world.store, &tenant_b, &owner, &admin)
            .expect_err("the shared tree is at 2.0.0");
        writeln!(log, "apply: {error}")?;
        match error {
            UpdateError::Install(InstallError::NeedsApproval(needed)) => match *needed {
                InstallApprovalNeeded::NeedsDowngradeApproval {
                    installed,
                    candidate,
                    ..
                } => {
                    assert_eq!(installed.as_deref(), Some("2.0.0"));
                    assert_eq!(candidate, "1.5.0");
                }
                other => panic!("expected a downgrade question, got {other}"),
            },
            other => panic!("expected the install to refuse, got {other}"),
        }
        assert_tree_is(&world.store, &v2_shape)?;
        assert_eq!(
            installed_revision(&tenant_b.load()?.fragment.document, EXTRA)?.version(),
            "1.0.0",
            "tenant B's record did not move"
        );
        assert_no_transaction_residue(&world.store, &tenant_b, log)?;
        Ok(())
    });
}

/// The release order of an update is the versions' own (SemVer 2.0.0), never
/// the caller's: a plan handed `ReleaseRelation::Upgrade` for an earlier
/// release is blocked as a downgrade, and applying it writes nothing.
#[test]
fn an_update_handed_upgrade_for_an_earlier_release_is_blocked_as_a_downgrade() {
    logged("update-ignores-a-callers-upgrade", |log| {
        let world = World::new(
            UpdatePolicy::AutoUpdateAlways,
            UpdatePolicy::AutoUpdateAlways,
        )?;
        let v2_shape = Shape {
            version: "2.0.0",
            skill: "v2 skill",
            ..V1
        };
        let v2 = world.publish(&v2_shape)?;
        install_owned(&world, &v2, &InstallApprovals::default())?;

        let owner = owner_approving_all(&world.v1, UpdatePolicy::AutoUpdateAlways)?;
        let admin = administrator(UpdatePolicy::AutoUpdateAlways)?;
        // `plan` hands `plan_update` `ReleaseRelation::Upgrade`.
        let planned = plan(
            &world.fragment,
            &world.v1,
            &owner,
            &admin,
            &passing_checks(),
        )?;
        writeln!(log, "plan: {:?}", planned.decision)?;
        assert!(
            planned
                .decision
                .blockers
                .contains(&UpdateBlocker::ReleaseOrdering(ReleaseRelation::Downgrade)),
            "{:?}",
            planned.decision
        );
        assert!(!planned.permits_automatic_update());
        let error = apply(
            &planned,
            &world.v1,
            &world.store,
            &world.fragment,
            &owner,
            &admin,
        )
        .expect_err("a blocked plan applies nothing");
        writeln!(log, "apply: {error}")?;
        assert!(matches!(error, UpdateError::Blocked { .. }), "{error}");
        assert_tree_is(&world.store, &v2_shape)?;
        assert_no_transaction_residue(&world.store, &world.fragment, log)?;
        Ok(())
    });
}

/// SemVer precedence on the install and update paths: a release candidate
/// installs over the release before it, and updates to its own release.
#[test]
fn a_release_candidate_installs_and_updates_to_its_release() {
    logged("release-candidate-to-release", |log| {
        let world = World::new(
            UpdatePolicy::AutoUpdateAlways,
            UpdatePolicy::AutoUpdateAlways,
        )?;
        let rc = world.publish(&Shape {
            version: "1.1.0-rc.1",
            skill: "candidate skill",
            ..V1
        })?;
        install_owned(&world, &rc, &InstallApprovals::default())?;
        let release_shape = Shape {
            version: "1.1.0",
            skill: "release skill",
            ..V1
        };
        let release = world.publish(&release_shape)?;
        let owner = owner_approving_all(&release, UpdatePolicy::AutoUpdateAlways)?;
        let admin = administrator(UpdatePolicy::AutoUpdateAlways)?;
        let planned = plan(&world.fragment, &release, &owner, &admin, &passing_checks())?;
        writeln!(log, "plan: {:?}", planned.decision)?;
        assert!(planned.permits_automatic_update(), "{:?}", planned.decision);
        apply(
            &planned,
            &release,
            &world.store,
            &world.fragment,
            &owner,
            &admin,
        )?;
        assert_tree_is(&world.store, &release_shape)?;
        Ok(())
    });
}

/// One tenant's fragment on a host whose installed store other tenants share:
/// its own record, plus the other tenants' records as the server reads them
/// for the install transaction.
struct CoTenant<'a> {
    own: &'a FileFragmentStore,
    others: Vec<&'a FileFragmentStore>,
}

impl FragmentStore for CoTenant<'_> {
    fn load(&self) -> Result<LoadedFragment, InstallError> {
        self.own.load()
    }

    fn commit(
        &self,
        expected: FragmentGeneration,
        next: &FragmentDocument,
    ) -> Result<(), InstallError> {
        self.own.commit(expected, next)
    }

    fn shared_install_records(&self, extension: &str) -> Result<Vec<J>, InstallError> {
        let mut records = Vec::new();
        for other in &self.others {
            let document = other.load()?.fragment.document;
            if let Some(installed) =
                document["extensions"].get(extension).and_then(|entry| entry.get(INSTALLED_KEY))
            {
                records.push(installed.clone());
            }
        }
        Ok(records)
    }
}

/// SEC-635: the install transaction holds the incoming release to every other
/// tenant's record of the shared store too
/// (`FragmentStore::shared_install_records`), under the same lock as the
/// tree. A record that names a later release than the tree (whose tree was
/// purged since) still keeps a rollback out; a store that reports no other
/// tenant compares nothing more.
#[test]
fn an_install_is_held_to_every_other_tenants_record_of_the_shared_store() {
    logged("install-holds-every-record", |log| {
        let world = World::new(
            UpdatePolicy::AutoUpdateAlways,
            UpdatePolicy::AutoUpdateAlways,
        )?;
        let v2 = world.publish(&Shape {
            version: "2.0.0",
            skill: "v2 skill",
            ..V1
        })?;
        install_owned(&world, &v2, &InstallApprovals::default())?;
        fs::remove_dir_all(world.store.join(EXTRA))?;
        let own = second_tenant(&world);
        let tenant_b = CoTenant {
            own: &own,
            others: vec![&world.fragment],
        };

        let error = install_into(&world, &tenant_b, &world.v1, &InstallApprovals::default())
            .expect_err("tenant A's record names 2.0.0");
        writeln!(log, "rollback past a record: {error}")?;
        match question(&error) {
            InstallApprovalNeeded::NeedsDowngradeApproval {
                installed,
                candidate,
                ..
            } => {
                assert_eq!(installed.as_deref(), Some("2.0.0"));
                assert_eq!(candidate, "1.0.0");
            }
            other => panic!("expected a downgrade question, got {other}"),
        }
        assert!(!world.store.join(EXTRA).exists(), "nothing was installed");
        assert!(!records_extension(&own)?, "nothing was recorded");

        install_into(&world, &tenant_b, &v2, &InstallApprovals::default())?;
        assert!(records_extension(&own)?);
        Ok(())
    });
}

/// The install transaction holds the Extension's write lock from its
/// continuity check to its commit (SEC-635): while another writer holds the
/// lock, an install of that name waits, writing nothing, and it proceeds once
/// the lock is released.
#[test]
fn an_install_waits_for_the_extensions_write_lock() {
    logged("install-waits-for-the-write-lock", |log| {
        let world = World::new(
            UpdatePolicy::AutoUpdateAlways,
            UpdatePolicy::AutoUpdateAlways,
        )?;
        let v2_shape = Shape {
            version: "2.0.0",
            skill: "v2 skill",
            ..V1
        };
        let v2 = world.publish(&v2_shape)?;
        let lock_path = world.store.join(".locks").join(format!("{EXTRA}.lock"));
        fs::create_dir_all(world.store.join(".locks"))?;
        let holder = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)?;
        fs2::FileExt::lock_exclusive(&holder)?;
        let (done, finished) = std::sync::mpsc::channel();
        let version = std::thread::scope(|scope| -> R<String> {
            let installing = scope.spawn(|| {
                let installed = install_owned(&world, &v2, &InstallApprovals::default())
                    .map(|outcome| outcome.version);
                let _ = done.send(());
                installed
            });
            let waited = finished.recv_timeout(std::time::Duration::from_millis(500)).is_err();
            writeln!(log, "waited for the write lock: {waited}")?;
            assert!(waited, "the install did not wait for the write lock");
            assert_tree_is(&world.store, &V1)?;
            fs2::FileExt::unlock(&holder)?;
            Ok(installing.join().expect("the install thread")?)
        })?;
        assert_eq!(version, "2.0.0");
        assert_tree_is(&world.store, &v2_shape)
    });
}

/// Remove the publisher key from the installed tree's sidecar, as a sidecar
/// written before keys were recorded lacks it
/// (`ExtensionProvenance::known_publisher` without `publisher_key`): it still
/// names the publisher account and the exact release.
fn forget_the_trees_key(world: &World) -> R {
    let dir = world.store.join(EXTRA);
    let sidecar = dir.join(PROVENANCE_SIDECAR);
    let text = fs::read_to_string(&sidecar)?;
    let kept: String = text
        .lines()
        .filter(|line| !line.trim_start().starts_with("publisher_key"))
        .map(|line| format!("{line}\n"))
        .collect();
    assert_ne!(kept, text, "the sidecar recorded a key to forget");
    fs::write(&sidecar, kept)?;
    let provenance = ExtensionProvenance::load_from_store_dir(&dir).expect("the sidecar reads");
    assert_eq!(provenance.publisher_key, None);
    assert!(provenance.publisher_id.is_some() && provenance.version_identity.is_some());
    Ok(())
}

/// SEC-635: an Extension installed before keys were recorded keeps installing
/// from its own publisher. Its tree's sidecar names the publisher but not the
/// key; an install record of the same release names the key, and the install
/// transaction reads the tree with it, whichever tenant's record that is.
/// Another publisher's release is still refused, and a tree that no record
/// names keeps an unknown key, so a signed release over it asks a person.
#[test]
fn a_tree_installed_before_keys_were_recorded_keeps_its_publisher() {
    logged("pre-key-tree-install", |log| {
        let world = World::new(
            UpdatePolicy::AutoUpdateAlways,
            UpdatePolicy::AutoUpdateAlways,
        )?;
        forget_the_trees_key(&world)?;
        let v2_shape = Shape {
            version: "2.0.0",
            skill: "v2 skill",
            ..V1
        };
        let v2 = world.publish(&v2_shape)?;

        let swapped = other_publishers_release(&world, "3.0.0")?;
        let error = install_owned(&world, &swapped, &InstallApprovals::default())
            .expect_err("another publisher's release is still a publisher change");
        writeln!(log, "another publisher: {error}")?;
        assert!(matches!(
            question(&error),
            InstallApprovalNeeded::NeedsPublisherChangeApproval { .. }
        ));

        // A tenant whose store sees no record of the tree.
        let alone = second_tenant(&world);
        let error = install_into(&world, &alone, &v2, &InstallApprovals::default())
            .expect_err("no record vouches for the tree's key");
        writeln!(log, "no record names the tree: {error}")?;
        match question(&error) {
            InstallApprovalNeeded::NeedsPublisherChangeApproval {
                old_publisher,
                old_fingerprint,
                ..
            } => {
                assert_eq!(old_publisher.as_deref(), Some("figma-labs"));
                assert_eq!(old_fingerprint, &None, "the tree's key is unknown");
            }
            other => panic!("expected a publisher question, got {other}"),
        }
        assert_tree_is(&world.store, &V1)?;
        assert!(!records_extension(&alone)?, "nothing was recorded");

        // The same tenant on a server that reads the other tenants' records:
        // the owner's record of 1.0.0 names the key.
        let tenant_b = CoTenant {
            own: &alone,
            others: vec![&world.fragment],
        };
        install_into(&world, &tenant_b, &v2, &InstallApprovals::default())?;
        assert_tree_is(&world.store, &v2_shape)?;
        let provenance = ExtensionProvenance::load_from_store_dir(&world.store.join(EXTRA))
            .expect("the new sidecar");
        assert!(
            provenance.publisher_key.is_some(),
            "the new sidecar records the key"
        );
        Ok(())
    });
}

/// SEC-635: the update path (`apply_update`, which approves nothing) over a
/// tree installed before keys were recorded. The caller's own install record
/// of the same release names the key, so a same-publisher update applies.
#[test]
fn an_update_applies_over_a_tree_installed_before_keys_were_recorded() {
    logged("pre-key-tree-update", |log| {
        let world = World::new(
            UpdatePolicy::AutoUpdateAlways,
            UpdatePolicy::AutoUpdateAlways,
        )?;
        forget_the_trees_key(&world)?;
        let v2_shape = Shape {
            version: "2.0.0",
            skill: "v2 skill",
            ..V1
        };
        let v2 = world.publish(&v2_shape)?;
        let owner = owner_approving_all(&v2, UpdatePolicy::AutoUpdateAlways)?;
        let admin = administrator(UpdatePolicy::AutoUpdateAlways)?;
        let planned = plan(&world.fragment, &v2, &owner, &admin, &passing_checks())?;
        writeln!(log, "plan: {:?}", planned.decision)?;
        assert!(planned.permits_automatic_update(), "{:?}", planned.decision);
        let outcome = apply(&planned, &v2, &world.store, &world.fragment, &owner, &admin)?;
        assert_eq!(outcome.version, "2.0.0");
        assert_tree_is(&world.store, &v2_shape)?;
        Ok(())
    });
}

/// A fragment store that records, at each call the install transaction makes,
/// whether the Extension's write lock is held at that moment: a fresh handle on
/// the lock file cannot take the lock while the transaction holds it.
struct LockProbe<'a> {
    inner: &'a FileFragmentStore,
    lock_path: std::path::PathBuf,
    calls: std::sync::Mutex<Vec<(&'static str, bool)>>,
}

impl LockProbe<'_> {
    fn probe(&self, call: &'static str) {
        let held = (|| -> std::io::Result<bool> {
            if let Some(dir) = self.lock_path.parent() {
                fs::create_dir_all(dir)?;
            }
            let handle = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&self.lock_path)?;
            match fs2::FileExt::try_lock_exclusive(&handle) {
                Ok(()) => {
                    fs2::FileExt::unlock(&handle)?;
                    Ok(false)
                }
                Err(error)
                    if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() =>
                {
                    Ok(true)
                }
                Err(error) => Err(error),
            }
        })()
        .expect("probe the write lock");
        self.calls.lock().expect("calls").push((call, held));
    }
}

impl FragmentStore for LockProbe<'_> {
    fn load(&self) -> Result<LoadedFragment, InstallError> {
        self.probe("load");
        self.inner.load()
    }

    fn commit(
        &self,
        expected: FragmentGeneration,
        next: &FragmentDocument,
    ) -> Result<(), InstallError> {
        self.probe("commit");
        self.inner.commit(expected, next)
    }

    fn shared_install_records(&self, _extension: &str) -> Result<Vec<J>, InstallError> {
        self.probe("shared_install_records");
        Ok(Vec::new())
    }
}

/// SEC-635: the install transaction reads what is installed, checks it and
/// commits, all under the Extension's write lock. At every call it makes to the
/// fragment store (the load, the other tenants' records read just before the
/// continuity check, and the commit) the lock is held. Unlike a timing test,
/// this fails whenever any of those calls runs unlocked.
#[test]
fn the_install_transaction_checks_and_commits_under_the_write_lock() {
    logged("install-checks-under-the-write-lock", |log| {
        let world = World::new(
            UpdatePolicy::AutoUpdateAlways,
            UpdatePolicy::AutoUpdateAlways,
        )?;
        let v2 = world.publish(&Shape {
            version: "2.0.0",
            skill: "v2 skill",
            ..V1
        })?;
        let probe = LockProbe {
            inner: &world.fragment,
            lock_path: world.store.join(".locks").join(format!("{EXTRA}.lock")),
            calls: std::sync::Mutex::new(Vec::new()),
        };
        install_into(&world, &probe, &v2, &InstallApprovals::default())?;
        let calls = probe.calls.into_inner().expect("calls");
        writeln!(log, "calls: {calls:?}")?;
        for required in ["load", "shared_install_records", "commit"] {
            assert!(
                calls.iter().any(|(call, _)| *call == required),
                "the transaction made no {required} call: {calls:?}"
            );
        }
        assert!(
            calls.iter().all(|(_, held)| *held),
            "a call ran without the write lock: {calls:?}"
        );
        Ok(())
    });
}

/// SEC-635: an install that waited for the write lock judges the tree the lock
/// holder left, not the one it saw before waiting. The holder records 3.0.0 in
/// the tree's sidecar, as an install of 3.0.0 would; once the lock is free,
/// the waiting install of 2.0.0 is refused as a downgrade and writes nothing.
#[test]
fn an_install_that_waited_for_the_lock_judges_what_the_holder_installed() {
    logged("install-judges-the-holders-tree", |log| {
        let world = World::new(
            UpdatePolicy::AutoUpdateAlways,
            UpdatePolicy::AutoUpdateAlways,
        )?;
        let v2 = world.publish(&Shape {
            version: "2.0.0",
            skill: "v2 skill",
            ..V1
        })?;
        let locks = world.store.join(".locks");
        fs::create_dir_all(&locks)?;
        let holder = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(locks.join(format!("{EXTRA}.lock")))?;
        fs2::FileExt::lock_exclusive(&holder)?;
        let (done, finished) = std::sync::mpsc::channel();
        let refused = std::thread::scope(|scope| -> R<InstallError> {
            let installing = scope.spawn(|| {
                let installed = install_owned(&world, &v2, &InstallApprovals::default());
                let _ = done.send(());
                installed
            });
            let waited = finished.recv_timeout(std::time::Duration::from_millis(500)).is_err();
            writeln!(log, "waited for the write lock: {waited}")?;
            assert!(waited, "the install did not wait for the write lock");
            let sidecar = world.store.join(EXTRA).join(PROVENANCE_SIDECAR);
            let text = fs::read_to_string(&sidecar)?;
            let moved = text.replace(&format!("{EXTRA}@1.0.0+"), &format!("{EXTRA}@3.0.0+"));
            assert_ne!(moved, text, "the sidecar names 1.0.0");
            fs::write(&sidecar, moved)?;
            fs2::FileExt::unlock(&holder)?;
            Ok(installing
                .join()
                .expect("the install thread")
                .expect_err("the tree is at 3.0.0 once the lock is free"))
        })?;
        writeln!(log, "after the lock: {refused}")?;
        match question(&refused) {
            InstallApprovalNeeded::NeedsDowngradeApproval {
                installed,
                candidate,
                ..
            } => {
                assert_eq!(installed.as_deref(), Some("3.0.0"));
                assert_eq!(candidate, "2.0.0");
            }
            other => panic!("expected a downgrade question, got {other}"),
        }
        assert_tree_is(&world.store, &V1)?;
        assert_eq!(
            installed_revision(&world.document()?, EXTRA)?.version(),
            "1.0.0"
        );
        Ok(())
    });
}
