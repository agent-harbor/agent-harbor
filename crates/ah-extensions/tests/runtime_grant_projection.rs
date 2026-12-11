// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX18 runtime grant projection and use-time broker re-check.
//!
//! Every Extension here is really published, really signed and really installed, so
//! the authority a "running" part exercises is the authority the install
//! transaction committed — not a value handed to the resolver. The regressions
//! below are about the three properties install-time resolution cannot express:
//!
//! 1. **Use time, not install time.** An approval revoked, an approval narrowed
//!    or an administrator ceiling lowered *after* the install is refused the
//!    next time the part tries to use the capability.
//! 2. **The record is the source.** The projection starts from the persisted
//!    effective set. A projection that started from the publisher's signed
//!    request would authorize scopes the install never granted, so the
//!    corresponding assertions fail against that behaviour.
//! 3. **Every term still only subtracts.** Runtime support and repository
//!    narrowing each reduce the effective set on their own, and no layer —
//!    including a later, broader owner approval — can add anything back.
//!
//! Each refusal below is paired with a positive control, so an assertion cannot
//! be satisfied by a projection that simply never authorizes anything.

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
use ah_extensions::capability::{
    CapabilityAccess, CapabilityEnvelope, CapabilityName as N, CapabilityScope as S, PartType,
};
use ah_extensions::grants::{
    ApprovalStatus, PartGrant, PartGrantState, RepositoryNarrowing, RuntimeSupport, TrustedGrants,
    TrustedScope,
};
use ah_extensions::install::{
    FileFragmentStore, FragmentStore, InstallOutcome, InstallRequest, install_verified_extension,
};
use ah_extensions::runtime_grant_projection::{
    CollectingGrantAudit, DenialCause, LayeredGrantState, RuntimeGrantBroker, RuntimeGrantError,
    RuntimeGrantProjection, UseDecision,
};
use ah_extensions::update::{InstalledRecordError, apply_update, installed_revision, plan_update};
use ah_extensions::update_policy::{
    CheckStatus, HardCheck, PartKey, ReleaseRelation, UpdatePolicy,
};
use ah_extensions::{
    PublisherIdentity, Registry, TrustRoot, TrustRootScope, VerifiedArtifact, load_extension,
};
use config_core::Scope;
use serde_json::json;
use support::logged;

type R<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

const EXTRA: &str = "runtime-grants";

/// The optional, lattice-shaped request the Active Proxy part declares.
///
/// Registry v1 has exactly one capability whose scope forms a containment
/// lattice (`project.files.read` over a subtree), and narrowing is only
/// observable on a capability the part does not *require* — a narrowed
/// mandatory scope blocks the part instead of shrinking it. The fixture
/// therefore declares this one optionally, so "narrowed to a sub-scope" and
/// "blocked" stay distinguishable outcomes.
const OPTIONAL_PROJECT_READ: &str = "capabilities = [{ name = \"project.files.read\", scope = \
     { kind = \"project-subtree\", path = \"src/app\" }, required = false, reason = \"Optional \
     project evidence\" }]";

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
fn native_key() -> PartKey {
    key(PartType::AgentNative, "native-fixture")
}
fn ui_key() -> PartKey {
    key(PartType::UiPlugin, "ui-panel")
}
fn proxy_key() -> PartKey {
    key(PartType::ActiveProxy, "corrector")
}

fn access(name: N, scope: S) -> CapabilityAccess {
    CapabilityAccess::new(name, scope).expect("fixture capability atom")
}

fn subtree(path: &str) -> CapabilityAccess {
    access(
        N::ProjectRead,
        S::ProjectSubtree {
            path: path.to_string(),
        },
    )
}

fn secret_use() -> CapabilityAccess {
    access(
        N::SecretUse,
        S::Named {
            id: "figma-token".to_string(),
        },
    )
}

fn plaintext_read() -> CapabilityAccess {
    access(
        N::PlaintextRead,
        S::Named {
            id: "figma-token".to_string(),
        },
    )
}

fn ui_view_read() -> CapabilityAccess {
    access(
        N::UiViewRead,
        S::Named {
            id: "ui-panel".to_string(),
        },
    )
}

fn packaged_code() -> CapabilityAccess {
    access(N::PackagedCodeExecute, S::PackagedCode {})
}

fn network() -> CapabilityAccess {
    access(
        N::NetworkConnect,
        S::NetworkEndpoint {
            host: "api.figma.com".to_string(),
            port: 443,
        },
    )
}

fn write_source(root: &Path, version: &str, ui_body: &str, proxy_code: &[u8]) -> R {
    fs::create_dir_all(root.join("active"))?;
    fs::create_dir_all(root.join("ui-panel"))?;
    fs::write(
        root.join("extra.toml"),
        format!(
            "name='{EXTRA}'\nversion='{version}'\ndescription='Signed mixed Extension'\n\n\
             [[skills]]\npath='skill.md'\n\n\
             [[credentials]]\nname='figma-token'\nkind='api_key'\n\
             inject_as={{ env = 'FIGMA_API_KEY' }}\n\n\
             [[mcp_servers]]\nname='figma-mcp'\ntype='http'\nurl='https://api.figma.com/mcp'\n\n\
             [[plugins]]\nname='native-fixture'\n\n\
             [[active_proxy_plugins]]\nid='corrector'\nmanifest='active/plugin.toml'\n\n\
             [[ui_plugins]]\npath='ui-panel'\n"
        ),
    )?;
    fs::write(root.join("skill.md"), format!("{version} skill"))?;
    fs::write(
        root.join("ui-panel/ah-plugin.json"),
        format!(r#"{{"id":"audit-panel","build":"{ui_body}"}}"#),
    )?;
    fs::write(root.join("active/plugin.exe"), proxy_code)?;
    fs::write(root.join("active/data.json"), b"")?;
    let mut manifest = fixture::manifest();
    // Capture refuses a declared digest that does not follow the bytes.
    manifest.entrypoints[0].digest = payload_digest(proxy_code);
    let serialized = toml::to_string(&manifest)?;
    // Written as a literal inline array rather than through the struct: Serde's
    // TOML writer emits `scope` as a sub-table, which would place `required` and
    // `reason` after a table and fail to serialize at all.
    let with_optional = serialized.replace("capabilities = []", OPTIONAL_PROJECT_READ);
    assert_ne!(
        with_optional, serialized,
        "the fixture must really declare the optional project-read request"
    );
    fs::write(root.join("active/plugin.toml"), with_optional)?;
    Ok(())
}

fn publish(
    workdir: &Path,
    registry: &Registry,
    publisher: &PublisherIdentity,
    version: &str,
    ui_body: &str,
    proxy_code: &[u8],
) -> R<VerifiedArtifact> {
    let source = workdir.join(format!("source-{version}"));
    write_source(&source, version, ui_body, proxy_code)?;
    let extra = load_extension(&source)?;
    // The coarse flag this milestone keeps only as a lower-trust clamp. It is
    // TRUE for this fixture, which is what makes every refusal below meaningful:
    // a privileged Extension still authorizes nothing the record does not carry.
    assert!(
        extra.is_privileged(),
        "the fixture must be a privileged Extension"
    );
    registry.publish(&extra, &source, publisher)?;
    Ok(registry.verify(EXTRA, version)?)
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

/// An owner view whose approval for each part is `choose(part, envelope)`.
///
/// `None` records **no approval at all** for that part, which is what revoking
/// one looks like on disk. An empty set is a different thing — a record that
/// approves nothing — and the two must not be conflated: only the first reports
/// [`ApprovalStatus::Absent`].
fn owner_view(
    artifact: &VerifiedArtifact,
    choose: impl Fn(&PartKey, &CapabilityEnvelope) -> Option<BTreeSet<CapabilityAccess>>,
) -> R<TrustedGrants> {
    let mut owner = TrustedGrants::empty(TrustedScope::of(Scope::User)?)
        .with_package_policy(UpdatePolicy::AutoUpdateAlways);
    for (part, envelope) in envelope_map(artifact)? {
        if let Some(approved) = choose(&part, &envelope) {
            owner = owner.with_grant(PartGrant::new(
                envelope.subject().clone(),
                artifact.revision(),
                approved,
            )?);
        }
    }
    Ok(owner)
}

/// An owner view approving exactly what each part asks for.
fn owner_approving_all(artifact: &VerifiedArtifact) -> R<TrustedGrants> {
    owner_view(artifact, |_, envelope| Some(envelope.requested().clone()))
}

fn administrator() -> R<TrustedGrants> {
    Ok(TrustedGrants::empty(TrustedScope::of(Scope::DbOrg)?)
        .with_package_policy(UpdatePolicy::AutoUpdateAlways))
}

fn passing_checks() -> BTreeMap<HardCheck, CheckStatus> {
    HardCheck::ALL.into_iter().map(|check| (check, CheckStatus::Passed)).collect()
}

fn runtime_for(envelopes: &BTreeMap<PartKey, CapabilityEnvelope>) -> RuntimeSupport {
    envelopes.values().fold(RuntimeSupport::none(), |support, envelope| {
        support.declare_supporting_all_of(envelope)
    })
}

/// A published, signed, really installed Extension plus the layers a brokered use
/// re-reads.
struct World {
    _temp: tempfile::TempDir,
    workdir: std::path::PathBuf,
    store: std::path::PathBuf,
    registry: Registry,
    publisher: PublisherIdentity,
    owner_store: FileFragmentStore,
    admin_store: FileFragmentStore,
    repo_store: FileFragmentStore,
    runtime: RuntimeSupport,
    v1: VerifiedArtifact,
}

impl World {
    /// Install v1 with the owner approving `choose(part, envelope)` per part,
    /// no administrator ceiling and no repository narrowing.
    fn new(
        choose: impl Fn(&PartKey, &CapabilityEnvelope) -> Option<BTreeSet<CapabilityAccess>>,
    ) -> R<Self> {
        Self::installed_with(choose, &RepositoryNarrowing::unrestricted())
    }

    /// The same install with a repository layer in force *at install time*.
    ///
    /// Separate from [`Self::new`] because a repository that deselects a part
    /// changes what the install transaction PERSISTS, not merely what a later
    /// projection computes — which is a different thing to regress against.
    fn installed_with(
        choose: impl Fn(&PartKey, &CapabilityEnvelope) -> Option<BTreeSet<CapabilityAccess>>,
        repository: &RepositoryNarrowing,
    ) -> R<Self> {
        let temp = tempfile::tempdir()?;
        let workdir = temp.path().join("work");
        let store = temp.path().join("store");
        fs::create_dir_all(&store)?;
        let publisher = PublisherIdentity::from_seed("figma-labs", [11; 32]);
        let registry = Registry::with_trust_root(
            temp.path().join("market"),
            TrustRoot::empty().with_pinned(publisher.designation(), TrustRootScope::User)?,
        );
        let owner_store = FileFragmentStore::new(temp.path().join("config/owner.json"));
        let admin_store = FileFragmentStore::new(temp.path().join("config/admin.json"));
        let repo_store = FileFragmentStore::new(temp.path().join("config/repo.json"));
        let v1 = publish(
            &workdir,
            &registry,
            &publisher,
            "1.0.0",
            "v1-ui",
            b"v1-proxy",
        )?;
        let runtime = runtime_for(&envelope_map(&v1)?);
        let owner = owner_view(&v1, choose)?;
        install_verified_extension(InstallRequest {
            artifact: &v1,
            store_root: &store,
            fragment: &owner_store,
            owner: &owner,
            admin: &administrator()?,
            repository,
            runtime: &runtime,
            checks: &passing_checks(),
        })?;
        Ok(Self {
            _temp: temp,
            workdir,
            store,
            registry,
            publisher,
            owner_store,
            admin_store,
            repo_store,
            runtime,
            v1,
        })
    }

    fn publish(&self, version: &str, ui_body: &str, proxy_code: &[u8]) -> R<VerifiedArtifact> {
        publish(
            &self.workdir,
            &self.registry,
            &self.publisher,
            version,
            ui_body,
            proxy_code,
        )
    }

    /// Replace the approvals in one layer's fragment, as an operator revoking or
    /// re-approving would.
    fn commit_grants(&self, store: &FileFragmentStore, view: &TrustedGrants) -> R {
        let mut loaded = store.load()?;
        view.write_into(
            &mut loaded.fragment.document,
            &mut loaded.fragment.enforced,
            EXTRA,
        );
        store.commit(loaded.generation, &loaded.fragment)?;
        Ok(())
    }

    /// Write the repository layer's narrowing keys directly: `RepositoryNarrowing`
    /// has no writer, precisely because a repository may never persist approvals.
    fn commit_repository(&self, value: serde_json::Value) -> R {
        let mut loaded = self.repo_store.load()?;
        loaded.fragment.document["extensions"][EXTRA] = value;
        self.repo_store.commit(loaded.generation, &loaded.fragment)?;
        Ok(())
    }

    fn owner_document(&self) -> R<serde_json::Value> {
        Ok(self.owner_store.load()?.fragment.document)
    }

    /// A broker reading every layer afresh on each call.
    fn broker(&self, audit: CollectingGrantAudit) -> RuntimeGrantBroker<LayeredGrantState<'_>> {
        RuntimeGrantBroker::auditing(
            LayeredGrantState::new(EXTRA, &self.owner_store, &self.runtime)
                .with_admin(&self.admin_store, Scope::DbOrg)
                .with_repository(&self.repo_store),
            audit,
        )
    }

    /// Project directly, with explicit terms, bypassing the layered state. Used
    /// where a test varies one term and holds everything else fixed.
    fn project(
        &self,
        owner: &TrustedGrants,
        admin: &TrustedGrants,
        repository: &RepositoryNarrowing,
        runtime: &RuntimeSupport,
    ) -> R<RuntimeGrantProjection> {
        Ok(RuntimeGrantProjection::project(
            &self.owner_document()?,
            EXTRA,
            owner,
            admin,
            repository,
            runtime,
        )?)
    }
}

/// Every part's state in one projection.
fn states(projection: &RuntimeGrantProjection) -> BTreeMap<PartKey, PartGrantState> {
    projection
        .parts()
        .iter()
        .map(|(part, grant)| (part.clone(), grant.state()))
        .collect()
}

/// Whether `(part, access)` is one of the `(part, access)` pairs in `removed`.
///
/// A named predicate so a test can say "everything the publisher asked for
/// EXCEPT these exact atoms of these exact parts" once, instead of open-coding
/// the same negated conjunction at every call site.
fn is_removed(
    part: &PartKey,
    access: &CapabilityAccess,
    removed: &[(PartKey, CapabilityAccess)],
) -> bool {
    removed.iter().any(|(key, atom)| key == part && atom == access)
}

/// The requested set of `envelope` minus every pair named in `removed`.
fn without(
    part: &PartKey,
    envelope: &CapabilityEnvelope,
    removed: &[(PartKey, CapabilityAccess)],
) -> BTreeSet<CapabilityAccess> {
    envelope
        .requested()
        .iter()
        .filter(|held| !is_removed(part, held, removed))
        .cloned()
        .collect()
}

fn all_parts() -> Vec<PartKey> {
    vec![
        credential_key(),
        mcp_key(),
        native_key(),
        ui_key(),
        proxy_key(),
    ]
}

#[test]
fn a_grant_revoked_after_install_is_refused_at_the_next_brokered_use() {
    logged("runtime-grant-revocation", |log| {
        let world = World::new(|_, envelope| Some(envelope.requested().clone()))?;
        let audit = CollectingGrantAudit::new();
        let broker = world.broker(audit.clone());

        // ---- Positive control: with the install's approvals still in force the
        //      brokered use succeeds, for every part the Extension declares.
        let before = broker.project(EXTRA)?;
        writeln!(log, "installed projection: {:#?}", states(&before))?;
        assert_eq!(
            states(&before),
            all_parts().into_iter().map(|p| (p, PartGrantState::Granted)).collect(),
            "every part of a fully approved install must be loadable"
        );
        let receipt = broker.authorize(EXTRA, &credential_key(), &secret_use())?;
        assert_eq!(receipt.revision, world.v1.revision());
        assert_eq!(receipt.access, secret_use());
        assert_eq!(
            receipt.fingerprint,
            before.grant(&credential_key()).expect("credential grant").fingerprint(),
            "the receipt names the authority it was issued under"
        );
        broker.authorize(EXTRA, &mcp_key(), &network())?;
        broker.authorize(EXTRA, &ui_key(), &ui_view_read())?;
        broker.authorize(EXTRA, &proxy_key(), &subtree("src/app/models"))?;

        // ---- Revoke exactly one part's approval, leaving the installed tree,
        //      the install record and every other approval untouched.
        //      Revocation removes the RECORD, which is the only thing that makes
        //      the approval `Absent`; a record approving the empty set is a
        //      different, weaker statement.
        let revoked = owner_view(&world.v1, |part, envelope| {
            (*part != credential_key()).then(|| envelope.requested().clone())
        })?;
        world.commit_grants(&world.owner_store, &revoked)?;

        let after = broker.project(EXTRA)?;
        writeln!(log, "after revocation: {:#?}", states(&after))?;
        let credential = after.grant(&credential_key()).expect("credential grant");
        assert_eq!(credential.recorded_state(), PartGrantState::Granted);
        assert_eq!(
            credential.state(),
            PartGrantState::GrantBlocked,
            "a part whose mandatory approval was revoked may no longer run"
        );
        assert!(credential.effective().access().is_empty());
        assert_eq!(
            credential.missing_required(),
            &BTreeSet::from([secret_use(), plaintext_read()])
        );

        let refused = broker.authorize(EXTRA, &credential_key(), &secret_use());
        writeln!(log, "revoked use: {refused:?}")?;
        match refused {
            Err(RuntimeGrantError::NotLoadable {
                ref part,
                ref state,
                ..
            }) => {
                assert_eq!(part, &credential_key());
                assert_eq!(*state, PartGrantState::GrantBlocked);
            }
            other => panic!("expected the revoked part to be refused, got {other:?}"),
        }

        // ---- Positive control for the refusal: every OTHER part still works,
        //      so the denial is the revocation and not a broker that stopped
        //      authorizing anything.
        broker.authorize(EXTRA, &mcp_key(), &network())?;
        broker.authorize(EXTRA, &ui_key(), &packaged_code())?;
        broker.authorize(EXTRA, &proxy_key(), &subtree("src/app/models"))?;
        assert_eq!(
            states(&after)[&mcp_key()],
            PartGrantState::Granted,
            "revoking one part must not disturb another"
        );

        // ---- Revocation is refusal, not a smaller grant: the record simply
        //      has no approval any more.
        assert_eq!(credential.owner_approval(), &ApprovalStatus::Absent);

        // ---- Re-approving restores it, which proves the refusal tracked the
        //      stored approval rather than some latched state.
        world.commit_grants(&world.owner_store, &owner_approving_all(&world.v1)?)?;
        broker.authorize(EXTRA, &credential_key(), &secret_use())?;

        // ---- Audit: every decision, allowed and denied, left a record.
        let entries = audit.entries();
        writeln!(log, "audit: {entries:#?}")?;
        let denied: Vec<_> = entries.iter().filter(|e| e.decision == UseDecision::Denied).collect();
        assert_eq!(denied.len(), 1, "exactly one use was refused");
        assert_eq!(denied[0].part, credential_key());
        assert!(denied[0].capability.contains("secret.use"));
        assert!(denied[0].refusal.as_deref().is_some_and(|r| r.contains("grant")));
        assert!(denied[0].fingerprint.is_none());
        let allowed: Vec<_> =
            entries.iter().filter(|e| e.decision == UseDecision::Allowed).collect();
        assert_eq!(allowed.len(), 8);
        assert!(
            allowed
                .iter()
                .all(|e| e.fingerprint.is_some()
                    && e.revision.as_deref() == Some(world.v1.revision())),
            "an allowed use records the revision-bound authority it ran under"
        );
        Ok(())
    });
}

#[test]
fn a_grant_narrowed_after_install_yields_the_narrowed_capability() {
    logged("runtime-grant-narrowing", |log| {
        let world = World::new(|_, envelope| Some(envelope.requested().clone()))?;
        let audit = CollectingGrantAudit::new();
        let broker = world.broker(audit.clone());

        // ---- Positive control: the install granted the whole `src/app` subtree
        //      and the optional UI view.
        broker.authorize(EXTRA, &proxy_key(), &subtree("src/app/models"))?;
        broker.authorize(EXTRA, &proxy_key(), &subtree("src/app/handlers"))?;
        broker.authorize(EXTRA, &ui_key(), &ui_view_read())?;

        // ---- Narrow the approved SCOPE to a sub-tree, and drop the UI plugin's
        //      optional view entirely. Nothing else changes.
        let narrowed = owner_view(&world.v1, |part, envelope| {
            Some(
                envelope
                    .requested()
                    .iter()
                    .filter(|held| !(*part == ui_key() && **held == ui_view_read()))
                    .map(|held| {
                        if *held == subtree("src/app") {
                            subtree("src/app/models")
                        } else {
                            held.clone()
                        }
                    })
                    .collect(),
            )
        })?;
        world.commit_grants(&world.owner_store, &narrowed)?;

        let after = broker.project(EXTRA)?;
        writeln!(log, "after narrowing: {:#?}", states(&after))?;
        let proxy = after.grant(&proxy_key()).expect("proxy grant");
        assert_eq!(
            proxy.state(),
            PartGrantState::Granted,
            "narrowing an OPTIONAL scope must not stop the part"
        );
        assert!(
            proxy.effective().access().contains(&subtree("src/app/models")),
            "the narrowed scope is what survives"
        );
        assert!(
            !proxy.effective().access().contains(&subtree("src/app")),
            "the original, broader scope must not survive: {:?}",
            proxy.effective().access()
        );

        // The narrowed capability is usable; the part of the original scope that
        // was narrowed away is not.
        broker.authorize(EXTRA, &proxy_key(), &subtree("src/app/models"))?;
        broker.authorize(EXTRA, &proxy_key(), &subtree("src/app/models/deep"))?;
        let outside = broker.authorize(EXTRA, &proxy_key(), &subtree("src/app/handlers"));
        writeln!(log, "narrowed-away scope: {outside:?}")?;
        assert!(
            matches!(outside, Err(RuntimeGrantError::NotGranted { .. })),
            "a scope the narrowed approval no longer covers must be refused"
        );

        // An optional capability dropped from the approval is absent, and its
        // part keeps running — the `grant-blocked` distinction is preserved.
        let ui = after.grant(&ui_key()).expect("ui grant");
        assert_eq!(ui.state(), PartGrantState::Granted);
        assert!(ui.effective().access().contains(&packaged_code()));
        assert!(!ui.effective().access().contains(&ui_view_read()));
        broker.authorize(EXTRA, &ui_key(), &packaged_code())?;
        assert!(matches!(
            broker.authorize(EXTRA, &ui_key(), &ui_view_read()),
            Err(RuntimeGrantError::NotGranted { .. })
        ));

        // ---- The owner cannot go the other way: an approval BROADER than the
        //      record still resolves to the record's scope, because every term
        //      is intersected with what the install committed.
        let widened = owner_view(&world.v1, |_, envelope| {
            Some(
                envelope
                    .requested()
                    .iter()
                    .map(|held| {
                        if *held == subtree("src/app") {
                            subtree("src")
                        } else {
                            held.clone()
                        }
                    })
                    .collect(),
            )
        })?;
        world.commit_grants(&world.owner_store, &widened)?;
        let widened_projection = broker.project(EXTRA)?;
        let proxy = widened_projection.grant(&proxy_key()).expect("proxy grant");
        writeln!(log, "widened approval: {:?}", proxy.effective().access())?;
        assert!(proxy.effective().access().contains(&subtree("src/app")));
        assert!(!proxy.effective().access().contains(&subtree("src")));
        assert!(matches!(
            broker.authorize(EXTRA, &proxy_key(), &subtree("src/other")),
            Err(RuntimeGrantError::NotGranted { .. })
        ));
        broker.authorize(EXTRA, &proxy_key(), &subtree("src/app/handlers"))?;
        Ok(())
    });
}

#[test]
fn lowering_the_administrator_ceiling_after_install_takes_effect_at_use_time() {
    logged("runtime-grant-admin-ceiling", |log| {
        let world = World::new(|_, envelope| Some(envelope.requested().clone()))?;
        let audit = CollectingGrantAudit::new();
        let broker = world.broker(audit.clone());

        // ---- Positive control: with no ceiling recorded, the install's
        //      authority is what a brokered use gets.
        broker.authorize(EXTRA, &credential_key(), &plaintext_read())?;
        broker.authorize(EXTRA, &proxy_key(), &subtree("src/app/models"))?;
        assert_eq!(
            broker
                .project(EXTRA)?
                .grant(&credential_key())
                .expect("credential grant")
                .admin_ceiling(),
            &ApprovalStatus::Absent,
            "an absent administrator record imposes no ceiling"
        );

        // ---- An administrator lowers the ceiling AFTER the install: the
        //      credential may still be used, but never read as plaintext, and
        //      the Active Proxy loses its optional project read entirely.
        let capped_out = [
            (credential_key(), plaintext_read()),
            (proxy_key(), subtree("src/app")),
        ];
        let mut ceiling = administrator()?;
        for (part, envelope) in envelope_map(&world.v1)? {
            ceiling = ceiling.with_grant(PartGrant::ceiling(
                envelope.subject().clone(),
                without(&part, &envelope, &capped_out),
            ));
        }
        world.commit_grants(&world.admin_store, &ceiling)?;

        let after = broker.project(EXTRA)?;
        writeln!(log, "after ceiling: {:#?}", states(&after))?;
        let credential = after.grant(&credential_key()).expect("credential grant");
        assert_eq!(credential.admin_ceiling(), &ApprovalStatus::Active);
        assert_eq!(
            credential.state(),
            PartGrantState::GrantBlocked,
            "the capped scope was mandatory, so the part may no longer run"
        );
        assert_eq!(
            credential.missing_required(),
            &BTreeSet::from([plaintext_read()])
        );
        assert!(
            matches!(
                broker.authorize(EXTRA, &credential_key(), &plaintext_read()),
                Err(RuntimeGrantError::NotLoadable { .. })
            ),
            "a lowered ceiling must be refused at the next use, not at the next install"
        );

        // The optional capability the ceiling removed is simply absent, and its
        // part keeps running — a ceiling only ever subtracts.
        let proxy = after.grant(&proxy_key()).expect("proxy grant");
        assert_eq!(proxy.state(), PartGrantState::Granted);
        assert!(!proxy.effective().access().contains(&subtree("src/app")));
        assert!(matches!(
            broker.authorize(EXTRA, &proxy_key(), &subtree("src/app/models")),
            Err(RuntimeGrantError::NotGranted { .. })
        ));

        // ---- Positive control for the refusals: the parts the ceiling did not
        //      touch still authorize, and the owner's own approval is unchanged.
        broker.authorize(EXTRA, &credential_key(), &secret_use()).expect_err(
            "the credential part is blocked as a whole, so even a capped-out scope is refused",
        );
        broker.authorize(EXTRA, &mcp_key(), &network())?;
        broker.authorize(EXTRA, &ui_key(), &ui_view_read())?;
        assert_eq!(
            after.grant(&mcp_key()).expect("mcp grant").owner_approval(),
            &ApprovalStatus::Active
        );

        // ---- Raising the ceiling again cannot restore more than the record.
        world.commit_grants(&world.admin_store, &administrator()?)?;
        broker.authorize(EXTRA, &credential_key(), &plaintext_read())?;
        assert!(
            matches!(
                broker.authorize(EXTRA, &proxy_key(), &subtree("src/other")),
                Err(RuntimeGrantError::NotGranted { .. })
            ),
            "an administrator record can only ever subtract"
        );
        Ok(())
    });
}

#[test]
fn the_projection_is_derived_from_the_persisted_record_not_the_signed_request() {
    logged("runtime-grant-record-is-authoritative", |log| {
        // Install with the owner WITHHOLDING the Active Proxy's optional project
        // read and the UI plugin's optional view. Both remain in the publisher's
        // signed request; neither is in what the install committed.
        let withheld = [
            (proxy_key(), subtree("src/app")),
            (ui_key(), ui_view_read()),
        ];
        let world = World::new(|part, envelope| Some(without(part, envelope, &withheld)))?;
        let audit = CollectingGrantAudit::new();
        let broker = world.broker(audit.clone());

        let signed = envelope_map(&world.v1)?;
        assert!(
            signed[&proxy_key()].requested().contains(&subtree("src/app")),
            "the publisher really did sign the optional request that was withheld"
        );
        assert!(signed[&ui_key()].requested().contains(&ui_view_read()));

        let projection = broker.project(EXTRA)?;
        writeln!(
            log,
            "withheld-optional projection: {:#?}",
            states(&projection)
        )?;
        assert_eq!(
            states(&projection),
            all_parts().into_iter().map(|p| (p, PartGrantState::Granted)).collect(),
            "withholding an OPTIONAL request leaves every part running"
        );
        assert!(matches!(
            broker.authorize(EXTRA, &proxy_key(), &subtree("src/app/models")),
            Err(RuntimeGrantError::NotGranted { .. })
        ));
        assert!(matches!(
            broker.authorize(EXTRA, &ui_key(), &ui_view_read()),
            Err(RuntimeGrantError::NotGranted { .. })
        ));

        // ---- The owner now approves EVERYTHING the publisher signed, without
        //      reinstalling. A projection that resolved
        //      `signed request ∩ owner ∩ …` would hand the running part the
        //      optional scopes at this point. The record never carried them, so
        //      the projection must not either.
        world.commit_grants(&world.owner_store, &owner_approving_all(&world.v1)?)?;
        let broadened = broker.project(EXTRA)?;
        let proxy = broadened.grant(&proxy_key()).expect("proxy grant");
        writeln!(
            log,
            "after approving the full signed request: {:?}",
            proxy.effective().access()
        )?;
        assert_eq!(
            proxy.owner_approval(),
            &ApprovalStatus::Active,
            "the owner's approval really is in force for this revision"
        );
        assert!(
            !proxy.effective().access().contains(&subtree("src/app")),
            "authority the install never recorded cannot appear at runtime"
        );
        assert!(matches!(
            broker.authorize(EXTRA, &proxy_key(), &subtree("src/app/models")),
            Err(RuntimeGrantError::NotGranted { .. })
        ));
        assert!(matches!(
            broker.authorize(EXTRA, &ui_key(), &ui_view_read()),
            Err(RuntimeGrantError::NotGranted { .. })
        ));
        // Positive control: the authority the record DOES carry still works, so
        // the two refusals are the record and not a broken approval.
        broker.authorize(EXTRA, &proxy_key(), &packaged_code())?;
        broker.authorize(EXTRA, &ui_key(), &packaged_code())?;

        // ---- Moving only the persisted row moves the answer. Every other input
        //      — artifact, owner view, administrator view, runtime, repository —
        //      is byte-identical to the call above.
        let mut loaded = world.owner_store.load()?;
        let row =
            &mut loaded.fragment.document["extensions"][EXTRA]["parts"]["mcp-server"]["figma-mcp"];
        row["effective"] = json!([]);
        row["missing-required"] = serde_json::to_value([network()])?;
        world.owner_store.commit(loaded.generation, &loaded.fragment)?;
        let moved = broker.project(EXTRA)?;
        writeln!(log, "after moving the record: {:#?}", states(&moved))?;
        assert_eq!(
            moved.parts()[&mcp_key()].state(),
            PartGrantState::GrantBlocked
        );
        assert!(matches!(
            broker.authorize(EXTRA, &mcp_key(), &network()),
            Err(RuntimeGrantError::NotLoadable { .. })
        ));

        // ---- A row whose `required` set is explained by neither column is a
        //      record that was edited: refuse rather than guess which half to
        //      believe.
        let mut loaded = world.owner_store.load()?;
        loaded.fragment.document["extensions"][EXTRA]["parts"]["mcp-server"]["figma-mcp"]["missing-required"] =
            json!([]);
        world.owner_store.commit(loaded.generation, &loaded.fragment)?;
        let broken = broker.project(EXTRA);
        writeln!(log, "unexplained required scope: {broken:?}")?;
        assert!(matches!(broken, Err(RuntimeGrantError::Malformed { .. })));

        // ---- And a row written by a build with a different projection is
        //      surfaced, not reinterpreted as a smaller or larger grant. Both
        //      strict readers deny unknown fields, and the install-record reader
        //      runs first, so this refusal arrives as a record error — which is
        //      the point: the projection never gets as far as deriving authority
        //      from a row it does not fully understand.
        let mut loaded = world.owner_store.load()?;
        loaded.fragment.document["extensions"][EXTRA]["parts"]["mcp-server"]["figma-mcp"]["surprise"] =
            json!(true);
        world.owner_store.commit(loaded.generation, &loaded.fragment)?;
        let surprising = broker.project(EXTRA);
        writeln!(log, "unknown row field: {surprising:?}")?;
        match surprising {
            Err(RuntimeGrantError::Record(InstalledRecordError::Malformed {
                ref key,
                ref detail,
            })) => {
                assert_eq!(key, "parts");
                assert!(detail.contains("surprise"), "{detail}");
            }
            other => panic!("expected an unknown row field to be refused, got {other:?}"),
        }
        Ok(())
    });
}

#[test]
fn runtime_support_and_repository_narrowing_each_reduce_the_effective_set() {
    logged("runtime-grant-support-and-repository", |log| {
        let world = World::new(|_, envelope| Some(envelope.requested().clone()))?;
        let owner = owner_approving_all(&world.v1)?;
        let admin = administrator()?;
        let envelopes = envelope_map(&world.v1)?;

        // ---- Positive control: full runtime support, no repository narrowing.
        let full = world.project(
            &owner,
            &admin,
            &RepositoryNarrowing::unrestricted(),
            &world.runtime,
        )?;
        assert_eq!(
            states(&full),
            all_parts().into_iter().map(|p| (p, PartGrantState::Granted)).collect()
        );
        full.authorize(&credential_key(), &secret_use())?;

        // ---- Runtime support alone. A part no runtime declares is UNSUPPORTED,
        //      which is an empty effective envelope and never "unrestricted".
        let none = world.project(
            &owner,
            &admin,
            &RepositoryNarrowing::unrestricted(),
            &RuntimeSupport::none(),
        )?;
        writeln!(log, "no runtime support: {:#?}", states(&none))?;
        assert!(
            none.parts().values().all(|grant| grant.state() == PartGrantState::GrantBlocked
                && grant.effective().access().is_empty()),
            "an undeclared runtime authorizes nothing"
        );
        assert!(none.loadable().is_empty());
        assert!(matches!(
            none.authorize(&credential_key(), &secret_use()),
            Err(RuntimeGrantError::NotLoadable { .. })
        ));

        // A runtime that confines only part of what was granted reduces exactly
        // that part's envelope and leaves the others alone.
        let partial = RuntimeSupport::none()
            .declare(credential_key(), [secret_use()])
            .declare_supporting_all_of(&envelopes[&mcp_key()])
            .declare_supporting_all_of(&envelopes[&native_key()])
            .declare_supporting_all_of(&envelopes[&ui_key()])
            .declare_supporting_all_of(&envelopes[&proxy_key()]);
        let reduced = world.project(
            &owner,
            &admin,
            &RepositoryNarrowing::unrestricted(),
            &partial,
        )?;
        writeln!(log, "partial runtime support: {:#?}", states(&reduced))?;
        let credential = reduced.grant(&credential_key()).expect("credential grant");
        assert_eq!(credential.state(), PartGrantState::GrantBlocked);
        assert_eq!(
            credential.missing_required(),
            &BTreeSet::from([plaintext_read()]),
            "only the scope the runtime cannot confine is missing"
        );
        assert_eq!(reduced.parts()[&mcp_key()].state(), PartGrantState::Granted);
        reduced.authorize(&mcp_key(), &network())?;

        // ---- Repository narrowing alone, with full runtime support. A deny
        //      list subtracts; it can never approve or widen.
        let denying = RepositoryNarrowing::unrestricted().denying([subtree("src/app")]);
        let denied = world.project(&owner, &admin, &denying, &world.runtime)?;
        writeln!(log, "repository deny list: {:#?}", states(&denied))?;
        let proxy = denied.grant(&proxy_key()).expect("proxy grant");
        assert_eq!(
            proxy.state(),
            PartGrantState::Granted,
            "denying an optional scope must not stop the part"
        );
        assert!(!proxy.effective().access().contains(&subtree("src/app")));
        assert!(matches!(
            denied.authorize(&proxy_key(), &subtree("src/app/models")),
            Err(RuntimeGrantError::NotGranted { .. })
        ));
        proxy_still_runs(&denied)?;

        // Denying a MANDATORY scope blocks that part and only that part.
        let hard = RepositoryNarrowing::unrestricted().denying([plaintext_read()]);
        let blocked = world.project(&owner, &admin, &hard, &world.runtime)?;
        assert_eq!(
            blocked.grant(&credential_key()).expect("credential").state(),
            PartGrantState::GrantBlocked
        );
        assert_eq!(blocked.parts()[&mcp_key()].state(), PartGrantState::Granted);

        // Deselecting a part makes it ABSENT, which is not the same as blocked.
        let selected = RepositoryNarrowing::unrestricted()
            .selecting(all_parts().into_iter().filter(|part| *part != ui_key()));
        let partial_select = world.project(&owner, &admin, &selected, &world.runtime)?;
        writeln!(log, "repository selection: {:#?}", states(&partial_select))?;
        let ui = partial_select.grant(&ui_key()).expect("ui grant");
        assert_eq!(ui.state(), PartGrantState::NotSelected);
        assert!(ui.effective().access().is_empty());
        assert!(matches!(
            partial_select.authorize(&ui_key(), &packaged_code()),
            Err(RuntimeGrantError::NotLoadable { .. })
        ));
        assert_eq!(
            partial_select.parts()[&proxy_key()].state(),
            PartGrantState::Granted
        );

        // ---- The same two terms, read through the live layered state, so the
        //      broker path and the direct projection agree.
        world.commit_repository(json!({
            "deny-capabilities": [plaintext_read()],
        }))?;
        let broker = world.broker(CollectingGrantAudit::new());
        assert!(matches!(
            broker.authorize(EXTRA, &credential_key(), &secret_use()),
            Err(RuntimeGrantError::NotLoadable { .. })
        ));
        broker.authorize(EXTRA, &mcp_key(), &network())?;

        // A repository that tries to APPROVE is rejected outright, not ignored.
        world.commit_repository(json!({
            "grants": { "credential": { "figma-token": {} } },
        }))?;
        let refused = broker.authorize(EXTRA, &mcp_key(), &network());
        writeln!(log, "repository approval attempt: {refused:?}")?;
        assert!(matches!(refused, Err(RuntimeGrantError::Grant(_))));
        Ok(())
    });
}

/// The Active Proxy part keeps the authority a deny list did not touch.
fn proxy_still_runs(projection: &RuntimeGrantProjection) -> R {
    projection.authorize(&proxy_key(), &packaged_code())?;
    Ok(())
}

#[test]
fn the_projection_and_the_update_planner_agree_about_what_is_installed() {
    logged("runtime-grant-agrees-with-update", |log| {
        let world = World::new(|_, envelope| Some(envelope.requested().clone()))?;
        let owner = owner_approving_all(&world.v1)?;
        let admin = administrator()?;
        let broker = world.broker(CollectingGrantAudit::new());

        let projection = broker.project(EXTRA)?;
        let record = installed_revision(&world.owner_document()?, EXTRA)?;
        assert_eq!(
            projection.installed(),
            &record,
            "the projection reads the installed artifact through the same reader"
        );
        assert_eq!(projection.installed(), &world.v1.revision_snapshot()?);
        assert_eq!(projection.revision(), world.v1.revision());
        assert_eq!(
            projection.parts().keys().cloned().collect::<Vec<_>>(),
            all_parts(),
            "the projection covers exactly the installed capability-bearing parts"
        );

        let v2 = world.publish("2.0.0", "v2-ui", b"v2-proxy")?;
        let planned = plan_update(
            &world.owner_store.load()?.fragment,
            EXTRA,
            &v2,
            &owner,
            &admin,
            ReleaseRelation::Upgrade,
            &passing_checks(),
        )?;
        writeln!(log, "planned update: {:#?}", planned.decision)?;
        assert_eq!(
            planned.installed,
            *projection.installed(),
            "planner and projection describe the SAME installed artifact"
        );
        assert!(planned.permits_automatic_update());

        // ---- Apply the update, then re-project. Both sides move together.
        let v2_owner = owner_approving_all(&v2)?;
        let v2_runtime = runtime_for(&envelope_map(&v2)?);
        let outcome: InstallOutcome = apply_update(
            &planned,
            InstallRequest {
                artifact: &v2,
                store_root: &world.store,
                fragment: &world.owner_store,
                owner: &v2_owner,
                admin: &admin,
                repository: &RepositoryNarrowing::unrestricted(),
                runtime: &v2_runtime,
                checks: &passing_checks(),
            },
        )?;
        assert_eq!(outcome.version, "2.0.0");

        let after = RuntimeGrantProjection::project(
            &world.owner_document()?,
            EXTRA,
            &v2_owner,
            &admin,
            &RepositoryNarrowing::unrestricted(),
            &v2_runtime,
        )?;
        writeln!(log, "after update: {:#?}", states(&after))?;
        assert_eq!(after.installed(), &v2.revision_snapshot()?);
        assert_eq!(after.revision(), v2.revision());
        assert_eq!(
            after.installed(),
            &installed_revision(&world.owner_document()?, EXTRA)?
        );
        assert_ne!(
            after.fingerprint(),
            projection.fingerprint(),
            "a different revision is a different authority fingerprint"
        );
        assert_eq!(
            states(&after),
            all_parts().into_iter().map(|p| (p, PartGrantState::Granted)).collect()
        );

        // ---- The v1 approvals are dead: they name a revision that is no longer
        //      installed, so they are inapplicable rather than inherited.
        let stale = RuntimeGrantProjection::project(
            &world.owner_document()?,
            EXTRA,
            &owner,
            &admin,
            &RepositoryNarrowing::unrestricted(),
            &v2_runtime,
        )?;
        writeln!(log, "v1 approvals against v2: {:#?}", states(&stale))?;
        assert!(
            stale.parts().values().all(|grant| matches!(
                grant.owner_approval(),
                ApprovalStatus::Inapplicable { .. }
            ) && grant.state() == PartGrantState::GrantBlocked),
            "consent is never inherited across revisions"
        );
        assert!(matches!(
            stale.authorize(&mcp_key(), &network()),
            Err(RuntimeGrantError::NotLoadable { .. })
        ));

        // ---- An Extension with no install record projects to nothing at all, never
        //      to an empty-but-authorized projection.
        let absent = RuntimeGrantProjection::project(
            &world.owner_document()?,
            "not-installed",
            &TrustedGrants::empty(TrustedScope::of(Scope::User)?),
            &admin,
            &RepositoryNarrowing::unrestricted(),
            &v2_runtime,
        );
        writeln!(log, "absent extra: {absent:?}")?;
        assert!(matches!(absent, Err(RuntimeGrantError::Record(_))));
        Ok(())
    });
}

#[test]
fn a_part_the_repository_deselected_at_install_time_still_projects_the_extra() {
    logged("runtime-grant-install-time-deselection", |log| {
        // The repository deselects a part that has MANDATORY scopes. This is the
        // documented "repository may narrow/select but never approve or widen"
        // path, and it makes the install transaction persist a row that no other
        // path produces: `state = not-selected` with an EMPTY `effective` AND an
        // EMPTY `missing-required`, because nothing about that part was ever
        // resolved — while `required` still names what the publisher made
        // mandatory. For that row `required` is genuinely not a subset of
        // `effective ∪ missing-required`.
        let selection = RepositoryNarrowing::unrestricted()
            .selecting(all_parts().into_iter().filter(|part| *part != credential_key()));
        let world =
            World::installed_with(|_, envelope| Some(envelope.requested().clone()), &selection)?;

        let document = world.owner_document()?;
        let row = document["extensions"][EXTRA]["parts"]["credential"]["figma-token"].clone();
        writeln!(
            log,
            "deselected row: {}",
            serde_json::to_string_pretty(&row)?
        )?;
        assert_eq!(row["state"], json!("not-selected"));
        assert_eq!(row["effective"], json!([]));
        assert_eq!(row["missing-required"], json!([]));
        let recorded_required: BTreeSet<CapabilityAccess> =
            serde_json::from_value(row["required"].clone())?;
        assert_eq!(
            recorded_required,
            BTreeSet::from([secret_use(), plaintext_read()]),
            "the fixture's deselected part really does carry mandatory scopes"
        );

        // The whole Extension must still project. Refusing here treated an honest
        // record as an edited one, and because the projection fails as a unit it
        // made every OTHER part of the Extension unauthorizable as well.
        let owner = owner_approving_all(&world.v1)?;
        let admin = administrator()?;
        let projection = world.project(
            &owner,
            &admin,
            &RepositoryNarrowing::unrestricted(),
            &world.runtime,
        )?;
        writeln!(log, "projection: {:#?}", states(&projection))?;

        let credential = projection.grant(&credential_key()).expect("credential grant");
        assert_eq!(credential.state(), PartGrantState::NotSelected);
        assert_eq!(credential.recorded_state(), PartGrantState::NotSelected);
        assert!(credential.effective().access().is_empty());
        assert!(matches!(
            projection.authorize(&credential_key(), &secret_use()),
            Err(RuntimeGrantError::NotLoadable { .. })
        ));

        // Positive control: every part the repository DID select is untouched and
        // still authorizes, which is the property the refusal destroyed.
        for part in all_parts().into_iter().filter(|part| *part != credential_key()) {
            assert_eq!(
                projection.grant(&part).expect("selected grant").state(),
                PartGrantState::Granted,
                "deselecting one part must not disturb {part:?}"
            );
        }
        projection.authorize(&mcp_key(), &network())?;
        projection.authorize(&proxy_key(), &packaged_code())?;
        projection.authorize(&ui_key(), &packaged_code())?;

        // The exemption is for not-selected rows ONLY: a row that WAS resolved
        // and whose required set is explained by neither column is still refused,
        // so this is not a hole in the consistency rule.
        let mut loaded = world.owner_store.load()?;
        let edited =
            &mut loaded.fragment.document["extensions"][EXTRA]["parts"]["mcp-server"]["figma-mcp"];
        edited["effective"] = json!([]);
        edited["missing-required"] = json!([]);
        world.owner_store.commit(loaded.generation, &loaded.fragment)?;
        let refused = RuntimeGrantProjection::project(
            &world.owner_document()?,
            EXTRA,
            &owner,
            &admin,
            &RepositoryNarrowing::unrestricted(),
            &world.runtime,
        );
        writeln!(log, "edited resolved row: {refused:?}")?;
        assert!(matches!(refused, Err(RuntimeGrantError::Malformed { .. })));
        Ok(())
    });
}

#[test]
fn a_blocked_part_permits_nothing_and_denial_causes_stay_distinguishable() {
    logged("runtime-grant-permits-and-denial-causes", |log| {
        let world = World::new(|_, envelope| Some(envelope.requested().clone()))?;
        let admin = administrator()?;

        // ---- `permits` is the predicate a runtime adapter asks directly, so its
        //      own loadability guard must hold independently of `authorize`,
        //      which short-circuits on `is_loadable` before ever reaching it.
        let full = world.project(
            &owner_approving_all(&world.v1)?,
            &admin,
            &RepositoryNarrowing::unrestricted(),
            &world.runtime,
        )?;
        let healthy = full.grant(&credential_key()).expect("credential grant");
        assert!(healthy.is_loadable());
        assert!(
            healthy.permits(&secret_use()),
            "positive control: a loadable part permits what it holds"
        );

        // Block the part by withdrawing runtime support for ONE mandatory scope.
        // Its effective set keeps `secret.use`, so a `permits` that forgot to ask
        // whether the part may run at all would still answer true here.
        let envelopes = envelope_map(&world.v1)?;
        let partial = RuntimeSupport::none()
            .declare(credential_key(), [secret_use()])
            .declare_supporting_all_of(&envelopes[&mcp_key()])
            .declare_supporting_all_of(&envelopes[&native_key()])
            .declare_supporting_all_of(&envelopes[&ui_key()])
            .declare_supporting_all_of(&envelopes[&proxy_key()]);
        let reduced = world.project(
            &owner_approving_all(&world.v1)?,
            &admin,
            &RepositoryNarrowing::unrestricted(),
            &partial,
        )?;
        let blocked = reduced.grant(&credential_key()).expect("credential grant");
        writeln!(
            log,
            "blocked grant: state={:?} effective={:?} missing={:?}",
            blocked.state(),
            blocked.effective().access(),
            blocked.missing_required()
        )?;
        assert_eq!(blocked.state(), PartGrantState::GrantBlocked);
        assert!(
            blocked.effective().access().contains(&secret_use()),
            "the scope really did survive into the effective set"
        );
        assert!(
            !blocked.permits(&secret_use()),
            "a part that may not run permits nothing, whatever survived in its effective set"
        );
        assert!(!blocked.permits(&plaintext_read()));

        // ---- A denial says WHICH of the reasons applies. Collapsing these to a
        //      single cause loses the distinction an operator needs to tell a
        //      revoked approval from a narrowed one.
        //
        // Cause 1: the approval is in force, the capability simply is not covered.
        let denied = RepositoryNarrowing::unrestricted().denying([subtree("src/app")]);
        let narrowed = world.project(
            &owner_approving_all(&world.v1)?,
            &admin,
            &denied,
            &world.runtime,
        )?;
        match narrowed.authorize(&proxy_key(), &subtree("src/app/models")) {
            Err(RuntimeGrantError::NotGranted { cause, .. }) => {
                writeln!(log, "narrowed-away cause: {cause}")?;
                assert_eq!(cause, DenialCause::NotCovered);
            }
            other => panic!("expected a narrowed scope to be refused, got {other:?}"),
        }

        // Cause 2: the owner's approval for this part is gone entirely. The UI
        // part's only mandatory scope is its packaged code, so revoking the whole
        // approval blocks it — which is the honest outcome, and the cause is
        // still reported on the part that stays loadable below.
        let revoked = owner_view(&world.v1, |part, envelope| {
            (*part != proxy_key()).then(|| envelope.requested().clone())
        })?;
        let without_proxy = world.project(
            &revoked,
            &admin,
            &RepositoryNarrowing::unrestricted(),
            &world.runtime,
        )?;
        let proxy = without_proxy.grant(&proxy_key()).expect("proxy grant");
        writeln!(
            log,
            "revoked proxy approval: {:?} state={:?}",
            proxy.owner_approval(),
            proxy.state()
        )?;
        assert_eq!(proxy.owner_approval(), &ApprovalStatus::Absent);

        // Cause 3: a record exists but names another revision, so it is inert.
        let mut rebound = TrustedGrants::empty(TrustedScope::of(Scope::User)?)
            .with_package_policy(UpdatePolicy::AutoUpdateAlways);
        for (part, grant) in owner_approving_all(&world.v1)?.grants() {
            let rebind = *part == proxy_key();
            rebound = rebound.with_grant(PartGrant::new(
                grant.subject().clone(),
                if rebind {
                    "0000000000000000000000000000000000000000000000000000000000000000"
                } else {
                    world.v1.revision()
                },
                grant.approved().iter().cloned(),
            )?);
        }
        let inert = world.project(
            &rebound,
            &admin,
            &RepositoryNarrowing::unrestricted(),
            &world.runtime,
        )?;
        let proxy = inert.grant(&proxy_key()).expect("proxy grant");
        writeln!(log, "other-revision approval: {:?}", proxy.owner_approval())?;
        assert!(matches!(
            proxy.owner_approval(),
            ApprovalStatus::Inapplicable { .. }
        ));

        // The three causes really are three distinct values with three distinct
        // operator-facing renderings.
        let causes = [
            DenialCause::NotCovered,
            DenialCause::NoOwnerApproval,
            DenialCause::ApprovalInapplicable,
        ];
        let rendered: BTreeSet<String> = causes.iter().map(ToString::to_string).collect();
        assert_eq!(rendered.len(), 3, "each denial cause reads differently");
        assert_eq!(
            DenialCause::from(&ApprovalStatus::Absent),
            DenialCause::NoOwnerApproval
        );
        assert_eq!(
            DenialCause::from(&ApprovalStatus::Inapplicable {
                recorded_revision: "other".to_string()
            }),
            DenialCause::ApprovalInapplicable,
            "an inert approval must not be reported as a mere narrowing"
        );
        assert_eq!(
            DenialCause::from(&ApprovalStatus::Active),
            DenialCause::NotCovered
        );
        Ok(())
    });
}
