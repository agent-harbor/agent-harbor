// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Public-library tests; no mock installer or runtime-enforcement claims.

mod support;

use std::io::Write;

use ah_extras::capability::*;
use serde_json::json;
use support::logged;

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
