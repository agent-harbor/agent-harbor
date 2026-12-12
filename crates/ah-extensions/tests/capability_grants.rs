// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX18 capability canonicalization plus the real signed install of a mixed
//! Extension: per-part approval, honest `grant-blocked` failure, the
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

use ah_extensions::capability::*;
use ah_extensions::grants::{
    ANY_REVISION, ApprovalStatus, GrantBinding, GrantError, GrantRole, PartGrant, PartGrantState,
    RepositoryNarrowing, ResolvedPart, RuntimeSupport, TrustedGrants, TrustedScope,
    effective_update_policy, resolve_part,
};
use ah_extensions::install::{
    FileFragmentStore, FragmentDocument, FragmentGeneration, FragmentStore, InstallError,
    InstallRequest, JournalRead, LoadedFragment, PendingInstall, install_verified_extension,
    installed_part_states, pending_installs, recover_interrupted_installs,
};
use ah_extensions::provenance::{ExtensionProvenance, InstallSource};
use ah_extensions::update_policy::{CheckStatus, HardCheck, PartKey, UpdatePolicy};
use ah_extensions::{
    PublisherIdentity, Registry, TrustRoot, TrustRootScope, VerifiedArtifact, load_extension,
};
use config_core::Scope;
use serde_json::json;
use support::logged;

/// Boxed-error result used by the install fixtures below.
type R<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

/// The mixed Extension used by the install test: one credential, one remote MCP
/// server, one agent-native plugin, one UI plugin and one Active Proxy plugin,
/// so a single signed artifact exercises every capability-bearing part type.
const MIXED: &str = "mixed-grants";

fn part(part_type: PartType, part_id: &str) -> PartKey {
    PartKey {
        part_type,
        part_id: part_id.to_string(),
    }
}

/// Write the Extension source tree. `marker` is a version-unique skill file, so a
/// later assertion can prove the installed tree never mixes two versions.
fn mixed_source(root: &Path, version: &str, marker: &str) -> R {
    fs::create_dir_all(root)?;
    fs::write(
        root.join("extra.toml"),
        format!(
            "name='{MIXED}'\nversion='{version}'\ndescription='Signed mixed Extension'\n\n\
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
    registry.publish(&load_extension(&source)?, &source, publisher)?;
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
    fn load(&self) -> Result<LoadedFragment, InstallError> {
        self.inner.load()
    }

    fn commit(
        &self,
        _expected: FragmentGeneration,
        _next: &FragmentDocument,
    ) -> Result<(), InstallError> {
        Err(InstallError::Fragment(
            "injected fragment commit failure".to_string(),
        ))
    }
}

/// A fragment store that observes the durable state at the exact instant the
/// transaction reaches its commit point and then **panics**, aborting the
/// install without unwinding any filesystem state.
///
/// A panic is the faithful stand-in for a power loss here: `install::commit`
/// holds no drop guards over the scratch directory, so the durable state left
/// behind is byte-for-byte the state a crash at that instant would leave. This
/// is what lets the recovery regression run against a state the REAL
/// transaction produced rather than a hand-built approximation.
struct CrashAtCommit<'a> {
    inner: &'a FileFragmentStore,
}

impl FragmentStore for CrashAtCommit<'_> {
    fn load(&self) -> Result<LoadedFragment, InstallError> {
        self.inner.load()
    }

    fn commit(
        &self,
        _expected: FragmentGeneration,
        _next: &FragmentDocument,
    ) -> Result<(), InstallError> {
        panic!("{CRASH_MARKER}")
    }
}

/// Panic payload the simulated power loss uses, so the test can tell its own
/// induced crash apart from a genuine assertion failure.
const CRASH_MARKER: &str = "ex18-simulated-power-loss";

/// Run `body`, swallowing only the simulated power loss. Any other panic is
/// re-raised unchanged so a real failure is never mistaken for the crash.
fn crashing(body: impl FnOnce()) {
    let previous = std::panic::take_hook();
    // nextest runs every test in its own process, so silencing the hook cannot
    // hide another test's panic; it is restored immediately regardless.
    std::panic::set_hook(Box::new(|_| {}));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(body));
    std::panic::set_hook(previous);
    match result {
        Ok(()) => panic!("the install was expected to crash at its commit point, but returned"),
        Err(payload) => {
            let message = payload
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| payload.downcast_ref::<&str>().copied())
                .unwrap_or("");
            if !message.contains(CRASH_MARKER) {
                std::panic::resume_unwind(payload);
            }
        }
    }
}

/// The single pending journal in `store`, failing loudly when the store does
/// not hold exactly one readable one.
fn only_journal(store: &Path) -> R<(std::path::PathBuf, PendingInstall)> {
    let entries = pending_installs(store)?;
    assert_eq!(
        entries.len(),
        1,
        "the in-flight transaction must have left exactly one journal, found {:?}",
        entries.iter().map(|entry| entry.path.clone()).collect::<Vec<_>>()
    );
    let entry = entries.into_iter().next().expect("one entry");
    let journal = entry
        .pending()
        .unwrap_or_else(|| panic!("journal must be readable: {:?}", entry.journal))
        .clone();
    Ok((entry.path, journal))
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
        let publisher = PublisherIdentity::from_seed("figma-labs", [7; 32]);
        let registry = Registry::with_trust_root(
            temp.path().join("market"),
            TrustRoot::empty().with_pinned(publisher.designation(), TrustRootScope::User)?,
        );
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

        let outcome = install_verified_extension(InstallRequest {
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
        let persisted = fragment.load()?.fragment;
        let document = persisted.document.clone();
        writeln!(log, "fragment={}", serde_json::to_string_pretty(&document)?)?;
        assert_eq!(installed_part_states(&document, MIXED), honest);
        assert_eq!(
            document["extensions"][MIXED]["installed"]["revision"],
            json!(v1.revision())
        );
        assert_eq!(
            document["extensions"][MIXED]["installed"]["publisher"],
            json!("figma-labs")
        );
        for pin in [
            format!("extensions.{MIXED}.grants"),
            format!("extensions.{MIXED}.parts"),
            format!("extensions.{MIXED}.installed"),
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
            let value = document["extensions"][MIXED][key].clone();
            assert!(
                !value.is_null(),
                "fixture must exercise a real '{key}' value"
            );
            let attempt = json!({ "extensions": { MIXED: { key: value } } });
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
            "extensions": {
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
        let swapped = install_verified_extension(InstallRequest {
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
        let refused = install_verified_extension(InstallRequest {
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
        let stale = install_verified_extension(InstallRequest {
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
        // Never mix files from two Extension versions.
        assert!(stale.store_dir.join("v2-note.md").exists());
        assert!(
            !stale.store_dir.join("v1-note.md").exists(),
            "the installed tree must be exactly one artifact's bytes"
        );
        assert_eq!(
            fragment.load()?.fragment.document["extensions"][MIXED]["installed"]["revision"],
            json!(v2.revision())
        );

        // Re-approving against the new revision restores the honest states.
        let rebound = owner_approvals(&v2_envelopes, v2.revision())?;
        let reapproved = install_verified_extension(InstallRequest {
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
        let failure = install_verified_extension(InstallRequest {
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

/// The version identity the hand-built recovery shapes below install. Recovery
/// proves the `staging -> live` rename landed by matching this against the live
/// tree's provenance sidecar, so the fixtures must write a real one.
const RECOVERY_IDENTITY: &str = "mixed-grants@9.9.9+blake3:cafe";

/// Write the provenance sidecar a materialized tree carries, so `dir` is
/// indistinguishable from a tree the real transaction staged.
fn mark_installed(dir: &Path, identity: &str) -> R {
    ExtensionProvenance::known_publisher(InstallSource::Marketplace, "figma-labs", identity)
        .write_to_store_dir(dir)?;
    Ok(())
}

/// One hand-built crash shape for [`MIXED`].
fn journal_for(
    live: &Path,
    staging: &Path,
    backup: &Path,
    had_previous: bool,
    fragment: FragmentDocument,
) -> PendingInstall {
    journal_named(MIXED, live, staging, backup, had_previous, fragment)
}

/// One hand-built crash shape for an arbitrary Extension name, so a roll-back
/// fixture can name an Extension the committed document has never heard of.
fn journal_named(
    extra: &str,
    live: &Path,
    staging: &Path,
    backup: &Path,
    had_previous: bool,
    fragment: FragmentDocument,
) -> PendingInstall {
    PendingInstall {
        extra: extra.to_string(),
        live: live.to_path_buf(),
        staging: staging.to_path_buf(),
        backup: backup.to_path_buf(),
        version_identity: RECOVERY_IDENTITY.to_string(),
        had_previous,
        base_generation: FragmentGeneration::INITIAL,
        fragment,
    }
}

/// The fragment a crashed transaction *intended* to commit: a complete
/// `extensions.<name>` record — installed revision, grants and per-part states.
///
/// Roll-back fixtures must carry one of these rather than
/// [`FragmentDocument::default`]. A default document has no `extensions.<name>`
/// subtree at all, so a recovery that wrongly committed on the roll-back path
/// would apply nothing and stay invisible in the stored content; `seed` makes
/// the intended revision differ from anything the suite has committed, so a
/// spurious commit is legible in the document as well as in the generation.
fn uncommitted_intent(name: &str, seed: &str) -> FragmentDocument {
    FragmentDocument {
        document: json!({
            "extensions": {
                name: {
                    "installed": { "revision": seed.repeat(64) },
                    "grants": { "mcp_server": { "srv": { "approved": [] } } },
                    "parts": { "mcp_server": { "srv": { "state": "granted" } } },
                }
            }
        }),
        enforced: vec![format!("extensions.{name}.installed")],
    }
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
        mark_installed(&live, RECOVERY_IDENTITY)?;
        let backup = work.join("forward.backup");
        fs::create_dir_all(&backup)?;
        fs::write(backup.join("marker"), "previous")?;
        let intended = FragmentDocument {
            document: json!({
                "extensions": { MIXED: { "installed": { "revision": "a".repeat(64) } } }
            }),
            enforced: vec![format!("extensions.{MIXED}.installed")],
        };
        let forward = journal_for(
            &live,
            &work.join("forward.staging"),
            &backup,
            true,
            intended.clone(),
        );
        fs::write(work.join("forward.journal"), serde_json::to_vec(&forward)?)?;
        let recovered = recover_interrupted_installs(&store, &fragment)?;
        writeln!(log, "roll-forward recovered={recovered:?}")?;
        assert_eq!(recovered.recovered, vec![MIXED.to_string()]);
        assert_eq!(
            recovered.rolled_forward,
            vec![MIXED.to_string()],
            "a landed store move must be COMPLETED, not merely cleaned up"
        );
        assert!(recovered.is_complete());
        assert_eq!(fragment.load()?.fragment, intended);
        assert_eq!(
            fragment.load()?.generation,
            FragmentGeneration::INITIAL.next(),
            "the roll forward is the one path allowed to commit, and it commits exactly once"
        );
        assert_eq!(fs::read_to_string(live.join("marker"))?, "next");
        assert!(!backup.exists());
        assert!(pending_installs(&store)?.is_empty());

        // A crash between moving the previous tree aside and renaming the new
        // one in: nothing may be committed, and the previous tree comes back.
        //
        // The journal carries a REAL intended subtree whose revision differs
        // from the committed one. With `FragmentDocument::default()` here, a
        // recovery that wrongly committed on the roll-back path would apply an
        // empty subtree and the content assertion below could not see it.
        fs::remove_dir_all(&live)?;
        let backup = work.join("backward.backup");
        fs::create_dir_all(&backup)?;
        fs::write(backup.join("marker"), "previous")?;
        let staging = work.join("backward.staging");
        fs::create_dir_all(&staging)?;
        let backward = journal_for(
            &live,
            &staging,
            &backup,
            true,
            uncommitted_intent(MIXED, "b"),
        );
        fs::write(
            work.join("backward.journal"),
            serde_json::to_vec(&backward)?,
        )?;
        let before = fragment.load()?;
        let report = recover_interrupted_installs(&store, &fragment)?;
        assert_eq!(report.recovered, vec![MIXED.to_string()]);
        assert!(
            report.rolled_forward.is_empty(),
            "a transaction whose tree never became live must not be completed"
        );
        assert_eq!(fs::read_to_string(live.join("marker"))?, "previous");
        assert!(!staging.exists());
        assert_eq!(
            fragment.load()?.fragment,
            intended,
            "a rolled-back transaction must not overwrite the committed fragment"
        );
        assert_eq!(
            fragment.load()?.generation,
            before.generation,
            "a rolled-back transaction must not advance the fragment generation: a commit of \
             identical content is still a commit, and only a landed tree may commit"
        );
        assert!(pending_installs(&store)?.is_empty());

        // ---- The rest of the reachable crash-shape table (see the doc comment
        //      on `recover_interrupted_installs`). Each shape is asserted to
        //      produce exactly one outcome, so the decision is total rather than
        //      a two-branch chain with a silent fall-through.
        //
        //      Every one of them is a roll-back or an unresolved outcome, so in
        //      addition to the store-side effect each asserts BOTH halves of
        //      "nothing was committed": the document is unchanged AND the
        //      generation has not moved. The generation is the half that cannot
        //      be masked by re-committing content the store already holds.
        let committed = fragment.load()?.fragment;
        let committed_generation = fragment.load()?.generation;

        // Re-install, crash AFTER the journal but BEFORE `live -> backup`: the
        // staging tree is complete and the OLD tree is still live. The live
        // tree's identity does not match the journal, so this must roll BACK
        // even though `live` exists.
        fs::remove_dir_all(&live)?;
        fs::create_dir_all(&live)?;
        fs::write(live.join("marker"), "previous")?;
        mark_installed(&live, "mixed-grants@1.0.0+blake3:0000")?;
        let staging = work.join("preswap.staging");
        fs::create_dir_all(&staging)?;
        mark_installed(&staging, RECOVERY_IDENTITY)?;
        let preswap = journal_for(
            &live,
            &staging,
            &work.join("preswap.backup"),
            true,
            intended.clone(),
        );
        fs::write(work.join("preswap.journal"), serde_json::to_vec(&preswap)?)?;
        let report = recover_interrupted_installs(&store, &fragment)?;
        writeln!(log, "pre-swap crash -> {report:?}")?;
        assert_eq!(report.recovered, vec![MIXED.to_string()]);
        assert!(report.rolled_forward.is_empty());
        assert_eq!(fs::read_to_string(live.join("marker"))?, "previous");
        assert!(!staging.exists());
        assert_eq!(fragment.load()?.fragment, committed);
        assert_eq!(
            fragment.load()?.generation,
            committed_generation,
            "a pre-swap crash must not advance the fragment generation"
        );

        // A staging remnant removed by something other than this transaction
        // must NOT be read as "the rename landed". Under an absence-only rule
        // (`!staging.is_dir() && live.is_dir()`) this shape rolls forward and
        // records grants for a tree that never became live.
        let staging = work.join("stolen.staging");
        let stolen = journal_for(
            &live,
            &staging,
            &work.join("stolen.backup"),
            true,
            intended.clone(),
        );
        fs::write(work.join("stolen.journal"), serde_json::to_vec(&stolen)?)?;
        let report = recover_interrupted_installs(&store, &fragment)?;
        writeln!(log, "missing-staging crash -> {report:?}")?;
        assert!(
            report.rolled_forward.is_empty(),
            "absence of a staging directory is not proof that the rename landed"
        );
        assert_eq!(
            fragment.load()?.fragment,
            committed,
            "a transaction that cannot be proved to have landed must record nothing"
        );
        assert_eq!(
            fragment.load()?.generation,
            committed_generation,
            "a transaction that cannot be proved to have landed must not advance the generation"
        );

        // Both candidate trees present: refuse to choose, commit nothing, and
        // keep the journal for an operator instead of guessing.
        let backup = work.join("ambiguous.backup");
        fs::create_dir_all(&backup)?;
        fs::write(backup.join("marker"), "previous")?;
        let ambiguous = journal_for(
            &live,
            &work.join("ambiguous.staging"),
            &backup,
            true,
            intended.clone(),
        );
        let ambiguous_path = work.join("ambiguous.journal");
        fs::write(&ambiguous_path, serde_json::to_vec(&ambiguous)?)?;
        let report = recover_interrupted_installs(&store, &fragment)?;
        writeln!(log, "ambiguous crash -> {report:?}")?;
        assert!(report.recovered.is_empty());
        assert_eq!(report.unresolved.len(), 1);
        assert_eq!(report.unresolved[0].extra.as_deref(), Some(MIXED));
        assert!(!report.unresolved[0].quarantined);
        assert!(
            ambiguous_path.is_file(),
            "an unresolved journal must be retained for an operator"
        );
        assert_eq!(fragment.load()?.fragment, committed);
        assert_eq!(
            fragment.load()?.generation,
            committed_generation,
            "an unresolved ambiguity must not advance the fragment generation"
        );
        assert!(
            backup.is_dir() && live.is_dir(),
            "neither tree may be destroyed"
        );
        fs::remove_file(&ambiguous_path)?;
        fs::remove_dir_all(&backup)?;

        // A transaction that moved a previous tree aside but can find neither
        // copy is a data-loss shape, not a roll-back: report it, commit nothing.
        let lost = journal_for(
            &store.join("absent-extra"),
            &work.join("lost.staging"),
            &work.join("lost.backup"),
            true,
            intended.clone(),
        );
        let lost_path = work.join("lost.journal");
        fs::write(&lost_path, serde_json::to_vec(&lost)?)?;
        let report = recover_interrupted_installs(&store, &fragment)?;
        writeln!(log, "lost-previous crash -> {report:?}")?;
        assert!(report.recovered.is_empty());
        assert_eq!(report.unresolved.len(), 1);
        assert!(lost_path.is_file());
        assert_eq!(fragment.load()?.fragment, committed);
        assert_eq!(
            fragment.load()?.generation,
            committed_generation,
            "a lost-previous-tree report must not advance the fragment generation"
        );
        fs::remove_file(&lost_path)?;

        // First install, crash after the journal and before the rename: nothing
        // to restore, nothing to commit, and the journal is consumed.
        let staging = work.join("first.staging");
        fs::create_dir_all(&staging)?;
        let first = journal_for(
            &store.join("absent-extra"),
            &staging,
            &work.join("first.backup"),
            false,
            intended.clone(),
        );
        fs::write(work.join("first.journal"), serde_json::to_vec(&first)?)?;
        let report = recover_interrupted_installs(&store, &fragment)?;
        writeln!(log, "first-install pre-rename crash -> {report:?}")?;
        assert_eq!(report.recovered, vec![MIXED.to_string()]);
        assert!(report.rolled_forward.is_empty());
        assert!(!staging.exists());
        assert_eq!(fragment.load()?.fragment, committed);
        assert_eq!(
            fragment.load()?.generation,
            committed_generation,
            "a first-install pre-rename crash must not advance the fragment generation"
        );
        assert!(pending_installs(&store)?.is_empty());

        Ok(())
    });
}

/// The module's headline guarantee, asserted directly: *"a recovery that cannot
/// prove the new tree became live … never commits approvals for a tree that is
/// not installed."*
///
/// Every crash-shape fixture above replays a subtree for `MIXED`, which the
/// store already holds, so their content assertions can only see a spurious
/// commit through a differing revision. Here the journal names an Extension the
/// committed document has never heard of, so the whole `extras.victim` key can
/// appear for exactly one reason: recovery committed the approvals of a tree
/// that never became live. That makes the failure legible in the CONTENT, and
/// the generation assertion catches the same regression even when the replayed
/// subtree happens to be identical to what is already stored.
///
/// The backup-present, live-absent shape is deliberate: it is the narrow branch
/// a roll-forward inserted after the ambiguity check would reach.
#[test]
fn a_rolled_back_transaction_commits_nothing_for_a_tree_that_never_became_live() {
    logged("install-recovery-grant-without-install", |log| {
        const VICTIM: &str = "victim";
        let temp = tempfile::tempdir()?;
        let store = temp.path().join("store");
        let work = store.join(".ah-install");
        fs::create_dir_all(&work)?;
        let fragment = FileFragmentStore::new(temp.path().join("config/extras.json"));

        // A committed document holding only an UNRELATED Extension, so "unchanged"
        // is a real observation and `extras.victim` is unambiguously new.
        let committed = FragmentDocument {
            document: json!({ "extensions": { "unrelated": { "enabled": true } } }),
            enforced: Vec::new(),
        };
        fragment.commit(fragment.load()?.generation, &committed)?;
        let before = fragment.load()?;
        assert_eq!(before.generation, FragmentGeneration::INITIAL.next());

        // The crash shape: the previous tree was moved aside, the new one never
        // landed, and the journal carries a complete intended record for it.
        let live = store.join(VICTIM);
        let backup = work.join("victim.backup");
        fs::create_dir_all(&backup)?;
        fs::write(backup.join("marker"), "previous")?;
        let staging = work.join("victim.staging");
        fs::create_dir_all(&staging)?;
        let victim = journal_named(
            VICTIM,
            &live,
            &staging,
            &backup,
            true,
            uncommitted_intent(VICTIM, "b"),
        );
        fs::write(work.join("victim.journal"), serde_json::to_vec(&victim)?)?;

        let report = recover_interrupted_installs(&store, &fragment)?;
        writeln!(log, "distinct-name roll-back -> {report:#?}")?;
        assert_eq!(report.recovered, vec![VICTIM.to_string()]);
        assert!(
            report.rolled_forward.is_empty(),
            "a tree that never became live must not be completed"
        );
        assert!(report.is_complete());

        let after = fragment.load()?;
        writeln!(
            log,
            "fragment after the distinct-name roll-back: gen={} doc={}",
            after.generation,
            serde_json::to_string(&after.fragment.document)?
        )?;
        assert!(
            after.fragment.document["extensions"].get(VICTIM).is_none(),
            "GRANT WITHOUT INSTALL: recovery committed a subtree for a tree that never became \
             live: {}",
            after.fragment.document
        );
        assert_eq!(
            after.fragment, committed,
            "a rolled-back transaction must not touch the committed document"
        );
        assert_eq!(
            after.generation, before.generation,
            "a rolled-back transaction must not advance the fragment generation"
        );

        // The roll back itself still did its job: the previous tree is restored
        // and the transaction reached a terminal state.
        assert_eq!(fs::read_to_string(live.join("marker"))?, "previous");
        assert!(!staging.exists());
        assert!(pending_installs(&store)?.is_empty());
        Ok(())
    });
}

/// The per-part states the shared owner fixture produces for the mixed Extension:
/// four parts approved, the Active Proxy plugin's required grants withheld.
fn honest_states() -> BTreeMap<PartKey, PartGrantState> {
    BTreeMap::from([
        (
            part(PartType::Credential, "figma-token"),
            PartGrantState::Granted,
        ),
        (
            part(PartType::McpServer, "figma-mcp"),
            PartGrantState::Granted,
        ),
        (
            part(PartType::AgentNative, "native-fixture"),
            PartGrantState::Granted,
        ),
        (
            part(PartType::UiPlugin, "ui-panel"),
            PartGrantState::Granted,
        ),
        (
            part(PartType::ActiveProxy, "corrector"),
            PartGrantState::GrantBlocked,
        ),
    ])
}

/// A crash between `rename(staging -> live)` and the fragment commit, on a
/// **first** install, must roll FORWARD.
///
/// This is the shape a backup-presence rule cannot classify: a first install
/// never creates `<nonce>.backup`, so `backup && live` is false and `backup`
/// alone is false, and the transaction fell through both branches — the journal
/// was deleted, the Extension was reported "recovered", and the intended fragment
/// was never committed, leaving the bytes live with no recorded authority.
///
/// The crash is induced by panicking inside the fragment store at the commit
/// point. `install::commit` holds no drop guards over the scratch directory, so
/// the durable state the panic leaves is the state a power loss at that instant
/// leaves — the recovery machinery is therefore exercised against a state the
/// REAL transaction produced, not a hand-built approximation.
#[test]
fn a_first_install_crash_before_the_fragment_commit_rolls_forward() {
    logged("install-crash-roll-forward", |log| {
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
        let checks = passing_checks();

        let v1 = publish(&workdir, &registry, &publisher, "1.0.0", "v1-note.md")?;
        let envelopes = envelope_map(&v1)?;
        let owner = owner_approvals(&envelopes, v1.revision())?;
        let admin = TrustedGrants::empty(TrustedScope::of(Scope::DbOrg)?);
        let runtime = runtime_for(&envelopes);
        let open = RepositoryNarrowing::unrestricted();

        // Nothing of this Extension exists yet: this really is a FIRST install, so
        // no backup directory will ever be created.
        assert!(!store.join(MIXED).exists());
        let before = fragment.load()?;
        assert_eq!(before.fragment, FragmentDocument::default());
        assert_eq!(before.generation, FragmentGeneration::INITIAL);

        crashing(|| {
            let _ = install_verified_extension(InstallRequest {
                artifact: &v1,
                store_root: &store,
                fragment: &CrashAtCommit { inner: &fragment },
                owner: &owner,
                admin: &admin,
                repository: &open,
                runtime: &runtime,
                checks: &checks,
            });
        });

        // ---- The durable state the real transaction left behind.
        //
        // That a journal exists here at all is the property the whole crash
        // recovery story rests on, and nothing used to observe it.
        let (journal_path, journal) = only_journal(&store)?;
        writeln!(
            log,
            "crash journal {} -> {journal:#?}",
            journal_path.display()
        )?;
        assert_eq!(journal.extra, MIXED);
        assert!(
            !journal.had_previous,
            "a first install must record that there was no previous tree"
        );
        assert_eq!(journal.base_generation, FragmentGeneration::INITIAL);
        assert_eq!(
            journal.version_identity,
            v1.identity().to_string(),
            "the journal must name the exact tree this transaction installs"
        );
        assert_eq!(
            journal.fragment.document["extensions"][MIXED]["installed"]["revision"],
            json!(v1.revision()),
            "the journal must carry the fragment the transaction intended to commit"
        );
        // Exactly the F1 shape: the rename landed, there is no backup, and the
        // fragment has NOT been committed.
        assert!(
            !journal.backup.exists(),
            "a first install creates no backup"
        );
        assert!(
            !journal.staging.exists(),
            "the staging rename had already landed when the crash hit"
        );
        assert!(journal.live.is_dir());
        assert!(journal.live.join("v1-note.md").is_file());
        assert_eq!(
            ExtensionProvenance::load_from_store_dir(&journal.live)
                .and_then(|provenance| provenance.version_identity)
                .as_deref(),
            Some(v1.identity().to_string().as_str()),
            "the live tree carries the sidecar recovery proves the rename by"
        );
        assert_eq!(
            fragment.load()?,
            before,
            "nothing was committed before the crash"
        );

        // ---- Recovery must COMPLETE the transaction, not discard it.
        let report = recover_interrupted_installs(&store, &fragment)?;
        writeln!(log, "recovery report={report:#?}")?;
        assert_eq!(report.recovered, vec![MIXED.to_string()]);
        assert_eq!(
            report.rolled_forward,
            vec![MIXED.to_string()],
            "a first-install crash after the store rename must roll FORWARD"
        );
        assert!(report.is_complete());

        let recovered = fragment.load()?;
        writeln!(
            log,
            "fragment after recovery={}",
            serde_json::to_string_pretty(&recovered.fragment)?
        )?;
        assert_eq!(
            recovered.fragment.document["extensions"][MIXED]["installed"]["revision"],
            json!(v1.revision()),
            "the installed record the crash lost must be present after recovery"
        );
        assert_eq!(
            installed_part_states(&recovered.fragment.document, MIXED),
            honest_states(),
            "every part's resolved state must be recorded, not just the revision"
        );
        for pin in [
            format!("extensions.{MIXED}.grants"),
            format!("extensions.{MIXED}.parts"),
            format!("extensions.{MIXED}.installed"),
        ] {
            assert!(
                recovered.fragment.enforced.contains(&pin),
                "missing pin {pin}"
            );
        }
        assert_eq!(recovered.generation, FragmentGeneration::INITIAL.next());

        // The tree is still live and the scratch is clean.
        assert!(store.join(MIXED).join("extra.toml").is_file());
        assert!(!journal_path.exists());
        assert!(pending_installs(&store)?.is_empty());
        let residue: Vec<_> = fs::read_dir(store.join(".ah-install"))?
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert!(
            residue.is_empty(),
            "recovery left scratch behind: {residue:?}"
        );

        // Sweeping again is a no-op: recovery is idempotent and terminal.
        let again = recover_interrupted_installs(&store, &fragment)?;
        assert_eq!(again, Default::default());
        assert_eq!(fragment.load()?, recovered);
        Ok(())
    });
}

/// A stored approval whose part exists in the installed revision but whose
/// **subject** names a different publisher account or key must be discarded by
/// the same commit that moves the store — never persisted as latent authority.
///
/// The pre-existing `ghost` fixture only covered the removed-PART case, so the
/// subject-matching half of `TrustedGrants::retain_installed` was unasserted.
#[test]
fn an_approval_naming_a_different_publisher_subject_is_never_persisted() {
    logged("install-foreign-subject-pruned", |log| {
        let temp = tempfile::tempdir()?;
        let workdir = temp.path().join("work");
        let store = temp.path().join("store");
        fs::create_dir_all(&store)?;
        let publisher = PublisherIdentity::from_seed("figma-labs", [13; 32]);
        let registry = Registry::with_trust_root(
            temp.path().join("market"),
            TrustRoot::empty().with_pinned(publisher.designation(), TrustRootScope::User)?,
        );
        let fragment = FileFragmentStore::new(temp.path().join("config/extras.json"));
        let checks = passing_checks();

        let v1 = publish(&workdir, &registry, &publisher, "1.0.0", "v1-note.md")?;
        let envelopes = envelope_map(&v1)?;
        let mcp_key = part(PartType::McpServer, "figma-mcp");
        let native_key = part(PartType::AgentNative, "native-fixture");
        let credential_key = part(PartType::Credential, "figma-token");
        let ui_key = part(PartType::UiPlugin, "ui-panel");

        // Two impostors, each naming an INSTALLED part but the wrong subject:
        // one substitutes the publisher KEY, the other the publisher ACCOUNT.
        // Both are otherwise perfectly formed approvals at the right revision.
        const WRONG_KEY: &str = "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";
        assert_ne!(WRONG_KEY, v1.publisher_key());
        let wrong_key_subject = CapabilitySubject::new(
            MIXED,
            PartType::McpServer,
            "figma-mcp",
            "figma-labs",
            WRONG_KEY,
        )?;
        let wrong_account_subject = CapabilitySubject::new(
            MIXED,
            PartType::AgentNative,
            "native-fixture",
            "impostor-labs",
            v1.publisher_key(),
        )?;
        let owner = owner_approvals(&envelopes, v1.revision())?
            .with_grant(PartGrant::new(
                wrong_key_subject,
                v1.revision(),
                envelopes[&mcp_key].requested().iter().cloned(),
            )?)
            .with_grant(PartGrant::new(
                wrong_account_subject,
                v1.revision(),
                envelopes[&native_key].requested().iter().cloned(),
            )?);
        let admin = TrustedGrants::empty(TrustedScope::of(Scope::DbOrg)?);

        let outcome = install_verified_extension(InstallRequest {
            artifact: &v1,
            store_root: &store,
            fragment: &fragment,
            owner: &owner,
            admin: &admin,
            repository: &RepositoryNarrowing::unrestricted(),
            runtime: &runtime_for(&envelopes),
            checks: &checks,
        })?;
        writeln!(log, "impostor install -> {:#?}", states(&outcome.parts))?;

        // Resolution refuses them: a subject mismatch is inapplicable, so both
        // parts are honestly blocked rather than quietly approved.
        for key in [&mcp_key, &native_key] {
            let resolved = resolved(&outcome.parts, key);
            assert_eq!(
                resolved.state,
                PartGrantState::GrantBlocked,
                "an approval for a different subject must not grant {key:?}"
            );
            assert_eq!(
                resolved.owner_approval,
                ApprovalStatus::Inapplicable {
                    recorded_revision: v1.revision().to_string()
                }
            );
        }
        assert_eq!(
            resolved(&outcome.parts, &credential_key).state,
            PartGrantState::Granted
        );
        assert_eq!(
            resolved(&outcome.parts, &ui_key).state,
            PartGrantState::Granted
        );

        // ---- And the commit persists neither of them.
        let document = fragment.load()?.fragment.document;
        let serialized = serde_json::to_string(&document)?;
        writeln!(log, "fragment={serialized}")?;
        assert!(
            !serialized.contains(WRONG_KEY),
            "an approval naming a different publisher KEY must not be persisted"
        );
        assert!(
            !serialized.contains("impostor-labs"),
            "an approval naming a different publisher ACCOUNT must not be persisted"
        );
        let readback =
            TrustedGrants::from_document(&document, MIXED, TrustedScope::of(Scope::User)?)?;
        assert_eq!(
            readback.grants().keys().cloned().collect::<BTreeSet<_>>(),
            BTreeSet::from([credential_key, ui_key]),
            "only approvals whose SUBJECT the installed revision contains survive the commit"
        );
        assert!(
            readback.grants().values().all(|grant| {
                grant.subject().publisher() == "figma-labs"
                    && grant.subject().publisher_key() == v1.publisher_key()
            }),
            "every surviving approval must name the installed artifact's exact publisher"
        );
        Ok(())
    });
}

/// One torn journal must not stop the sweep, and must itself reach a defined
/// terminal state instead of blocking recovery forever.
#[test]
fn an_unreadable_journal_is_quarantined_without_blocking_the_sweep() {
    logged("install-recovery-torn-journal", |log| {
        let temp = tempfile::tempdir()?;
        let store = temp.path().join("store");
        let work = store.join(".ah-install");
        fs::create_dir_all(&work)?;
        let fragment = FileFragmentStore::new(temp.path().join("config/extras.json"));

        // A journal truncated mid-write, exactly what a failed `write_all`
        // used to leave behind. It sorts BEFORE the valid one, so an
        // abort-the-whole-sweep enumeration hides the valid neighbour.
        let torn_path = work.join("aaa-torn.journal");
        let torn_bytes = br#"{"extra":"mixed-gra"#;
        fs::write(&torn_path, torn_bytes)?;

        // A perfectly valid neighbouring transaction to roll back. Its journal
        // carries a real intended subtree, so a recovery that wrongly committed
        // on the roll-back path would be visible in the stored document.
        let live = store.join(MIXED);
        let backup = work.join("zzz.backup");
        fs::create_dir_all(&backup)?;
        fs::write(backup.join("marker"), "previous")?;
        let staging = work.join("zzz.staging");
        fs::create_dir_all(&staging)?;
        let valid = journal_for(
            &live,
            &staging,
            &backup,
            true,
            uncommitted_intent(MIXED, "c"),
        );
        fs::write(work.join("zzz.journal"), serde_json::to_vec(&valid)?)?;
        let before = fragment.load()?;
        assert_eq!(before.fragment, FragmentDocument::default());
        assert_eq!(before.generation, FragmentGeneration::INITIAL);

        // Enumeration surfaces the damage instead of failing the whole scan.
        let entries = pending_installs(&store)?;
        assert_eq!(entries.len(), 2);
        assert!(
            matches!(&entries[0].journal, JournalRead::Corrupt(detail) if detail.contains("aaa-torn")),
            "a torn journal must be reported, not thrown: {:?}",
            entries[0].journal
        );
        assert!(entries[1].pending().is_some());

        let report = recover_interrupted_installs(&store, &fragment)?;
        writeln!(log, "sweep over a torn journal -> {report:#?}")?;
        assert_eq!(
            report.recovered,
            vec![MIXED.to_string()],
            "a torn journal must not block recovery of its neighbours"
        );
        assert!(report.rolled_forward.is_empty());
        assert_eq!(fs::read_to_string(live.join("marker"))?, "previous");
        assert!(!staging.exists());

        // Neither the roll-back nor the quarantine may commit anything: the
        // document AND the generation must be exactly what they were, because a
        // commit of identical content still advances the generation.
        let after = fragment.load()?;
        writeln!(
            log,
            "fragment after the torn-journal sweep: gen={} doc={}",
            after.generation,
            serde_json::to_string(&after.fragment.document)?
        )?;
        assert_eq!(
            after, before,
            "a rolled-back neighbour and a quarantined journal must both commit nothing"
        );

        // The torn journal reached a terminal state: quarantined, reported, and
        // its bytes retained for inspection rather than discarded.
        assert_eq!(report.unresolved.len(), 1);
        let unresolved = &report.unresolved[0];
        assert!(unresolved.quarantined);
        assert!(unresolved.detail.contains("malformed install journal"));
        assert!(
            !torn_path.exists(),
            "the torn journal must stop being enumerated"
        );
        assert_eq!(
            fs::read(&unresolved.path)?,
            torn_bytes,
            "the bytes must be kept"
        );
        assert!(
            pending_installs(&store)?.is_empty(),
            "the quarantined journal must no longer be enumerated"
        );

        // A second sweep is clean: the poison pill is gone for good.
        let again = recover_interrupted_installs(&store, &fragment)?;
        assert_eq!(again, Default::default());
        assert_eq!(
            fragment.load()?,
            before,
            "a sweep that resolves nothing must leave the fragment exactly as it found it"
        );
        Ok(())
    });
}

/// A journal whose bytes cannot be read AT ALL is a distinct terminal state
/// from a torn one: it is reported, deliberately left where it is so a later
/// sweep can retry the transient I/O, and — the half that matters — it commits
/// nothing.
#[test]
fn an_unreadable_journal_is_reported_without_committing_anything() {
    logged("install-recovery-unreadable-journal", |log| {
        let temp = tempfile::tempdir()?;
        let store = temp.path().join("store");
        let work = store.join(".ah-install");
        fs::create_dir_all(&work)?;
        let fragment = FileFragmentStore::new(temp.path().join("config/extras.json"));

        // Seed a committed document so "unchanged" is a real observation rather
        // than the vacuous equality of two empty defaults.
        fragment.commit(
            fragment.load()?.generation,
            &uncommitted_intent("unrelated", "d"),
        )?;
        let before = fragment.load()?;
        assert_eq!(before.generation, FragmentGeneration::INITIAL.next());

        // A DIRECTORY carrying the `.journal` extension: the sweep enumerates
        // it, but reading it fails on every platform, which is exactly the
        // transient-I/O shape `JournalRead::Unreadable` exists for.
        let unreadable = work.join("unreadable.journal");
        fs::create_dir_all(&unreadable)?;
        let entries = pending_installs(&store)?;
        assert_eq!(entries.len(), 1);
        assert!(
            matches!(&entries[0].journal, JournalRead::Unreadable(detail) if detail.contains("unreadable.journal")),
            "an unreadable journal must be reported as unreadable, not guessed at: {:?}",
            entries[0].journal
        );
        assert!(entries[0].pending().is_none());

        let report = recover_interrupted_installs(&store, &fragment)?;
        writeln!(log, "sweep over an unreadable journal -> {report:#?}")?;
        assert!(report.recovered.is_empty());
        assert!(report.rolled_forward.is_empty());
        assert!(
            !report.is_complete(),
            "an unreadable journal must be surfaced, not silently dropped"
        );
        assert_eq!(report.unresolved.len(), 1);
        assert_eq!(report.unresolved[0].path, unreadable);
        assert_eq!(report.unresolved[0].extra, None);
        assert!(
            !report.unresolved[0].quarantined,
            "an unreadable journal must be left in place so a later sweep can retry it"
        );
        assert!(unreadable.is_dir(), "the file must not be moved or removed");

        let after = fragment.load()?;
        writeln!(
            log,
            "fragment after the unreadable-journal sweep: gen={} doc={}",
            after.generation,
            serde_json::to_string(&after.fragment.document)?
        )?;
        assert_eq!(
            after, before,
            "an unresolved journal must commit nothing: neither document nor generation may move"
        );
        Ok(())
    });
}

/// A fragment store whose compare-and-swap never succeeds because the store
/// keeps moving underneath the caller, counting the attempts so the retry can
/// be proved bounded rather than a single shot or an unbounded spin.
struct AlwaysMoving<'a> {
    inner: &'a FileFragmentStore,
    attempts: std::cell::Cell<u32>,
}

impl FragmentStore for AlwaysMoving<'_> {
    fn load(&self) -> Result<LoadedFragment, InstallError> {
        self.inner.load()
    }

    fn commit(
        &self,
        expected: FragmentGeneration,
        _next: &FragmentDocument,
    ) -> Result<(), InstallError> {
        self.attempts.set(self.attempts.get() + 1);
        Err(InstallError::FragmentConflict {
            expected,
            found: expected.next(),
        })
    }
}

/// Roll forward is the only path allowed to commit — and when its commit cannot
/// land, it must still commit NOTHING and leave the journal for an operator
/// rather than reporting the transaction recovered.
#[test]
fn a_roll_forward_that_cannot_commit_leaves_the_journal_unresolved() {
    logged("install-recovery-uncommittable-roll-forward", |log| {
        let temp = tempfile::tempdir()?;
        let store = temp.path().join("store");
        let work = store.join(".ah-install");
        fs::create_dir_all(&work)?;
        let fragment = FileFragmentStore::new(temp.path().join("config/extras.json"));
        fragment.commit(
            fragment.load()?.generation,
            &uncommitted_intent("unrelated", "d"),
        )?;
        let before = fragment.load()?;

        // A journal whose store move provably LANDED: the staging directory is
        // gone and the live tree's sidecar names this transaction's identity,
        // so recovery must attempt a roll forward.
        let live = store.join(MIXED);
        fs::create_dir_all(&live)?;
        mark_installed(&live, RECOVERY_IDENTITY)?;
        let landed = journal_for(
            &live,
            &work.join("landed.staging"),
            &work.join("landed.backup"),
            false,
            uncommitted_intent(MIXED, "b"),
        );
        let landed_path = work.join("landed.journal");
        fs::write(&landed_path, serde_json::to_vec(&landed)?)?;

        // ---- The commit keeps losing its compare-and-swap.
        let moving = AlwaysMoving {
            inner: &fragment,
            attempts: std::cell::Cell::new(0),
        };
        let report = recover_interrupted_installs(&store, &moving)?;
        writeln!(
            log,
            "roll forward against a moving store -> {report:#?} after {} commit attempts",
            moving.attempts.get()
        )?;
        assert!(report.recovered.is_empty());
        assert!(report.rolled_forward.is_empty());
        assert_eq!(report.unresolved.len(), 1);
        assert_eq!(report.unresolved[0].extra.as_deref(), Some(MIXED));
        assert!(!report.unresolved[0].quarantined);
        assert!(
            moving.attempts.get() > 1,
            "the CAS retry must be a bounded loop, not a single shot: {} attempt(s)",
            moving.attempts.get()
        );
        assert!(
            landed_path.is_file(),
            "a journal recovery could not resolve must be retained for an operator"
        );
        assert!(live.is_dir(), "the live tree must not be destroyed");
        assert_eq!(
            fragment.load()?,
            before,
            "a roll forward whose commit never landed must leave the fragment untouched"
        );

        // ---- And the same when the store refuses outright rather than moving.
        let failing = FailingCommit { inner: &fragment };
        let report = recover_interrupted_installs(&store, &failing)?;
        writeln!(log, "roll forward against a refusing store -> {report:#?}")?;
        assert!(report.recovered.is_empty());
        assert!(report.rolled_forward.is_empty());
        assert_eq!(report.unresolved.len(), 1);
        assert!(
            report.unresolved[0].detail.contains("injected fragment commit failure"),
            "the operator must be told why: {}",
            report.unresolved[0].detail
        );
        assert!(landed_path.is_file());
        let after = fragment.load()?;
        writeln!(
            log,
            "fragment after the refused roll forward: gen={} doc={}",
            after.generation,
            serde_json::to_string(&after.fragment.document)?
        )?;
        assert_eq!(
            after, before,
            "a refused roll forward must commit nothing: neither document nor generation may move"
        );
        Ok(())
    });
}

/// A fragment store that reports a pinned, stale generation from `load` while
/// delegating everything else — the durable equivalent of having read the
/// fragment before a concurrent install of a DIFFERENT Extension committed.
struct StaleReader<'a> {
    inner: &'a FileFragmentStore,
    generation: FragmentGeneration,
}

impl FragmentStore for StaleReader<'_> {
    fn load(&self) -> Result<LoadedFragment, InstallError> {
        Ok(LoadedFragment {
            generation: self.generation,
            fragment: self.inner.load()?.fragment,
        })
    }

    fn commit(
        &self,
        expected: FragmentGeneration,
        next: &FragmentDocument,
    ) -> Result<(), InstallError> {
        self.inner.commit(expected, next)
    }
}

/// The fragment half of the transaction must not be a lost update.
///
/// Without a compare-and-swap, two concurrent installs both read generation N,
/// and the second commit erases the first's `installed` / `grants` / `parts`
/// record while its bytes stay in the store — an installed tree with no
/// recorded authority, reached without any crash.
#[test]
fn a_concurrent_fragment_commit_is_refused_instead_of_erasing_another_install() {
    logged("install-generation-cas", |log| {
        let temp = tempfile::tempdir()?;
        let workdir = temp.path().join("work");
        let store = temp.path().join("store");
        fs::create_dir_all(&store)?;
        let publisher = PublisherIdentity::from_seed("figma-labs", [17; 32]);
        let registry = Registry::with_trust_root(
            temp.path().join("market"),
            TrustRoot::empty().with_pinned(publisher.designation(), TrustRootScope::User)?,
        );
        let fragment = FileFragmentStore::new(temp.path().join("config/extras.json"));
        let checks = passing_checks();

        // ---- The bare contract first: commit refuses a stale generation.
        let start = fragment.load()?;
        assert_eq!(start.generation, FragmentGeneration::INITIAL);
        let first = FragmentDocument {
            document: json!({ "extensions": { "a": { "enabled": true } } }),
            enforced: Vec::new(),
        };
        fragment.commit(start.generation, &first)?;
        assert_eq!(
            fragment.load()?.generation,
            FragmentGeneration::INITIAL.next()
        );
        let second = FragmentDocument {
            document: json!({ "extensions": { "b": { "enabled": true } } }),
            enforced: Vec::new(),
        };
        let conflict = fragment.commit(start.generation, &second).unwrap_err();
        writeln!(log, "stale commit -> {conflict}")?;
        assert!(matches!(
            conflict,
            InstallError::FragmentConflict {
                expected: e,
                found: f,
            } if e == FragmentGeneration::INITIAL && f == FragmentGeneration::INITIAL.next()
        ));
        assert_eq!(
            fragment.load()?.fragment,
            first,
            "a refused commit must leave the winner's document untouched"
        );
        // Committing against the CURRENT generation still works, so the guard
        // refuses staleness rather than wedging the store.
        fragment.commit(fragment.load()?.generation, &FragmentDocument::default())?;

        // ---- Now the real transaction, against a stale read.
        let v1 = publish(&workdir, &registry, &publisher, "1.0.0", "v1-note.md")?;
        let envelopes = envelope_map(&v1)?;
        let admin = TrustedGrants::empty(TrustedScope::of(Scope::DbOrg)?);
        let open = RepositoryNarrowing::unrestricted();
        install_verified_extension(InstallRequest {
            artifact: &v1,
            store_root: &store,
            fragment: &fragment,
            owner: &owner_approvals(&envelopes, v1.revision())?,
            admin: &admin,
            repository: &open,
            runtime: &runtime_for(&envelopes),
            checks: &checks,
        })?;
        let committed = fragment.load()?;
        assert_eq!(
            committed.fragment.document["extensions"][MIXED]["installed"]["revision"],
            json!(v1.revision())
        );

        let v2 = publish(&workdir, &registry, &publisher, "2.0.0", "v2-note.md")?;
        let v2_envelopes = envelope_map(&v2)?;
        let stale = StaleReader {
            inner: &fragment,
            generation: FragmentGeneration::INITIAL,
        };
        let refused = install_verified_extension(InstallRequest {
            artifact: &v2,
            store_root: &store,
            fragment: &stale,
            owner: &owner_approvals(&v2_envelopes, v2.revision())?,
            admin: &admin,
            repository: &open,
            runtime: &runtime_for(&v2_envelopes),
            checks: &checks,
        });
        writeln!(log, "install against a stale fragment -> {refused:?}")?;
        assert!(
            matches!(refused, Err(InstallError::FragmentConflict { .. })),
            "a stale install must be refused explicitly"
        );

        // Fail closed: the earlier install's record survives intact, the store
        // is rolled back to it, and no journal or scratch is left behind.
        assert_eq!(
            fragment.load()?,
            committed,
            "a refused install must not erase the other install's grant record"
        );
        let live = store.join(MIXED);
        assert!(live.join("v1-note.md").is_file());
        assert!(
            !live.join("v2-note.md").exists(),
            "the store half must roll back when the fragment half is refused"
        );
        assert!(pending_installs(&store)?.is_empty());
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

/// An administrator ceiling must be expressible so that it does NOT lapse when
/// the Extension is updated, while an owner approval must remain revision-bound.
#[test]
fn an_administrator_ceiling_can_outlive_a_revision_while_an_owner_approval_cannot() {
    logged("admin-ceiling-binding", |log| {
        let revision_a = "a".repeat(64);
        let revision_b = "b".repeat(64);
        let read = CapabilityAccess::new(CapabilityName::ProjectRead, tree("src"))?;
        let write = CapabilityAccess::new(CapabilityName::ProjectWrite, tree("src"))?;
        let requested = envelope(vec![
            request(CapabilityName::ProjectRead, tree("src"), true),
            request(CapabilityName::ProjectWrite, tree("src"), true),
        ]);
        let key = part(PartType::ActiveProxy, "direnv");
        let runtime = RuntimeSupport::none().declare_supporting_all_of(&requested);
        let open = RepositoryNarrowing::unrestricted();
        let owner_at =
            |revision: &str| -> R<TrustedGrants> {
                Ok(
                    TrustedGrants::empty(TrustedScope::of(Scope::User)?).with_grant(
                        PartGrant::new(subject(), revision, requested.requested().iter().cloned())?,
                    ),
                )
            };

        // A ceiling that permits reads only, stated once and bound to no
        // particular revision.
        let ceiling = TrustedGrants::empty(TrustedScope::of(Scope::DbOrg)?)
            .with_grant(PartGrant::ceiling(subject(), [read.clone()]));
        assert_eq!(ceiling.grants()[&key].binding(), &GrantBinding::AnyRevision);
        assert_eq!(ceiling.grants()[&key].revision(), ANY_REVISION);

        for revision in [&revision_a, &revision_b] {
            let resolved = resolve_part(
                &requested,
                revision,
                &owner_at(revision)?,
                &ceiling,
                &open,
                &runtime,
            )?;
            writeln!(log, "ceiling at {revision} -> {resolved:#?}")?;
            assert_eq!(
                resolved.admin_ceiling,
                ApprovalStatus::Active,
                "a revision-independent ceiling must stay in force across an update"
            );
            assert_eq!(resolved.effective.access(), &BTreeSet::from([read.clone()]));
            assert_eq!(
                resolved.state,
                PartGrantState::GrantBlocked,
                "the owner cannot re-approve past the administrator's ceiling"
            );
            assert_eq!(resolved.missing_required, BTreeSet::from([write.clone()]));
        }

        // Control, and the documented semantics of the other binding: a ceiling
        // an administrator bound to ONE revision is a statement about that
        // revision only, so it is inapplicable — and therefore imposes nothing —
        // at any other. EX19 may treat the administrator tier as hard only for
        // records written with the any-revision binding.
        let bound = TrustedGrants::empty(TrustedScope::of(Scope::DbOrg)?)
            .with_grant(PartGrant::new(subject(), &revision_a, [read.clone()])?);
        let at_a = resolve_part(
            &requested,
            &revision_a,
            &owner_at(&revision_a)?,
            &bound,
            &open,
            &runtime,
        )?;
        assert_eq!(at_a.admin_ceiling, ApprovalStatus::Active);
        assert_eq!(at_a.state, PartGrantState::GrantBlocked);
        let at_b = resolve_part(
            &requested,
            &revision_b,
            &owner_at(&revision_b)?,
            &bound,
            &open,
            &runtime,
        )?;
        writeln!(log, "revision-bound ceiling at b -> {at_b:#?}")?;
        assert_eq!(
            at_b.admin_ceiling,
            ApprovalStatus::Inapplicable {
                recorded_revision: revision_a.clone()
            }
        );
        assert_eq!(at_b.state, PartGrantState::Granted);

        // ---- The owner tier may never hold that binding.
        let unbound_owner = TrustedGrants::empty(TrustedScope::of(Scope::User)?)
            .with_grant(PartGrant::ceiling(subject(), [read.clone()]));
        assert_eq!(
            resolve_part(
                &requested,
                &revision_a,
                &unbound_owner,
                &ceiling,
                &open,
                &runtime
            )
            .unwrap_err(),
            GrantError::UnboundApproval {
                role: GrantRole::Owner,
                part: "direnv".to_string()
            },
            "an owner approval that outlived its revision would inherit consent"
        );

        // ---- And the same refusal applies at the parse boundary, while an
        //      administrator layer reads the wildcard back faithfully.
        let mut document = json!({ "extensions": {} });
        let mut enforced = Vec::new();
        ceiling.write_into(&mut document, &mut enforced, "corrections");
        let serialized = serde_json::to_string(&document)?;
        writeln!(log, "persisted ceiling={serialized}")?;
        assert!(
            serialized.contains(&format!("\"revision\":\"{ANY_REVISION}\"")),
            "the ceiling must persist its binding, not a revision it never named"
        );
        let admin_readback = TrustedGrants::from_document(
            &document,
            "corrections",
            TrustedScope::of(Scope::DbOrg)?,
        )?;
        assert_eq!(admin_readback, ceiling);
        assert_eq!(
            TrustedGrants::from_document(&document, "corrections", TrustedScope::of(Scope::User)?)
                .unwrap_err(),
            GrantError::UnboundApproval {
                role: GrantRole::Owner,
                part: "direnv".to_string()
            }
        );
        Ok(())
    });
}

/// SEC-635: the sweep resolves each journal under its Extension's write lock,
/// like every other writer of that name's tree. While another writer holds the
/// lock, the sweep waits and touches nothing; once the lock is free it rolls
/// the interrupted transaction back. A journal whose name is not an Extension
/// name cannot be locked: it is reported unresolved and left for an operator,
/// and no lock file is created for it.
#[test]
fn recovery_resolves_each_journal_under_its_extensions_write_lock() {
    logged("recovery-under-the-write-lock", |log| {
        let temp = tempfile::tempdir()?;
        let store = temp.path().join("store");
        let work = store.join(".ah-install");
        fs::create_dir_all(&work)?;
        let fragment = FileFragmentStore::new(temp.path().join("config/extras.json"));
        // A first install that crashed after its journal, before its rename.
        let staging = work.join("held.staging");
        fs::create_dir_all(&staging)?;
        let held = journal_for(
            &store.join(MIXED),
            &staging,
            &work.join("held.backup"),
            false,
            uncommitted_intent(MIXED, "c"),
        );
        fs::write(work.join("held.journal"), serde_json::to_vec(&held)?)?;

        let locks = store.join(".locks");
        fs::create_dir_all(&locks)?;
        let holder = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(locks.join(format!("{MIXED}.lock")))?;
        fs2::FileExt::lock_exclusive(&holder)?;
        let (done, finished) = std::sync::mpsc::channel();
        let report = std::thread::scope(|scope| -> R<_> {
            let sweeping = scope.spawn(|| {
                let report = recover_interrupted_installs(&store, &fragment);
                let _ = done.send(());
                report
            });
            let waited = finished.recv_timeout(std::time::Duration::from_millis(500)).is_err();
            writeln!(log, "the sweep waited for the write lock: {waited}")?;
            assert!(
                waited,
                "the sweep resolved a journal whose write lock another writer held"
            );
            assert!(
                staging.exists(),
                "nothing was touched while the lock was held"
            );
            assert!(work.join("held.journal").exists());
            fs2::FileExt::unlock(&holder)?;
            Ok(sweeping.join().expect("the sweep thread")?)
        })?;
        writeln!(log, "after the lock: {report:?}")?;
        assert_eq!(report.recovered, vec![MIXED.to_string()]);
        assert!(!staging.exists());
        assert!(pending_installs(&store)?.is_empty());

        let crafted = journal_named(
            "../escape",
            &store.join("escape"),
            &work.join("crafted.staging"),
            &work.join("crafted.backup"),
            false,
            uncommitted_intent("escape", "d"),
        );
        fs::write(work.join("crafted.journal"), serde_json::to_vec(&crafted)?)?;
        let report = recover_interrupted_installs(&store, &fragment)?;
        writeln!(log, "crafted name: {report:?}")?;
        assert!(report.recovered.is_empty());
        assert_eq!(report.unresolved.len(), 1, "{report:?}");
        assert!(
            report.unresolved[0].detail.contains("is not an Extension name"),
            "{:?}",
            report.unresolved
        );
        assert!(
            work.join("crafted.journal").exists(),
            "the journal is left for an operator"
        );
        assert!(
            !store.join("escape.lock").exists(),
            "no lock file outside the lock directory"
        );
        Ok(())
    });
}
