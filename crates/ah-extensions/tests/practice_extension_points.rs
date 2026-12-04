// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Enabled-Practices **EP1** at the library seam: the practice manifest fields
//! (`categories`, `provides`, `depends_on`, `conflicts`, `default_enabled`),
//! reserved Extension names, the `duration` option type, the final
//! enablement-resolution step, enablement origins, and "the active provider
//! of slot S" (`specs/Extensions.md` §"Planned Changes: Practice Extension
//! Points").
//!
//! Manifests are parsed by the real parser and validator; origins come from a
//! real layered resolution of TOML files (`config-core`). No mocks.

use std::collections::BTreeMap;

use ah_extensions::enablement::{
    FinalStepFailure, active_provider, check_final_step, describe_enablement_origin,
};
use ah_extensions::schema::{ExtensionManifest, OptionType};
use ah_extensions::{Extension, interpolate_options};
use serde_json::json;

fn manifest(name: &str, body: &str) -> Result<ExtensionManifest, String> {
    let text = format!("name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"d\"\n{body}");
    Extension::from_str(&text)
        .map(|extra| extra.manifest)
        .map_err(|e| e.to_string())
}

const CONTRACT: &str = "[[options]]\nkey = \"landing-branch\"\ntype = \"string\"\n\
                        [[options]]\nkey = \"publish-landing-branch-on-start\"\ntype = \"bool\"\n";

#[test]
fn test_practice_fields_parse_beside_the_requires_table() {
    let m = manifest(
        "agents-branch-workflow",
        &format!(
            "categories = [\"practice\"]\nprovides = [\"branching-model\"]\n\
             depends_on = [\"helper\"]\nconflicts = [\"feature-branches\"]\n\
             {CONTRACT}[requires]\nskills = true\n"
        ),
    )
    .expect("parses");
    assert_eq!(m.categories, vec!["practice"]);
    assert!(m.has_category("practice"));
    assert_eq!(m.provides, vec!["branching-model"]);
    assert_eq!(m.depends_on, vec!["helper"]);
    assert_eq!(m.conflicts, vec!["feature-branches"]);
    assert!(
        m.requires.skills,
        "[requires] stays the capability-facets table"
    );
    assert!(!m.declared_default_enabled());
}

#[test]
fn test_practice_fields_are_validated() {
    for (body, needle) in [
        ("categories = [\"workflow\"]", "unknown category 'workflow'"),
        (
            "categories = [\"practice\", \"practice\"]",
            "lists 'practice' more than once",
        ),
        (
            "provides = [\"deploy-target\"]",
            "provides unknown slot 'deploy-target'",
        ),
        (
            "depends_on = [\"self-ref\"]",
            "depends_on names the Extension itself",
        ),
        (
            "conflicts = [\"self-ref\"]",
            "conflicts names the Extension itself",
        ),
        (
            "depends_on = [\"x\"]\nconflicts = [\"x\"]",
            "'x' is in both depends_on and conflicts",
        ),
        (
            "depends_on = [\"../up\"]",
            "depends_on entry '../up' is not an Extension name",
        ),
    ] {
        let error = manifest("self-ref", body).expect_err(body);
        assert!(error.contains(needle), "{body}: {error}");
    }
}

#[test]
fn test_reserved_and_dotted_names_are_refused() {
    for name in ["default", "trust"] {
        let error = manifest(name, "").expect_err(name);
        assert!(
            error.contains(&format!("extension name '{name}' is reserved")),
            "{error}"
        );
        assert!(
            error.contains("default, trust"),
            "the list is named: {error}"
        );
    }
    assert!(manifest("dotted.name", "").unwrap_err().contains("contains '.'"));
    // A reserved word inside a longer name is an ordinary name.
    assert!(manifest("default-practice", "").is_ok());
    assert!(manifest("trusty", "").is_ok());
}

#[test]
fn test_duration_option_default_value_and_interpolation() {
    let m = manifest(
        "dur",
        "[[options]]\nkey = \"every\"\ntype = \"duration\"\ndefault = \"30m\"\n",
    )
    .expect("a valid duration default");
    assert_eq!(m.option("every").unwrap().option_type, OptionType::Duration);
    assert_eq!(OptionType::Duration.token(), "duration");

    for (default, needle) in [
        ("\"30x\"", "option 'every' default '30x' is not a duration"),
        ("\"1h30m\"", "default '1h30m' is not a duration"),
        ("30", "is not a duration string"),
    ] {
        let error = manifest(
            "dur",
            &format!("[[options]]\nkey = \"every\"\ntype = \"duration\"\ndefault = {default}\n"),
        )
        .expect_err(default);
        assert!(error.contains(needle), "{default}: {error}");
    }

    m.validate_option_value("every", "2h").expect("2h is a duration");
    m.validate_option_value("every", "45").expect("a bare number is seconds");
    let error = m.validate_option_value("every", "soon").unwrap_err().to_string();
    assert!(
        error.contains("option 'every' is a duration but value 'soon' is not one"),
        "{error}"
    );

    // `${options.every}` interpolates the string as written.
    let values = m.resolve_options(&BTreeMap::new()).unwrap();
    assert_eq!(
        interpolate_options("every ${options.every}", &values).unwrap(),
        "every 30m"
    );
    let overridden = m
        .resolve_options(&BTreeMap::from([("every".to_string(), "2h".to_string())]))
        .unwrap();
    assert_eq!(
        interpolate_options("${options.every}", &overridden).unwrap(),
        "2h"
    );
}

/// A registry of test manifests by name, for the final step.
fn registry(entries: &[(&str, &str)]) -> BTreeMap<String, ExtensionManifest> {
    entries
        .iter()
        .map(|(name, body)| (name.to_string(), manifest(name, body).expect(name)))
        .collect()
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

#[test]
fn test_final_step_reports_every_failure_with_origins() {
    let manifests = registry(&[
        (
            "a-branching",
            &format!("provides = [\"branching-model\"]\n{CONTRACT}"),
        ),
        (
            "b-branching",
            &format!("provides = [\"branching-model\"]\n{CONTRACT}"),
        ),
        (
            "half",
            "provides = [\"branching-model\"]\n[[options]]\nkey = \"landing-branch\"\n\
             type = \"bool\"\n",
        ),
        ("builder-one", "provides = [\"build-tool\"]"),
        ("builder-two", "provides = [\"build-tool\"]"),
        ("needs", "depends_on = [\"missing\"]"),
        ("left", "conflicts = [\"right\"]"),
        ("right", "conflicts = [\"left\"]"),
    ]);
    let lookup = |name: &str| manifests.get(name).cloned();
    let origin = |name: &str| format!("<{name}>");

    // A valid set: one provider per slot, no dependency or conflict at issue.
    check_final_step(
        &names(&["a-branching", "builder-one", "left"]),
        lookup,
        origin,
    )
    .expect("resolves");

    let failures = check_final_step(
        &names(&[
            "a-branching",
            "b-branching",
            "half",
            "builder-one",
            "builder-two",
            "needs",
            "left",
            "right",
        ]),
        lookup,
        origin,
    )
    .expect_err("fails");
    let rendered: Vec<String> = failures.0.iter().map(ToString::to_string).collect();
    assert_eq!(
        rendered,
        vec![
            "exclusive slot 'branching-model' has 3 effective providers: 'a-branching' \
             (<a-branching>) and 'b-branching' (<b-branching>) and 'half' (<half>); enable at \
             most one in this scope (disable the other with `ah extensions disable`)"
                .to_string(),
            "'half' provides slot 'branching-model' but declares its contract option \
             'landing-branch' as bool instead of string (<half>)"
                .to_string(),
            "'half' provides slot 'branching-model' but does not declare its contract option \
             'publish-landing-branch-on-start' (bool) (<half>)"
                .to_string(),
            "exclusive slot 'build-tool' has 2 effective providers: 'builder-one' \
             (<builder-one>) and 'builder-two' (<builder-two>); enable at most one in this \
             scope (disable the other with `ah extensions disable`)"
                .to_string(),
            "'needs' depends on 'missing', which is not effective here ('needs': <needs>; \
             'missing': <missing>)"
                .to_string(),
            "'left' conflicts with 'right', and both are effective ('left': <left>; 'right': \
             <right>)"
                .to_string(),
        ],
        "every failure, once each (a conflict both sides declare is one), in a stable order"
    );
    assert!(matches!(
        failures.0[0],
        FinalStepFailure::ExclusiveSlot { .. }
    ));
    // A versioned reference resolves by name, and an unknown manifest
    // contributes nothing.
    check_final_step(&names(&["a-branching@1.0.0", "unknown"]), lookup, origin).expect("resolves");
}

#[test]
fn test_active_provider_resolves_contract_options() {
    let manifests = registry(&[
        (
            "feature-branches",
            "provides = [\"branching-model\"]\n[[options]]\nkey = \"landing-branch\"\n\
             type = \"string\"\ndefault = \"main\"\n[[options]]\n\
             key = \"publish-landing-branch-on-start\"\ntype = \"bool\"\n",
        ),
        (
            "other-branching",
            &format!("provides = [\"branching-model\"]\n{CONTRACT}"),
        ),
        ("plain", ""),
    ]);
    let lookup = |name: &str| manifests.get(name).cloned();

    // No provider: a valid state.
    assert_eq!(
        active_provider("branching-model", &names(&["plain"]), &json!({}), lookup),
        Ok(None)
    );
    // One provider: stored values win over defaults, the core default fills
    // what neither sets.
    let active = active_provider(
        "branching-model",
        &names(&["plain", "feature-branches"]),
        &json!({}),
        lookup,
    )
    .unwrap()
    .expect("active");
    assert_eq!(active.name, "feature-branches");
    assert_eq!(
        active.options,
        BTreeMap::from([
            ("landing-branch".to_string(), "main".to_string()),
            (
                "publish-landing-branch-on-start".to_string(),
                "false".to_string()
            ),
        ])
    );
    let stored = json!({ "extensions": { "feature-branches": { "options": {
        "landing-branch": "agents", "publish-landing-branch-on-start": true
    } } } });
    let active = active_provider(
        "branching-model",
        &names(&["feature-branches"]),
        &stored,
        lookup,
    )
    .unwrap()
    .unwrap();
    assert_eq!(active.options["landing-branch"], "agents");
    assert_eq!(active.options["publish-landing-branch-on-start"], "true");
    // Two providers of an exclusive slot, and an unregistered slot, are errors.
    assert!(
        active_provider(
            "branching-model",
            &names(&["feature-branches", "other-branching"]),
            &json!({}),
            lookup
        )
        .unwrap_err()
        .contains("2 effective providers")
    );
    assert!(active_provider("deploy-target", &[], &json!({}), lookup).is_err());
}

#[test]
fn test_enablement_origins_name_the_layer_pin_and_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let user = dir.path().join("user.toml");
    let repo = dir.path().join("repo.toml");
    std::fs::write(
        &user,
        "enforced = [\"extensions.pinned.enabled\"]\n[extensions.pinned]\nenabled = false\n\
         [extensions.plain]\nenabled = true\n",
    )
    .unwrap();
    std::fs::write(&repo, "[extensions.pinned]\nenabled = true\n").unwrap();
    let paths = config_core::paths::Paths {
        system: dir.path().join("absent-system.toml"),
        user,
        repo: Some(repo),
        repo_user: None,
        cli_config: None,
    };
    let builtin = config_core::InjectedLayer::with_fragment(
        config_core::Scope::BuiltIn,
        json!({ "extensions": { "shipped": { "enabled": true } } }),
        "built-in Extension defaults",
    );
    let resolved = config_core::load_all_with_injected(&paths, None, &[builtin]).unwrap();
    let describe = |scope: config_core::Scope| format!("{} scope", scope.policy_tag());
    let origin = |name: &str, with: &[String], without: &[String]| {
        describe_enablement_origin(name, &resolved.provenance, with, without, &describe)
    };
    assert_eq!(
        origin("plain", &[], &[]),
        "extensions.plain.enabled = true at user scope"
    );
    assert_eq!(
        origin("pinned", &[], &[]),
        "extensions.pinned.enabled = false at user scope, pinned by user scope"
    );
    assert_eq!(
        origin("shipped", &[], &[]),
        "extensions.shipped.enabled = true as the built-in default of ah-lib://extensions/shipped"
    );
    assert_eq!(
        origin("nowhere", &[], &[]),
        "extensions.nowhere.enabled is not set at any scope"
    );
    assert_eq!(
        origin("plain", &names(&["plain@1.0.0"]), &[]),
        "--with plain (launch override)"
    );
    assert_eq!(
        origin("plain", &names(&["plain"]), &names(&["plain"])),
        "--without plain (launch override)",
        "--without beats --with"
    );
}

/// EP2: `[[prompt_fragments]]` parses with both forms, makes the Extension
/// session-affecting (so a fragment-only Extension is selectable per role),
/// and is validated: exactly one of `path` and `program`, known tiers, unique
/// ids, paths inside the Extension or an `ah-lib://`/`ah-db://` reference, and
/// no `affects_sessions = false` beside a fragment. A program-form fragment is
/// code the launching host runs, so it makes the Extension privileged.
#[test]
fn test_prompt_fragments_parse_derive_affects_sessions_and_are_validated() {
    let fragment_only = manifest(
        "fragment-only",
        "[[prompt_fragments]]\nid = \"rules\"\ntarget = \"base\"\nroles = [\"reviewer\"]\n\
         tiers = [\"full\"]\norder = 200\npath = \"prompts/rules.md\"\n",
    )
    .expect("a file fragment parses");
    assert!(
        fragment_only.affects_sessions(),
        "a fragment-only Extension derives affects_sessions = true"
    );
    assert!(
        !fragment_only.is_privileged(),
        "a file fragment is context, not code"
    );
    let fragment = &fragment_only.prompt_fragments[0];
    assert!(fragment.applies_to("reviewer", "full"));
    assert!(!fragment.applies_to("reviewer", "lite"));
    assert!(!fragment.applies_to("implementation", "full"));
    assert_eq!(fragment.payload_path(), Some("prompts/rules.md"));

    let program = manifest(
        "program-form",
        "[[prompt_fragments]]\nid = \"computed\"\ntarget = \"role\"\nprogram = \"prompts/c.sh\"\n",
    )
    .expect("a program fragment parses");
    assert!(program.affects_sessions());
    assert!(
        program.is_privileged(),
        "a prompt program is code the host runs"
    );
    let lib = manifest(
        "lib-ref",
        "[[prompt_fragments]]\nid = \"shared\"\ntarget = \"task\"\npath = \"ah-lib://guides/x.md\"\n",
    )
    .expect("an ah-lib:// fragment parses");
    assert_eq!(lib.prompt_fragments[0].payload_path(), None);

    for (body, needle) in [
        (
            "affects_sessions = false\n[[prompt_fragments]]\nid = \"a\"\ntarget = \"base\"\npath = \"a.md\"\n",
            "require affects_sessions = true",
        ),
        (
            "[[prompt_fragments]]\nid = \"a\"\ntarget = \"base\"\npath = \"a.md\"\nprogram = \"a.sh\"\n",
            "exactly one of `path` and `program`",
        ),
        (
            "[[prompt_fragments]]\nid = \"a\"\ntarget = \"base\"\n",
            "exactly one of `path` and `program`",
        ),
        (
            "[[prompt_fragments]]\nid = \"a\"\ntarget = \"base\"\ntiers = [\"medium\"]\npath = \"a.md\"\n",
            "unknown tier 'medium'",
        ),
        (
            "[[prompt_fragments]]\nid = \"a\"\ntarget = \"base\"\npath = \"a.md\"\n\
             [[prompt_fragments]]\nid = \"a\"\ntarget = \"role\"\npath = \"b.md\"\n",
            "not unique",
        ),
        (
            "[[prompt_fragments]]\nid = \"a\"\ntarget = \"base\"\npath = \"../escape.md\"\n",
            "must stay under the extra root",
        ),
        (
            "[[prompt_fragments]]\nid = \"a\"\ntarget = \"base\"\npath = \"https://example.com/a.md\"\n",
            "unsupported scheme",
        ),
        (
            "[[prompt_fragments]]\nid = \"a\"\ntarget = \"base\"\npath = \"ah-lib://../etc/passwd\"\n",
            "without '..'",
        ),
        (
            "[[prompt_fragments]]\nid = \"a\"\ntarget = \"system\"\npath = \"a.md\"\n",
            "unknown variant",
        ),
    ] {
        let error = manifest("bad-fragment", body).expect_err(body);
        assert!(
            error.contains(needle),
            "{body}: expected '{needle}' in: {error}"
        );
    }
}
