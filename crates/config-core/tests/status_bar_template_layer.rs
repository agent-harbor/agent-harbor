// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The status row's templates and their priorities are validated when a
//! configuration layer loads, so `ah config` (and every command that resolves
//! configuration) reports a rejected template with its key and the file it
//! came from (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ8, § Configuration;
//! `specs/Configuration.md` §"A layer that does not load").
//!
//! No mocks: real TOML files through the real loader.

use config_core::{LayerFault, LayerLoadErrorKind, Scope, load_all, paths::Paths};

fn user_scope_only(path: &std::path::Path) -> Paths {
    Paths {
        system: path.parent().expect("parent").join("nonexistent-system.toml"),
        user: path.to_path_buf(),
        repo: None,
        repo_user: None,
        cli_config: None,
    }
}

fn write(dir: &std::path::Path, contents: &str) -> std::path::PathBuf {
    let path = dir.join("config.toml");
    std::fs::write(&path, contents).expect("write config");
    path
}

/// Valid templates, per-view templates and priorities load and resolve.
#[test]
fn valid_templates_and_priorities_load() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = write(
        tmp.path(),
        "[tui.status-bar]\n\
         template = \"{halts} {cost} {cost-rate} {spacer} {context} {leader}\"\n\
         template-activity = \"{cost:80} {spacer} {context} {repo-stats.ci:7} {cost}\"\n\
         template-native-live = \"\"\n",
    );
    let resolved = load_all(&user_scope_only(&path), None).expect("resolve");
    assert!(
        resolved.layer_errors.is_empty(),
        "{:?}",
        resolved.layer_errors
    );
    let section = &resolved.json["tui"]["status-bar"];
    assert_eq!(
        section["template-activity"],
        "{cost:80} {spacer} {context} {repo-stats.ci:7} {cost}"
    );
}

/// A template naming an unknown widget, a third `{spacer}`, text outside
/// braces, a priority on `{spacer}` or out of 0 to 99, or a value of the
/// wrong type
/// makes the layer report the key, the file and (for a name) the widget.
#[test]
fn a_rejected_template_is_reported_with_its_key_file_and_widget() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cases: &[(&str, &str, &str)] = &[
        (
            "template = \"{halts} {bogus} {spacer} {context}\"",
            "tui.status-bar.template",
            "unknown widget `{bogus}`",
        ),
        (
            "template-post-record = \"{spacer} {halts} {spacer} {context} {spacer}\"",
            "tui.status-bar.template-post-record",
            "`{spacer}` appears more than twice",
        ),
        (
            // Text belongs to the entry before it (SVSB-AREQ20): text with
            // none before it is a fault.
            "template-native-live = \"then {halts} {context}\"",
            "tui.status-bar.template-native-live",
            "text `then` has no widget before it",
        ),
        // A widget's priority (SVSB-AREQ15), 0 to 99, never on `{spacer}`.
        (
            "template = \"{cost:100} {spacer} {context}\"",
            "tui.status-bar.template",
            "the priority of `{cost:100}` is not an integer from 0 to 99",
        ),
        (
            "template-activity = \"{cost} {spacer:3} {context}\"",
            "tui.status-bar.template-activity",
            "`{spacer}` takes no priority",
        ),
        // A value of the wrong type is the schema's: the nullable `[tui]`
        // table reports its enclosing path.
        ("template = 3", "tui", ""),
    ];
    for (line, key, problem) in cases {
        let path = write(tmp.path(), &format!("[tui.status-bar]\n{line}\n"));
        let resolved = load_all(&user_scope_only(&path), None).expect("lenient policy resolves");
        let error = resolved
            .layer_errors
            .first()
            .unwrap_or_else(|| panic!("{line}: the layer is reported"));
        assert_eq!(error.kind, LayerLoadErrorKind::Invalid, "{line}");
        assert_eq!(error.scope, Scope::User, "{line}");
        assert_eq!(error.path, path, "{line}");
        assert!(
            error.faults.iter().any(|fault| matches!(
                fault,
                LayerFault::Key { key: k, problem: p } if k.starts_with(key) && p.contains(problem)
            )),
            "{line}: {:?}",
            error.faults
        );
        let rendered = error.to_string();
        assert!(rendered.contains(&path.display().to_string()), "{rendered}");
    }
}

/// M16 (SVSB-AREQ15, the operator's decision of 2026-12-02): `tiers` and
/// `drop-order` are not keys any more. Either one, whatever its value, is a
/// fault of the layer that names the replacement, priorities in the template,
/// and the layer is not also reported as having an unexpected key.
#[test]
fn m16_tiers_and_drop_order_are_faults_naming_the_replacement() {
    let tmp = tempfile::tempdir().expect("tempdir");
    for (line, key) in [
        ("tiers = { tools = 2 }", "tui.status-bar.tiers"),
        ("drop-order = [\"cost\"]", "tui.status-bar.drop-order"),
        ("tiers = 7", "tui.status-bar.tiers"),
    ] {
        let path = write(
            tmp.path(),
            &format!("[tui.status-bar]\ntemplate = \"{{cost}} {{spacer}} {{context}}\"\n{line}\n"),
        );
        let resolved = load_all(&user_scope_only(&path), None).expect("lenient policy resolves");
        let error = resolved
            .layer_errors
            .first()
            .unwrap_or_else(|| panic!("{line}: the layer is reported"));
        assert_eq!(error.path, path, "{line}");
        assert_eq!(
            error.faults,
            vec![LayerFault::Key {
                key: key.to_string(),
                problem: format!(
                    "{key} is no longer read: give each widget a priority in the template \
                     instead, e.g. {{tools:10}} (a higher priority is kept longer)"
                ),
            }],
            "{line}: one fault, naming the replacement"
        );
        assert!(
            error.to_string().contains("a priority in the template"),
            "{error}"
        );
    }
    // Vacuity guard: the same template without either key loads cleanly.
    let path = write(
        tmp.path(),
        "[tui.status-bar]\ntemplate = \"{cost:80} {spacer} {context:1}\"\n",
    );
    let resolved = load_all(&user_scope_only(&path), None).expect("resolve");
    assert!(
        resolved.layer_errors.is_empty(),
        "{:?}",
        resolved.layer_errors
    );
}
