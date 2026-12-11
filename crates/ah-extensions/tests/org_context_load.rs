// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `OrgContext::load`: the workspace's `.ah/org/org.toml` decides who holds
//! which grant. Only a workspace without that document falls back to the
//! unrestricted solo-developer context. `specs/Organizational-Context.md`,
//! "Scaling Model", says "Solo developer (default). No `.ah/org/` directory.
//! The workspace's developer implicitly holds every grant" and "A person's
//! authority derives solely from `org.toml`".
//!
//! The outward Marketplace publish gate reads `publication.approve` through
//! this loader: `ah extensions publish` and the REST publish handler both call
//! `OrgContext::load(&repo_root)`. A loader that answered "solo" for a
//! workspace that has an org document would hand every requester every grant.

mod support;

use std::io::Write;
use std::path::Path;

use ah_extensions::OrgContext;
use support::logged;

/// A minimal org: a product-owner who holds `publication.approve` directly,
/// and a contributor who does not.
const ORG_TOML: &str = r#"
[[roles]]
id = "product-owner"
grants = ["task.create", "publication.approve"]

[[roles]]
id = "contributor"
grants = ["task.create", "task.steer"]

[[people]]
id = "maria"
roles = ["product-owner"]

[[people]]
id = "sam"
roles = ["contributor"]
"#;

/// Write `text` as the workspace's `.ah/org/org.toml`.
fn write_org_toml(workspace: &Path, text: &str) {
    let org_dir = workspace.join(".ah/org");
    std::fs::create_dir_all(&org_dir).expect("create .ah/org");
    std::fs::write(org_dir.join("org.toml"), text).expect("write org.toml");
}

/// A workspace with no `.ah/org/` resolves to the solo-developer context, in
/// which every grant is held. `load` succeeds instead of failing on the absent
/// document.
///
/// Kills `crates/ah-extensions/src/org.rs:62:12: delete ! in OrgContext::load`.
/// That mutant reads the absent `org.toml` and returns an error.
#[test]
fn load_without_an_org_document_resolves_to_the_unrestricted_solo_context() {
    logged("org-load-solo", |log| {
        let workspace = tempfile::tempdir()?;

        let org = OrgContext::load(workspace.path()).map_err(|error| {
            format!(
                "a workspace without .ah/org/ must resolve to the solo context, not an error: \
                 {error:#}"
            )
        })?;
        writeln!(log, "solo context: {org:?}")?;

        assert!(
            org.has_grant("anyone", "publication.approve"),
            "the solo developer holds publication.approve"
        );
        assert!(
            org.has_grant("anyone", "org.change"),
            "the solo developer holds every grant"
        );
        Ok(())
    });
}

/// A workspace whose `.ah/org/org.toml` exists is governed by that document.
/// A contributor, and a person the document does not list, are denied
/// `publication.approve`, and the role bindings come from the file.
///
/// Kills `crates/ah-extensions/src/org.rs:62:12: delete ! in OrgContext::load`.
/// That mutant returns the unrestricted solo context exactly when the document
/// exists, so the contributor would hold `publication.approve`.
#[test]
fn load_with_an_org_document_is_governed_by_it_not_by_the_solo_default() {
    logged("org-load-document", |log| {
        let workspace = tempfile::tempdir()?;
        write_org_toml(workspace.path(), ORG_TOML);

        let org = OrgContext::load(workspace.path())
            .map_err(|error| format!("a well-formed org.toml loads: {error:#}"))?;
        writeln!(log, "org context: {org:?}")?;

        assert!(
            !org.has_grant("sam", "publication.approve"),
            "a contributor in org.toml must not hold publication.approve: a present org document \
             must never be replaced by the unrestricted solo context"
        );
        assert!(
            !org.has_grant("nobody", "publication.approve"),
            "a person whom org.toml does not list holds no grant"
        );
        // Positive control: the document really is in force, not an empty context.
        assert!(
            org.has_grant("maria", "publication.approve"),
            "the product-owner in org.toml holds publication.approve"
        );
        assert_eq!(
            org.roles_of("sam"),
            vec!["contributor".to_string()],
            "role bindings are read from org.toml"
        );
        Ok(())
    });
}

/// A `.ah/org/org.toml` that does not parse is refused (fail-closed). It is
/// never treated as the solo context, which holds every grant. The CLI and
/// REST publish paths propagate this error, so a broken org document blocks
/// an outward publish instead of authorizing it.
///
/// Kills `crates/ah-extensions/src/org.rs:62:12: delete ! in OrgContext::load`.
/// That mutant returns the solo context whenever the document exists, without
/// parsing it.
#[test]
fn load_refuses_a_malformed_org_document_instead_of_granting_everything() {
    logged("org-load-malformed", |log| {
        let workspace = tempfile::tempdir()?;
        // `roles` must be an array of tables; a string is a type error.
        write_org_toml(workspace.path(), "roles = \"founder\"\n");

        let error = OrgContext::load(workspace.path())
            .expect_err("a malformed org.toml must be refused, not treated as the solo context");
        let rendered = format!("{error:#}");
        writeln!(log, "refusal: {rendered}")?;
        assert!(
            rendered.contains("org.toml"),
            "the refusal names the org document: {rendered}"
        );
        Ok(())
    });
}
