// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision M2: golden argv/env of every resume recipe and
//! version boundary in the recovery capability registry
//! (`specs/Agent-Session-Supervision.md` §6).
//!
//! Each registry entry with a resume launch recipe has one golden file under
//! `tests/golden/resume_argv/`, holding its revision id and the rendered
//! launch (or the typed refusal) of every case below. Set
//! `AH_UPDATE_RECOVERY_GOLDENS=1` to rewrite them after a deliberate change;
//! the structural assertions here hold regardless of the goldens, so a
//! regenerated golden cannot hide a secret leak or a split id.
//!
//! No mocks. The credential store is an in-test [`SecretResolver`] holding a
//! canary value: the point is to prove the canary never reaches a rendered or
//! printed form, which needs a value the test knows.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use ah_recovery_capability::{
    ArgPart, CwdPolicy, EnvBinding, EnvValue, IdFormat, LaunchRecipe, OptionPreservation,
    ParserConventions, PathRole, PolicySetting, ProbeOutcome, PromptSlot, RecoveryCapability,
    RenderInput, SecretRef, SecretResolver, SecretValue, StructuredLaunch, ValueSlot, VersionRange,
    registry,
};
use common::TestLog;
use serde_json::{Value, json};

const CANARY: &str = "sk-CANARY-0d9f1e2a3b4c5d6e7f";
const UUID_ID: &str = "0199a1b2-3c4d-7e5f-8a9b-0c1d2e3f4a5b";
const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// Holds one canary credential for every reference.
struct CanaryStore;

impl SecretResolver for CanaryStore {
    fn resolve(&self, reference: &SecretRef) -> Option<SecretValue> {
        Some(SecretValue::new(reference.clone(), CANARY))
    }
}

/// Holds no credential.
struct EmptyStore;

impl SecretResolver for EmptyStore {
    fn resolve(&self, _reference: &SecretRef) -> Option<SecretValue> {
        None
    }
}

fn base_input() -> RenderInput {
    let mut paths = BTreeMap::new();
    paths.insert(
        PathRole::NativeStoreRoot,
        PathBuf::from("/home/dev/.agent-store"),
    );
    RenderInput {
        native_id: Some(UUID_ID.to_string()),
        // A space in the working directory must not split anything.
        cwd: PathBuf::from("/work/project dir"),
        paths,
        ..RenderInput::default()
    }
}

/// The render cases every recipe is run through.
fn cases() -> Vec<(&'static str, RenderInput, bool)> {
    let with = |change: &dyn Fn(&mut RenderInput)| {
        let mut input = base_input();
        change(&mut input);
        input
    };
    vec![
        ("minimal", base_input(), true),
        ("no_credential_held", base_input(), false),
        (
            "model",
            with(&|i| i.model = Some("test-model-1".into())),
            true,
        ),
        (
            "sandbox_native",
            with(&|i| {
                i.sandbox = Some(PolicySetting::Native {
                    value: "workspace-write".into(),
                })
            }),
            true,
        ),
        (
            "approval_native",
            with(&|i| {
                i.approval = Some(PolicySetting::Native {
                    value: "on-request".into(),
                })
            }),
            true,
        ),
        (
            "approval_bypass",
            with(&|i| i.approval = Some(PolicySetting::Bypass)),
            true,
        ),
        (
            "sandbox_bypass",
            with(&|i| i.sandbox = Some(PolicySetting::Bypass)),
            true,
        ),
        (
            "bypass_both",
            with(&|i| {
                i.sandbox = Some(PolicySetting::Bypass);
                i.approval = Some(PolicySetting::Bypass);
            }),
            true,
        ),
        (
            "prompt",
            with(&|i| i.prompt = Some("The system restarted; continue the task.".into())),
            true,
        ),
        (
            "prompt_option_like",
            with(&|i| i.prompt = Some("---\nrecovery: true\n---".into())),
            true,
        ),
        (
            "id_with_spaces",
            with(&|i| i.native_id = Some("my session name".into())),
            true,
        ),
        (
            "id_leading_dash",
            with(&|i| i.native_id = Some("--help".into())),
            true,
        ),
        (
            "id_latest",
            with(&|i| i.native_id = Some("latest".into())),
            true,
        ),
        ("id_missing", with(&|i| i.native_id = None), true),
        ("id_nul", with(&|i| i.native_id = Some("a\0b".into())), true),
        (
            "cwd_relative",
            with(&|i| i.cwd = PathBuf::from("work/project")),
            true,
        ),
        ("store_path_missing", with(&|i| i.paths.clear()), true),
        (
            "model_option_like",
            with(&|i| i.model = Some("--dangerously-skip-permissions".into())),
            true,
        ),
    ]
}

fn render_json(
    entry: &RecoveryCapability,
    recipe: &LaunchRecipe,
    input: &RenderInput,
    with_secret: bool,
) -> (Value, Option<StructuredLaunch>) {
    let secrets: &dyn SecretResolver = if with_secret {
        &CanaryStore
    } else {
        &EmptyStore
    };
    match recipe.render(&entry.identity.format, input, secrets) {
        Ok(launch) => (
            json!({ "launch": serde_json::to_value(&launch).expect("launch json") }),
            Some(launch),
        ),
        Err(error) => (
            json!({ "refused": serde_json::to_value(&error).expect("error json") }),
            None,
        ),
    }
}

/// Structural assertions that hold for every rendered launch, whatever the
/// golden says.
fn check_launch(
    label: &str,
    launch: &StructuredLaunch,
    input: &RenderInput,
    recipe: &LaunchRecipe,
    failures: &mut Vec<String>,
) {
    let words: Vec<String> = launch
        .argv
        .iter()
        .map(|word| word.to_str().expect("utf-8 word").to_string())
        .collect();
    // The secret never appears in any printed or serialized form.
    let printed = [
        format!("{launch:?}"),
        format!("{launch}"),
        serde_json::to_string(launch).expect("launch json"),
        words.join(" "),
    ];
    for form in &printed {
        if form.contains(CANARY) {
            failures.push(format!("{label}: the credential leaked: {form}"));
        }
    }
    // … but it is handed to the child process.
    let mut command = std::process::Command::new(&launch.program);
    launch.apply_to(&mut command);
    let child_env: BTreeMap<String, String> = command
        .get_envs()
        .filter_map(|(name, value)| {
            Some((name.to_str()?.to_string(), value?.to_str()?.to_string()))
        })
        .collect();
    for (name, _) in &launch.env {
        if !child_env.contains_key(name) {
            failures.push(format!("{label}: {name} not applied to the command"));
        }
    }
    let credential_bindings = recipe
        .env
        .iter()
        .filter(|binding| matches!(binding.value, EnvValue::SecretRef { .. }))
        .count();
    let exposed = child_env.values().filter(|value| value.as_str() == CANARY).count();
    let expected_exposed = launch
        .env
        .iter()
        .filter(|(_, value)| matches!(value, ah_recovery_capability::RenderedEnvValue::Secret(_)))
        .count();
    if exposed != expected_exposed || expected_exposed > credential_bindings {
        failures.push(format!(
            "{label}: {exposed} credentials applied, {expected_exposed} rendered"
        ));
    }
    if command.get_current_dir() != Some(input.cwd.as_path()) || launch.cwd != input.cwd {
        failures.push(format!("{label}: working directory not preserved"));
    }

    // The id is exactly one word, never confused with an option.
    if let Some(id) = &input.native_id {
        let placements: Vec<usize> = words
            .iter()
            .enumerate()
            .filter(|(_, word)| *word == id || word.ends_with(&format!("={id}")))
            .map(|(index, _)| index)
            .collect();
        if placements.len() != 1 {
            failures.push(format!(
                "{label}: id placed {} times in {words:?}",
                placements.len()
            ));
        } else if id.starts_with('-') {
            let at = placements[0];
            let escaped = words[at] != *id || words[..at].iter().any(|word| word == "--");
            if !escaped {
                failures.push(format!(
                    "{label}: option-like id is a bare word in {words:?}"
                ));
            }
        }
    }
    // The prompt, when given, is one word after `--` or its option.
    if let Some(prompt) = &input.prompt {
        let at = words
            .iter()
            .position(|word| word == prompt || word.ends_with(&format!("={prompt}")));
        match at {
            None => failures.push(format!("{label}: prompt missing from {words:?}")),
            Some(at) if prompt.starts_with('-') && words[at] == *prompt => {
                let after_end = words[..at].iter().any(|word| word == "--");
                let after_flag = at > 0 && words[at - 1].starts_with("--") && words[at - 1] != "--";
                if !after_end && !after_flag {
                    failures.push(format!("{label}: option-like prompt is a bare word"));
                }
            }
            Some(_) => {}
        }
    }
    if words.iter().any(|word| word.contains('\0')) {
        failures.push(format!("{label}: a word contains NUL"));
    }
    // A bypass switch shared by sandbox and approval bypasses both, so it may
    // appear only when both settings asked for a bypass; otherwise a request
    // for one would silently weaken the other.
    if let (
        OptionPreservation::Flag {
            bypass_switch: Some(sandbox_switch),
            ..
        },
        OptionPreservation::Flag {
            bypass_switch: Some(approval_switch),
            ..
        },
    ) = (&recipe.sandbox, &recipe.approval)
    {
        let both_bypassed = matches!(input.sandbox, Some(PolicySetting::Bypass))
            && matches!(input.approval, Some(PolicySetting::Bypass));
        if sandbox_switch == approval_switch && words.contains(sandbox_switch) && !both_bypassed {
            failures.push(format!(
                "{label}: shared bypass switch {sandbox_switch} emitted for a single setting"
            ));
        }
    }
}

/// The version-boundary cells of `range`, each with the refusal tag it must
/// produce (`None`: selected). Inside the range (strictly between the bounds,
/// when the range has room), at each bound, and just outside each bound: the
/// previous patch, the bound's own pre-release (which SemVer orders before
/// it) and the next patch. An undeclared range selects no version at all:
/// the version is refused as outside its pair's tested ranges when the pair
/// has some (`pair_tested`), and for the missing range otherwise.
fn boundary_versions(
    range: &VersionRange,
    pair_tested: bool,
) -> Vec<(&'static str, String, Option<&'static str>)> {
    const OUTSIDE: Option<&str> = Some("version_outside_range");
    let VersionRange::Tested { min, max } = range else {
        let refusal = if pair_tested {
            OUTSIDE
        } else {
            Some("no_tested_version_range")
        };
        return vec![("any", "1.0.0".to_string(), refusal)];
    };
    let mut below = min.clone();
    if below.patch > 0 {
        below.patch -= 1;
    } else if below.minor > 0 {
        below.minor -= 1;
    } else {
        below.major = below.major.saturating_sub(1);
    }
    let mut below_pre = min.clone();
    below_pre.pre = semver::Prerelease::new("rc.1").expect("a valid pre-release");
    let mut above = max.clone();
    above.patch += 1;
    let mut cells = vec![
        ("below_min", below.to_string(), OUTSIDE),
        ("below_min_prerelease", below_pre.to_string(), OUTSIDE),
        ("at_min", min.to_string(), None),
    ];
    let mut inside = min.clone();
    inside.patch += 1;
    if inside < *max {
        cells.push(("inside", inside.to_string(), None));
    }
    cells.push(("at_max", max.to_string(), None));
    cells.push(("above_max", above.to_string(), OUTSIDE));
    cells
}

/// `<software>__<backend>.json` for a pair's classification (its first
/// entry), and `<software>__<backend>__<min>[-<max>].json` for each further
/// tested range of the pair.
fn golden_path(entry: &RecoveryCapability) -> PathBuf {
    let classification = registry()
        .classification(entry.key.software, entry.key.backend)
        .is_ok_and(|first| std::ptr::eq(first, entry));
    let range = match (&entry.key.versions, classification) {
        (VersionRange::Tested { min, max }, false) if min == max => format!("__{min}"),
        (VersionRange::Tested { min, max }, false) => format!("__{min}-{max}"),
        _ => String::new(),
    };
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden/resume_argv")
        .join(format!(
            "{}__{}{range}.json",
            entry.key.software.cli_arg(),
            entry.key.backend
        ))
}

#[test]
fn test_session_supervision_resume_argv_golden_matrix() {
    let log = TestLog::new("test_session_supervision_resume_argv_golden_matrix");
    let update = std::env::var_os("AH_UPDATE_RECOVERY_GOLDENS").is_some_and(|value| value == "1");
    let mut failures = Vec::new();
    let mut expected_files = Vec::new();
    let mut recipes = 0;

    for entry in registry().entries() {
        let Some(recipe) = entry.resume_recipe() else {
            continue;
        };
        recipes += 1;
        let key = entry.key.to_string();
        let mut cells = serde_json::Map::new();
        for (name, input, with_secret) in cases() {
            let label = format!("{key} {name}");
            let (value, launch) = render_json(entry, recipe, &input, with_secret);
            if let Some(launch) = launch {
                check_launch(&label, &launch, &input, recipe, &mut failures);
            }
            cells.insert(name.to_string(), value);
        }
        // The recipe never offers a prompt it cannot deliver.
        if recipe.accepts_prompt()
            != matches!(
                entry.prompt_transport,
                ah_recovery_capability::PromptTransport::Argv
            )
        {
            failures.push(format!(
                "{key}: argv prompt slot disagrees with prompt transport"
            ));
        }

        let mut boundaries = serde_json::Map::new();
        let pair_tested = registry()
            .entries_of(entry.key.software, entry.key.backend)
            .iter()
            .any(|entry| matches!(entry.key.versions, VersionRange::Tested { .. }));
        for (name, version, expected_refusal) in boundary_versions(&entry.key.versions, pair_tested)
        {
            let probe = ProbeOutcome::Succeeded {
                version_output: format!("{} {version}", recipe.program),
                executable_digest: DIGEST.to_string(),
            };
            let result =
                match registry().select(entry.key.software.cli_arg(), entry.key.backend, &probe) {
                    Ok(selection) => {
                        if !std::ptr::eq(selection.capability, entry) {
                            failures.push(format!("{key} {name}: selected another entry"));
                        }
                        json!({ "selected": selection.revision_id, "version": version })
                    }
                    Err(refusal) => json!({ "refused": refusal, "version": version }),
                };
            // Selected exactly inside the range, and otherwise refused with
            // the refusal that names why.
            let refusal_tag = result.get("refused").and_then(|refused| refused.get("refusal"));
            let as_expected = match expected_refusal {
                None => result.get("selected").is_some(),
                Some(tag) => refusal_tag.and_then(Value::as_str) == Some(tag),
            };
            if !as_expected {
                failures.push(format!(
                    "{key} {name}: boundary result {result}, expected {}",
                    expected_refusal.unwrap_or("selected")
                ));
            }
            boundaries.insert(name.to_string(), result);
        }

        let document = json!({
            "key": key,
            "revision_id": entry.revision_id(),
            "program": recipe.program,
            "cases": cells,
            "version_boundaries": boundaries,
        });
        let text = format!(
            "{}\n",
            serde_json::to_string_pretty(&document).expect("golden json")
        );
        if text.contains(CANARY) {
            failures.push(format!("{key}: the credential reached the golden document"));
        }
        let path = golden_path(entry);
        expected_files.push(path.file_name().expect("file name").to_owned());
        if update {
            fs::create_dir_all(path.parent().expect("golden dir")).expect("create golden dir");
            fs::write(&path, &text).expect("write golden");
            log.line(format!("updated {}", path.display()));
            continue;
        }
        match fs::read_to_string(&path) {
            Ok(golden) if golden == text => log.line(format!("ok {key}")),
            Ok(_) | Err(_) => {
                let actual = log.path().with_extension(format!(
                    "{}__{}.actual.json",
                    entry.key.software.cli_arg(),
                    entry.key.backend
                ));
                fs::write(&actual, &text).expect("write actual");
                failures.push(format!(
                    "{key}: golden {} differs; actual written to {} (AH_UPDATE_RECOVERY_GOLDENS=1 \
                     rewrites after a deliberate change)",
                    path.display(),
                    actual.display()
                ));
            }
        }
    }

    // No stale golden for an entry that no longer has a recipe.
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden/resume_argv");
    if let Ok(entries) = fs::read_dir(&dir) {
        for file in entries.flatten() {
            if !expected_files.contains(&file.file_name()) {
                failures.push(format!("stale golden {}", file.path().display()));
            }
        }
    }
    if recipes == 0 {
        failures.push("no resume recipe was rendered".to_string());
    }
    log.line(format!("recipes={recipes}"));
    synthetic_recipe_covers_every_part(&mut failures);
    log.finish(&failures);
}

/// The registry's recipes do not use every typed part (no CLI here takes its
/// working directory as an option or a literal environment value), so a
/// synthetic recipe covers the rest of the renderer.
fn synthetic_recipe_covers_every_part(failures: &mut Vec<String>) {
    let recipe = LaunchRecipe {
        program: "agent".into(),
        argv: vec![
            ArgPart::Cwd {
                flag: "--cwd".into(),
            },
            ArgPart::Model,
            ArgPart::lit("resume"),
            ArgPart::NativeId {
                slot: ValueSlot::Option {
                    flag: "--id".into(),
                },
            },
            ArgPart::Prompt {
                slot: PromptSlot::Option {
                    flag: "--prompt".into(),
                },
            },
        ],
        env: vec![
            EnvBinding {
                name: "AGENT_MODE".into(),
                value: EnvValue::Literal {
                    value: "resume".into(),
                },
                required: true,
            },
            EnvBinding {
                name: "AGENT_TOKEN".into(),
                value: EnvValue::SecretRef {
                    reference: SecretRef {
                        id: "agent-credential:synthetic".into(),
                    },
                },
                required: true,
            },
        ],
        cwd: CwdPolicy::ExactRecordedDirectory,
        model: OptionPreservation::value_flag("--model"),
        sandbox: OptionPreservation::undeclared("synthetic"),
        approval: OptionPreservation::undeclared("synthetic"),
        parser: ParserConventions {
            joined_option_values: true,
            end_of_options: false,
        },
    };
    let mut input = base_input();
    input.native_id = Some("-dash id".into());
    input.model = Some("m 1".into());
    input.prompt = Some("-p like".into());
    match recipe.render(&IdFormat::opaque(), &input, &CanaryStore) {
        Ok(launch) => {
            let words: Vec<String> =
                launch.argv.iter().map(|w| w.to_string_lossy().into_owned()).collect();
            let expected = [
                "--cwd",
                "/work/project dir",
                "--model",
                "m 1",
                "resume",
                "--id=-dash id",
                "--prompt=-p like",
            ];
            if words != expected {
                failures.push(format!("synthetic argv {words:?}"));
            }
            check_launch("synthetic", &launch, &input, &recipe, failures);
            let env: Value = serde_json::to_value(&launch).expect("json")["env"].clone();
            if env
                != json!({"AGENT_MODE": "resume", "AGENT_TOKEN": "<redacted:agent-credential:synthetic>"})
            {
                failures.push(format!("synthetic env {env}"));
            }
        }
        Err(error) => failures.push(format!("synthetic render refused: {error}")),
    }
    // A required credential that is not held refuses the render.
    match recipe.render(&IdFormat::opaque(), &input, &EmptyStore) {
        Err(ah_recovery_capability::RenderError::MissingSecret { .. }) => {}
        other => failures.push(format!("missing required secret: {other:?}")),
    }
    // Without the joined form, the same option-like id is refused.
    let mut strict = recipe.clone();
    strict.parser = ParserConventions::UNKNOWN;
    match strict.render(&IdFormat::opaque(), &input, &CanaryStore) {
        Err(ah_recovery_capability::RenderError::OptionLikeValue { .. }) => {}
        other => failures.push(format!("option-like id without an escape: {other:?}")),
    }
    // The SecretValue itself never prints its value.
    let secret = SecretValue::new(SecretRef { id: "r".into() }, CANARY);
    for form in [
        format!("{secret:?}"),
        format!("{secret}"),
        serde_json::to_string(&secret).expect("json"),
    ] {
        if form.contains(CANARY) {
            failures.push(format!("SecretValue printed its value: {form}"));
        }
    }
}
