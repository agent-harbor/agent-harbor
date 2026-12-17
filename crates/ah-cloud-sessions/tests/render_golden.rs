// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CENV-M3 verification (`milestones/2026-12-15-Cloud-Environments.milestones.org`):
//!
//! * `render_golden_per_service`: one declaration renders to the checked-in
//!   golden artifacts of each of the five services, and a changed
//!   declaration value changes only the artifacts that carry it;
//! * `render_refuses_a_secret_value`: a declaration holding a value under a
//!   secret name is refused naming the key.
//!
//! Regenerate the golden tree with `AH_UPDATE_GOLDEN=1` and review the diff.
//! On a mismatch the actual rendering is written under the test's log
//! directory, whose path the failure prints.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ah_cloud_sessions::render::MANIFEST_FILE;
use ah_cloud_sessions::{
    Declaration, DeclarationError, RenderedEnvironment, ServiceId, render, resolve_access,
};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn fixture_text() -> String {
    std::fs::read_to_string(crate_dir().join("tests/fixtures/cloud-environments.toml"))
        .expect("the fixture declaration is checked in")
}

fn render_all(text: &str) -> BTreeMap<ServiceId, RenderedEnvironment> {
    let decl = Declaration::parse(text).expect("the fixture declaration parses");
    let env = decl.environment("reprobuild").unwrap();
    let family = decl.family_of(env);
    ServiceId::ALL
        .into_iter()
        .map(|service| {
            let access = resolve_access(env, family, service, &crate_dir()).unwrap();
            (service, render(service, env, &access).unwrap())
        })
        .collect()
}

/// Every file under `dir`, by path relative to it.
fn read_tree(dir: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                out.insert(rel, std::fs::read_to_string(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

/// A unique log directory for this test's output (AGENTS.md § Test writing
/// guidelines).
fn log_dir(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ah-cloud-sessions-{test}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn render_golden_per_service() {
    let rendered = render_all(&fixture_text());
    let golden_root = crate_dir().join("tests/golden");
    let update = std::env::var_os("AH_UPDATE_GOLDEN").is_some();
    let logs = log_dir("render_golden_per_service");
    let mut mismatches = Vec::new();

    for (service, env) in &rendered {
        let golden = golden_root.join(service.as_str());
        if update {
            let _ = std::fs::remove_dir_all(&golden);
            env.write_to_dir(&golden).unwrap();
        }
        let actual_dir = logs.join(service.as_str());
        env.write_to_dir(&actual_dir).unwrap();
        let actual = read_tree(&actual_dir);
        let expected = read_tree(&golden);
        // Anti-vacuity: each service's golden tree holds the manifest and at
        // least one artifact, so an empty golden directory cannot pass.
        assert!(
            expected.contains_key(MANIFEST_FILE) && expected.len() >= 2,
            "{service}: golden tree {} is empty or has no manifest",
            golden.display()
        );
        if actual != expected {
            mismatches.push(format!(
                "{service}: rendered {} differs from golden {}",
                actual_dir.display(),
                golden.display()
            ));
        }
    }
    assert!(
        mismatches.is_empty(),
        "golden mismatch (regenerate with AH_UPDATE_GOLDEN=1 after review):\n{}",
        mismatches.join("\n")
    );

    // Every service's manifest carries the digest of its own rendering.
    for (service, env) in &rendered {
        let manifest: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(golden_root.join(service.as_str()).join(MANIFEST_FILE))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(manifest["digest"], env.digest(), "{service}");
    }
}

/// The artifact paths whose content differs between two renderings of one
/// service.
fn changed_artifacts(a: &RenderedEnvironment, b: &RenderedEnvironment) -> BTreeSet<String> {
    a.artifacts
        .keys()
        .chain(b.artifacts.keys())
        .filter(|path| {
            a.artifacts.get(*path).map(|x| &x.content) != b.artifacts.get(*path).map(|x| &x.content)
        })
        .cloned()
        .collect()
}

/// Render the fixture with `from` replaced by `to` and check, per service,
/// exactly which artifacts changed and that the digest moved with them.
fn assert_change_locality(from: &str, to: &str, expected: &[(ServiceId, &[&str])]) {
    let base_text = fixture_text();
    assert!(base_text.contains(from), "the fixture holds {from:?}");
    let base = render_all(&base_text);
    let changed = render_all(&base_text.replace(from, to));
    for (service, paths) in expected {
        let got = changed_artifacts(&base[service], &changed[service]);
        let want: BTreeSet<String> = paths.iter().map(|p| p.to_string()).collect();
        assert_eq!(got, want, "{service}: changing {from:?} to {to:?}");
        if !paths.is_empty() {
            assert_ne!(
                base[service].digest(),
                changed[service].digest(),
                "{service}: the digest must change with {from:?}"
            );
        }
    }
}

#[test]
fn render_changed_value_changes_only_its_artifacts() {
    use ServiceId::*;
    // on-start lives in the per-session place of each service.
    assert_change_locality(
        "on-start = [\"repro hooks ensure --vcs\"]",
        "on-start = [\"repro hooks ensure --vcs\", \"just warm\"]",
        &[
            (Claude, &["settings/session-start.sh"]),
            (Codex, &["settings/install-script.sh"]),
            (Cursor, &[".cursor/environment.json"]),
            (Copilot, &[".github/workflows/copilot-setup-steps.yml"]),
            (Antigravity, &["settings/env-setup.sh"]),
        ],
    );
    // The network hosts are carried by the environment settings, never by a
    // setup script.
    assert_change_locality(
        "hosts = [\"devshells.example.com\"]",
        "hosts = [\"devshells.example.com\", \"cache.example.org\"]",
        &[
            (Claude, &["settings/environment.json"]),
            (Codex, &["settings/environment-config.json"]),
            (Cursor, &[]),
            (
                Copilot,
                &["settings/COPILOT_AGENT_FIREWALL_ALLOW_LIST_ADDITIONS"],
            ),
            (Antigravity, &["settings/project.json"]),
        ],
    );
    // The selection is carried by the setup text only.
    assert_change_locality(
        "selector = \"reprobuild\"",
        "selector = \"reprobuild-core\"",
        &[
            (Claude, &["settings/setup.sh"]),
            (Codex, &["settings/install-script.sh"]),
            (Cursor, &[".cursor/ah-setup.sh"]),
            (Copilot, &[".github/workflows/copilot-setup-steps.yml"]),
            (Antigravity, &["settings/env-setup.sh"]),
        ],
    );
    // A service's own name changes only that service, and leaves every
    // other service's digest (and so its binding) untouched.
    assert_change_locality(
        "name = \"ah-reprobuild\"",
        "name = \"ah-reprobuild-2\"",
        &[
            (Claude, &["settings/environment.json"]),
            (Codex, &[]),
            (Cursor, &[]),
            (Copilot, &[]),
            (Antigravity, &[]),
        ],
    );
    let base = render_all(&fixture_text());
    let renamed =
        render_all(&fixture_text().replace("name = \"ah-reprobuild\"", "name = \"ah-x\""));
    for service in [Codex, Cursor, Copilot, Antigravity] {
        assert_eq!(
            base[&service].digest(),
            renamed[&service].digest(),
            "{service}"
        );
    }
}

#[test]
fn rendered_artifacts_never_hold_a_credential() {
    for (service, env) in render_all(&fixture_text()) {
        for (path, artifact) in &env.artifacts {
            assert!(
                !ah_domain_types::secret_patterns::contains_secret(&artifact.content),
                "{service}: {path} holds a credential"
            );
            // The credential is read by name; it is never assigned a literal.
            assert!(
                !artifact.content.contains("ARTIFACT_READER="),
                "{service}: {path} assigns the credential"
            );
        }
    }
}

#[test]
fn copilot_workflow_is_valid_yaml_with_the_required_job() {
    let rendered = render_all(&fixture_text());
    let workflow =
        &rendered[&ServiceId::Copilot].artifacts[".github/workflows/copilot-setup-steps.yml"];
    let doc: serde_yaml::Value = serde_yaml::from_str(&workflow.content).expect("valid YAML");
    let job = &doc["jobs"]["copilot-setup-steps"];
    assert_eq!(job["runs-on"], serde_yaml::Value::from("ubuntu-latest"));
    let steps = job["steps"].as_sequence().unwrap();
    let restore = &steps[1];
    assert_eq!(
        restore["env"]["ARTIFACT_READER"],
        serde_yaml::Value::from("${{ secrets.ARTIFACT_READER }}")
    );
    let script = restore["run"].as_str().unwrap();
    assert!(script.starts_with("set -euo pipefail\n"), "{script}");
    assert!(script.contains("REPRO_BUNDLE_STRICT=1 bash"), "{script}");
}

#[test]
fn rendered_setup_scripts_parse_as_bash() {
    let Ok(bash) = which_bash() else {
        // bash is in every dev shell; a host without it cannot run setup
        // scripts either.
        panic!("bash is required to check the rendered setup scripts");
    };
    let logs = log_dir("rendered_setup_scripts_parse_as_bash");
    for (service, env) in render_all(&fixture_text()) {
        for (path, artifact) in &env.artifacts {
            if !path.ends_with(".sh") {
                continue;
            }
            let file = logs.join(format!("{service}-{}", path.replace('/', "_")));
            std::fs::write(&file, &artifact.content).unwrap();
            let status = std::process::Command::new(&bash).arg("-n").arg(&file).status().unwrap();
            assert!(
                status.success(),
                "{service}: {path} ({}) is not valid bash",
                file.display()
            );
        }
    }
}

fn which_bash() -> Result<PathBuf, ()> {
    std::env::var_os("PATH")
        .and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|dir| dir.join("bash"))
                .find(|candidate| candidate.is_file())
        })
        .ok_or(())
}

#[test]
fn render_refuses_a_secret_value() {
    let base = fixture_text();
    let cases: [(&str, &str, &str); 5] = [
        // A value under a declared secret name, in a service table.
        (
            "antigravity = { project = \"reprobuild\" }",
            "antigravity = { project = \"reprobuild\", ARTIFACT_READER = \"x\" }",
            "environment.reprobuild.services.antigravity.ARTIFACT_READER",
        ),
        // `secrets` written as a table assigns values.
        (
            "secrets = [\"ARTIFACT_READER\"]",
            "secrets = { ARTIFACT_READER = \"value\" }",
            "environment.reprobuild.secrets.ARTIFACT_READER",
        ),
        // A key named after a credential.
        (
            "access = { shipped = \"github-release\", app-id = 1234567, installation-id = 76543210 }",
            "access = { shipped = \"github-release\", app-id = 1234567, installation-id = 76543210, token = \"abc\" }",
            "family.devshell-reprobuild.access.token",
        ),
        // A credential-shaped value under an innocuous key.
        (
            "on-start = [\"repro hooks ensure --vcs\"]",
            "on-start = [\"curl -H 'x: ghp_0123456789abcdefghijABCDEFGHIJ0123' x\"]",
            "environment.reprobuild.on-start[0]",
        ),
        // A PEM block.
        (
            "project = \"reprobuild\" }",
            "project = \"reprobuild\" }\nkey-file = \"-----BEGIN RSA PRIVATE KEY-----\\nMIIBOgIBAAJBAKj34GkxFhD90vcNLYLInFEX6Ppy1tPf9Cnzj4p4WGeKLs1Pt8Qu\\n-----END RSA PRIVATE KEY-----\"",
            "environment.reprobuild.services.key-file",
        ),
    ];
    for (from, to, key) in cases {
        assert!(base.contains(from), "fixture holds {from:?}");
        let text = base.replacen(from, to, 1);
        match Declaration::parse(&text) {
            Err(DeclarationError::SecretValue { key: got, .. }) => {
                assert_eq!(got, key, "refusal names the key");
                let message = Declaration::parse(&text).unwrap_err().to_string();
                assert!(message.contains(key), "{message}");
                assert!(
                    !message.contains("ghp_0123"),
                    "the message never repeats the value"
                );
            }
            other => panic!("{to:?}: expected a secret refusal naming {key}, got {other:?}"),
        }
    }
    // Negative control: the unmodified fixture is accepted.
    Declaration::parse(&base).expect("the fixture names its secret and holds no value");
}
