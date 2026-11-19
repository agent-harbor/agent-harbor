// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The status row's templates and drop order are validated when a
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

/// Valid templates, per-view templates and a drop order load and resolve.
#[test]
fn valid_templates_and_drop_order_load() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = write(
        tmp.path(),
        "[tui.status-bar]\n\
         template = \"{halts} {cost} {cost-rate} {spacer} {context} {leader}\"\n\
         template-activity = \"{cost} {spacer} {context} {repo-stats.ci} {cost}\"\n\
         template-native-live = \"\"\n\
         drop-order = [\"repo-stats.ci\", \"cost-rate\", \"context\"]\n\
         tiers = { tools = 2, \"repo-stats.ci\" = 3 }\n",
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
        "{cost} {spacer} {context} {repo-stats.ci} {cost}"
    );
    assert_eq!(section["drop-order"][0], "repo-stats.ci");
    assert_eq!(section["tiers"]["tools"], 2);
}

/// A template naming an unknown widget, a third `{spacer}`, text outside
/// braces, a drop-order entry naming no widget, a tier of a widget that is
/// not a shortcut or out of 1 to 3, or a value of the wrong type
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
            "template-native-live = \"{halts}, {context}\"",
            "tui.status-bar.template-native-live",
            "text outside braces",
        ),
        (
            "drop-order = [\"cost-rate\", \"warp\"]",
            "tui.status-bar.drop-order.1",
            "unknown widget `{warp}`",
        ),
        // `tui.status-bar.tiers` (SVSB-AREQ14): a shortcut widget's tier,
        // 1 to 3.
        (
            "tiers = { cost = 1 }",
            "tui.status-bar.tiers.cost",
            "`cost` is not a shortcut widget",
        ),
        ("tiers = { help = 4 }", "tui", ""),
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
