// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX0 verification tests for the Extension manifest parser, the add-from-file
//! primitive, and the effective-set resolver.

use std::path::PathBuf;

use ah_domain_types::McpTransportType;
use ah_extensions::{
    CredentialKind, Extension, ExtensionError, ExtensionRef, InjectTarget, load_extension, resolve,
};

/// Absolute path to the `figma-wireframing` fixture directory.
fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/figma-wireframing")
}

/// Read the fixture's `extra.toml` text.
fn fixture_manifest() -> String {
    std::fs::read_to_string(fixture_dir().join("extra.toml")).expect("read fixture extra.toml")
}

/// A well-formed `extra.toml` (the figma-wireframing fixture) parses into the
/// typed model; unknown fields AND unregistered credential kinds are rejected
/// with a clear error.
#[test]
fn verify_extra_manifest_parses_and_validates() {
    // --- Happy path: the fixture manifest parses into the typed model. ---
    let extra = Extension::from_str(&fixture_manifest()).expect("fixture manifest parses");
    let manifest = &extra.manifest;

    assert_eq!(manifest.name, "figma-wireframing");
    assert_eq!(manifest.version, "1.0.0");
    assert_eq!(
        manifest.description,
        "Wireframe websites in Figma from a Website-IA."
    );

    // Skill payload reference.
    assert_eq!(manifest.skills.len(), 1);
    assert_eq!(manifest.skills[0].path, "skills/figma-wireframing.md");

    // MCP server: figma http server, transport reused from ah-domain-types.
    assert_eq!(manifest.mcp_servers.len(), 1);
    let figma = &manifest.mcp_servers[0];
    assert_eq!(figma.name, "figma");
    assert_eq!(figma.transport_type, McpTransportType::Http);
    assert_eq!(figma.url.as_deref(), Some("https://mcp.figma.com/mcp"));
    assert!(figma.command.is_none());

    // Credential: figma-pat bearer_token injected as env FIGMA_API_KEY.
    assert_eq!(manifest.credentials.len(), 1);
    let cred = &manifest.credentials[0];
    assert_eq!(cred.name, "figma-pat");
    assert_eq!(cred.kind, CredentialKind::BearerToken);
    assert_eq!(cred.scopes, vec!["file_content:read".to_string()]);
    assert_eq!(
        cred.inject_as,
        InjectTarget::Env("FIGMA_API_KEY".to_string())
    );

    // [requires] facets.
    assert!(manifest.requires.mcp);
    assert!(manifest.requires.skills);
    assert!(!manifest.requires.plugins);

    // Content-addressing + version identity for provenance.
    assert_eq!(
        extra.content_address().len(),
        64,
        "blake3 hex digest is 64 chars"
    );
    assert!(extra.content_address().bytes().all(|b| b.is_ascii_hexdigit()));
    let identity = extra.version_identity();
    assert_eq!(identity.name, "figma-wireframing");
    assert_eq!(identity.version, "1.0.0");
    assert_eq!(
        identity.to_string(),
        format!("figma-wireframing@1.0.0+blake3:{}", extra.content_address())
    );

    // --- Rejection path 1: an unknown field is rejected (deny_unknown_fields). ---
    let unknown_field = r#"
name = "bad"
version = "1.0.0"
description = "has an unknown field"
bogus_field = "nope"
"#;
    let err = Extension::from_str(unknown_field).expect_err("unknown field must be rejected");
    let msg = err.to_string();
    assert!(
        msg.contains("bogus_field") || msg.contains("unknown field"),
        "expected an unknown-field diagnostic, got: {msg}"
    );
    assert!(matches!(err, ExtensionError::Parse(_)));

    // --- Rejection path 2: an unregistered credential kind is rejected. ---
    let bad_kind = r#"
name = "bad-kind"
version = "1.0.0"
description = "unregistered credential kind"

[[credentials]]
name = "mystery"
kind = "totp_seed"
inject_as = { env = "MYSTERY" }
"#;
    let err =
        Extension::from_str(bad_kind).expect_err("unregistered credential kind must be rejected");
    let msg = err.to_string();
    assert!(
        msg.contains("unknown variant") || msg.contains("totp_seed"),
        "expected an unknown-credential-kind diagnostic, got: {msg}"
    );

    // Sanity: each registered credential kind is accepted.
    for kind in ["api_key", "oauth_subscription", "bearer_token"] {
        let good = format!(
            r#"
name = "ok"
version = "1.0.0"
description = "registered kind"

[[credentials]]
name = "c"
kind = "{kind}"
inject_as = {{ env = "TOKEN" }}
"#
        );
        Extension::from_str(&good).unwrap_or_else(|e| panic!("kind {kind} must parse: {e}"));
    }

    // --- Rejection path 3: a `file` inject target that escapes the sandbox. ---
    // The launch-time File injector writes under the isolated home; a manifest
    // must not declare a target that traverses out of the sandbox (a `..`
    // component or an absolute path). These are rejected at parse time.
    for bad_path in ["../../etc/evil", "/etc/passwd", "a/../../escape"] {
        let escaping = format!(
            "name = \"escaping-file-cred\"\nversion = \"1.0.0\"\n\
             description = \"file inject target escaping the sandbox\"\n\n\
             [[credentials]]\nname = \"leak\"\nkind = \"api_key\"\n\
             inject_as = {{ file = \"{bad_path}\" }}\n"
        );
        let err = Extension::from_str(&escaping).expect_err(&format!(
            "escaping file target '{bad_path}' must be rejected"
        ));
        assert!(
            matches!(err, ExtensionError::Validation(_)),
            "escaping file target '{bad_path}' must be a validation error, got: {err}"
        );
    }

    // Sanity: a well-formed sandbox-relative `file` target is accepted.
    let ok_file = r#"
name = "ok-file-cred"
version = "1.0.0"
description = "sandbox-relative file target"

[[credentials]]
name = "c"
kind = "api_key"
inject_as = { file = "secrets/token" }
"#;
    Extension::from_str(ok_file).expect("a sandbox-relative file target must parse");
}

/// `load_extension(path)` reads the fixture directory's `extra.toml` + payload into
/// the typed model, and the resolver deduplicates/orders the effective set and
/// reports an MCP-name conflict and a credential-injection conflict instead of
/// silently merging.
#[test]
fn verify_add_extra_from_local_directory() {
    // --- Add-from-file: read extra.toml + payload from the local directory. ---
    let extra = load_extension(fixture_dir()).expect("load_extension reads the fixture directory");
    assert_eq!(extra.name(), "figma-wireframing");
    assert_eq!(extra.manifest.skills[0].path, "skills/figma-wireframing.md");

    // The payload is folded into the content address: loading from the
    // directory (manifest + skill file) differs from hashing the manifest
    // alone, proving the payload was actually read.
    let manifest_only = Extension::from_str(&fixture_manifest()).expect("parse manifest only");
    assert_ne!(
        extra.content_address(),
        manifest_only.content_address(),
        "load_extension must fold payload into the content address"
    );

    // A typed reference parser for `name[@version]`.
    let bare: ExtensionRef = "figma-wireframing".parse().expect("bare ref parses");
    assert_eq!(bare, ExtensionRef::new("figma-wireframing", None));
    let pinned: ExtensionRef = "figma-wireframing@1.0.0".parse().expect("pinned ref parses");
    assert_eq!(
        pinned,
        ExtensionRef::new("figma-wireframing", Some("1.0.0".to_string()))
    );
    assert!("".parse::<ExtensionRef>().is_err(), "empty ref is rejected");
    assert!(
        "name@".parse::<ExtensionRef>().is_err(),
        "empty version is rejected"
    );

    // --- Dedup + order: the same Extension referenced twice collapses to one. ---
    let effective = resolve(vec![extra.clone(), extra.clone()]).expect("dedup resolves");
    assert_eq!(effective.len(), 1, "identical Extensions are deduplicated");
    assert_eq!(effective.extras[0].name(), "figma-wireframing");

    // --- MCP-name conflict: a second Extension redeclaring MCP server "figma". ---
    let mcp_clash = Extension::from_str(
        r#"
name = "figma-alt"
version = "2.0.0"
description = "collides on the figma mcp server name"

[[mcp_servers]]
name = "figma"
type = "http"
url = "https://example.com/figma"
"#,
    )
    .expect("mcp-clash extra parses");
    let err = resolve(vec![extra.clone(), mcp_clash]).expect_err("mcp conflict is reported");
    match err {
        ExtensionError::McpServerConflict {
            server,
            first,
            second,
        } => {
            assert_eq!(server, "figma");
            assert_eq!(first, "figma-wireframing");
            assert_eq!(second, "figma-alt");
        }
        other => panic!("expected McpServerConflict, got: {other}"),
    }

    // --- Credential-injection conflict: a second Extension injecting env FIGMA_API_KEY. ---
    let inject_clash = Extension::from_str(
        r#"
name = "figma-token-clone"
version = "1.0.0"
description = "collides on the credential injection target"

[[credentials]]
name = "other-pat"
kind = "api_key"
inject_as = { env = "FIGMA_API_KEY" }
"#,
    )
    .expect("inject-clash extra parses");
    let err =
        resolve(vec![extra.clone(), inject_clash]).expect_err("injection conflict is reported");
    match err {
        ExtensionError::CredentialInjectionConflict {
            target,
            first,
            second,
        } => {
            assert_eq!(target, "env:FIGMA_API_KEY");
            assert_eq!(first, "figma-wireframing");
            assert_eq!(second, "figma-token-clone");
        }
        other => panic!("expected CredentialInjectionConflict, got: {other}"),
    }

    // --- A missing payload path is rejected by load_extension. ---
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        tmp.path().join("extra.toml"),
        r#"
name = "broken"
version = "1.0.0"
description = "references a payload that does not exist"

[[skills]]
path = "skills/missing.md"
"#,
    )
    .expect("write broken manifest");
    let err = load_extension(tmp.path()).expect_err("missing payload is rejected");
    assert!(
        matches!(err, ExtensionError::MissingPayload { .. }),
        "expected MissingPayload, got: {err}"
    );
}

/// Privilege classification for the monotonic policy floor (EX3): an Extension is
/// privileged iff it carries a credential, an MCP server, or a plugin; a
/// skills-only Extension is non-privileged / repo-appropriate.
#[test]
fn verify_extra_privilege_classification() {
    // The figma-wireframing fixture carries both a credential and an MCP server
    // → privileged.
    let figma = Extension::from_str(&fixture_manifest()).expect("parse figma fixture");
    assert!(
        figma.is_privileged(),
        "an Extension carrying a credential + MCP server must be privileged"
    );

    // A skills-only Extension is non-privileged (repo-appropriate).
    let skills_only = Extension::from_str(
        r#"
name = "repo-skill"
version = "1.0.0"
description = "a skill-only, repo-appropriate extra"

[[skills]]
path = "skills/repo-skill.md"
"#,
    )
    .expect("parse skills-only extra");
    assert!(
        !skills_only.is_privileged(),
        "a skills-only Extension must be non-privileged"
    );

    // A credential-only Extension is privileged (secret access).
    let cred_only = Extension::from_str(
        r#"
name = "cred-only"
version = "1.0.0"
description = "carries only a credential"

[[credentials]]
name = "some-pat"
kind = "bearer_token"
inject_as = { env = "SOME_PAT" }
"#,
    )
    .expect("parse cred-only extra");
    assert!(
        cred_only.is_privileged(),
        "a credential-bearing Extension must be privileged"
    );

    // An MCP-only Extension is privileged (unsandboxed server).
    let mcp_only = Extension::from_str(
        r#"
name = "mcp-only"
version = "1.0.0"
description = "carries only an mcp server"

[[mcp_servers]]
name = "svc"
type = "http"
url = "https://example.com/mcp"
"#,
    )
    .expect("parse mcp-only extra");
    assert!(
        mcp_only.is_privileged(),
        "an MCP-server-bearing Extension must be privileged"
    );
}
