// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A repository cannot switch off the investigation a trusted scope asked for
//! by turning silence detection off: the silence-detection keys of
//! `[anti_halting]` are security-critical, read from trusted scopes only
//! (`specs/Halt-Discovery.md` § "Investigation of silent sessions" → "Launch";
//! `specs/Configuration.md` § "Security-critical keys and the monotonic policy
//! floor" and § "`[anti_halting.proxy_silence]` Section").
//!
//! The launcher watches a session for silence only while `[anti_halting]
//! enabled` and `[anti_halting.proxy_silence] enabled` are both true; it
//! counts a silence after `threshold` without an LLM request; and with
//! `unattended_only` it ignores a `turn_ended` silence in a session a person
//! is watching (`ah-cli` `proxy_silence_args_from`). A trusted scope's
//! `on_silence = "investigate"` investigates nothing when any of them says
//! otherwise: `enabled = false`, `threshold = "9999h"` and
//! `unattended_only = true` suppress the investigation as surely as
//! `[anti_halting.proxy_silence.investigator] cooldown = "9999h"` does, and
//! the launcher already reads that table from trusted layers only. So each of
//! the four is a `SecurityCriticalKey`, under both spellings of the
//! `[anti_halting]` table, with the trusted-scopes-only lattice. The value of
//! an untrusted layer (a repository's `.agents/config.toml` and
//! `.agents/config.user.toml`, and the workspace file at any revision but the
//! enrolled one) is ignored and reported as `UntrustedValueIgnored`, whatever
//! it is, and the highest-precedence trusted value stands. An untrusted
//! layer's pin on one is refused at load, so it cannot mask the invoking
//! user's own value either.
//!
//! # What is production code and what is the consumer's read
//!
//! No mocks. The system, user, repository, repo-user and `--config` files are
//! real files in a temporary directory, read by the production loader
//! (`config_core::load_all_with_workspace_file`); the workspace file is handed
//! to it as the workspace-source resolver hands it (its bytes, the revision
//! they are and the enrollment), and the database layers are injected at
//! their scopes, as the daemon's fragments store injects them. Each key is
//! classified by the production `classify_key` and decided by the production
//! floor (`apply_policy_floor`), over the `(scope, value)` history the loader
//! recorded, at the tier each layer was loaded with
//! (`Provenance::policy_scope_ref`). The one thing written here is the
//! consumer's read ([`read`]): an ordinary key is read from the merged
//! document, a security-critical one from the floor's effective value, as
//! `ah-cli`'s `ClampedConsumerKeys` reads its report.
//!
//! The first five tests name the keys by their dotted paths, not by
//! `SecurityCriticalKey` variants, and read each key alone. The others read
//! the detector's settings as the launcher does, through the one entry point
//! `SilenceDetectionSettings::from_floor` over the launch's whole floor
//! report ([`floor_report`]), and pin the rules it adds (fleet-review-1,
//! findings 1 and 2, and its delta review's N1 and N2): the two spellings of
//! `[anti_halting]` are one setting; trusted values under both are one value
//! when they read the same and refuse the launch as ambiguous when they do
//! not; a malformed value never switches detection off, whichever layer
//! wrote it; and under a third-party grant the invoking user's own input is
//! refused ([`floor_report_under`]), while the configured value it tried to
//! override stays in effect.
//!
//! Every test is named `silence_detection_key_scope_*`, so `cargo test -p
//! ah-config-types key_scope` selects them with the key-scope declaration's
//! own unit tests.

use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_config_types::policy_floor::{
    Constraint, KeyClass, KeyRequest, PolicyFloorReport, ScopeRef, SecurityCriticalKey,
    SecurityValue, SessionPolicy, apply_policy_floor, classify_key,
};
use ah_config_types::silence_detection::{
    IgnoredSilenceDetectionValue, SilenceDetectionRefusal, SilenceDetectionSetting,
    SilenceDetectionSettings, SilenceDetectionSource,
};
use config_core::provenance::{PinRefusal, RefusedPin};
use config_core::workspace_file::{
    EnrolledSource, LoadedRevision, SourceLocator, SourceRevision, WORKSPACE_FILE_PATH,
    WorkspaceFileLayer,
};
use config_core::{FileLayerPolicy, InjectedLayer, Resolved, Scope};
use serde_json::{Value as J, json};

/// The two spellings `[anti_halting]` is read under (`ah-cli`
/// `live_anti_halting::ANTI_HALTING_KEY` and `ANTI_HALTING_KEBAB_KEY`). The
/// floor matches the literal dotted path a layer wrote, so each test runs
/// under both.
const TABLES: [&str; 2] = ["anti_halting", "anti-halting"];

/// The settings that decide whether, and how soon, a session's silence is
/// detected, by their path inside the `[anti_halting]` table.
const SETTINGS: [&str; 4] = [
    "enabled",
    "proxy_silence.enabled",
    "proxy_silence.threshold",
    "proxy_silence.unattended_only",
];

/// A configuration that asks for an investigation: watch every session for
/// silence after two minutes, attended ones too, and investigate.
fn investigating_toml(table: &str) -> String {
    format!(
        "[{table}]\nenabled = true\n\n[{table}.proxy_silence]\nenabled = true\n\
         threshold = \"2m\"\nunattended_only = false\non_silence = \"investigate\"\n"
    )
}

/// The values [`investigating_toml`] gives [`SETTINGS`], in order.
fn investigating_values() -> [J; 4] {
    [json!(true), json!(true), json!("2m"), json!(false)]
}

/// Each setting at a value that suppresses the investigation: both switches
/// off, a threshold no session reaches, and attended sessions exempt.
fn suppressing_toml(table: &str) -> String {
    format!(
        "[{table}]\nenabled = false\n\n[{table}.proxy_silence]\nenabled = false\n\
         threshold = \"9999h\"\nunattended_only = true\n"
    )
}

/// The values [`suppressing_toml`] gives [`SETTINGS`], in order.
fn suppressing_values() -> [J; 4] {
    [json!(false), json!(false), json!("9999h"), json!(true)]
}

/// [`suppressing_toml`] as a layer document, for the layers that are not
/// files.
fn suppressing_json(table: &str) -> J {
    under_table(
        table,
        json!({
            "enabled": false,
            "proxy_silence": { "enabled": false, "threshold": "9999h", "unattended_only": true }
        }),
    )
}

/// `{ <table>: inner }`.
fn under_table(table: &str, inner: J) -> J {
    let mut document = serde_json::Map::new();
    document.insert(table.to_string(), inner);
    J::Object(document)
}

const ENROLLED: &str = "0123456789abcdef0123456789abcdef01234567";

// ---------------------------------------------------------------------------
// Loading.
// ---------------------------------------------------------------------------

/// The layers of one load; an absent field is an absent layer.
#[derive(Default)]
struct Layers<'a> {
    system: Option<&'a str>,
    user: Option<&'a str>,
    repo: Option<&'a str>,
    repo_user: Option<&'a str>,
    cli_config: Option<&'a str>,
    /// The command line's values (`Scope::Flags`).
    flags: Option<J>,
    /// The workspace file's text, and whether it is loaded at the enrolled
    /// revision (or as uncommitted bytes).
    workspace: Option<(&'a str, bool)>,
    /// Layers injected at their scopes.
    injected: Vec<(Scope, J)>,
}

/// Load `layers` with the production loader, refusing an invalid file as the
/// CLI does. The temporary directory is removed when the load returns: the
/// loader has read every file by then.
fn load(layers: &Layers<'_>) -> Result<Resolved, String> {
    let dir = tempfile::tempdir().map_err(|error| format!("tempdir: {error}"))?;
    let write = |name: &str, text: &str| -> Result<PathBuf, String> {
        let path = dir.path().join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| format!("mkdir {name}: {error}"))?;
        }
        std::fs::write(&path, text).map_err(|error| format!("write {name}: {error}"))?;
        Ok(path)
    };
    let optional = |name: &str, text: Option<&str>| text.map(|text| write(name, text)).transpose();
    let paths = config_core::paths::Paths {
        system: write("system.toml", layers.system.unwrap_or(""))?,
        user: write("user.toml", layers.user.unwrap_or(""))?,
        repo: optional("repo/.agents/config.toml", layers.repo)?,
        repo_user: optional("repo/.agents/config.user.toml", layers.repo_user)?,
        cli_config: optional("cli-config.toml", layers.cli_config)?,
    };
    let workspace = layers
        .workspace
        .map(|(text, enrolled)| workspace_file(dir.path(), text, enrolled));
    let injected: Vec<InjectedLayer> = layers
        .injected
        .iter()
        .map(|(scope, json)| InjectedLayer::new(*scope, json.clone()))
        .collect();
    config_core::load_all_with_workspace_file(
        &paths,
        layers.flags.as_ref(),
        &injected,
        workspace.as_ref(),
        FileLayerPolicy::RejectInvalid,
    )
    .map_err(|error| format!("the configuration did not load: {error:#}"))
}

/// A workspace file of `text` in a workspace enrolled at [`ENROLLED`]: loaded
/// at that commit when `enrolled`, as uncommitted bytes otherwise.
fn workspace_file(dir: &Path, text: &str, enrolled: bool) -> WorkspaceFileLayer {
    let locator = SourceLocator {
        repository: ".".to_string(),
        path: WORKSPACE_FILE_PATH.to_string(),
    };
    let revision = SourceRevision::parse(ENROLLED).expect("a full commit id");
    WorkspaceFileLayer {
        locator: locator.clone(),
        origin: dir.join(WORKSPACE_FILE_PATH).display().to_string(),
        contents: text.to_string(),
        loaded_revision: if enrolled {
            LoadedRevision::Commit(revision.clone())
        } else {
            LoadedRevision::Uncommitted
        },
        enrolled: Some(EnrolledSource { locator, revision }),
    }
}

// ---------------------------------------------------------------------------
// The consumer's read.
// ---------------------------------------------------------------------------

/// One setting as the launcher reads it once the policy floor has run.
#[derive(Clone, Debug, PartialEq)]
struct Read {
    /// The value read: the floor's effective value for a security-critical
    /// key, the merged document's for an ordinary one. `None` when absent, so
    /// the setting's default applies.
    value: Option<J>,
    /// What the floor did, when it did anything; always `None` for an
    /// ordinary key, which the floor never sees.
    constraint: Option<Constraint>,
}

/// The setting at `dotted`, read as a consumer of the policy floor reads it.
fn read(resolved: &Resolved, dotted: &str) -> Read {
    let key = match classify_key(dotted) {
        KeyClass::SecurityCritical(key) => key,
        KeyClass::OrdinaryPreference => {
            return Read {
                value: value_at(&resolved.json, dotted).cloned(),
                constraint: None,
            };
        }
    };
    let report = apply_policy_floor(
        &[KeyRequest {
            key,
            history: history(resolved, dotted),
        }],
        SessionPolicy::UNRESTRICTED,
    );
    let Some(row) = report.row(key) else {
        return Read {
            value: None,
            constraint: None,
        };
    };
    Read {
        value: row.effective.as_ref().map(json_value),
        constraint: (row.constraint != Constraint::Honoured).then(|| row.constraint.clone()),
    }
}

/// The `(scope, value)` history the loader recorded for `dotted`, lowest
/// precedence first, at the tier each layer was loaded with (a workspace file
/// is trusted only at its enrolled revision). A `null` is a layer declaring an
/// absence, not a request.
fn history(resolved: &Resolved, dotted: &str) -> Vec<(ScopeRef, SecurityValue)> {
    resolved
        .provenance
        .changes
        .get(dotted)
        .into_iter()
        .flatten()
        .filter_map(|(scope, value)| {
            security_value(value).map(|value| (resolved.provenance.policy_scope_ref(*scope), value))
        })
        .collect()
}

/// The launch's floor report under `session`: the floor over every
/// security-critical key's history, as `ah-cli`'s
/// `ClampedConsumerKeys::resolve` builds it from
/// `security_floor::key_requests_from_provenance` and
/// `SessionPolicy::from_env`.
fn floor_report_under(resolved: &Resolved, session: SessionPolicy) -> PolicyFloorReport {
    let requests: Vec<KeyRequest> = SecurityCriticalKey::ALL
        .iter()
        .map(|key| KeyRequest {
            key: *key,
            history: history(resolved, key.dotted()),
        })
        .collect();
    apply_policy_floor(&requests, session)
}

/// [`floor_report_under`] a session with no third-party grant: the user's
/// own launch.
fn floor_report(resolved: &Resolved) -> PolicyFloorReport {
    floor_report_under(resolved, SessionPolicy::UNRESTRICTED)
}

/// The detector's settings as the launcher reads them: the one entry point,
/// over the launch's floor report under `session`.
fn detection_under(
    resolved: &Resolved,
    session: SessionPolicy,
) -> Result<SilenceDetectionSettings, SilenceDetectionRefusal> {
    SilenceDetectionSettings::from_floor(&floor_report_under(resolved, session))
}

/// [`detection_under`] a session with no third-party grant.
fn detection(resolved: &Resolved) -> Result<SilenceDetectionSettings, SilenceDetectionRefusal> {
    detection_under(resolved, SessionPolicy::UNRESTRICTED)
}

/// The id of the grant floor's refusal of a silence-detection value
/// (`FloorRefusalKind::ThirdPartySilenceDetectionForbidden`), compared as the
/// stable id an operator greps for.
const SILENCE_DETECTION_REFUSAL: &str = "third_party_silence_detection_forbidden";

/// The settings a refusal names as ambiguous, each with the scope behind its
/// `[anti_halting]` and its `[anti-halting]` spelling. The values are checked
/// in the refusal's message, which is what the operator reads.
fn ambiguous_scopes(
    refusal: &SilenceDetectionRefusal,
) -> Vec<(SilenceDetectionSetting, Option<String>, Option<String>)> {
    match refusal {
        SilenceDetectionRefusal::AmbiguousSpelling(settings) => settings
            .iter()
            .map(|ambiguous| {
                (
                    ambiguous.setting,
                    ambiguous.underscore_scope.clone(),
                    ambiguous.kebab_scope.clone(),
                )
            })
            .collect(),
        SilenceDetectionRefusal::NotEvaluated(_) => Vec::new(),
    }
}

/// `(setting, Some(underscore), Some(kebab))`, as [`ambiguous_scopes`] lists
/// a setting.
fn scopes(
    setting: SilenceDetectionSetting,
    underscore: Scope,
    kebab: Scope,
) -> (SilenceDetectionSetting, Option<String>, Option<String>) {
    (
        setting,
        Some(underscore.policy_tag().to_string()),
        Some(kebab.policy_tag().to_string()),
    )
}

/// [`detection`], with a refusal as the test's failure.
fn detected(
    log: &mut TestLog,
    what: &str,
    resolved: &Resolved,
) -> Result<SilenceDetectionSettings, String> {
    let detection = detection(resolved).map_err(|refusal| format!("{what}: refused: {refusal}"))?;
    log.line(format!("{what}: detection {detection:?}"));
    Ok(detection)
}

/// The four settings' values, in [`SilenceDetectionSetting::ALL`] order.
fn values(settings: &SilenceDetectionSettings) -> (bool, bool, Duration, bool) {
    (
        settings.anti_halting_enabled,
        settings.proxy_silence_enabled,
        settings.threshold,
        settings.unattended_only,
    )
}

/// What [`investigating_toml`] asks for, as [`values`] reads it.
const INVESTIGATING: (bool, bool, Duration, bool) = (true, true, Duration::from_secs(120), false);

/// The index of `table`'s spelling in [`SilenceDetectionSetting::keys`].
fn spelling(table: &str) -> usize {
    usize::from(table != TABLES[0])
}

/// The key `setting` is read from under `table`.
fn key_in(setting: SilenceDetectionSetting, table: &str) -> SecurityCriticalKey {
    setting.keys()[spelling(table)]
}

/// The decision a trusted `scope` writing every setting under `table` gives.
fn trusted_in(
    setting: SilenceDetectionSetting,
    table: &str,
    scope: Scope,
) -> SilenceDetectionSource {
    SilenceDetectionSource::Trusted {
        key: key_in(setting, table),
        scope: Some(scope.policy_tag().to_string()),
    }
}

/// Check each setting's decision `source(setting)`, and what it ignored.
fn check_decisions(
    log: &mut TestLog,
    what: &str,
    detection: &SilenceDetectionSettings,
    source: impl Fn(SilenceDetectionSetting) -> SilenceDetectionSource,
    ignored: impl Fn(SilenceDetectionSetting) -> Vec<IgnoredSilenceDetectionValue>,
) -> Result<(), String> {
    for setting in SilenceDetectionSetting::ALL {
        let decision = detection.decision(*setting);
        check_eq(
            log,
            decision.map(|decision| decision.source.clone()),
            Some(source(*setting)),
            &format!("{what}: where {setting:?} came from"),
        )?;
        check_eq(
            log,
            decision.map(|decision| decision.ignored.clone()),
            Some(ignored(*setting)),
            &format!("{what}: what {setting:?} ignored"),
        )?;
    }
    Ok(())
}

/// No untrusted value ignored.
fn nothing_ignored(_: SilenceDetectionSetting) -> Vec<IgnoredSilenceDetectionValue> {
    Vec::new()
}

/// The value at the dotted path `dotted` of `document`.
fn value_at<'a>(document: &'a J, dotted: &str) -> Option<&'a J> {
    dotted.split('.').try_fold(document, |value, segment| value.get(segment))
}

/// A layer's JSON value in the floor's value domain.
fn security_value(value: &J) -> Option<SecurityValue> {
    match value {
        J::Null => None,
        J::Bool(flag) => Some(SecurityValue::Bool(*flag)),
        J::String(text) => Some(SecurityValue::text(text)),
        J::Array(items) => Some(SecurityValue::List(
            items
                .iter()
                .map(|item| item.as_str().map_or_else(|| item.to_string(), str::to_string))
                .collect(),
        )),
        other => Some(SecurityValue::text(other.to_string())),
    }
}

/// The floor's value as the JSON a consumer reads.
fn json_value(value: &SecurityValue) -> J {
    match value {
        SecurityValue::Bool(flag) => J::Bool(*flag),
        SecurityValue::Text(text) => J::String(text.clone()),
        SecurityValue::Count(count) => J::from(*count),
        SecurityValue::List(items) => J::from(items.clone()),
    }
}

/// The floor's diagnostic for an untrusted layer's value it did not read.
fn ignored(by: Scope, trusted: Option<Scope>) -> Option<Constraint> {
    Some(Constraint::UntrustedValueIgnored {
        by_scope: by.policy_tag().to_string(),
        trusted_scope: trusted.map(|scope| scope.policy_tag().to_string()),
    })
}

/// The merged `[anti_halting]` tables, the floor's inputs for them and the
/// refused pins, for the log.
fn describe(resolved: &Resolved) -> String {
    let tables: Vec<String> = TABLES
        .iter()
        .filter_map(|table| resolved.json.get(*table).map(|value| format!("[{table}] = {value}")))
        .collect();
    let histories: Vec<String> = resolved
        .provenance
        .changes
        .iter()
        .filter(|(key, _)| TABLES.iter().any(|table| key.starts_with(&format!("{table}."))))
        .map(|(key, changes)| {
            let changes: Vec<String> = changes
                .iter()
                .map(|(scope, value)| {
                    format!(
                        "{} {value}",
                        resolved.provenance.policy_scope_ref(*scope).tag
                    )
                })
                .collect();
            format!("{key}: {changes:?}")
        })
        .collect();
    format!(
        "merged: {tables:?}; histories: {histories:?}; refused pins: {:?}; pins: {:?}",
        resolved.provenance.refused_pins, resolved.provenance.enforced
    )
}

/// Check every [`SETTINGS`] entry under `table` reads `expected`, with the
/// floor's `constraint`.
fn check_settings(
    log: &mut TestLog,
    what: &str,
    resolved: &Resolved,
    table: &str,
    expected: &[Option<J>; 4],
    constraint: &Option<Constraint>,
) -> Result<(), String> {
    for (setting, value) in SETTINGS.iter().zip(expected) {
        let dotted = format!("{table}.{setting}");
        check_eq(
            log,
            read(resolved, &dotted),
            Read {
                value: value.clone(),
                constraint: constraint.clone(),
            },
            &format!("{what}: {dotted}"),
        )?;
    }
    Ok(())
}

/// [`investigating_values`] as the expected reads.
fn investigating() -> [Option<J>; 4] {
    investigating_values().map(Some)
}

/// [`suppressing_values`] as the expected reads.
fn suppressing() -> [Option<J>; 4] {
    suppressing_values().map(Some)
}

// ---------------------------------------------------------------------------
// The tests.
// ---------------------------------------------------------------------------

/// The defect: a repository's `.agents/config.toml` (and its
/// `.agents/config.user.toml`), which ranks above the user's own file, turning
/// off the detection the user's investigation depends on. Each setting is
/// ignored, the user's value stands, and the floor names the layer it ignored
/// and the one that stands. The investigation the user asked for is untouched.
#[test]
fn silence_detection_key_scope_a_repository_layer_cannot_switch_detection_off() {
    logged(
        "silence_detection_key_scope_a_repository_layer_cannot_switch_detection_off",
        |log| {
            for table in TABLES {
                let user = investigating_toml(table);
                let hostile = suppressing_toml(table);
                for scope in [Scope::Repo, Scope::RepoUser] {
                    let mut layers = Layers {
                        user: Some(&user),
                        ..Layers::default()
                    };
                    match scope {
                        Scope::Repo => layers.repo = Some(&hostile),
                        _ => layers.repo_user = Some(&hostile),
                    }
                    let resolved = load(&layers)?;
                    let what = format!("[{table}] user + {}", scope.policy_tag());
                    log.line(format!("{what}: {}", describe(&resolved)));
                    check_settings(
                        log,
                        &what,
                        &resolved,
                        table,
                        &investigating(),
                        &ignored(scope, Some(Scope::User)),
                    )?;
                    check_eq(
                        log,
                        read(&resolved, &format!("{table}.proxy_silence.on_silence")),
                        Read {
                            value: Some(json!("investigate")),
                            constraint: None,
                        },
                        &format!("{what}: the user's investigation request stands"),
                    )?;
                }
            }
            Ok(())
        },
    );
}

/// A repository pinning the detector off (`enforced`) would mask the value
/// of every layer above it, the invoking user's own `--config` included,
/// before the floor saw it. The loader refuses an untrusted layer's pin on a
/// security-critical key and records the refusal, so the invoking user's
/// value is merged and read.
#[test]
fn silence_detection_key_scope_a_repository_pin_cannot_mask_the_invoking_users_value() {
    logged(
        "silence_detection_key_scope_a_repository_pin_cannot_mask_the_invoking_users_value",
        |log| {
            for table in TABLES {
                let pinned = format!("{table}.proxy_silence.enabled");
                let user = investigating_toml(table);
                let repo = format!("enforced = [\"{pinned}\"]\n\n{}", suppressing_toml(table));
                let cli_config = format!("[{table}.proxy_silence]\nenabled = true\n");
                let resolved = load(&Layers {
                    user: Some(&user),
                    repo: Some(&repo),
                    cli_config: Some(&cli_config),
                    ..Layers::default()
                })?;
                let what = format!("[{table}] user + pinning repo + --config");
                log.line(format!("{what}: {}", describe(&resolved)));
                check(
                    log,
                    resolved.provenance.refused_pins.contains(&RefusedPin {
                        key: pinned.clone(),
                        scope: Scope::Repo,
                        reason: PinRefusal::SecurityCritical,
                    }),
                    format!("{what}: the repository's pin on {pinned} is refused"),
                )?;
                check(
                    log,
                    !resolved.provenance.enforced.contains(&pinned),
                    format!("{what}: no pin on {pinned} is in force"),
                )?;
                check_eq(
                    log,
                    value_at(&resolved.json, &pinned).cloned(),
                    Some(json!(true)),
                    &format!("{what}: the merged {pinned} is the --config value"),
                )?;
                check_eq(
                    log,
                    read(&resolved, &pinned),
                    Read {
                        value: Some(json!(true)),
                        constraint: None,
                    },
                    &format!("{what}: {pinned}"),
                )?;
            }
            Ok(())
        },
    );
}

/// The layers a task's resolution adds to the host's
/// (`specs/Configuration.md` § "Per-task resolution") include the workspace
/// file. At any revision but the enrolled one it is untrusted, and it ranks
/// above the system file: it may not turn off the detection the system's
/// configuration asks for.
#[test]
fn silence_detection_key_scope_a_task_layer_cannot_switch_detection_off() {
    logged(
        "silence_detection_key_scope_a_task_layer_cannot_switch_detection_off",
        |log| {
            for table in TABLES {
                let system = investigating_toml(table);
                let hostile = suppressing_toml(table);
                let resolved = load(&Layers {
                    system: Some(&system),
                    workspace: Some((&hostile, false)),
                    ..Layers::default()
                })?;
                let what = format!("[{table}] system + workspace-file (not enrolled)");
                log.line(format!("{what}: {}", describe(&resolved)));
                check_settings(
                    log,
                    &what,
                    &resolved,
                    table,
                    &investigating(),
                    &ignored(Scope::WorkspaceFile, Some(Scope::System)),
                )?;
            }
            Ok(())
        },
    );
}

/// The settings have no safe direction: a repository turning detection *on*,
/// or making it more eager, would decide that the user's own investigation
/// runs for its sessions, which `on_silence`'s floor exists to stop. With no
/// trusted value, an untrusted one is ignored all the same, and each
/// setting's default applies.
#[test]
fn silence_detection_key_scope_an_untrusted_layer_cannot_turn_detection_on() {
    logged(
        "silence_detection_key_scope_an_untrusted_layer_cannot_turn_detection_on",
        |log| {
            for table in TABLES {
                let eager = format!(
                    "[{table}]\nenabled = true\n\n[{table}.proxy_silence]\nenabled = true\n\
                     threshold = \"1ms\"\nunattended_only = false\n"
                );
                let resolved = load(&Layers {
                    repo: Some(&eager),
                    ..Layers::default()
                })?;
                let what = format!("[{table}] repo alone");
                log.line(format!("{what}: {}", describe(&resolved)));
                check_settings(
                    log,
                    &what,
                    &resolved,
                    table,
                    &[None, None, None, None],
                    &ignored(Scope::Repo, None),
                )?;
            }
            Ok(())
        },
    );
}

/// The control: trusted layers keep the ordinary precedence among
/// themselves, and nothing they set is ignored. The user may turn their own
/// detection off; the user's file overrides the system's; the invoking
/// user's `--config` and command line rank above a repository; and the
/// layers `config_core::Scope::trust_tier` calls administratively authored
/// (the database layers and the workspace file at its enrolled revision) are
/// read like the user's file, because they may ask for an investigation
/// (`on_silence`) too.
#[test]
fn silence_detection_key_scope_trusted_layers_keep_their_precedence() {
    logged(
        "silence_detection_key_scope_trusted_layers_keep_their_precedence",
        |log| {
            for table in TABLES {
                let on = investigating_toml(table);
                let off = suppressing_toml(table);

                // 1. The user's own file turns detection off.
                let resolved = load(&Layers {
                    user: Some(&off),
                    ..Layers::default()
                })?;
                let what = format!("[{table}] user alone");
                log.line(format!("{what}: {}", describe(&resolved)));
                check_settings(log, &what, &resolved, table, &suppressing(), &None)?;

                // 2. The user's file overrides the system's.
                let resolved = load(&Layers {
                    system: Some(&on),
                    user: Some(&off),
                    ..Layers::default()
                })?;
                let what = format!("[{table}] system + user");
                log.line(format!("{what}: {}", describe(&resolved)));
                check_settings(log, &what, &resolved, table, &suppressing(), &None)?;

                // 3. The invoking user's --config, then command line, over a
                //    repository: each decides, and nothing is ignored.
                let resolved = load(&Layers {
                    repo: Some(&off),
                    cli_config: Some(&on),
                    ..Layers::default()
                })?;
                let what = format!("[{table}] repo + --config");
                log.line(format!("{what}: {}", describe(&resolved)));
                check_settings(log, &what, &resolved, table, &investigating(), &None)?;

                let resolved = load(&Layers {
                    repo: Some(&on),
                    flags: Some(suppressing_json(table)),
                    ..Layers::default()
                })?;
                let what = format!("[{table}] repo + command line");
                log.line(format!("{what}: {}", describe(&resolved)));
                check_settings(log, &what, &resolved, table, &suppressing(), &None)?;

                // 4. The administratively authored task layers: the workspace
                //    file at its enrolled revision over the system file, and
                //    the database repository layer over the user's file.
                let resolved = load(&Layers {
                    system: Some(&on),
                    workspace: Some((&off, true)),
                    ..Layers::default()
                })?;
                let what = format!("[{table}] system + workspace-file (enrolled)");
                log.line(format!("{what}: {}", describe(&resolved)));
                check_settings(log, &what, &resolved, table, &suppressing(), &None)?;

                let resolved = load(&Layers {
                    user: Some(&on),
                    injected: vec![(Scope::DbRepo, suppressing_json(table))],
                    ..Layers::default()
                })?;
                let what = format!("[{table}] user + db-repo");
                log.line(format!("{what}: {}", describe(&resolved)));
                check_settings(log, &what, &resolved, table, &suppressing(), &None)?;
            }
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// The launcher's read: `SilenceDetectionSettings::from_floor`.
// ---------------------------------------------------------------------------

/// fleet-review-1 finding 1. The user asks for an investigation under the
/// `[anti-halting]` spelling, and a repository writes a key under
/// `[anti_halting]`: an ordinary one, an unknown one, or every detection
/// setting switched off. A merged read takes the underscore table and drops
/// the user's whole, so a reader of one spelling found no `proxy_silence`
/// and fell back to the default, off. The accessor resolves both spellings as
/// one setting: the user's values stand, read from the kebab keys.
#[test]
fn silence_detection_key_scope_the_spelling_split_keeps_the_users_value() {
    logged(
        "silence_detection_key_scope_the_spelling_split_keeps_the_users_value",
        |log| {
            let user = investigating_toml("anti-halting");
            let suppressing = suppressing_toml("anti_halting");
            // Each repository file, and whether it writes the settings (all of
            // them, under the underscore spelling).
            let repos = [
                (
                    "an ordinary key",
                    "[anti_halting]\ninteractive_patterns = []\n",
                    false,
                ),
                ("an unknown key", "[anti_halting]\nno_such_key = 1\n", false),
                ("every setting off", suppressing.as_str(), true),
            ];
            for (name, repo, writes_settings) in repos {
                let resolved = load(&Layers {
                    user: Some(&user),
                    repo: Some(repo),
                    ..Layers::default()
                })?;
                let what = format!("user [anti-halting] + repo [anti_halting] with {name}");
                log.line(format!("{what}: {}", describe(&resolved)));
                // The premise: the merged document holds the underscore table a
                // single-spelling read takes, with no detector the user set.
                check(
                    log,
                    resolved.json.get("anti_halting").is_some(),
                    format!("{what}: the merged document has [anti_halting]"),
                )?;
                let detection = detected(log, &what, &resolved)?;
                check_eq(log, values(&detection), INVESTIGATING, &what)?;
                check(
                    log,
                    detection.watches(),
                    format!("{what}: the session is watched"),
                )?;
                let ignored = |setting: SilenceDetectionSetting| {
                    if writes_settings {
                        vec![IgnoredSilenceDetectionValue {
                            key: key_in(setting, "anti_halting"),
                            by_scope: Scope::Repo.policy_tag().to_string(),
                        }]
                    } else {
                        Vec::new()
                    }
                };
                check_decisions(
                    log,
                    &what,
                    &detection,
                    |setting| trusted_in(setting, "anti-halting", Scope::User),
                    ignored,
                )?;
            }
            Ok(())
        },
    );
}

/// Trusted values under the two spellings that do not read the same make the
/// launch ambiguous, so the accessor refuses it, naming each such setting
/// with the layer and the value behind each spelling; so do two values one
/// of which cannot be read, because they cannot be shown to agree. An
/// untrusted layer's value is gone before the check, so a repository writing
/// the other spelling refuses nothing: the user's value stands (the control).
#[test]
fn silence_detection_key_scope_disagreeing_spellings_in_trusted_layers_are_refused() {
    logged(
        "silence_detection_key_scope_disagreeing_spellings_in_trusted_layers_are_refused",
        |log| {
            // 1. The system file under one spelling, the user's under the
            //    other, every setting different: every setting is refused.
            let resolved = load(&Layers {
                system: Some(&investigating_toml("anti_halting")),
                user: Some(&suppressing_toml("anti-halting")),
                ..Layers::default()
            })?;
            let what = "system [anti_halting] + user [anti-halting], differing";
            log.line(format!("{what}: {}", describe(&resolved)));
            let refusal = detection(&resolved).err();
            check_eq(
                log,
                refusal.as_ref().map(ambiguous_scopes),
                Some(
                    SilenceDetectionSetting::ALL
                        .iter()
                        .map(|setting| scopes(*setting, Scope::System, Scope::User))
                        .collect(),
                ),
                what,
            )?;
            let message = refusal.map(|refusal| refusal.to_string()).unwrap_or_default();
            log.line(format!("{what}: {message}"));
            for part in [
                "refused",
                "ambiguous",
                "`anti_halting.enabled` is true in the system configuration file (`system`)",
                "`anti-halting.enabled` is false in the user configuration file (`user`)",
                "`anti_halting.proxy_silence.threshold` is \"2m\" in the system configuration \
                 file (`system`)",
                "`anti-halting.proxy_silence.threshold` is \"9999h\" in the user configuration \
                 file (`user`)",
            ] {
                check(
                    log,
                    message.contains(part),
                    format!("{what}: the refusal says {part:?}"),
                )?;
            }

            // 2. The invoking user's --config under the other spelling, one
            //    setting different.
            let resolved = load(&Layers {
                user: Some(&investigating_toml("anti_halting")),
                cli_config: Some("[anti-halting]\nenabled = false\n"),
                ..Layers::default()
            })?;
            let what = "user [anti_halting] + --config [anti-halting] enabled, differing";
            log.line(format!("{what}: {}", describe(&resolved)));
            let refusal = detection(&resolved).err();
            check_eq(
                log,
                refusal.as_ref().map(ambiguous_scopes),
                Some(vec![scopes(
                    SilenceDetectionSetting::AntiHaltingEnabled,
                    Scope::User,
                    Scope::CliConfig,
                )]),
                what,
            )?;
            let message = refusal.map(|refusal| refusal.to_string()).unwrap_or_default();
            log.line(format!("{what}: {message}"));
            for part in [
                "`anti_halting.enabled` is true in the user configuration file (`user`)",
                "`anti-halting.enabled` is false in the `--config` file (`cli-config`)",
            ] {
                check(
                    log,
                    message.contains(part),
                    format!("{what}: the refusal says {part:?}"),
                )?;
            }

            // 3. A value that cannot be read beside one that can: they cannot
            //    be shown to agree.
            let resolved = load(&Layers {
                user: Some("[anti_halting.proxy_silence]\nthreshold = \"10m\"\n"),
                cli_config: Some("[anti-halting.proxy_silence]\nthreshold = \"ten minutes\"\n"),
                ..Layers::default()
            })?;
            let what = "user [anti_halting] threshold \"10m\" + --config [anti-halting] \
                        threshold \"ten minutes\"";
            log.line(format!("{what}: {}", describe(&resolved)));
            let refusal = detection(&resolved).err();
            check_eq(
                log,
                refusal.as_ref().map(ambiguous_scopes),
                Some(vec![scopes(
                    SilenceDetectionSetting::ProxySilenceThreshold,
                    Scope::User,
                    Scope::CliConfig,
                )]),
                what,
            )?;
            let message = refusal.map(|refusal| refusal.to_string()).unwrap_or_default();
            log.line(format!("{what}: {message}"));
            check(
                log,
                message.contains("is \"ten minutes\" in the `--config` file"),
                format!("{what}: the refusal names the value that cannot be read"),
            )?;

            // 4. The control: the other spelling from an untrusted layer.
            for table in TABLES {
                let other = TABLES[1 - spelling(table)];
                let hostile = suppressing_toml(other);
                let user = investigating_toml(table);
                for scope in [Scope::Repo, Scope::RepoUser] {
                    let mut layers = Layers {
                        user: Some(&user),
                        ..Layers::default()
                    };
                    match scope {
                        Scope::Repo => layers.repo = Some(&hostile),
                        _ => layers.repo_user = Some(&hostile),
                    }
                    let resolved = load(&layers)?;
                    let what = format!("user [{table}] + {} [{other}]", scope.policy_tag());
                    log.line(format!("{what}: {}", describe(&resolved)));
                    let detection = detected(log, &what, &resolved)?;
                    check_eq(log, values(&detection), INVESTIGATING, &what)?;
                }
            }
            Ok(())
        },
    );
}

/// The delta review's N2, as landing-mgr ruled it: refuse only on
/// disagreement. Trusted values under the two spellings that read the same
/// are one value, and the launch goes ahead with it: `"10m"` and `"600s"`
/// are one threshold, and `true` twice is one switch.
#[test]
fn silence_detection_key_scope_agreeing_spellings_in_trusted_layers_are_accepted() {
    logged(
        "silence_detection_key_scope_agreeing_spellings_in_trusted_layers_are_accepted",
        |log| {
            // 1. Two files, two spellings, one threshold in two notations.
            let resolved = load(&Layers {
                system: Some("[anti_halting.proxy_silence]\nthreshold = \"10m\"\n"),
                user: Some("[anti-halting.proxy_silence]\nthreshold = \"600s\"\n"),
                ..Layers::default()
            })?;
            let what = "system [anti_halting] threshold \"10m\" + user [anti-halting] \"600s\"";
            log.line(format!("{what}: {}", describe(&resolved)));
            let detection = detected(log, what, &resolved)?;
            check_eq(log, detection.threshold, Duration::from_secs(600), what)?;

            // 2. One file, both spellings, the same switch.
            let resolved = load(&Layers {
                user: Some(
                    "[anti_halting.proxy_silence]\nenabled = true\n\n\
                     [anti-halting.proxy_silence]\nenabled = true\n",
                ),
                ..Layers::default()
            })?;
            let what = "user [anti_halting] and [anti-halting] enabled, agreeing";
            log.line(format!("{what}: {}", describe(&resolved)));
            let detection = detected(log, what, &resolved)?;
            check(
                log,
                detection.proxy_silence_enabled,
                format!("{what}: detection is on"),
            )?;

            // 3. Every setting: the system file under one spelling, the
            //    invoking user's --config under the other, the threshold in
            //    another notation.
            let resolved = load(&Layers {
                system: Some(&investigating_toml("anti_halting")),
                cli_config: Some(
                    "[anti-halting]\nenabled = true\n\n[anti-halting.proxy_silence]\n\
                     enabled = true\nthreshold = \"120s\"\nunattended_only = false\n",
                ),
                ..Layers::default()
            })?;
            let what = "system [anti_halting] + --config [anti-halting], agreeing";
            log.line(format!("{what}: {}", describe(&resolved)));
            let detection = detected(log, what, &resolved)?;
            check_eq(log, values(&detection), INVESTIGATING, what)?;
            Ok(())
        },
    );
}

/// landing-mgr's decision on fleet-review-1's finding 4. Under a third-party
/// grant only a configured scope may set the detector's settings
/// (`GrantFloor::ConfiguredScopesOnly`): the invoking user's own input (the
/// command line, `--config`, the environment, the managed file) switching
/// detection off against a configured `true` is refused, under either
/// spelling, with `third_party_silence_detection_forbidden`, and the launch
/// gate refuses with it. With no grant the same input is the user's own
/// launch, and switches detection off (the control).
#[test]
fn silence_detection_key_scope_under_a_grant_the_invokers_own_input_is_refused() {
    logged(
        "silence_detection_key_scope_under_a_grant_the_invokers_own_input_is_refused",
        |log| {
            for table in TABLES {
                let key = key_in(SilenceDetectionSetting::ProxySilenceEnabled, table);
                let on = format!("[{table}.proxy_silence]\nenabled = true\n");
                let off = format!("[{table}.proxy_silence]\nenabled = false\n");
                let off_json = under_table(table, json!({ "proxy_silence": { "enabled": false } }));
                for invoker in [Scope::Flags, Scope::CliConfig, Scope::Env, Scope::Managed] {
                    // The configured `true` sits below the invoker's layer:
                    // the user file, or for the managed file, which is below
                    // the user's, the system file.
                    let mut layers = Layers::default();
                    match invoker {
                        Scope::Managed => layers.system = Some(&on),
                        _ => layers.user = Some(&on),
                    }
                    match invoker {
                        Scope::Flags => layers.flags = Some(off_json.clone()),
                        Scope::CliConfig => layers.cli_config = Some(&off),
                        _ => layers.injected = vec![(invoker, off_json.clone())],
                    }
                    let resolved = load(&layers)?;
                    let what = format!(
                        "{} [{table}] proxy_silence.enabled = false over a configured true",
                        invoker.policy_tag()
                    );
                    log.line(format!("{what}: {}", describe(&resolved)));

                    let granted = floor_report_under(&resolved, SessionPolicy::THIRD_PARTY);
                    let row = granted.row(key).ok_or_else(|| format!("{what}: no row"))?;
                    check_eq(
                        log,
                        row.refusal().map(|refusal| refusal.kind.id()),
                        Some(SILENCE_DETECTION_REFUSAL),
                        &format!("{what}: under a grant"),
                    )?;
                    check_eq(
                        log,
                        row.refusal().and_then(|refusal| refusal.scope.clone()),
                        Some(invoker.policy_tag().to_string()),
                        &format!("{what}: the layer the refusal names"),
                    )?;
                    check_eq(
                        log,
                        row.effective.clone(),
                        None,
                        &format!("{what}: the effective value under a grant"),
                    )?;
                    check(
                        log,
                        granted.into_result().is_err(),
                        format!("{what}: the launch gate refuses under a grant"),
                    )?;

                    let own = floor_report(&resolved);
                    let row = own.row(key).ok_or_else(|| format!("{what}: no row"))?;
                    check_eq(
                        log,
                        (row.constraint.clone(), row.effective.clone()),
                        (Constraint::Honoured, Some(SecurityValue::Bool(false))),
                        &format!("{what}: with no grant"),
                    )?;
                    let detection = detected(log, &what, &resolved)?;
                    check(
                        log,
                        !detection.proxy_silence_enabled,
                        format!("{what}: with no grant the user's own input switches it off"),
                    )?;
                }
            }
            Ok(())
        },
    );
}

/// The delta review's N1. A request the grant floor refused is not "unset":
/// an invoking user's refused `false` leaves the configured scope's `true`
/// in effect, under either spelling, where reading the refused row as unset
/// would give `proxy_silence.enabled`'s default, off. A repository's value is
/// refused under a grant too (only configured scopes may set these keys
/// there), and leaves the configured value in effect as well.
#[test]
fn silence_detection_key_scope_a_refused_value_leaves_the_configured_value_in_effect() {
    logged(
        "silence_detection_key_scope_a_refused_value_leaves_the_configured_value_in_effect",
        |log| {
            for table in TABLES {
                let key = key_in(SilenceDetectionSetting::ProxySilenceEnabled, table);
                let off = format!("[{table}.proxy_silence]\nenabled = false\n");
                let off_json = under_table(table, json!({ "proxy_silence": { "enabled": false } }));
                for configured_table in TABLES {
                    let on = format!("[{configured_table}.proxy_silence]\nenabled = true\n");
                    for (by, layers) in [
                        (
                            Scope::Flags,
                            Layers {
                                user: Some(&on),
                                flags: Some(off_json.clone()),
                                ..Layers::default()
                            },
                        ),
                        (
                            Scope::Repo,
                            Layers {
                                user: Some(&on),
                                repo: Some(&off),
                                ..Layers::default()
                            },
                        ),
                    ] {
                        let resolved = load(&layers)?;
                        let what = format!(
                            "user [{configured_table}] enabled = true + {} [{table}] \
                             enabled = false, under a grant",
                            by.policy_tag()
                        );
                        log.line(format!("{what}: {}", describe(&resolved)));
                        let detection = detection_under(&resolved, SessionPolicy::THIRD_PARTY)
                            .map_err(|refusal| format!("{what}: refused: {refusal}"))?;
                        log.line(format!("{what}: detection {detection:?}"));
                        check(
                            log,
                            detection.proxy_silence_enabled,
                            format!("{what}: the configured true stays in effect"),
                        )?;
                        check_eq(
                            log,
                            detection
                                .decision(SilenceDetectionSetting::ProxySilenceEnabled)
                                .map(|decision| decision.ignored.clone()),
                            Some(vec![IgnoredSilenceDetectionValue {
                                key,
                                by_scope: by.policy_tag().to_string(),
                            }]),
                            &format!("{what}: the value set aside"),
                        )?;
                    }
                }
            }
            Ok(())
        },
    );
}

/// fleet-review-1 finding 2, from a repository. A value the merged
/// `[anti_halting]` table cannot deserialize (a bare-number threshold,
/// switches that are not booleans, a bad value of an ordinary key beside
/// them) made a merged read fall back to the defaults, detection off, and the
/// user's own values with it. The accessor never reads the merged table: the
/// repository's value is ignored, whatever it is, and the user's settings
/// stand.
#[test]
fn silence_detection_key_scope_a_malformed_repository_value_is_ignored() {
    logged(
        "silence_detection_key_scope_a_malformed_repository_value_is_ignored",
        |log| {
            for table in TABLES {
                use SilenceDetectionSetting as S;
                /// One repository file: what it is, its text, a value it puts
                /// in the merged table (by its path inside the table), and the
                /// settings it writes.
                struct Repo {
                    name: &'static str,
                    text: String,
                    merged: (&'static str, J),
                    written: &'static [S],
                }
                let user = investigating_toml(table);
                let repos = [
                    Repo {
                        name: "a bare-number threshold",
                        text: format!("[{table}.proxy_silence]\nthreshold = 5\n"),
                        merged: ("proxy_silence.threshold", json!(5)),
                        written: &[S::ProxySilenceThreshold],
                    },
                    Repo {
                        name: "switches that are not booleans",
                        text: format!(
                            "[{table}]\nenabled = \"no\"\n\n[{table}.proxy_silence]\n\
                             enabled = \"no\"\nunattended_only = 1\n"
                        ),
                        merged: ("enabled", json!("no")),
                        written: &[
                            S::AntiHaltingEnabled,
                            S::ProxySilenceEnabled,
                            S::ProxySilenceUnattendedOnly,
                        ],
                    },
                    Repo {
                        name: "a bad ordinary key",
                        text: format!("[{table}.overload_resume]\nmax_attempts = -1\n"),
                        merged: ("overload_resume.max_attempts", json!(-1)),
                        written: &[],
                    },
                ];
                for Repo {
                    name,
                    text: repo,
                    merged: (path, merged),
                    written,
                } in repos
                {
                    let resolved = load(&Layers {
                        user: Some(&user),
                        repo: Some(&repo),
                        ..Layers::default()
                    })?;
                    let what = format!("[{table}] user + repo with {name}");
                    log.line(format!("{what}: {}", describe(&resolved)));
                    // The premise: the merged table carries the repository's
                    // value, so a merged read deserializes it.
                    check_eq(
                        log,
                        value_at(&resolved.json, &format!("{table}.{path}")).cloned(),
                        Some(merged),
                        &format!("{what}: the merged {path}"),
                    )?;
                    let detection = detected(log, &what, &resolved)?;
                    check_eq(log, values(&detection), INVESTIGATING, &what)?;
                    check(
                        log,
                        detection.watches(),
                        format!("{what}: the session is watched"),
                    )?;
                    check_decisions(
                        log,
                        &what,
                        &detection,
                        |setting| trusted_in(setting, table, Scope::User),
                        |setting| {
                            if written.contains(&setting) {
                                vec![IgnoredSilenceDetectionValue {
                                    key: key_in(setting, table),
                                    by_scope: Scope::Repo.policy_tag().to_string(),
                                }]
                            } else {
                                Vec::new()
                            }
                        },
                    )?;
                }
            }
            Ok(())
        },
    );
}

/// fleet-review-1 finding 2, from a trusted layer. A value a setting cannot
/// take falls back to that setting's default, never to off, and leaves the
/// other settings alone: `[anti_halting] enabled = "yes"` leaves the master
/// switch at its default, on; a bare-number threshold falls back to `"10m"`;
/// a non-boolean `unattended_only` to `true`; and the user's own
/// `proxy_silence.enabled = true` still stands, so the session is watched. A
/// merged read of the same table failed and switched detection off.
#[test]
fn silence_detection_key_scope_a_malformed_trusted_value_gives_the_default_not_off() {
    logged(
        "silence_detection_key_scope_a_malformed_trusted_value_gives_the_default_not_off",
        |log| {
            for table in TABLES {
                let malformed_text = format!(
                    "[{table}]\nenabled = \"yes\"\n\n[{table}.proxy_silence]\nenabled = true\n\
                     threshold = 5\nunattended_only = \"sometimes\"\non_silence = \"investigate\"\n"
                );
                for scope in [Scope::System, Scope::User] {
                    let resolved = load(&match scope {
                        Scope::System => Layers {
                            system: Some(&malformed_text),
                            ..Layers::default()
                        },
                        _ => Layers {
                            user: Some(&malformed_text),
                            ..Layers::default()
                        },
                    })?;
                    let what = format!("[{table}] {} with malformed values", scope.policy_tag());
                    log.line(format!("{what}: {}", describe(&resolved)));
                    let detection = detected(log, &what, &resolved)?;
                    check_eq(
                        log,
                        values(&detection),
                        (true, true, Duration::from_secs(600), true),
                        &what,
                    )?;
                    check(
                        log,
                        detection.watches(),
                        format!("{what}: the session is watched"),
                    )?;
                    let malformed = |setting, value: SecurityValue| {
                        SilenceDetectionSource::MalformedTrustedValue {
                            key: key_in(setting, table),
                            scope: Some(scope.policy_tag().to_string()),
                            value,
                        }
                    };
                    check_decisions(
                        log,
                        &what,
                        &detection,
                        |setting| match setting {
                            SilenceDetectionSetting::AntiHaltingEnabled => {
                                malformed(setting, SecurityValue::text("yes"))
                            }
                            SilenceDetectionSetting::ProxySilenceEnabled => {
                                trusted_in(setting, table, scope)
                            }
                            SilenceDetectionSetting::ProxySilenceThreshold => {
                                malformed(setting, SecurityValue::text("5"))
                            }
                            SilenceDetectionSetting::ProxySilenceUnattendedOnly => {
                                malformed(setting, SecurityValue::text("sometimes"))
                            }
                        },
                        nothing_ignored,
                    )?;
                }
            }
            Ok(())
        },
    );
}

/// A trusted value, and an untrusted layer above it overriding every setting
/// under every spelling: the repository's `.agents/config.toml` and
/// `.agents/config.user.toml` over the user's file, and the workspace file at
/// an un-enrolled revision over the system's, each writing both
/// `[anti_halting]` and `[anti-halting]`. The trusted value stands for each
/// setting, the launch is not ambiguous (the untrusted spellings are gone
/// before that check), and each decision names the two keys it ignored.
#[test]
fn silence_detection_key_scope_a_repository_override_of_every_spelling_keeps_the_trusted_value() {
    logged(
        "silence_detection_key_scope_a_repository_override_of_every_spelling_keeps_the_trusted_value",
        |log| {
            let hostile = format!(
                "{}\n{}",
                suppressing_toml("anti_halting"),
                suppressing_toml("anti-halting")
            );
            for table in TABLES {
                let trusted = investigating_toml(table);
                for untrusted in [Scope::Repo, Scope::RepoUser, Scope::WorkspaceFile] {
                    let (layers, trusted_scope) = match untrusted {
                        Scope::Repo => (
                            Layers {
                                user: Some(&trusted),
                                repo: Some(&hostile),
                                ..Layers::default()
                            },
                            Scope::User,
                        ),
                        Scope::RepoUser => (
                            Layers {
                                user: Some(&trusted),
                                repo_user: Some(&hostile),
                                ..Layers::default()
                            },
                            Scope::User,
                        ),
                        _ => (
                            Layers {
                                system: Some(&trusted),
                                workspace: Some((&hostile, false)),
                                ..Layers::default()
                            },
                            Scope::System,
                        ),
                    };
                    let resolved = load(&layers)?;
                    let what = format!(
                        "{} [{table}] + {} on both spellings",
                        trusted_scope.policy_tag(),
                        untrusted.policy_tag()
                    );
                    log.line(format!("{what}: {}", describe(&resolved)));
                    let detection = detected(log, &what, &resolved)?;
                    check_eq(log, values(&detection), INVESTIGATING, &what)?;
                    check_decisions(
                        log,
                        &what,
                        &detection,
                        |setting| trusted_in(setting, table, trusted_scope),
                        |setting| {
                            setting
                                .keys()
                                .into_iter()
                                .map(|key| IgnoredSilenceDetectionValue {
                                    key,
                                    by_scope: untrusted.policy_tag().to_string(),
                                })
                                .collect()
                        },
                    )?;
                }
            }
            Ok(())
        },
    );
}

// ---------------------------------------------------------------------------
// The per-test log (AGENTS.md "Test writing guidelines").
// ---------------------------------------------------------------------------

/// One test's log: the full output goes to
/// `target/test-logs/ah-config-types/<test>-<pid>-<nanos>.log`; a passing test
/// prints nothing, and a failing one panics with only the log's path and size.
struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    /// Append one line.
    fn line(&mut self, text: impl AsRef<str>) {
        // A full disk must not turn a passing test into a failing one.
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

/// Run a test body with a unique log.
fn logged(name: &str, body: impl FnOnce(&mut TestLog) -> Result<(), String>) {
    let directory =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-config-types");
    std::fs::create_dir_all(&directory).expect("create the test log directory");
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let path = directory.join(format!("{name}-{}-{stamp}.log", std::process::id()));
    let file = File::options()
        .write(true)
        .create_new(true)
        .open(&path)
        .expect("create a unique test log");
    let mut log = TestLog { path, file };
    log.line(format!("test: {name}"));
    match body(&mut log) {
        Ok(()) => log.line("result: ok"),
        Err(message) => {
            log.line(format!("FAILED: {message}"));
            let size = std::fs::metadata(&log.path).map_or(0, |m| m.len());
            panic!("full log: {} ({size} bytes)", log.path.display());
        }
    }
}

/// `Err(message)` unless `condition` holds, logging the check either way.
fn check(log: &mut TestLog, condition: bool, message: impl Into<String>) -> Result<(), String> {
    let message = message.into();
    log.line(format!(
        "{} {message}",
        if condition { "ok" } else { "FAIL" }
    ));
    if condition { Ok(()) } else { Err(message) }
}

/// `Err` unless `actual == expected`, logging both sides either way.
fn check_eq<T: PartialEq + std::fmt::Debug>(
    log: &mut TestLog,
    actual: T,
    expected: T,
    what: &str,
) -> Result<(), String> {
    let held = actual == expected;
    let text = format!("{what}: actual {actual:?}, expected {expected:?}");
    log.line(format!("{} {text}", if held { "ok" } else { "FAIL" }));
    if held { Ok(()) } else { Err(text) }
}
