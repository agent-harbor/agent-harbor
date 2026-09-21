// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX18 capability canonicalization plus the real signed install of a mixed
//! Extra: per-part approval, honest `grant-blocked` failure, the
//! repository-cannot-approve invariant, and the atomic store/fragment commit.
//! The signing, the registry and the installed store are real here; only the
//! authority terms a trusted caller must supply are provided by the test.

#[path = "support/active_proxy_fixture.rs"]
mod fixture;
mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::Path;

use ah_extras::capability::*;
use ah_extras::grants::{
    ApprovalStatus, GrantError, PartGrant, PartGrantState, RepositoryNarrowing, ResolvedPart,
    RuntimeSupport, TrustedGrants, TrustedScope, effective_update_policy, resolve_part,
};
use ah_extras::install::{
    FileFragmentStore, FragmentDocument, FragmentStore, InstallError, InstallRequest,
    PendingInstall, install_verified_extra, installed_part_states, pending_installs,
    recover_interrupted_installs,
};
use ah_extras::update_policy::{CheckStatus, HardCheck, PartKey, UpdatePolicy};
use ah_extras::{PublisherIdentity, Registry, VerifiedArtifact, load_extra};
use config_core::Scope;
use serde_json::json;
use support::logged;

/// Boxed-error result used by the install fixtures below.
type R<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

/// The mixed Extra used by the install test: one credential, one remote MCP
/// server, one agent-native plugin, one UI plugin and one Active Proxy plugin,
/// so a single signed artifact exercises every capability-bearing part type.
const MIXED: &str = "mixed-grants";

fn part(part_type: PartType, part_id: &str) -> PartKey {
    PartKey {
        part_type,
        part_id: part_id.to_string(),
    }
}

/// Write the Extra source tree. `marker` is a version-unique skill file, so a
/// later assertion can prove the installed tree never mixes two versions.
fn mixed_source(root: &Path, version: &str, marker: &str) -> R {
    fs::create_dir_all(root)?;
    fs::write(
        root.join("extra.toml"),
        format!(
            "name='{MIXED}'\nversion='{version}'\ndescription='Signed mixed Extra'\n\n\
             [[skills]]\npath='skill.md'\n\n\
             [[skills]]\npath='{marker}'\n\n\
             [[credentials]]\nname='figma-token'\nkind='api_key'\n\
             inject_as={{ env = 'FIGMA_API_KEY' }}\n\n\
             [[mcp_servers]]\nname='figma-mcp'\ntype='http'\n\
             url='https://api.figma.com/mcp'\n\n\
             [[plugins]]\nname='native-fixture'\n"
        ),
    )?;
    fs::write(root.join("skill.md"), "# shared skill")?;
    fs::write(root.join(marker), format!("# {marker}"))?;
    fixture::append_parts(root)?;
    Ok(())
}

/// Publish `version` from a freshly written source tree and return the real
/// verified (account-signed, v2) artifact the installer consumes.
fn publish(
    workdir: &Path,
    registry: &Registry,
    publisher: &PublisherIdentity,
    version: &str,
    marker: &str,
) -> R<VerifiedArtifact> {
    let source = workdir.join(format!("source-{version}"));
    mixed_source(&source, version, marker)?;
    registry.publish(&load_extra(&source)?, &source, publisher)?;
    Ok(registry.verify(MIXED, version)?)
}

fn envelope_map(artifact: &VerifiedArtifact) -> R<BTreeMap<PartKey, CapabilityEnvelope>> {
    Ok(artifact
        .part_envelopes()?
        .into_iter()
        .map(|envelope| {
            (
                part(envelope.subject().part_type(), envelope.subject().part_id()),
                envelope,
            )
        })
        .collect())
}

/// The owner approval used throughout: everything the part requests, except
/// that the Active Proxy plugin gets NO approval at all (its required grants
/// are denied) and the UI plugin's *optional* data-view facility is withheld.
fn owner_approvals(
    envelopes: &BTreeMap<PartKey, CapabilityEnvelope>,
    revision: &str,
) -> R<TrustedGrants> {
    let mut owner = TrustedGrants::empty(TrustedScope::of(Scope::User)?)
        .with_package_policy(UpdatePolicy::AutoUpdateOnlyWithTheSameCapabilities);
    for (key, envelope) in envelopes {
        let approved: Vec<CapabilityAccess> = match key.part_type {
            PartType::ActiveProxy => continue,
            PartType::UiPlugin => envelope
                .requested()
                .iter()
                .filter(|access| access.name() == CapabilityName::PackagedCodeExecute)
                .cloned()
                .collect(),
            _ => envelope.requested().iter().cloned().collect(),
        };
        owner = owner.with_grant(PartGrant::new(
            envelope.subject().clone(),
            revision,
            approved,
        )?);
    }
    Ok(owner)
}

fn runtime_for(envelopes: &BTreeMap<PartKey, CapabilityEnvelope>) -> RuntimeSupport {
    envelopes.values().fold(RuntimeSupport::none(), |support, envelope| {
        support.declare_supporting_all_of(envelope)
    })
}

/// Fresh activation checks, all passing. Supplying them explicitly is the same
/// honest contract `update_policy` uses: an omitted check is never a pass.
fn passing_checks() -> BTreeMap<HardCheck, CheckStatus> {
    HardCheck::ALL.into_iter().map(|check| (check, CheckStatus::Passed)).collect()
}

fn states(parts: &[ResolvedPart]) -> BTreeMap<PartKey, PartGrantState> {
    parts.iter().map(|p| (p.part.clone(), p.state)).collect()
}

fn resolved<'a>(parts: &'a [ResolvedPart], key: &PartKey) -> &'a ResolvedPart {
    parts.iter().find(|p| p.part == *key).expect("resolved part is present")
}

/// Resolve every part without touching the store, for the narrowing cases.
fn resolve_all(
    envelopes: &BTreeMap<PartKey, CapabilityEnvelope>,
    revision: &str,
    owner: &TrustedGrants,
    admin: &TrustedGrants,
    repository: &RepositoryNarrowing,
    runtime: &RuntimeSupport,
) -> R<Vec<ResolvedPart>> {
    envelopes
        .values()
        .map(|envelope| {
            resolve_part(envelope, revision, owner, admin, repository, runtime).map_err(Into::into)
        })
        .collect()
}

/// A fragment store whose commit always fails, wrapping a real one so `load`
/// still reflects the committed state. Used to prove the store is rolled back
/// when the configuration half of the transaction cannot land.
struct FailingCommit<'a> {
    inner: &'a FileFragmentStore,
}

impl FragmentStore for FailingCommit<'_> {
    fn load(&self) -> Result<FragmentDocument, InstallError> {
        self.inner.load()
    }

    fn commit(&self, _next: &FragmentDocument) -> Result<(), InstallError> {
        Err(InstallError::Fragment(
            "injected fragment commit failure".to_string(),
        ))
    }
}

fn subject() -> CapabilitySubject {
    CapabilitySubject::new(
        "corrections",
        PartType::ActiveProxy,
        "direnv",
        "publisher",
        "ab".repeat(32),
    )
    .unwrap()
}

fn request(name: CapabilityName, scope: CapabilityScope, required: bool) -> CapabilityRequest {
    CapabilityRequest {
        name,
        scope,
        required,
        reason: "user-facing only".into(),
    }
}

fn tree(path: &str) -> CapabilityScope {
    CapabilityScope::ProjectSubtree { path: path.into() }
}

fn envelope(requests: Vec<CapabilityRequest>) -> CapabilityEnvelope {
    CapabilityEnvelope::new(subject(), requests).unwrap()
}

fn authority(access: impl IntoIterator<Item = CapabilityAccess>) -> CapabilityAuthority {
    CapabilityAuthority::new(subject(), access)
}

#[test]
fn capability_envelopes_are_canonical_and_fail_closed() {
    logged("canonical", |log| {
        let mut first = request(
            CapabilityName::NetworkConnect,
            CapabilityScope::NetworkEndpoint {
                host: "API.Example.COM".into(),
                port: 443,
            },
            true,
        );
        let second = request(CapabilityName::ProjectRead, tree("src"), false);
        let a = envelope(vec![first.clone(), second.clone(), first.clone()]);
        first.reason = "translated reason".into();
        first.scope = CapabilityScope::NetworkEndpoint {
            host: "api.example.com".into(),
            port: 443,
        };
        let b = envelope(vec![second, first]);
        writeln!(log, "left={a:#?}\nright={b:#?}")?;
        assert_eq!(a, b);
        assert_eq!(serde_json::to_vec(&a)?, serde_json::to_vec(&b)?);
        assert_eq!(
            serde_json::from_slice::<CapabilityEnvelope>(&serde_json::to_vec(&a)?)?,
            a
        );
        for (field, value) in [
            ("schema_version", json!(2)),
            ("schema_version", json!(0)),
            ("unexpected", json!(true)),
        ] {
            let mut invalid = serde_json::to_value(&a)?;
            invalid[field] = value;
            let outcome = serde_json::from_value::<CapabilityEnvelope>(invalid.clone());
            writeln!(log, "invalid={invalid}\nresult={outcome:?}")?;
            assert!(outcome.is_err());
        }
        let mut invalid = serde_json::to_value(&a)?;
        invalid["requests"][0]["name"] = json!("privileged");
        assert!(serde_json::from_value::<CapabilityEnvelope>(invalid).is_err());
        Ok(())
    });
}

#[test]
fn capability_scope_registry_rejects_unknown_and_ambiguous_inputs() {
    logged("invalid-scopes", |log| {
        for path in [
            "",
            ".",
            "..",
            "/src",
            "src/../etc",
            "src/./x",
            "src//x",
            "src/",
            "C:/src",
            r"src\x",
            "//server/share",
            "src/*",
            "src/file ",
            "src/file.",
            "src/CON.txt",
            "src/COM1",
            "src/a:b",
            "src/é",
            "src\0",
        ] {
            let result = CapabilityAccess::new(CapabilityName::ProjectRead, tree(path));
            writeln!(log, "path={path:?}: {result:?}")?;
            assert!(result.is_err(), "accepted ambiguous path {path:?}");
        }
        for (host, port) in [
            ("*.example.com", 443),
            ("https://example.com", 443),
            ("example.com.", 443),
            ("127.0.0.1", 443),
            ("::1", 443),
            ("-bad.com", 443),
            ("x..com", 443),
            ("", 443),
            ("api.com", 0),
        ] {
            let result = CapabilityAccess::new(
                CapabilityName::NetworkConnect,
                CapabilityScope::NetworkEndpoint {
                    host: host.into(),
                    port,
                },
            );
            writeln!(log, "endpoint={host:?}:{port}: {result:?}")?;
            assert!(result.is_err());
        }
        for pointer in ["", "command", "/bad~", "/bad~2", "/bad\n"] {
            let result = CapabilityAccess::new(
                CapabilityName::ToolArgumentsWrite,
                CapabilityScope::ToolField {
                    tool: "exec".into(),
                    pointer: pointer.into(),
                },
            );
            writeln!(log, "pointer={pointer:?}: {result:?}")?;
            assert!(result.is_err());
        }
        let mismatched = CapabilityAccess::new(
            CapabilityName::ProjectRead,
            CapabilityScope::ResponseText {},
        );
        writeln!(log, "mismatched={mismatched:?}")?;
        assert!(mismatched.is_err());
        let input = json!({"schema_version":1,"subject":subject(),"requests":[{
            "name":"response.read.text","scope":{"kind":"response-text","path":"src"},"required":true,"reason":"x"}]});
        assert!(serde_json::from_value::<CapabilityEnvelope>(input).is_err());
        Ok(())
    });
}

#[test]
fn capability_semantics_preserve_requiredness_read_write_and_scope_differences() {
    logged("semantic-differences", |log| {
        let base = envelope(vec![request(
            CapabilityName::ProjectRead,
            tree("src"),
            true,
        )]);
        for other in [
            envelope(vec![request(
                CapabilityName::ProjectRead,
                tree("src/module"),
                true,
            )]),
            envelope(vec![request(
                CapabilityName::ProjectRead,
                tree("src"),
                false,
            )]),
            envelope(vec![request(
                CapabilityName::ProjectWrite,
                tree("src"),
                true,
            )]),
            envelope(Vec::new()),
        ] {
            writeln!(log, "base={base:?}\nother={other:?}")?;
            assert_ne!(base, other);
        }
        let optional_parent = request(CapabilityName::ProjectRead, tree("src"), false);
        let required_child = request(CapabilityName::ProjectRead, tree("src/lib"), true);
        let mixed = envelope(vec![optional_parent.clone(), required_child.clone()]);
        assert_ne!(mixed, envelope(vec![optional_parent]));
        assert_ne!(mixed, base);
        assert_eq!(
            mixed,
            serde_json::from_str(&serde_json::to_string(&mixed)?)?
        );
        assert_eq!(mixed.requested().len(), 1);
        assert_eq!(mixed.required().len(), 1);
        // Redundant covered children are not a semantic change.
        assert_eq!(
            base,
            envelope(vec![
                request(CapabilityName::ProjectRead, tree("src"), true),
                required_child
            ])
        );
        Ok(())
    });
}

#[test]
fn capability_resolution_intersects_every_term_and_omits_denied_optional_access() {
    logged("four-way-intersection", |log| {
        let requested = envelope(vec![
            request(CapabilityName::ProjectRead, tree("src"), true),
            request(CapabilityName::ProjectWrite, tree("src"), false),
        ]);
        let complete = authority(requested.requested().iter().cloned());
        let empty = authority([]);
        let read = authority([CapabilityAccess::new(
            CapabilityName::ProjectRead,
            tree("src"),
        )?]);
        let healthy = resolve_capabilities(&requested, &complete, &complete, &complete)?;
        writeln!(log, "healthy={healthy:#?}")?;
        assert!(!healthy.grant_blocked());
        assert_eq!(healthy.effective, complete);
        for withheld in 0..3 {
            let mut terms = [&complete, &complete, &complete];
            terms[withheld] = &empty;
            let result = resolve_capabilities(&requested, terms[0], terms[1], terms[2])?;
            writeln!(log, "withheld={withheld}: {result:#?}")?;
            assert!(result.effective.access().is_empty());
            assert!(result.grant_blocked());
            assert_eq!(result.missing_required, requested.required().clone());
        }
        let optional_denied = resolve_capabilities(&requested, &read, &complete, &complete)?;
        writeln!(log, "optional-denied={optional_denied:#?}")?;
        assert!(!optional_denied.grant_blocked());
        assert_eq!(optional_denied.effective, read);
        // A grant cannot create a request, even if all three trusted terms contain it.
        let no_requests = envelope(Vec::new());
        let result = resolve_capabilities(&no_requests, &complete, &complete, &complete)?;
        assert!(result.effective.access().is_empty());
        assert!(!result.grant_blocked());
        Ok(())
    });
}

#[test]
fn capability_subtree_intersection_narrows_without_prefix_or_case_expansion() {
    logged("subtree-meet", |log| {
        let requested = envelope(vec![request(
            CapabilityName::ProjectRead,
            tree("src"),
            false,
        )]);
        let broad = authority([CapabilityAccess::new(
            CapabilityName::ProjectRead,
            tree("src"),
        )?]);
        let narrow = authority([CapabilityAccess::new(
            CapabilityName::ProjectRead,
            tree("src/lib"),
        )?]);
        let smallest = authority([CapabilityAccess::new(
            CapabilityName::ProjectRead,
            tree("src/lib/a"),
        )?]);
        for terms in [
            [&broad, &narrow, &smallest],
            [&smallest, &broad, &narrow],
            [&narrow, &smallest, &broad],
        ] {
            let result = resolve_capabilities(&requested, terms[0], terms[1], terms[2])?;
            writeln!(log, "narrowed={result:#?}")?;
            assert_eq!(result.effective, smallest);
        }
        let mandatory = envelope(vec![request(
            CapabilityName::ProjectRead,
            tree("src"),
            true,
        )]);
        assert!(resolve_capabilities(&mandatory, &narrow, &broad, &broad)?.grant_blocked());
        for path in ["src2", "SRC", "src-library"] {
            let unrelated = authority([CapabilityAccess::new(
                CapabilityName::ProjectRead,
                tree(path),
            )?]);
            let result = resolve_capabilities(&requested, &unrelated, &broad, &broad)?;
            writeln!(log, "unrelated={path}: {result:?}")?;
            assert!(result.effective.access().is_empty());
        }
        Ok(())
    });
}

#[test]
fn capability_authority_is_bound_to_package_publisher_key_and_typed_part() {
    logged("subject-isolation", |log| {
        let requested = envelope(vec![request(
            CapabilityName::ResponseTextRead,
            CapabilityScope::ResponseText {},
            true,
        )]);
        let good = authority(requested.requested().iter().cloned());
        let mut other_subjects = Vec::new();
        for part_type in [
            PartType::Credential,
            PartType::McpServer,
            PartType::AgentNative,
            PartType::UiPlugin,
            PartType::Payload,
        ] {
            other_subjects.push(CapabilitySubject::new(
                "corrections",
                part_type,
                "direnv",
                "publisher",
                "ab".repeat(32),
            )?);
        }
        other_subjects.extend([
            CapabilitySubject::new(
                "another",
                PartType::ActiveProxy,
                "direnv",
                "publisher",
                "ab".repeat(32),
            )?,
            CapabilitySubject::new(
                "corrections",
                PartType::ActiveProxy,
                "formatter",
                "publisher",
                "ab".repeat(32),
            )?,
            CapabilitySubject::new(
                "corrections",
                PartType::ActiveProxy,
                "direnv",
                "other",
                "ab".repeat(32),
            )?,
            CapabilitySubject::new(
                "corrections",
                PartType::ActiveProxy,
                "direnv",
                "publisher",
                "cd".repeat(32),
            )?,
        ]);
        for other in other_subjects {
            let wrong = CapabilityAuthority::new(other, requested.requested().iter().cloned());
            for terms in [
                [&wrong, &good, &good],
                [&good, &wrong, &good],
                [&good, &good, &wrong],
            ] {
                let result = resolve_capabilities(&requested, terms[0], terms[1], terms[2]);
                writeln!(log, "wrong={wrong:?}: {result:?}")?;
                assert_eq!(result, Err(CapabilityError::SubjectMismatch));
            }
        }
        let mut invalid = serde_json::to_value(subject())?;
        invalid["publisher_key"] = json!("");
        assert!(serde_json::from_value::<CapabilitySubject>(invalid).is_err());
        for id in ["", "../part", "name space", "a/b", "ä"] {
            assert!(
                CapabilitySubject::new(
                    "corrections",
                    PartType::ActiveProxy,
                    id,
                    "publisher",
                    "ab".repeat(32)
                )
                .is_err()
            );
        }
        Ok(())
    });
}

#[test]
fn capability_exact_atoms_do_not_grant_sibling_authorities() {
    logged("exact-atoms", |log| {
        let cases = [
            (
                CapabilityName::ToolArgumentsRead,
                CapabilityScope::ToolField {
                    tool: "exec".into(),
                    pointer: "/command".into(),
                },
                CapabilityName::ToolArgumentsRead,
                CapabilityScope::ToolField {
                    tool: "other".into(),
                    pointer: "/command".into(),
                },
            ),
            (
                CapabilityName::NetworkConnect,
                CapabilityScope::NetworkEndpoint {
                    host: "api.example.com".into(),
                    port: 443,
                },
                CapabilityName::NetworkConnect,
                CapabilityScope::NetworkEndpoint {
                    host: "other.example.com".into(),
                    port: 443,
                },
            ),
            (
                CapabilityName::ProcessExecute,
                CapabilityScope::ExecutableDigest {
                    digest: "ab".repeat(32),
                },
                CapabilityName::ProcessExecute,
                CapabilityScope::ExecutableDigest {
                    digest: "cd".repeat(32),
                },
            ),
            (
                CapabilityName::ToolArgumentsRead,
                CapabilityScope::ToolField {
                    tool: "exec".into(),
                    pointer: "/command".into(),
                },
                CapabilityName::ToolArgumentsWrite,
                CapabilityScope::ToolField {
                    tool: "exec".into(),
                    pointer: "/command".into(),
                },
            ),
            (
                CapabilityName::ToolArgumentsRead,
                CapabilityScope::ToolField {
                    tool: "exec".into(),
                    pointer: "/command".into(),
                },
                CapabilityName::ToolArgumentsRead,
                CapabilityScope::ToolField {
                    tool: "exec".into(),
                    pointer: "/command/arg".into(),
                },
            ),
            (
                CapabilityName::NetworkConnect,
                CapabilityScope::NetworkEndpoint {
                    host: "api.example.com".into(),
                    port: 443,
                },
                CapabilityName::NetworkConnect,
                CapabilityScope::NetworkEndpoint {
                    host: "api.example.com".into(),
                    port: 80,
                },
            ),
            (
                CapabilityName::SecretUse,
                CapabilityScope::Named { id: "one".into() },
                CapabilityName::SecretUse,
                CapabilityScope::Named { id: "two".into() },
            ),
            (
                CapabilityName::ResponseTextRead,
                CapabilityScope::ResponseText {},
                CapabilityName::ResponseTextWrite,
                CapabilityScope::ResponseText {},
            ),
            (
                CapabilityName::UiViewRead,
                CapabilityScope::Named { id: "tasks".into() },
                CapabilityName::SecretUse,
                CapabilityScope::Named { id: "tasks".into() },
            ),
        ];
        for (name, scope, other_name, other_scope) in cases {
            let requested = envelope(vec![request(name, scope, true)]);
            let wrong = authority([CapabilityAccess::new(other_name, other_scope)?]);
            let result = resolve_capabilities(&requested, &wrong, &wrong, &wrong)?;
            writeln!(
                log,
                "requested={requested:?}\nwrong={wrong:?}\nresult={result:?}"
            )?;
            assert!(result.grant_blocked());
            assert!(result.effective.access().is_empty());
        }
        let upper = CapabilityAccess::new(
            CapabilityName::ProcessExecute,
            CapabilityScope::ExecutableDigest {
                digest: "AB".repeat(32),
            },
        )?;
        let lower = CapabilityAccess::new(
            CapabilityName::ProcessExecute,
            CapabilityScope::ExecutableDigest {
                digest: "ab".repeat(32),
            },
        )?;
        assert_eq!(upper, lower);
        assert!(
            CapabilityAccess::new(
                CapabilityName::ProcessExecute,
                CapabilityScope::ExecutableDigest {
                    digest: "short".into()
                }
            )
            .is_err()
        );
        Ok(())
    });
}

#[test]
fn install_approval_is_per_part_and_repo_cannot_grant() {
    logged("install-per-part-grants", |log| {
        let temp = tempfile::tempdir()?;
        let workdir = temp.path().join("work");
        let store = temp.path().join("store");
        fs::create_dir_all(&store)?;
        let registry = Registry::new(temp.path().join("market"));
        let publisher = PublisherIdentity::from_seed("figma-labs", [7; 32]);
        let fragment = FileFragmentStore::new(temp.path().join("config/extras.json"));
        let checks = passing_checks();

        // ---- A real signed mixed artifact, and the requests it actually makes.
        let v1 = publish(&workdir, &registry, &publisher, "1.0.0", "v1-note.md")?;
        let envelopes = envelope_map(&v1)?;
        writeln!(
            log,
            "v1 revision={} parts={:?}",
            v1.revision(),
            envelopes.keys().collect::<Vec<_>>()
        )?;
        assert_eq!(
            v1.authenticated_publisher_id(),
            Some("figma-labs"),
            "the install path requires account-authenticated v2 evidence"
        );
        let expected_parts = BTreeSet::from([
            part(PartType::Credential, "figma-token"),
            part(PartType::McpServer, "figma-mcp"),
            part(PartType::AgentNative, "native-fixture"),
            part(PartType::UiPlugin, "ui-panel"),
            part(PartType::ActiveProxy, "corrector"),
        ]);
        assert_eq!(
            envelopes.keys().cloned().collect::<BTreeSet<_>>(),
            expected_parts,
            "every capability-bearing part type must yield a signed request"
        );
        let ui_exec = CapabilityAccess::new(
            CapabilityName::PackagedCodeExecute,
            CapabilityScope::PackagedCode {},
        )?;
        let ui_view = CapabilityAccess::new(
            CapabilityName::UiViewRead,
            CapabilityScope::Named {
                id: "ui-panel".into(),
            },
        )?;
        let secret_use = CapabilityAccess::new(
            CapabilityName::SecretUse,
            CapabilityScope::Named {
                id: "figma-token".into(),
            },
        )?;
        let ui_key = part(PartType::UiPlugin, "ui-panel");
        let proxy_key = part(PartType::ActiveProxy, "corrector");
        let credential_key = part(PartType::Credential, "figma-token");
        // The withheld facility really is an OPTIONAL request of the signed
        // artifact, so "absent" below is a decision and not a missing input.
        assert!(envelopes[&ui_key].requested().contains(&ui_view));
        assert!(!envelopes[&ui_key].required().contains(&ui_view));
        assert!(envelopes[&ui_key].required().contains(&ui_exec));
        assert!(!envelopes[&proxy_key].required().is_empty());

        // ---- Owner approves four parts (one only partially) and denies the
        //      Active Proxy plugin's required grants entirely.
        let owner = owner_approvals(&envelopes, v1.revision())?;
        let ghost = CapabilitySubject::new(
            MIXED,
            PartType::McpServer,
            "ghost",
            "figma-labs",
            v1.publisher_key(),
        )?;
        let owner = owner.with_grant(PartGrant::new(ghost, v1.revision(), [])?);
        let admin = TrustedGrants::empty(TrustedScope::of(Scope::DbOrg)?)
            .with_package_policy(UpdatePolicy::OnlyManualUpdate);
        let runtime = runtime_for(&envelopes);
        let open = RepositoryNarrowing::unrestricted();

        let outcome = install_verified_extra(InstallRequest {
            artifact: &v1,
            store_root: &store,
            fragment: &fragment,
            owner: &owner,
            admin: &admin,
            repository: &open,
            runtime: &runtime,
            checks: &checks,
        })?;
        writeln!(log, "install v1 -> {:#?}", outcome.parts)?;

        let honest = BTreeMap::from([
            (credential_key.clone(), PartGrantState::Granted),
            (
                part(PartType::McpServer, "figma-mcp"),
                PartGrantState::Granted,
            ),
            (
                part(PartType::AgentNative, "native-fixture"),
                PartGrantState::Granted,
            ),
            (ui_key.clone(), PartGrantState::Granted),
            (proxy_key.clone(), PartGrantState::GrantBlocked),
        ]);
        assert_eq!(states(&outcome.parts), honest, "per-part resolution");

        // The required-denied plugin is honestly blocked, not skipped: it has no
        // effective authority, its whole required set is reported, and its bytes
        // are nonetheless installed alongside the parts that resolved.
        let blocked = resolved(&outcome.parts, &proxy_key);
        assert_eq!(blocked.owner_approval, ApprovalStatus::Absent);
        assert!(blocked.effective.access().is_empty());
        assert_eq!(
            blocked.missing_required,
            *envelopes[&proxy_key].required(),
            "a grant-blocked part must report every required scope it lacks"
        );
        assert_eq!(outcome.grant_blocked().len(), 1);
        for relative in [
            "extra.toml",
            "skill.md",
            "v1-note.md",
            "active/plugin.toml",
            "active/plugin.exe",
            "ui-panel/ah-plugin.json",
            ".provenance.toml",
        ] {
            assert!(
                outcome.store_dir.join(relative).exists(),
                "install must be complete, not partial: missing {relative}"
            );
        }

        // Optional denied facility is ABSENT, not present-but-inert.
        let ui = resolved(&outcome.parts, &ui_key);
        assert!(ui.effective.access().contains(&ui_exec));
        assert!(!ui.effective.access().contains(&ui_view));
        assert!(ui.missing_required.is_empty());

        // The administrator ceiling clamps the owner's faster policy.
        assert_eq!(outcome.package_policy, UpdatePolicy::OnlyManualUpdate);
        assert_eq!(
            effective_update_policy(
                None,
                &TrustedGrants::empty(TrustedScope::of(Scope::User)?)
                    .with_package_policy(UpdatePolicy::OnlyManualUpdate),
                &TrustedGrants::empty(TrustedScope::of(Scope::DbOrg)?)
                    .with_package_policy(UpdatePolicy::AutoUpdateAlways),
            ),
            UpdatePolicy::OnlyManualUpdate,
            "an administrator ceiling can restrict an owner policy, never widen it"
        );

        // ---- What the transaction actually persisted.
        let persisted = fragment.load()?;
        let document = persisted.document.clone();
        writeln!(log, "fragment={}", serde_json::to_string_pretty(&document)?)?;
        assert_eq!(installed_part_states(&document, MIXED), honest);
        assert_eq!(
            document["extras"][MIXED]["installed"]["revision"],
            json!(v1.revision())
        );
        assert_eq!(
            document["extras"][MIXED]["installed"]["publisher"],
            json!("figma-labs")
        );
        for pin in [
            format!("extras.{MIXED}.grants"),
            format!("extras.{MIXED}.parts"),
            format!("extras.{MIXED}.installed"),
        ] {
            assert!(persisted.enforced.contains(&pin), "missing pin {pin}");
        }
        let serialized = serde_json::to_string(&document)?;
        assert!(
            !serialized.contains("ui.view.read"),
            "a denied optional facility must leave no record at all"
        );
        assert!(
            !serialized.contains("ghost"),
            "an approval for a part that did not install must not be persisted"
        );
        let readback =
            TrustedGrants::from_document(&document, MIXED, TrustedScope::of(Scope::User)?)?;
        assert_eq!(
            readback.grants().keys().cloned().collect::<BTreeSet<_>>(),
            BTreeSet::from([
                credential_key.clone(),
                part(PartType::McpServer, "figma-mcp"),
                part(PartType::AgentNative, "native-fixture"),
                ui_key.clone(),
            ]),
            "only approvals for parts this revision contains survive the commit"
        );
        assert!(readback.grants().values().all(|g| g.revision() == v1.revision()));

        // ---- The repository can never approve or widen.
        assert_eq!(
            TrustedScope::of(Scope::Repo).unwrap_err(),
            GrantError::RepositoryCannotApprove {
                key: "grants".into()
            }
        );
        assert_eq!(
            TrustedScope::of(Scope::RepoUser).unwrap_err(),
            GrantError::RepositoryCannotApprove {
                key: "grants".into()
            }
        );
        for scope in [Scope::Env, Scope::CliConfig, Scope::Flags] {
            assert_eq!(
                TrustedScope::of(scope).unwrap_err(),
                GrantError::UntrustedApprovalScope(scope)
            );
        }
        // The rejected document is byte-for-byte the one that JUST produced the
        // accepted install, so the refusal is about provenance and nothing else.
        assert_eq!(
            RepositoryNarrowing::from_document(&document, MIXED).unwrap_err(),
            GrantError::RepositoryCannotApprove {
                key: "grants".into()
            }
        );
        for key in [
            "grants",
            "update-policy",
            "update-policy-overrides",
            "installed",
            "parts",
        ] {
            let value = document["extras"][MIXED][key].clone();
            assert!(
                !value.is_null(),
                "fixture must exercise a real '{key}' value"
            );
            let attempt = json!({ "extras": { MIXED: { key: value } } });
            assert_eq!(
                RepositoryNarrowing::from_document(&attempt, MIXED).unwrap_err(),
                GrantError::RepositoryCannotApprove { key: key.into() },
                "repository write of owner-only key '{key}' must be rejected"
            );
        }
        // Positive control: the SAME owner data, read at a trusted scope,
        // reproduces the accepted resolution exactly.
        assert_eq!(
            states(&resolve_all(
                &envelopes,
                v1.revision(),
                &readback,
                &admin,
                &open,
                &runtime
            )?),
            honest
        );
        // Positive control: a narrowing-only repository document is accepted.
        let repo_document = json!({
            "extras": {
                MIXED: {
                    "enabled": true,
                    "deny-capabilities": [secret_use],
                }
            }
        });
        let denying = RepositoryNarrowing::from_document(&repo_document, MIXED)?;
        let narrowed = resolve_all(
            &envelopes,
            v1.revision(),
            &readback,
            &admin,
            &denying,
            &runtime,
        )?;
        writeln!(log, "repo-denied={:#?}", states(&narrowed))?;
        assert_eq!(
            resolved(&narrowed, &credential_key).state,
            PartGrantState::GrantBlocked,
            "a repository deny narrows honestly, producing a grant-blocked part"
        );
        assert!(
            resolved(&narrowed, &credential_key)
                .effective
                .access()
                .is_subset(resolved(&outcome.parts, &credential_key).effective.access())
        );
        // A repository "deny" naming access nobody requested changes nothing: it
        // cannot introduce an atom, and it must not remove an unrelated one.
        let unrelated = RepositoryNarrowing::unrestricted().denying([
            CapabilityAccess::new(
                CapabilityName::ProjectWrite,
                CapabilityScope::ProjectSubtree { path: "src".into() },
            )?,
            CapabilityAccess::new(
                CapabilityName::SecretUse,
                CapabilityScope::Named {
                    id: "unrelated".into(),
                },
            )?,
        ]);
        let unchanged = resolve_all(
            &envelopes,
            v1.revision(),
            &readback,
            &admin,
            &unrelated,
            &runtime,
        )?;
        assert_eq!(unchanged, outcome.parts, "repository input cannot widen");
        for envelope in envelopes.values() {
            assert!(
                unrelated
                    .term(envelope)
                    .access()
                    .iter()
                    .all(|atom| envelope.requested().contains(atom)),
                "a repository term is always a subset of the signed request"
            );
        }
        // Selection narrows the install; it is not a second approval path.
        let selected = RepositoryNarrowing::unrestricted()
            .selecting([proxy_key.clone(), credential_key.clone()]);
        let partial = resolve_all(
            &envelopes,
            v1.revision(),
            &readback,
            &admin,
            &selected,
            &runtime,
        )?;
        assert_eq!(
            states(&partial),
            BTreeMap::from([
                (credential_key.clone(), PartGrantState::Granted),
                (
                    part(PartType::McpServer, "figma-mcp"),
                    PartGrantState::NotSelected
                ),
                (
                    part(PartType::AgentNative, "native-fixture"),
                    PartGrantState::NotSelected
                ),
                (ui_key.clone(), PartGrantState::NotSelected),
                (proxy_key.clone(), PartGrantState::GrantBlocked),
            ]),
            "selecting a denied part must not approve it"
        );

        // A trusted layer cannot be used in the wrong role either, and a refused
        // install writes nothing.
        let before = fragment.load()?;
        let swapped = install_verified_extra(InstallRequest {
            artifact: &v1,
            store_root: &store,
            fragment: &fragment,
            owner: &admin,
            admin: &admin,
            repository: &open,
            runtime: &runtime,
            checks: &checks,
        });
        assert!(matches!(
            swapped,
            Err(InstallError::Grant(GrantError::RoleMismatch { .. }))
        ));
        assert_eq!(fragment.load()?, before);

        // An omitted activation check is never a pass, and refusal is total.
        let refused = install_verified_extra(InstallRequest {
            artifact: &v1,
            store_root: &store,
            fragment: &fragment,
            owner: &owner,
            admin: &admin,
            repository: &open,
            runtime: &runtime,
            checks: &BTreeMap::new(),
        });
        assert!(matches!(
            refused,
            Err(InstallError::HardCheck {
                status: CheckStatus::Unchecked,
                ..
            })
        ));
        assert_eq!(fragment.load()?, before);

        // ---- Approval activates only the intended revision-bound envelope.
        let v2 = publish(&workdir, &registry, &publisher, "2.0.0", "v2-note.md")?;
        let v2_envelopes = envelope_map(&v2)?;
        assert_ne!(v1.revision(), v2.revision());
        let stale = install_verified_extra(InstallRequest {
            artifact: &v2,
            store_root: &store,
            fragment: &fragment,
            owner: &readback,
            admin: &admin,
            repository: &open,
            runtime: &runtime_for(&v2_envelopes),
            checks: &checks,
        })?;
        writeln!(
            log,
            "v2 with v1-bound approvals -> {:#?}",
            states(&stale.parts)
        )?;
        assert!(
            stale.parts.iter().all(|p| p.state == PartGrantState::GrantBlocked),
            "consent recorded for one revision must never be inherited by another"
        );
        assert_eq!(
            resolved(&stale.parts, &credential_key).owner_approval,
            ApprovalStatus::Inapplicable {
                recorded_revision: v1.revision().to_string()
            }
        );
        // Never mix files from two Extra versions.
        assert!(stale.store_dir.join("v2-note.md").exists());
        assert!(
            !stale.store_dir.join("v1-note.md").exists(),
            "the installed tree must be exactly one artifact's bytes"
        );
        assert_eq!(
            fragment.load()?.document["extras"][MIXED]["installed"]["revision"],
            json!(v2.revision())
        );

        // Re-approving against the new revision restores the honest states.
        let rebound = owner_approvals(&v2_envelopes, v2.revision())?;
        let reapproved = install_verified_extra(InstallRequest {
            artifact: &v2,
            store_root: &store,
            fragment: &fragment,
            owner: &rebound,
            admin: &admin,
            repository: &open,
            runtime: &runtime_for(&v2_envelopes),
            checks: &checks,
        })?;
        assert_eq!(states(&reapproved.parts), honest);
        assert_eq!(
            resolved(&reapproved.parts, &credential_key).owner_approval,
            ApprovalStatus::Active
        );

        // ---- The store and the fragment move together, or not at all.
        let committed = fragment.load()?;
        let v3 = publish(&workdir, &registry, &publisher, "3.0.0", "v3-note.md")?;
        let v3_envelopes = envelope_map(&v3)?;
        let failure = install_verified_extra(InstallRequest {
            artifact: &v3,
            store_root: &store,
            fragment: &FailingCommit { inner: &fragment },
            owner: &owner_approvals(&v3_envelopes, v3.revision())?,
            admin: &admin,
            repository: &open,
            runtime: &runtime_for(&v3_envelopes),
            checks: &checks,
        });
        writeln!(log, "injected commit failure -> {failure:?}")?;
        assert!(matches!(failure, Err(InstallError::Fragment(_))));
        let live = store.join(MIXED);
        assert!(
            live.join("v2-note.md").exists() && !live.join("v3-note.md").exists(),
            "a failed configuration commit must roll the installed store back"
        );
        assert_eq!(fragment.load()?, committed);
        assert!(
            pending_installs(&store)?.is_empty(),
            "a rolled-back transaction leaves no pending journal"
        );
        let residue: Vec<_> = fs::read_dir(store.join(".ah-install"))?
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert!(
            residue.is_empty(),
            "transaction scratch left behind: {residue:?}"
        );
        Ok(())
    });
}

#[test]
fn interrupted_install_transactions_are_recovered_deterministically() {
    logged("install-recovery", |log| {
        let temp = tempfile::tempdir()?;
        let store = temp.path().join("store");
        let work = store.join(".ah-install");
        fs::create_dir_all(&work)?;
        let fragment = FileFragmentStore::new(temp.path().join("config/extras.json"));

        // A crash after the store rename: the intended fragment is in the
        // journal, so the transaction must roll FORWARD and become visible.
        let live = store.join(MIXED);
        fs::create_dir_all(&live)?;
        fs::write(live.join("marker"), "next")?;
        let backup = work.join("forward.backup");
        fs::create_dir_all(&backup)?;
        fs::write(backup.join("marker"), "previous")?;
        let intended = FragmentDocument {
            document: json!({
                "extras": { MIXED: { "installed": { "revision": "a".repeat(64) } } }
            }),
            enforced: vec![format!("extras.{MIXED}.installed")],
        };
        let forward = PendingInstall {
            extra: MIXED.to_string(),
            live: live.clone(),
            staging: work.join("forward.staging"),
            backup: backup.clone(),
            fragment: intended.clone(),
        };
        fs::write(work.join("forward.journal"), serde_json::to_vec(&forward)?)?;
        let recovered = recover_interrupted_installs(&store, &fragment)?;
        writeln!(log, "roll-forward recovered={recovered:?}")?;
        assert_eq!(recovered, vec![MIXED.to_string()]);
        assert_eq!(fragment.load()?, intended);
        assert_eq!(fs::read_to_string(live.join("marker"))?, "next");
        assert!(!backup.exists());
        assert!(pending_installs(&store)?.is_empty());

        // A crash between moving the previous tree aside and renaming the new
        // one in: nothing may be committed, and the previous tree comes back.
        fs::remove_dir_all(&live)?;
        let backup = work.join("backward.backup");
        fs::create_dir_all(&backup)?;
        fs::write(backup.join("marker"), "previous")?;
        let staging = work.join("backward.staging");
        fs::create_dir_all(&staging)?;
        let backward = PendingInstall {
            extra: MIXED.to_string(),
            live: live.clone(),
            staging: staging.clone(),
            backup: backup.clone(),
            fragment: FragmentDocument::default(),
        };
        fs::write(
            work.join("backward.journal"),
            serde_json::to_vec(&backward)?,
        )?;
        assert_eq!(
            recover_interrupted_installs(&store, &fragment)?,
            vec![MIXED.to_string()]
        );
        assert_eq!(fs::read_to_string(live.join("marker"))?, "previous");
        assert!(!staging.exists());
        assert_eq!(
            fragment.load()?,
            intended,
            "a rolled-back transaction must not overwrite the committed fragment"
        );
        assert!(pending_installs(&store)?.is_empty());
        Ok(())
    });
}
