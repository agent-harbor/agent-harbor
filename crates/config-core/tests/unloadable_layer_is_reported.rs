// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:ignore unloadable jsonschema TOPSECRE

//! A configuration layer that will not parse must not be **silently** dropped,
//! and the documented `default-agents` shapes must not be what makes it fail.
//!
//! The measured defect: a file whose first line was `editor = "vim"` resolved
//! that key, and the *same* file with any `default-agents` entry appended — or a
//! misspelled enum value, or a wrong-typed scalar, or a plain TOML syntax error
//! — resolved **nothing at all**, with no diagnostic at any log level. A
//! configuration layer is all-or-nothing by construction (the merge operates on
//! whole documents), so the file-and-key diagnostic is the whole of the user's
//! defence against believing in a configuration they do not have. That is
//! `specs/Configuration.md` §"A layer that does not load".
//!
//! Tested here rather than only at the CLI boundary because this is the layer
//! that decides: `load_file_layer` chooses between recording and refusing, and
//! `loader::read_layer` is the one place a `toml`/`jsonschema` error — both of
//! which quote the offending **value** in their `Display` — is turned into
//! something printable.

use config_core::{
    FileLayerPolicy, LayerFault, LayerLoadErrorKind, Scope, load_all, load_all_with_policy,
    paths::Paths,
};

/// A `Paths` whose only file-backed layer is the user scope, at `path`.
fn user_scope_only(path: &std::path::Path) -> Paths {
    Paths {
        system: path.parent().expect("parent").join("nonexistent-system.toml"),
        user: path.to_path_buf(),
        repo: None,
        repo_user: None,
        cli_config: None,
    }
}

/// A `Paths` whose only file-backed layer is an explicitly named `--config`.
fn cli_config_only(dir: &std::path::Path, path: &std::path::Path) -> Paths {
    Paths {
        system: dir.join("nonexistent-system.toml"),
        user: dir.join("nonexistent-user.toml"),
        repo: None,
        repo_user: None,
        cli_config: Some(path.to_path_buf()),
    }
}

fn write(dir: &std::path::Path, contents: &str) -> std::path::PathBuf {
    let path = dir.join("config.toml");
    std::fs::write(&path, contents).expect("write config");
    path
}

/// A discovered layer that will not load is **recorded with the failing key or
/// line**, while a layer that will load still resolves.
///
/// The first cell is the premise: without it, every assertion below is also
/// satisfied by a `Paths` that points at nothing, which is the vacuity this
/// fixture is most exposed to.
///
/// @tag config-core
/// @tag unit
#[test]
fn an_unloadable_discovered_layer_is_recorded_with_its_failing_key_or_line() {
    let tmp = tempfile::tempdir().expect("tempdir");

    // PREMISE: this fixture really does resolve a user-scope file.
    let good = write(tmp.path(), "editor = \"vim\"\n");
    let resolved = load_all(&user_scope_only(&good), None).expect("resolve a valid layer");
    assert_eq!(
        resolved.json.get("editor").and_then(|v| v.as_str()),
        Some("vim"),
        "the premise failed: the user-scope layer was not read at all"
    );
    assert!(
        resolved.layer_errors.is_empty(),
        "a valid layer must report no load error, got {:?}",
        resolved.layer_errors
    );

    // A schema failure names the KEY. `editor` is set first and is still lost —
    // that whole-layer loss is what the diagnostic exists to disclose.
    let bad_enum = write(
        tmp.path(),
        "editor = \"vim\"\ndefault-split-mode = \"nonsense-not-an-enum\"\n",
    );
    let resolved = load_all(&user_scope_only(&bad_enum), None).expect("lenient policy resolves");
    assert_eq!(
        resolved.json.get("editor"),
        None,
        "the measured behaviour is whole-layer loss; if this changed, the \
         diagnostic's wording changed with it"
    );
    let error = resolved.layer_errors.first().expect("the dropped layer is recorded");
    assert_eq!(error.kind, LayerLoadErrorKind::Invalid);
    assert_eq!(error.scope, Scope::User);
    assert_eq!(error.path, bad_enum);
    assert!(
        error.faults.iter().any(|fault| matches!(
            fault,
            LayerFault::Key { key, .. } if key == "default-split-mode"
        )),
        "the fault must name the failing key, got {:?}",
        error.faults
    );
    let rendered = error.to_string();
    assert!(
        rendered.contains(&bad_enum.display().to_string()),
        "the message must name the file: {rendered}"
    );
    assert!(
        rendered.contains("default-split-mode"),
        "the message must name the failing key: {rendered}"
    );

    // A wrong-typed scalar is the same story through a different keyword.
    let bad_type = write(tmp.path(), "editor = \"vim\"\nlog-level = 12345\n");
    let resolved = load_all(&user_scope_only(&bad_type), None).expect("lenient policy resolves");
    let error = resolved.layer_errors.first().expect("the dropped layer is recorded");
    assert!(
        error.to_string().contains("log-level"),
        "the message must name the failing key: {error}"
    );

    // A TOML syntax error has no key, so it is reported by POSITION. Column 6 is
    // the first character the parser could not accept on line 2 ("this |is").
    let bad_syntax = write(tmp.path(), "editor = \"vim\"\nthis is not toml\n");
    let resolved = load_all(&user_scope_only(&bad_syntax), None).expect("lenient policy resolves");
    let error = resolved.layer_errors.first().expect("the dropped layer is recorded");
    assert!(
        error.faults.iter().any(|fault| matches!(
            fault,
            LayerFault::Syntax {
                line: 2,
                column: 6,
                ..
            }
        )),
        "the fault must carry the 1-based line and column, got {:?}",
        error.faults
    );
    assert!(
        error.to_string().contains("line 2, column 6"),
        "the message must name the position: {error}"
    );
}

/// A key the Extensions rebrand retired without an alias makes its layer
/// invalid, naming the key and its replacement, instead of loading cleanly and
/// configuring nothing.
///
/// Regression for Extensions M2: `[extras]` stopped being read as the
/// `[extensions]` section, and the root schema leaves unknown tables open, so a
/// user's `[extras.trust] unsigned = "refuse"` loaded with no diagnostic and
/// silently stopped refusing unsigned installs. Since Enabled-Practices EP1 the
/// per-Extension `extras.<name>.*` keys are retired the same way (they are now
/// `extensions.<name>.*`), so a legacy `[extras.figma] disabled = true` is
/// reported rather than silently re-enabling the Extension.
///
/// @tag config-core
/// @tag unit
#[test]
fn a_retired_extras_key_is_reported_with_its_replacement() {
    let tmp = tempfile::tempdir().expect("tempdir");

    for (contents, key, replacement) in [
        (
            "[extras.trust]\nunsigned = \"refuse\"\n",
            "extras.trust.unsigned",
            "extensions.trust.unsigned",
        ),
        (
            "[extras.trust]\nrequire-signature = true\n",
            "extras.trust.require-signature",
            "extensions.trust.require-signature",
        ),
        (
            "[extras]\ndefault = [\"figma-wireframing\"]\n",
            "extras.default",
            "extensions.default",
        ),
        (
            "[extras.figma]\ndisabled = true\n",
            "extras.figma.disabled",
            "extensions.figma.disabled",
        ),
        (
            "[extras.repo-stats.options]\nwindow = \"90d\"\n",
            "extras.repo-stats.options.window",
            "extensions.repo-stats.options.window",
        ),
        (
            "[extras.default]\nenabled = true\n",
            "extras.default.enabled",
            "extensions.default.enabled",
        ),
    ] {
        let path = write(tmp.path(), &format!("editor = \"vim\"\n{contents}"));

        // Discovered layer: skipped, and recorded with the key and replacement.
        let resolved = load_all(&user_scope_only(&path), None).expect("lenient policy resolves");
        assert_eq!(
            resolved.json.get("editor"),
            None,
            "{key}: the layer must not load"
        );
        let error = resolved.layer_errors.first().expect("the retired key is recorded");
        assert_eq!(error.kind, LayerLoadErrorKind::Invalid);
        assert!(
            error.faults.iter().any(|fault| matches!(
                fault,
                LayerFault::Key { key: k, problem } if k == key && problem.contains(replacement)
            )),
            "{key}: the fault must name the key and {replacement}, got {:?}",
            error.faults
        );

        // Strict policy: refused, with the same names.
        let refusal = load_all_with_policy(
            &user_scope_only(&path),
            None,
            &[],
            FileLayerPolicy::RejectInvalid,
        )
        .expect_err("the strict policy refuses a retired key");
        let rendered = format!("{refusal:#}");
        assert!(
            rendered.contains(key) && rendered.contains(replacement),
            "{key}: {rendered}"
        );
    }

    // The canonical spellings, the section keys beside per-Extension keys,
    // load with no error.
    let path = write(
        tmp.path(),
        "[extensions]\ndefault = [\"figma-wireframing\"]\n[extensions.trust]\nunsigned = \
         \"refuse\"\nrequire-signature = true\n[extensions.figma]\nenabled = true\n",
    );
    let resolved = load_all(&user_scope_only(&path), None).expect("resolve");
    assert!(
        resolved.layer_errors.is_empty(),
        "{:?}",
        resolved.layer_errors
    );
    assert_eq!(
        resolved.json.pointer("/extensions/trust/unsigned").and_then(|v| v.as_str()),
        Some("refuse")
    );
    assert_eq!(
        resolved.json.pointer("/extensions/figma/enabled").and_then(|v| v.as_bool()),
        Some(true)
    );
}

/// A layer that writes per-Extension keys under a name the `[extensions]`
/// section reserves (`default`, `trust`) is reported by key, instead of
/// failing later at typed extraction or configuring an Extension that cannot
/// exist (Enabled-Practices EP1; `specs/Extensions.md` §"Reserved names").
///
/// @tag config-core
/// @tag unit
#[test]
fn a_reserved_extension_name_used_as_a_namespace_is_reported() {
    let tmp = tempfile::tempdir().expect("tempdir");
    for (contents, key) in [
        (
            "[extensions.default]\nenabled = true\n",
            "extensions.default",
        ),
        (
            "[extensions.trust]\nunsigned = \"warn\"\nenabled = true\n",
            "extensions.trust.enabled",
        ),
    ] {
        let path = write(tmp.path(), &format!("editor = \"vim\"\n{contents}"));
        let resolved = load_all(&user_scope_only(&path), None).expect("lenient policy resolves");
        assert_eq!(
            resolved.json.get("editor"),
            None,
            "{key}: the layer must not load"
        );
        let error = resolved.layer_errors.first().expect("the reserved name is recorded");
        assert!(
            error.faults.iter().any(|fault| matches!(
                fault,
                LayerFault::Key { key: k, problem } if k == key && problem.contains("reserved")
            )),
            "{key}: {:?}",
            error.faults
        );
    }
}

/// The diagnostic names keys and positions and **never a value from the file**.
///
/// `jsonschema`'s own rendering of this failure is
/// `"<value>" is not valid under any of the schemas listed in the 'anyOf'
/// keyword` and `toml`'s is the offending source line under a caret, so the
/// value reaches the terminal unless something stops it. A configuration value
/// is as likely as not a credential, and this diagnostic is printed
/// unconditionally on standard error.
///
/// @tag config-core
/// @tag unit
#[test]
fn the_diagnostic_quotes_no_value_from_the_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // A distinctive string in the position of a value, in both a schema failure
    // and a syntax failure.
    const SECRET: &str = "sk-live-9Q3nTOPSECRETvalue";

    let bad_enum = write(tmp.path(), &format!("default-split-mode = \"{SECRET}\"\n"));
    let resolved = load_all(&user_scope_only(&bad_enum), None).expect("lenient policy resolves");
    let rendered = resolved.layer_errors.first().expect("recorded").to_string();
    assert!(
        !rendered.contains(SECRET),
        "a value from the file reached the diagnostic: {rendered}"
    );
    // PREMISE for the cell above: the layer really did fail, so the absence of
    // the secret is redaction rather than there being no message at all.
    assert!(
        rendered.contains("default-split-mode"),
        "the premise failed: nothing was reported for this layer: {rendered}"
    );

    let bad_syntax = write(tmp.path(), &format!("editor \"{SECRET}\"\n"));
    let resolved = load_all(&user_scope_only(&bad_syntax), None).expect("lenient policy resolves");
    let rendered = resolved.layer_errors.first().expect("recorded").to_string();
    assert!(
        !rendered.contains(SECRET),
        "a value from the file reached the syntax diagnostic: {rendered}"
    );
    assert!(
        rendered.contains("line 1"),
        "the premise failed: nothing was reported for this layer: {rendered}"
    );
}

/// A file that disagrees with the schema in many places is answered by the
/// **first few faults and a count**, not by a wall of text in front of the
/// command the operator ran.
///
/// The cap is [`LayerFault::MAX_REPORTED`], and it is a property of the
/// message rather than of the record: every fault stays on the
/// [`config_core::LayerLoadError`] for `ah config --explain-security` to
/// report, and only the rendering is bounded. Both halves are asserted,
/// because a cap that also truncated the record would make the audit surface
/// lie.
///
/// @tag config-core
/// @tag unit
#[test]
fn many_faults_are_rendered_as_the_first_few_and_a_count() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // Nine wrong-typed scalars, so the count is unambiguous either side of the
    // cap. Nine rather than six so an off-by-one in the remainder shows.
    const BAD_KEYS: [&str; 9] = [
        "editor",
        "log-level",
        "ui",
        "tui-font",
        "browser-profile",
        "chatgpt-username",
        "codex-workspace",
        "remote-server",
        "service-base-url",
    ];
    let body = BAD_KEYS.iter().map(|key| format!("{key} = 12345\n")).collect::<String>();
    let path = write(tmp.path(), &body);
    let resolved = load_all(&user_scope_only(&path), None).expect("lenient policy resolves");
    let error = resolved.layer_errors.first().expect("the dropped layer is recorded");

    // PREMISE: the record really carries every fault, so the rendering below
    // is a cap and not a loss.
    assert_eq!(
        error.faults.len(),
        BAD_KEYS.len(),
        "the record must keep every fault, got {:?}",
        error.faults
    );

    let rendered = error.to_string();
    let named = BAD_KEYS.iter().filter(|key| rendered.contains(&format!("{key}: "))).count();
    assert_eq!(
        named,
        LayerFault::MAX_REPORTED,
        "the message must name exactly MAX_REPORTED faults: {rendered}"
    );
    let rest = BAD_KEYS.len() - LayerFault::MAX_REPORTED;
    assert!(
        rendered.contains(&format!("(and {rest} more)")),
        "the message must count what it did not name: {rendered}"
    );

    // Under the cap there is no count at all, so a short list is not given a
    // trailing "(and 0 more)".
    let few = write(tmp.path(), "editor = 12345\nlog-level = 12345\n");
    let resolved = load_all(&user_scope_only(&few), None).expect("lenient policy resolves");
    let rendered = resolved.layer_errors.first().expect("recorded").to_string();
    assert!(
        rendered.contains("editor: ") && rendered.contains("log-level: "),
        "both faults must be named: {rendered}"
    );
    assert!(
        !rendered.contains("more)"),
        "a list under the cap must carry no remainder: {rendered}"
    );
}

/// An **explicitly named** `--config` layer is refused rather than warned about
/// — missing, or present and invalid — and the refusal names the path and the
/// failing key.
///
/// This is the half of the policy that differs by who chose the file. The
/// discovered layers are warned about because refusing them bricks a CLI over a
/// file the user may not own; a path the caller just typed has neither problem.
///
/// @tag config-core
/// @tag unit
#[test]
fn an_explicitly_named_layer_is_refused_rather_than_warned_about() {
    let tmp = tempfile::tempdir().expect("tempdir");

    // PREMISE: a VALID explicit layer resolves, so the refusals below are about
    // validity and not about the `--config` scope being unreadable here.
    let good = write(tmp.path(), "editor = \"vim\"\n");
    let resolved =
        load_all(&cli_config_only(tmp.path(), &good), None).expect("a valid --config resolves");
    assert_eq!(
        resolved.json.get("editor").and_then(|v| v.as_str()),
        Some("vim")
    );

    let bad = write(tmp.path(), "editor = \"vim\"\nlog-level = 12345\n");
    let error = load_all(&cli_config_only(tmp.path(), &bad), None)
        .expect_err("an invalid explicit layer is refused, not skipped");
    let rendered = format!("{error:#}");
    assert!(
        rendered.contains(&bad.display().to_string()),
        "the refusal must name the file: {rendered}"
    );
    assert!(
        rendered.contains("log-level"),
        "the refusal must name the failing key: {rendered}"
    );

    let absent = tmp.path().join("not-written.toml");
    let error = load_all(&cli_config_only(tmp.path(), &absent), None)
        .expect_err("a missing explicit layer is refused, not skipped");
    assert!(
        format!("{error:#}").contains(&absent.display().to_string()),
        "the refusal must name the file: {error:#}"
    );
}

/// The strict policy's own refusal also names the failing key.
///
/// `FileLayerPolicy::RejectInvalid` is what resource preparation loads with, and
/// its diagnostic used to be the path alone — which is the same "bisect the file
/// by hand" dead end the lenient path had, reached through the other branch.
///
/// @tag config-core
/// @tag unit
#[test]
fn the_strict_policy_names_the_failing_key_too() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bad = write(tmp.path(), "editor = \"vim\"\nlog-level = 12345\n");
    let error = load_all_with_policy(
        &user_scope_only(&bad),
        None,
        &[],
        FileLayerPolicy::RejectInvalid,
    )
    .expect_err("the strict policy refuses an invalid layer");
    assert!(
        format!("{error:#}").contains("log-level"),
        "the strict refusal must name the failing key: {error:#}"
    );
}

/// Every `default-agents` shape `specs/Configuration.md` §Keys documents **loads
/// as a layer**, which is the half the schema owns.
///
/// This is the defect underneath the silent voiding: the derived JSON Schema for
/// `AgentChoice` required `agent` and `model` and enumerated `AgentSoftware`'s
/// PascalCase variant names, so `software = "claude"` — the spelling both
/// `specs/Configuration.md` and `specs/TUI-PRD.md` §Configuration write — was
/// invalid, and took every other key in the file with it. The schema now comes
/// from the deserializer's own definition, so there is one story about which
/// shapes exist.
///
/// @tag config-core
/// @tag unit
#[test]
fn every_documented_default_agents_shape_loads_as_a_layer() {
    let tmp = tempfile::tempdir().expect("tempdir");
    for (name, body) in [
        // `specs/TUI-PRD.md` §Configuration, verbatim in shape.
        (
            "flat inline array",
            "default-agents = [\n  { software = \"claude\", model = \"sonnet\", count = 1 },\n  \
             { software = \"codex\", model = \"gpt-5\", count = 2 },\n]\n",
        ),
        (
            "flat array of tables",
            "[[default-agents]]\nsoftware = \"claude\"\nmodel = \"sonnet\"\ncount = 1\n",
        ),
        (
            "flat, software only",
            "[[default-agents]]\nsoftware = \"claude\"\n",
        ),
        // `specs/Configuration.md` §Keys: `{ agent = { software, version }, model, count }`.
        (
            "nested inline",
            "[[default-agents]]\nagent = { software = \"claude\", version = \"latest\" }\nmodel = \
             \"sonnet\"\ncount = 1\n",
        ),
        (
            "nested, software only",
            "[[default-agents]]\nagent = { software = \"claude\" }\n",
        ),
        // The exact variant name, which is the REST wire spelling and what
        // `crates/ah-cli/tests/repo_init_integration.rs` writes.
        (
            "nested sub-table, exact variant name",
            "[[default-agents]]\nmodel = \"default\"\ncount = 1\n[default-agents.agent]\nsoftware \
             = \"Codex\"\nversion = \"latest\"\n",
        ),
        (
            "command-line spelling with punctuation",
            "[[default-agents]]\nsoftware = \"claude-code\"\n",
        ),
    ] {
        // `editor` rides along in every case: the regression is not "the key is
        // rejected", it is "the key's rejection voids the rest of the file".
        let path = write(tmp.path(), &format!("editor = \"vim\"\n{body}"));
        let resolved = load_all(&user_scope_only(&path), None).expect("resolve");
        assert!(
            resolved.layer_errors.is_empty(),
            "[{name}] the layer did not load: {:?}",
            resolved.layer_errors
        );
        assert_eq!(
            resolved.json.get("editor").and_then(|v| v.as_str()),
            Some("vim"),
            "[{name}] the rest of the file was voided"
        );
        assert!(
            resolved
                .json
                .get("default-agents")
                .and_then(|value| value.as_array())
                .is_some_and(|entries| !entries.is_empty()),
            "[{name}] the key itself did not survive the merge"
        );
    }
}

/// An **empty** user `config.toml` is an empty layer: it resolves exactly as a
/// missing one does, under both file policies, and reports nothing.
///
/// A sandbox launch creates the user configuration files that are missing as
/// empty files, so that the sandbox has a path to seal read-only and the
/// workload cannot create one of its own there
/// (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` § 5.2,
/// `ah_domain_types::agent_harbor_state::AgentHarborProtectedConfig`). That is
/// sound only if the placeholder changes nothing: not the resolved values, not
/// the provenance's layer list, and not the strict policy's verdict.
///
/// @tag config-core
/// @tag unit
#[test]
fn an_empty_user_layer_resolves_like_a_missing_one() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let missing = tmp.path().join("missing").join("config.toml");
    let empty = write(tmp.path(), "");
    for policy in [
        FileLayerPolicy::IgnoreInvalid,
        FileLayerPolicy::RejectInvalid,
    ] {
        let absent = load_all_with_policy(&user_scope_only(&missing), None, &[], policy)
            .expect("resolve without a user file");
        let placeholder = load_all_with_policy(&user_scope_only(&empty), None, &[], policy)
            .expect("an empty user file must load under either policy");
        assert_eq!(
            placeholder.json, absent.json,
            "{policy:?}: an empty user file changed the resolved configuration"
        );
        assert!(
            placeholder.layer_errors.is_empty(),
            "{policy:?}: an empty user file reported {:?}",
            placeholder.layer_errors
        );
        let contributing = |resolved: &config_core::Resolved| {
            resolved
                .sandbox_effective_config()
                .layers()
                .iter()
                .filter(|layer| layer.document.as_object().is_some_and(|o| !o.is_empty()))
                .count()
        };
        assert_eq!(
            contributing(&placeholder),
            contributing(&absent),
            "{policy:?}: an empty user file contributed a non-empty layer"
        );
    }
}

/// A misspelled key inside `[credentials]` is reported **by name**, and the
/// registry keys `ah_credentials` reads load.
///
/// `credentials` is typed with its own schema (not `anyOf [section, null]`),
/// so the fault names the unexpected key; under the `anyOf` it was only "the
/// value matches none of the permitted shapes" at `credentials`, which tells
/// the operator nothing about which of the section's keys to fix.
///
/// @tag config-core
/// @tag unit
#[test]
fn a_misspelled_credentials_key_is_named() {
    let tmp = tempfile::tempdir().expect("tempdir");

    // PREMISE: the documented registry keys load as a layer.
    let good = write(
        tmp.path(),
        "[credentials]\nstorage-path = \"/srv/credentials\"\n\
         default-accounts = { codex = \"work\" }\n\
         [credentials.auto-verify]\non-start = true\n",
    );
    let resolved = load_all(&user_scope_only(&good), None).expect("resolve a valid layer");
    assert!(
        resolved.layer_errors.is_empty(),
        "the documented [credentials] keys must load, got {:?}",
        resolved.layer_errors
    );
    assert_eq!(
        resolved.json.pointer("/credentials/default-accounts/codex"),
        Some(&serde_json::json!("work"))
    );

    let misspelled = write(
        tmp.path(),
        "[credentials]\nstorage-pth = \"/srv/credentials\"\n",
    );
    let resolved = load_all(&user_scope_only(&misspelled), None).expect("lenient policy resolves");
    let error = resolved.layer_errors.first().expect("the dropped layer is recorded");
    assert!(
        error.faults.iter().any(|fault| matches!(
            fault,
            LayerFault::Key { key, problem } if key == "credentials" && problem.contains("storage-pth")
        )),
        "the fault must name the misspelled key, got {:?}",
        error.faults
    );
}
