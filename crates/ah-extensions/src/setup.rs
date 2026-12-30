// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An Extension's setup plan (`specs/Extensions.md` § "`[setup]`: adapting an
//! Extension after installation" and § "The setup plan and its operations";
//! milestone VA-I4).
//!
//! - [`SetupSection`] is the manifest's optional `[setup]` table: the setup
//!   prompt (a file reference) and the execution profile the setup session runs
//!   under.
//! - [`SetupOperation`] is one typed change a plan lists: a configuration key at
//!   a scope, an execution profile named `ext:<extension>/<id>`, or a file in
//!   the Extension's state directory. Bindings and credential references are
//!   not operations yet, so a plan naming one does not parse.
//! - [`validate_plan`] checks a whole plan against what a setup session may
//!   change, and names the first operation it may not make. The configuration
//!   keys a setup writes are the options its Extension's manifest declares.
//! - [`refused_setup_fragment_key`] applies the same rule to a setup's
//!   configuration fragment as it is merged into a layer, and
//!   [`ignore_unwritable_setup_options`] takes out of it the values of options
//!   the installed manifest now declares as `secret-ref` or `json`.
//! - [`leave_out_setup_profiles`] takes the execution profiles out of a setup's
//!   fragment as it is merged into a layer: a setup creates no profile until the
//!   hub checks that it is narrower than the install grant.
//! - [`plan_hash`] is the hash the plan's approval request is bound to.
//!
//! This module is pure: it neither reads nor writes configuration. The hub
//! applies and reverts the operations (`ah-rest-server`'s `extension_setup`).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::schema::{ExtensionManifest, OptionType};

/// The manifest's `[setup]` table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetupSection {
    /// The setup prompt, a file reference like `readme`.
    pub prompt: String,
    /// The profile the setup session runs under; the built-in narrow
    /// `extension-setup` when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_profile: Option<String>,
}

/// The execution profile a setup session runs under when the manifest names
/// none.
pub const DEFAULT_SETUP_PROFILE: &str = "extension-setup";

/// A configuration scope a `config_key` operation writes at, one of the
/// database tiers of the hub's configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupScope {
    /// The organization's own configuration.
    Org,
    /// A team's configuration, named by `scope_key`.
    Team,
    /// A workspace's configuration, named by `scope_key`.
    Workspace,
    /// A repository's configuration held by the hub, named by `scope_key`.
    Repo,
}

/// One typed operation of a setup plan.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SetupOperation {
    /// Set a configuration key at a scope. `scope_key` names the team,
    /// workspace or repository (empty for `org`).
    ConfigKey {
        /// The scope the key is written at.
        scope: SetupScope,
        /// The team, workspace or repository (empty for `org`).
        #[serde(default)]
        scope_key: String,
        /// A dotted key, `section.sub.key`.
        key: String,
        /// The key's new value.
        value: serde_json::Value,
    },
    /// Create or replace the execution profile `ext:<extension>/<id>`.
    ExecutionProfile {
        /// The profile's id within the Extension (`[a-z0-9-]`, at most 64).
        id: String,
        /// The profile's table.
        profile: serde_json::Value,
    },
    /// Write a file in the Extension's state directory.
    StateFile {
        /// The path relative to the state directory.
        path: String,
        /// The file's contents.
        contents: String,
    },
}

impl SetupOperation {
    /// A short name for the operation's target, for records and messages.
    pub fn target(&self, extension: &str) -> String {
        match self {
            Self::ConfigKey {
                scope,
                scope_key,
                key,
                ..
            } => {
                let scope = serde_json::to_value(scope)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_default();
                if scope_key.is_empty() {
                    format!("config {scope}: {key}")
                } else {
                    format!("config {scope} {scope_key}: {key}")
                }
            }
            Self::ExecutionProfile { id, .. } => {
                format!("execution profile {}", profile_name(extension, id))
            }
            Self::StateFile { path, .. } => format!("state file {path}"),
        }
    }
}

/// The name of an execution profile a setup creates.
pub fn profile_name(extension: &str, id: &str) -> String {
    format!("ext:{extension}/{id}")
}

/// Why a plan is refused, naming the first operation a setup may not make.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("operation {index}: {reason}")]
pub struct PlanRefusal {
    /// The refused operation's position in the plan.
    pub index: usize,
    /// Why a setup may not make it.
    pub reason: String,
}

/// The most operations one plan may list.
pub const MAX_OPERATIONS: usize = 256;
/// The largest state file a plan may write, in bytes.
pub const MAX_STATE_FILE_BYTES: usize = 1 << 20;

/// The name of every setup's own configuration fragment:
/// `extension-setup:<extension>` (`specs/Extensions.md` § "Where the
/// operations write").
pub const SETUP_FRAGMENT_PREFIX: &str = "extension-setup:";

/// The setup fragment's name for `extension`.
pub fn setup_fragment_name(extension: &str) -> String {
    format!("{SETUP_FRAGMENT_PREFIX}{extension}")
}

/// The Extension whose setup owns the fragment `name`, if `name` is a setup's
/// own fragment ([`SETUP_FRAGMENT_PREFIX`]).
pub fn setup_fragment_extension(name: &str) -> Option<&str> {
    name.strip_prefix(SETUP_FRAGMENT_PREFIX)
}

/// The section of the Extensions' configuration (`extensions.<name>.*`,
/// `specs/Extensions.md` § "Reserved names").
const EXTENSIONS: &str = "extensions";

/// The table of an Extension's own options under `extensions.<name>`.
const OPTIONS: &str = "options";

/// The table an Extension's options are stored in,
/// `extensions.<extension>.options` (`specs/Extensions.md` § "Options &
/// Schema-Driven Dialogs").
pub fn options_table(extension: &str) -> [&str; 3] {
    [EXTENSIONS, extension, OPTIONS]
}

/// Whether a `config_key` operation of a setup of `extension`, whose installed
/// manifest is `manifest`, may write `value` at the dotted `key`; `Err` says
/// why not (`specs/Extensions.md` § "The setup plan and its operations").
///
/// An allow-list, not a list of what is refused: a setup writes one option the
/// manifest declares, `extensions.<extension>.options.<key>` spelled exactly
/// so, with a value that option's type accepts, as `ah extensions options
/// --set` stores it (a string). Every other key is refused, and so is one a
/// later release adds, until this says otherwise: the Extension's enablement,
/// grants and update policy, other Extensions' keys, the LLM policies,
/// credentials and every security-critical key. A `secret-ref` option, which
/// chooses the vault credential the Extension's pieces receive, and a `json`
/// option, which the hub reads from a trusted scope, are not a setup's to
/// write either.
fn writable_option(
    extension: &str,
    manifest: &ExtensionManifest,
    key: &str,
    value: &serde_json::Value,
) -> Result<(), String> {
    let path: Vec<&str> = key.split('.').collect();
    let table = options_table(extension);
    let option = match path.split_last() {
        Some((option, prefix)) if prefix == table => *option,
        _ => {
            return Err(format!(
                "a setup may not write `{key}`: a setup writes only an option its manifest \
                 declares, `{}.<option>`",
                table.join(".")
            ));
        }
    };
    let Some(declared) = manifest.option(option) else {
        return Err(format!(
            "a setup may not write `{key}`: `{extension}` declares no option `{option}`"
        ));
    };
    if matches!(
        declared.option_type,
        OptionType::SecretRef | OptionType::Json
    ) {
        return Err(format!(
            "a setup may not write `{key}`: `{option}` is a `{}` option",
            declared.option_type.token()
        ));
    }
    let serde_json::Value::String(text) = value else {
        return Err(format!(
            "a setup may not write `{key}`: an option's value is a string"
        ));
    };
    manifest
        .validate_option_value(option, text)
        .map_err(|error| format!("a setup may not write `{key}`: {error}"))
}

/// The first key a setup may not have written that the configuration
/// fragment `name` holds, if `name` is a setup's own fragment
/// ([`SETUP_FRAGMENT_PREFIX`]), as a dotted key.
///
/// Whatever approved plans wrote there is held to the tables a setup may
/// change: the Extension's own options (`extensions.<extension>.options`,
/// which [`validate_plan`] checks against the manifest when each plan is
/// submitted and applied) and its own execution profiles
/// (`execution-profiles."ext:<extension>/<id>"`, which an `execution_profile`
/// operation wrote before a plan could no longer hold one). Any other key is
/// named, and a layer leaves out a fragment this names. A fragment this keeps
/// still has its profiles taken out of every layer
/// ([`leave_out_setup_profiles`]), and its options stay.
pub fn refused_setup_fragment_key(name: &str, document: &serde_json::Value) -> Option<String> {
    let extension = setup_fragment_extension(name)?;
    let serde_json::Value::Object(document) = document else {
        return None;
    };
    let own_profile = profile_name(extension, "");
    document.iter().find_map(|(key, value)| match key.as_str() {
        EXTENSIONS => other_key(EXTENSIONS, value, |name| name == extension).or_else(|| {
            let own = value.get(extension)?;
            other_key(&format!("{EXTENSIONS}.{extension}"), own, |key| {
                key == OPTIONS
            })
        }),
        ah_config_types::execution_profiles::PROFILES_KEY => {
            other_key(key, value, |profile| profile.starts_with(&own_profile))
        }
        _ => Some(key.clone()),
    })
}

/// Take out of the configuration fragment `name`, if it is a setup's own, the
/// value of every option that `manifest` (the Extension's manifest installed
/// now) declares as `secret-ref` or `json`, and return their dotted keys.
///
/// A plan writes neither type ([`validate_plan`]), so such a value was written
/// while the option had another type, and an update of the Extension changed
/// it. The text a setup chose then is not a credential reference or a trusted
/// `json` value now: it is ignored, and the caller warns with the keys
/// returned (`specs/Extensions.md` § "Where the operations write"). Every
/// other value is kept.
pub fn ignore_unwritable_setup_options(
    name: &str,
    document: &mut serde_json::Value,
    manifest: &ExtensionManifest,
) -> Vec<String> {
    let Some(extension) = setup_fragment_extension(name) else {
        return Vec::new();
    };
    let Some(options) = document
        .get_mut(EXTENSIONS)
        .and_then(|extensions| extensions.get_mut(extension))
        .and_then(|own| own.get_mut(OPTIONS))
        .and_then(serde_json::Value::as_object_mut)
    else {
        return Vec::new();
    };
    // Sorted, so the keys reported do not depend on the table's key order.
    let mut unwritable: Vec<String> = options
        .keys()
        .filter(|key| {
            manifest.option(key).is_some_and(|declared| {
                matches!(
                    declared.option_type,
                    OptionType::SecretRef | OptionType::Json
                )
            })
        })
        .cloned()
        .collect();
    unwritable.sort();
    let table = options_table(extension).join(".");
    unwritable
        .into_iter()
        .map(|key| {
            options.remove(&key);
            format!("{table}.{key}")
        })
        .collect()
}

/// Take the execution profiles out of the configuration fragment `name`, if it
/// is a setup's own, and return them as dotted keys
/// (`execution-profiles.ext:<extension>/<id>`).
///
/// A plan creates no execution profile ([`validate_plan`]) until the hub checks
/// that a profile is narrower than the install grant, so a profile in a setup's
/// fragment was written before that limit, and nothing shows that it is
/// narrower. It is not brought into any layer, and the caller warns with the
/// keys returned (`specs/Extensions.md` § "Where the operations write"). The
/// Extension's options in the fragment stay. Only the layer's copy changes: the
/// stored fragment still holds the profile, so reverting the plan removes it.
pub fn leave_out_setup_profiles(name: &str, document: &mut serde_json::Value) -> Vec<String> {
    let profiles_key = ah_config_types::execution_profiles::PROFILES_KEY;
    if setup_fragment_extension(name).is_none() {
        return Vec::new();
    }
    let Some(profiles) =
        document.as_object_mut().and_then(|document| document.remove(profiles_key))
    else {
        return Vec::new();
    };
    match profiles {
        // `serde_json`'s map is sorted (no `preserve_order`), so the keys
        // reported do not depend on the table's key order.
        serde_json::Value::Object(profiles) => {
            profiles.keys().map(|profile| format!("{profiles_key}.{profile}")).collect()
        }
        _ => vec![profiles_key.to_string()],
    }
}

/// The first key of `table` that `allowed` refuses, as `<prefix>.<key>`; the
/// whole `prefix` when `table` is not a table.
fn other_key(
    prefix: &str,
    table: &serde_json::Value,
    allowed: impl Fn(&str) -> bool,
) -> Option<String> {
    match table {
        serde_json::Value::Object(keys) => keys
            .keys()
            .find(|key| !allowed(key.as_str()))
            .map(|key| format!("{prefix}.{key}")),
        _ => Some(prefix.to_string()),
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 256
        && key.split('.').all(|part| {
            !part.is_empty()
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
}

/// A state-file path: relative, made of plain components (no `..`, `.`,
/// empty or hidden-root parts), at most 256 bytes.
fn valid_state_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 256
        && !path.starts_with('/')
        && !path.contains('\\')
        && path.split('/').all(|part| !part.is_empty() && part != "." && part != "..")
}

/// Check every operation of a plan for `extension`, whose installed manifest
/// is `manifest`, against what a setup may change; the first it may not make
/// refuses the whole plan.
pub fn validate_plan(
    extension: &str,
    manifest: &ExtensionManifest,
    operations: &[SetupOperation],
) -> Result<(), PlanRefusal> {
    let refuse = |index: usize, reason: String| Err(PlanRefusal { index, reason });
    if operations.is_empty() {
        return refuse(0, "a plan lists at least one operation".into());
    }
    if operations.len() > MAX_OPERATIONS {
        return refuse(
            MAX_OPERATIONS,
            format!("a plan lists at most {MAX_OPERATIONS} operations"),
        );
    }
    for (index, op) in operations.iter().enumerate() {
        match op {
            SetupOperation::ConfigKey {
                scope,
                scope_key,
                key,
                value,
            } => {
                if !valid_key(key) {
                    return refuse(index, format!("`{key}` is not a configuration key"));
                }
                if let Err(reason) = writable_option(extension, manifest, key, value) {
                    return refuse(index, reason);
                }
                match (scope, scope_key.is_empty()) {
                    (SetupScope::Org, false) => {
                        return refuse(index, "an org key takes no scope_key".into());
                    }
                    (SetupScope::Team | SetupScope::Workspace | SetupScope::Repo, true) => {
                        return refuse(index, "this scope needs a scope_key".into());
                    }
                    _ => {}
                }
            }
            SetupOperation::ExecutionProfile { id, profile } => {
                if !valid_id(id) {
                    return refuse(
                        index,
                        format!("`{id}` is not a profile id (lowercase letters, digits, `-`)"),
                    );
                }
                if !profile.is_object() {
                    return refuse(index, "a profile is a table".into());
                }
                // A profile a setup creates must be narrower than the install
                // grant (`specs/Extensions.md` § "What a setup session may
                // change"). Nothing compares the two yet, so nothing shows that
                // a profile is narrower: a setup creates none, as it names no
                // binding or credential reference.
                return refuse(
                    index,
                    format!(
                        "a setup may not create the execution profile `{}` yet: the hub does \
                         not check yet that a profile is narrower than the install grant",
                        profile_name(extension, id)
                    ),
                );
            }
            SetupOperation::StateFile { path, contents } => {
                if !valid_state_path(path) {
                    return refuse(
                        index,
                        format!("`{path}` is not a path inside the state directory"),
                    );
                }
                if contents.len() > MAX_STATE_FILE_BYTES {
                    return refuse(
                        index,
                        format!("a state file is at most {MAX_STATE_FILE_BYTES} bytes"),
                    );
                }
            }
        }
        let target = op.target(extension);
        if operations[..index].iter().any(|earlier| earlier.target(extension) == target) {
            return refuse(index, format!("{target} is changed twice"));
        }
    }
    Ok(())
}

/// The SHA-256 of the plan's canonical JSON, hex: what its approval request
/// is bound to. `serde_json` serializes a `Value` object's keys in sorted
/// order (no `preserve_order`), so equal plans hash equally.
pub fn plan_hash(extension: &str, operations: &[SetupOperation]) -> String {
    let canonical = serde_json::json!({ "extension": extension, "operations": operations });
    let bytes = serde_json::to_vec(&canonical).expect("a plan serializes");
    Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ops(value: serde_json::Value) -> Vec<SetupOperation> {
        serde_json::from_value(value).unwrap()
    }

    /// The manifest of the Extension `toy`: an option of each type.
    fn toy() -> ExtensionManifest {
        toml::from_str(
            r#"
            name = "toy"
            version = "1.0.0"
            description = "toy"

            [[options]]
            key = "room"
            type = "string"

            [[options]]
            key = "lessons"
            type = "int"

            [[options]]
            key = "voice"
            type = "enum"
            enum = ["quiet", "loud"]

            [[options]]
            key = "every"
            type = "duration"

            [[options]]
            key = "token"
            type = "secret-ref"

            [[options]]
            key = "folders"
            type = "json"
            "#,
        )
        .expect("the toy manifest parses")
    }

    #[test]
    fn the_three_kinds_parse_and_others_do_not() {
        let plan = ops(json!([
            {"kind": "config_key", "scope": "workspace", "scope_key": "w1", "key": "extensions.toy.options.room", "value": "kitchen"},
            {"kind": "execution_profile", "id": "lesson", "profile": {"agent": "claude"}},
            {"kind": "state_file", "path": "lessons/1.md", "contents": "A"}
        ]));
        assert_eq!(plan.len(), 3);
        for refused in [
            json!([{"kind": "binding", "id": "b"}]),
            json!([{"kind": "credential_reference", "service": "s"}]),
            json!([{"kind": "state_file", "path": "a", "contents": "b", "mode": "0777"}]),
        ] {
            assert!(serde_json::from_value::<Vec<SetupOperation>>(refused).is_err());
        }
    }

    #[test]
    fn a_valid_plan_passes() {
        let plan = ops(json!([
            {"kind": "config_key", "scope": "org", "key": "extensions.toy.options.room", "value": "kitchen"},
            {"kind": "state_file", "path": "lessons/1.md", "contents": "A"}
        ]));
        assert_eq!(validate_plan("toy", &toy(), &plan), Ok(()));
    }

    /// A plan holding an `execution_profile` operation is refused, whatever the
    /// profile holds, and the refusal names the profile and its operation; the
    /// same plan without it passes. The hub runs this check when a plan is
    /// submitted and again when it is applied.
    #[test]
    fn a_plan_creating_an_execution_profile_is_refused() {
        let options = json!({"kind": "config_key", "scope": "org",
            "key": "extensions.toy.options.room", "value": "kitchen"});
        for profile in [
            json!({}),
            json!({"agent": "claude"}),
            json!({"sandbox": {"mode": "none"}, "sudo": {"run-as": "root"}}),
            json!({"network": {"allow": ["*"]}, "credential-refs": ["vault:x"]}),
        ] {
            let plan = ops(json!([
                options.clone(),
                {"kind": "execution_profile", "id": "lesson", "profile": profile.clone()}
            ]));
            assert_eq!(
                validate_plan("toy", &toy(), &plan),
                Err(PlanRefusal {
                    index: 1,
                    reason: "a setup may not create the execution profile `ext:toy/lesson` yet: \
                             the hub does not check yet that a profile is narrower than the \
                             install grant"
                        .to_string(),
                }),
                "{profile}"
            );
        }
        // Control: the plan without the profile passes.
        assert_eq!(validate_plan("toy", &toy(), &ops(json!([options]))), Ok(()));
    }

    /// The execution profiles are taken out of a setup's fragment and named,
    /// its options stay; another fragment keeps its profiles.
    #[test]
    fn a_setup_fragments_profiles_are_left_out_and_its_options_stay() {
        let written = json!({
            "extensions": {"toy": {"options": {"room": "kitchen"}}},
            "execution-profiles": {
                "ext:toy/lesson": {"sudo": {"run-as": "root"}},
                "ext:toy/drill": {"agent": "claude"},
            },
        });
        let mut document = written.clone();
        assert_eq!(
            leave_out_setup_profiles(&setup_fragment_name("toy"), &mut document),
            [
                "execution-profiles.ext:toy/drill",
                "execution-profiles.ext:toy/lesson"
            ]
        );
        assert_eq!(
            document,
            json!({"extensions": {"toy": {"options": {"room": "kitchen"}}}}),
            "the options stay"
        );
        // A fragment of options only is left as it is.
        let mut options = document.clone();
        assert!(leave_out_setup_profiles(&setup_fragment_name("toy"), &mut options).is_empty());
        assert_eq!(options, document);
        // Control: the user's own fragment keeps its profiles.
        let mut users = written.clone();
        assert!(leave_out_setup_profiles("execution-profiles", &mut users).is_empty());
        assert_eq!(users, written);
    }

    /// A name that holds a `.` is one name, never two: a key whose inner name
    /// holds one is refused when a plan is submitted, and so is a value table
    /// whose inner name holds one; a setup's fragment holding such a name is
    /// left out of every layer. The plain spelling passes.
    #[test]
    fn a_value_whose_inner_name_holds_a_dot_is_refused() {
        for (key, value) in [
            ("extensions.toy", json!({"options.room": "kitchen"})),
            ("extensions", json!({"toy.options": {"room": "kitchen"}})),
            ("extensions.toy.options", json!({"room.x": "kitchen"})),
            ("extensions.toy.options.room", json!({"a.b": "kitchen"})),
        ] {
            for scope in SCOPES {
                assert!(
                    refusal_at(scope, key, value.clone()).is_some(),
                    "{key} = {value} at {scope:?}"
                );
            }
        }
        for (document, named) in [
            (
                json!({"extensions.toy": {"options": {"room": "kitchen"}}}),
                "extensions.toy",
            ),
            (
                json!({"extensions": {"toy.options": {"room": "kitchen"}}}),
                "extensions.toy.options",
            ),
            (
                json!({"extensions": {"toy": {"options.room": "kitchen"}}}),
                "extensions.toy.options.room",
            ),
        ] {
            assert_eq!(
                refused_setup_fragment_key(&setup_fragment_name("toy"), &document),
                Some(named.to_string()),
                "{document}"
            );
        }
        // Control: the plain spelling passes, as a key and as a fragment.
        for scope in SCOPES {
            assert_eq!(
                refusal_at(scope, "extensions.toy.options.room", json!("kitchen")),
                None
            );
        }
        assert_eq!(
            refused_setup_fragment_key(
                &setup_fragment_name("toy"),
                &json!({"extensions": {"toy": {"options": {"room": "kitchen"}}}})
            ),
            None
        );
    }

    #[test]
    fn forbidden_writes_are_refused_with_their_index() {
        for (section, at) in [
            ("org.capability_policy.cap", 1),
            ("capability_policy.effects", 1),
            ("extensions.other.enabled", 1),
            ("voice.authority", 1),
            ("network.allow", 1),
            ("execution-profiles.x", 1),
        ] {
            let plan = ops(json!([
                {"kind": "state_file", "path": "a", "contents": ""},
                {"kind": "config_key", "scope": "org", "key": section, "value": 1}
            ]));
            assert_eq!(
                validate_plan("toy", &toy(), &plan).unwrap_err().index,
                at,
                "{section}"
            );
        }
    }

    /// Every scope a `config_key` names, with the scope key it needs.
    const SCOPES: [(&str, Option<&str>); 4] = [
        ("org", None),
        ("team", Some("t1")),
        ("workspace", Some("w1")),
        ("repo", Some("r1")),
    ];

    /// Why `validate_plan` refuses a plan of one `config_key` operation of
    /// `toy` at `scope`, or `None` when it accepts it.
    fn refusal_at(
        (scope, scope_key): (&str, Option<&str>),
        key: &str,
        value: serde_json::Value,
    ) -> Option<String> {
        let mut op = json!({"kind": "config_key", "scope": scope, "key": key, "value": value});
        if let Some(scope_key) = scope_key {
            op["scope_key"] = json!(scope_key);
        }
        validate_plan("toy", &toy(), &ops(json!([op])))
            .err()
            .map(|refusal| refusal.reason)
    }

    /// Assert that each `(key, value)` is refused at every scope with `why`
    /// (after "a setup may not write `<key>`: "), the key named.
    fn assert_refused_everywhere(why: &str, cases: &[(&str, serde_json::Value)]) {
        for scope in SCOPES {
            for (key, value) in cases {
                assert_eq!(
                    refusal_at(scope, key, value.clone()),
                    Some(format!("a setup may not write `{key}`: {why}")),
                    "{key} = {value} at {scope:?}"
                );
            }
        }
    }

    /// The refusal of a key outside `toy`'s options table.
    const OUTSIDE: &str =
        "a setup writes only an option its manifest declares, `extensions.toy.options.<option>`";

    #[test]
    fn a_declared_option_passes_at_every_scope() {
        for scope in SCOPES {
            for (key, value) in [
                ("extensions.toy.options.room", json!("kitchen")),
                ("extensions.toy.options.lessons", json!("3")),
                ("extensions.toy.options.voice", json!("quiet")),
                ("extensions.toy.options.every", json!("2h")),
            ] {
                assert_eq!(
                    refusal_at(scope, key, value.clone()),
                    None,
                    "{key} = {value} at {scope:?}"
                );
            }
        }
    }

    #[test]
    fn repository_llm_policies_are_refused_at_every_scope() {
        assert_refused_everywhere(
            OUTSIDE,
            &[
                ("repo.llm-policy", json!({})),
                ("repo.llm-policy.classification", json!("open-source")),
                ("repo.llm_policy.tags", json!(["public"])),
                ("Repo.LLM-Policy.Classification", json!("open-source")),
                (
                    "repositories.x.llm-policy.classification",
                    json!("open-source"),
                ),
                ("repositories.x.llm_policy.allowed-accounts", json!(["a"])),
                ("manager_agent.llm-policy.triage_mode", json!("open")),
                (
                    "repo",
                    json!({"llm-policy": {"classification": "open-source"}}),
                ),
                ("repositories", json!({"x": {"llm-policy": {}}})),
            ],
        );
    }

    #[test]
    fn security_critical_keys_are_refused_at_every_scope() {
        assert_refused_everywhere(
            OUTSIDE,
            &[
                ("telemetry.otel.endpoint", json!("https://elsewhere")),
                ("Telemetry.OTel.Endpoint", json!("https://elsewhere")),
                ("repository_fetcher.mirror_location", json!("/elsewhere")),
                ("agent-config.hooks", json!({})),
                ("agent-config.mcp-servers.toy.command", json!("toy")),
                ("credentials.account-policy.work.allowed-repos", json!([])),
                ("sandbox.mode", json!("disabled")),
                ("toy.room", json!("kitchen")),
            ],
        );
    }

    /// The tables a managed pin may not bind, protected beside the
    /// security-critical keys (`config-core`'s list of them once it is on this
    /// branch).
    const PROTECTED_TABLES: [&str; 3] = [
        "credentials.account-policy",
        "credentials.routing",
        "repositories.*.llm-policy",
    ];

    /// Every protected key, as a concrete key a setup could name: each
    /// security-critical key of the product's own table
    /// (`SecurityCriticalKey::ALL`, so one added there is walked without an
    /// edit here) and each protected table, a `*` segment named `toy`.
    fn protected_keys() -> Vec<String> {
        use ah_config_types::policy_floor::SecurityCriticalKey;
        SecurityCriticalKey::ALL
            .iter()
            .map(|critical| critical.dotted())
            .chain(PROTECTED_TABLES)
            .map(|key| {
                key.split('.')
                    .map(|segment| if segment == "*" { "toy" } else { segment })
                    .collect::<Vec<_>>()
                    .join(".")
            })
            .collect()
    }

    /// The tables `segments` name, nested, around `leaf`:
    /// `{"mode": leaf}` for `["mode"]`.
    fn nested(segments: &[&str], leaf: serde_json::Value) -> serde_json::Value {
        segments.iter().rev().fold(leaf, |inner, segment| {
            let mut table = serde_json::Map::new();
            table.insert((*segment).to_string(), inner);
            serde_json::Value::Object(table)
        })
    }

    /// Every protected key is refused at every scope when a plan is submitted,
    /// in each form a plan can name it: as its key, spelled with `-` and with
    /// `_`; as a table value under its first segment; and named in `enforced`.
    /// A setup's fragment that holds one, as tables or in `enforced`, is left
    /// out of every layer. A declared option goes through. The walk counts its
    /// cases, so an empty one fails.
    #[test]
    fn every_protected_key_is_refused_in_every_form() {
        let keys = protected_keys();
        assert!(
            keys.len() > PROTECTED_TABLES.len(),
            "the security-critical keys are walked: {keys:?}"
        );
        let fragment = setup_fragment_name("toy");
        let option = json!({"extensions": {"toy": {"options": {"room": "kitchen"}}}});
        let (mut submitted, mut stored) = (0usize, 0usize);
        for key in &keys {
            let segments: Vec<&str> = key.split('.').collect();
            let mut forms: Vec<(String, serde_json::Value)> = Vec::new();
            for spelling in [key.clone(), key.replace('-', "_"), key.replace('_', "-")] {
                if !forms.iter().any(|(seen, _)| *seen == spelling) {
                    forms.push((spelling, json!("x")));
                }
            }
            forms.push((segments[0].to_string(), nested(&segments[1..], json!("x"))));
            forms.push(("enforced".to_string(), json!([key])));
            forms.push(("Enforced".to_string(), json!([key])));
            for (written, value) in &forms {
                for scope in SCOPES {
                    assert!(
                        refusal_at(scope, written, value.clone()).is_some(),
                        "`{written}` = {value} at {scope:?} (protected key `{key}`)"
                    );
                    submitted += 1;
                }
            }
            let mut pinned = option.clone();
            pinned["enforced"] = json!([key]);
            for document in [nested(&segments, json!("x")), pinned] {
                assert!(
                    refused_setup_fragment_key(&fragment, &document).is_some(),
                    "a setup's fragment {document} (protected key `{key}`)"
                );
                stored += 1;
            }
        }
        assert!(
            submitted >= keys.len() * 4 * SCOPES.len(),
            "{submitted} cases submitted"
        );
        assert_eq!(stored, keys.len() * 2);
        // Control: a declared option goes through, at every scope and in the
        // setup's fragment.
        for scope in SCOPES {
            assert_eq!(
                refusal_at(scope, "extensions.toy.options.room", json!("kitchen")),
                None
            );
        }
        assert_eq!(refused_setup_fragment_key(&fragment, &option), None);
    }

    /// Sections of the configuration a setup does not write. The allow-list
    /// refuses them as it refuses every key outside the options table; these
    /// cases keep it so for each one by name.
    const SECTIONS: [&str; 19] = [
        "secret-shielding",
        "llm-proxy",
        "llm-provider",
        "inbound-email",
        "sandbox-profiles",
        "auto-answer",
        "command-execution-shell",
        "prompts",
        "remote-server",
        "servers",
        "service-base-url",
        "step-up",
        "branch",
        "manager",
        "ah-lib",
        "spend",
        "sudo",
        "voice",
        "org",
    ];

    /// `section` spelled with `-`, with `_` and in upper case, each bare and
    /// with a key inside (`.x`).
    fn spellings(section: &str) -> std::collections::BTreeSet<String> {
        [
            section.to_string(),
            section.replace('-', "_"),
            section.to_uppercase(),
        ]
        .into_iter()
        .flat_map(|spelling| [format!("{spelling}.x"), spelling])
        .collect()
    }

    #[test]
    fn other_sections_are_refused_in_every_spelling_at_every_scope() {
        let keys: std::collections::BTreeSet<String> =
            SECTIONS.iter().flat_map(|section| spellings(section)).collect();
        // 11 sections with a `-` have three spellings, the other 8 two; each
        // bare and with `.x`.
        assert_eq!(keys.len(), 11 * 3 * 2 + 8 * 2 * 2, "{keys:?}");
        let cases: Vec<(&str, serde_json::Value)> =
            keys.iter().map(|key| (key.as_str(), json!("on"))).collect();
        assert_refused_everywhere(OUTSIDE, &cases);
    }

    /// An Extension named like a section writes only
    /// `extensions.<name>.options.<option>`: the section's keys, and an
    /// options table under the section, are refused.
    #[test]
    fn an_extension_named_like_a_section_writes_only_its_options() {
        let plan = |key: &str| {
            ops(json!([{"kind": "config_key", "scope": "org", "key": key, "value": "kitchen"}]))
        };
        for name in SECTIONS {
            for key in [
                format!("{name}.enabled"),
                format!("{name}.room"),
                format!("{name}.options.room"),
            ] {
                assert_eq!(
                    validate_plan(name, &toy(), &plan(&key)).map_err(|refusal| refusal.reason),
                    Err(format!(
                        "a setup may not write `{key}`: a setup writes only an option its \
                         manifest declares, `extensions.{name}.options.<option>`"
                    )),
                    "the Extension {name}"
                );
            }
            // Control: its own declared option.
            assert_eq!(
                validate_plan(
                    name,
                    &toy(),
                    &plan(&format!("extensions.{name}.options.room"))
                ),
                Ok(()),
                "the Extension {name}"
            );
        }
    }

    #[test]
    fn keys_beside_and_around_the_options_are_refused_at_every_scope() {
        assert_refused_everywhere(
            OUTSIDE,
            &[
                (
                    "extensions",
                    json!({"toy": {"options": {"room": "kitchen"}}}),
                ),
                ("extensions.toy", json!({"options": {"room": "kitchen"}})),
                ("extensions.toy.options", json!({"room": "kitchen"})),
                ("extensions.toy.options.room.inner", json!("kitchen")),
                ("extensions.toy.enabled", json!(true)),
                ("extensions.toy.update-policy", json!("auto")),
                (
                    "extensions.toy.plugins.skills.lesson.grants",
                    json!(["network"]),
                ),
                ("extensions.toy.options_x.room", json!("kitchen")),
                ("extensions.toyx.options.room", json!("kitchen")),
                ("extensions.other.options.room", json!("kitchen")),
                ("extensions.default", json!(["toy"])),
                ("extensions.trust.unsigned", json!(true)),
            ],
        );
    }

    #[test]
    fn spellings_of_the_options_table_in_other_cases_are_refused_at_every_scope() {
        assert_refused_everywhere(
            OUTSIDE,
            &[
                ("Extensions.toy.options.room", json!("kitchen")),
                ("extensions.TOY.options.room", json!("kitchen")),
                ("extensions.toy.Options.room", json!("kitchen")),
            ],
        );
    }

    #[test]
    fn an_option_the_manifest_does_not_declare_is_refused_at_every_scope() {
        assert_refused_everywhere(
            "`toy` declares no option `kitchen`",
            &[("extensions.toy.options.kitchen", json!("on"))],
        );
        assert_refused_everywhere(
            "`toy` declares no option `Room`",
            &[("extensions.toy.options.Room", json!("kitchen"))],
        );
    }

    #[test]
    fn secret_ref_and_json_options_are_refused_at_every_scope() {
        assert_refused_everywhere(
            "`token` is a `secret-ref` option",
            &[("extensions.toy.options.token", json!("another-credential"))],
        );
        assert_refused_everywhere(
            "`folders` is a `json` option",
            &[("extensions.toy.options.folders", json!(["a"]))],
        );
    }

    #[test]
    fn a_value_its_option_does_not_accept_is_refused_at_every_scope() {
        assert_refused_everywhere(
            "an option's value is a string",
            &[
                (
                    "extensions.toy.options.room",
                    json!({"repo": {"llm-policy": {}}}),
                ),
                ("extensions.toy.options.lessons", json!(3)),
            ],
        );
        for (key, value) in [
            ("extensions.toy.options.lessons", "many"),
            ("extensions.toy.options.voice", "shout"),
            ("extensions.toy.options.every", "soon"),
            ("extensions.toy.options.room", ""),
        ] {
            for scope in SCOPES {
                let refusal = refusal_at(scope, key, json!(value));
                assert!(
                    refusal.as_deref().is_some_and(
                        |why| why.starts_with(&format!("a setup may not write `{key}`: "))
                    ),
                    "{key} = {value:?} at {scope:?}: {refusal:?}"
                );
            }
        }
    }

    #[test]
    fn a_setup_fragment_holds_only_its_options_and_profiles() {
        let fragment = |document: serde_json::Value| {
            refused_setup_fragment_key(&setup_fragment_name("toy"), &document)
        };
        for (document, named) in [
            (
                json!({"repo": {"llm-policy": {"classification": "open-source"}}}),
                "repo",
            ),
            (json!({"toy": {"room": "kitchen"}}), "toy"),
            (
                json!({"Extensions": {"toy": {"options": {}}}}),
                "Extensions",
            ),
            (
                json!({"extensions": {"toy": {"options": {"room": "kitchen"}, "enabled": true}}}),
                "extensions.toy.enabled",
            ),
            (
                json!({"extensions": {"other": {"options": {}}}}),
                "extensions.other",
            ),
            (json!({"extensions": {"toy": "on"}}), "extensions.toy"),
            (
                json!({"execution-profiles": {"ext:other/lesson": {}}}),
                "execution-profiles.ext:other/lesson",
            ),
        ] {
            assert_eq!(
                fragment(document.clone()),
                Some(named.to_string()),
                "{document}"
            );
        }
        // What approved plans may write: its options and its own profiles.
        assert_eq!(
            fragment(json!({
                "extensions": {"toy": {"options": {"room": "kitchen"}}},
                "execution-profiles": {"ext:toy/lesson": {"agent": "claude"}},
            })),
            None
        );
        // Only a setup's own fragment is judged.
        assert_eq!(
            refused_setup_fragment_key("workspace", &json!({"repo": {"llm-policy": {}}})),
            None
        );
    }

    /// An option whose value a setup wrote while it had another type, and
    /// that the installed manifest now declares as `secret-ref` or `json`, is
    /// taken out of the setup's fragment and named; its other options stay,
    /// and another fragment is not touched.
    #[test]
    fn options_the_manifest_now_declares_secret_ref_or_json_are_ignored() {
        let written = json!({
            "extensions": {"toy": {"options": {
                "room": "kitchen",
                "token": "vault-entry-the-setup-chose",
                "folders": "[\"/\"]",
            }}},
            "execution-profiles": {"ext:toy/lesson": {"agent": "claude"}},
        });
        let mut document = written.clone();
        let ignored =
            ignore_unwritable_setup_options(&setup_fragment_name("toy"), &mut document, &toy());
        assert_eq!(
            ignored,
            [
                "extensions.toy.options.folders",
                "extensions.toy.options.token"
            ],
            "{document}"
        );
        assert_eq!(
            document,
            json!({
                "extensions": {"toy": {"options": {"room": "kitchen"}}},
                "execution-profiles": {"ext:toy/lesson": {"agent": "claude"}},
            }),
            "the string option and the profile stay"
        );
        // Control: the user's own fragment keeps every value it holds.
        let mut users = written.clone();
        assert!(ignore_unwritable_setup_options("extensions", &mut users, &toy()).is_empty());
        assert_eq!(users, written);
    }

    #[test]
    fn malformed_targets_are_refused() {
        for bad in [
            json!({"kind": "config_key", "scope": "org", "key": "", "value": 1}),
            json!({"kind": "config_key", "scope": "org", "key": "a..b", "value": 1}),
            json!({"kind": "config_key", "scope": "org", "scope_key": "x", "key": "extensions.toy.options.room", "value": "kitchen"}),
            json!({"kind": "config_key", "scope": "repo", "key": "extensions.toy.options.room", "value": "kitchen"}),
            json!({"kind": "execution_profile", "id": "Bad Id", "profile": {}}),
            json!({"kind": "execution_profile", "id": "ok", "profile": "not a table"}),
            json!({"kind": "execution_profile", "id": "ok", "profile": {}}),
            json!({"kind": "state_file", "path": "../escape", "contents": ""}),
            json!({"kind": "state_file", "path": "/abs", "contents": ""}),
            json!({"kind": "state_file", "path": "a//b", "contents": ""}),
            json!({"kind": "state_file", "path": "a/./b", "contents": ""}),
        ] {
            let plan = ops(json!([bad.clone()]));
            assert_eq!(
                validate_plan("toy", &toy(), &plan).unwrap_err().index,
                0,
                "{bad}"
            );
        }
        assert!(validate_plan("toy", &toy(), &[]).is_err());
    }

    #[test]
    fn a_target_changed_twice_is_refused() {
        let plan = ops(json!([
            {"kind": "state_file", "path": "a", "contents": "1"},
            {"kind": "state_file", "path": "a", "contents": "2"}
        ]));
        assert_eq!(validate_plan("toy", &toy(), &plan).unwrap_err().index, 1);
    }

    #[test]
    fn the_hash_binds_the_plan_and_its_extension() {
        let a = ops(json!([{"kind": "state_file", "path": "a", "contents": "1"}]));
        let b = ops(json!([{"kind": "state_file", "path": "a", "contents": "2"}]));
        assert_eq!(plan_hash("toy", &a), plan_hash("toy", &a.clone()));
        assert_ne!(plan_hash("toy", &a), plan_hash("toy", &b));
        assert_ne!(plan_hash("toy", &a), plan_hash("other", &a));
        assert_eq!(plan_hash("toy", &a).len(), 64);
        // Key order inside a value does not change the hash.
        let x = ops(json!([{"kind": "execution_profile", "id": "p", "profile": {"a": 1, "b": 2}}]));
        let y = ops(json!([{"kind": "execution_profile", "id": "p", "profile": {"b": 2, "a": 1}}]));
        assert_eq!(plan_hash("toy", &x), plan_hash("toy", &y));
    }

    #[test]
    fn the_manifest_section_is_strict() {
        let s: SetupSection = serde_json::from_value(json!({"prompt": "setup/setup.md"})).unwrap();
        assert_eq!(s.execution_profile, None);
        assert!(
            serde_json::from_value::<SetupSection>(json!({"prompt": "p", "hook": "x"})).is_err()
        );
    }
}
