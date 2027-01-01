// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which Extensions of a launch are third-party, and the refusal of a launch
//! whose network can't be limited for them (`specs/Extensions.md` § "Network
//! egress for third-party Extensions").
//!
//! The launcher and the REST server share this rule, so an Extension can't be
//! third-party for one and not for the other.

use std::collections::BTreeSet;
use std::path::{Component, Path};

use ah_domain_types::McpTransportType;
use config_core::Scope;
use config_core::provenance::Provenance;
use serde_json::Value as Json;

use crate::floor::ref_identity;
use crate::provenance::ExtensionProvenance;
use crate::schema::ExtensionManifest;
use crate::store::ExtensionStore;

/// Whose set the asked Extensions are in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetOf {
    /// The session's own: an untrusted layer brings an Extension when it
    /// enables it.
    Session,
    /// A role's: naming it for any role counts too.
    Role,
}

/// A launch with third-party Extensions whose network can't be limited.
#[derive(Debug, thiserror::Error)]
#[error(
    "refusing to launch: Extension(s) {extensions:?} are third-party (named by the repository's \
     own configuration, installed without a known publisher's signature or without a readable \
     record of the install, changed since the install, or named by nobody this session knows), \
     and {why}. {help}"
)]
pub struct ThirdPartyRefused {
    /// The names of the Extensions.
    pub extensions: Vec<String>,
    /// Why the network can't be limited.
    pub why: String,
    /// What the person can do.
    pub help: String,
}

/// What a person can do about a refused launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Help {
    /// Start it in the local sandbox, or without the Extensions.
    LocalSandbox,
    /// Start it without them; no sandbox helps.
    LeaveOut,
    /// Start it without them in the roles that add them; no sandbox helps.
    LeaveOutOfRoles,
    /// Start a new task without them.
    NewTask,
}

impl Help {
    fn text(self, extensions: &[String]) -> String {
        let flags = |flag: &str| -> String {
            let given: Vec<String> = extensions
                .iter()
                .filter(|name| is_plain_name(name))
                .map(|name| format!("`{flag}{name}`"))
                .collect();
            if given.len() == extensions.len() {
                given.join(" ")
            } else {
                "remove them from the flag or the configuration that names them by a path".into()
            }
        };
        let session = flags("--without ");
        let role = flags("--role-without <role>:");
        match self {
            Self::LocalSandbox => format!(
                "Start it in the local sandbox, where its network is off: `--sandbox-profile \
                 local`; or start it without them: {session}"
            ),
            Self::LeaveOut => {
                format!("A sandbox doesn't help here; start it without them: {session}")
            }
            Self::LeaveOutOfRoles => {
                format!("A sandbox doesn't help here; start it without them: {role}")
            }
            Self::NewTask => format!(
                "Start a new task without them (`ah agent start`: {session}, or where a role adds \
                 them {role}; in a task request: `extensions.without`)"
            ),
        }
    }
}

/// Refuse a launch over the third-party `extensions`; with none it passes.
///
/// # Errors
///
/// [`ThirdPartyRefused`], when there is one.
pub fn refuse(extensions: Vec<String>, why: &str, help: Help) -> Result<(), ThirdPartyRefused> {
    if extensions.is_empty() {
        return Ok(());
    }
    Err(ThirdPartyRefused {
        help: help.text(&extensions),
        extensions,
        why: why.to_string(),
    })
}

/// The names of the third-party Extensions among `references`, each once.
///
/// An installed Extension is third-party when an untrusted layer of
/// `resolution` names it for `set`, or when the store doesn't record that a known
/// publisher signed what lies there. A reference that is no plain name, such as a
/// path into the repository, always is. `installed` is the store without the
/// built-ins: those are Agent Harbor's own, whoever enables them.
pub fn third_party_extensions<'a>(
    resolution: &Provenance,
    references: impl IntoIterator<Item = &'a str>,
    set: SetOf,
    installed: &dyn ExtensionStore,
) -> Vec<String> {
    let named = names_of_layers(resolution, set, |scope| {
        !resolution.trust_tier(scope).is_trusted_for_extras_floor()
    });
    let mut found: Vec<String> = Vec::new();
    for name in references.into_iter().map(ref_identity) {
        let third_party = !is_plain_name(&name)
            || installed
                .extension_dir(&name)
                .is_some_and(|dir| named.contains(&name) || !is_a_known_publishers(&dir));
        if third_party && !found.contains(&name) {
            found.push(name);
        }
    }
    found
}

/// Whether the agent itself connects to a server of this Extension.
pub fn asks_for_the_network(manifest: &ExtensionManifest) -> bool {
    manifest.mcp_servers.iter().any(|server| {
        matches!(
            server.transport_type,
            McpTransportType::Http | McpTransportType::Sse
        )
    })
}

/// Why a third-party Extension with a prompt program is refused everywhere.
pub const PROGRAM_NOT_LIMITED: &str =
    "a prompt program of theirs would run outside the session's sandbox, with the network";

/// Whether Agent Harbor itself runs a program of this Extension while it
/// assembles a prompt: outside the session's sandbox and before it exists.
pub fn has_a_prompt_program(manifest: &ExtensionManifest) -> bool {
    manifest.prompt_fragments.iter().any(|fragment| fragment.program.is_some())
}

/// Whether the installed Extension `name` can be read, asks for no network and
/// has no prompt program, so that a session whose network is off already limits
/// it.
pub fn runs_without_the_network(name: &str, installed: &dyn ExtensionStore) -> bool {
    is_plain_name(name)
        && installed
            .extension_dir(name)
            .and_then(|dir| crate::load_extension(&dir).ok())
            .is_some_and(|extension| {
                !asks_for_the_network(&extension.manifest)
                    && !has_a_prompt_program(&extension.manifest)
            })
}

/// Whether `name` is one plain component of a path, so that the store finds it
/// in its own folder.
fn is_plain_name(name: &str) -> bool {
    let mut components = Path::new(name).components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(only)), None) if only == name
    )
}

/// Whether the store records at `dir` that a known publisher signed the install,
/// and the Extension there still has the identity that was signed. A folder
/// without a record, or with one that can't be read or doesn't say what was signed,
/// isn't one: nobody says whose it is. The identity covers the manifest and the files it declares
/// ([`crate::schema::VersionIdentity`]); a site pack's source is told the same way
/// (`crate::site_pack`).
fn is_a_known_publishers(dir: &Path) -> bool {
    let signed = ExtensionProvenance::load_from_store_dir(dir)
        .filter(ExtensionProvenance::is_known_publisher)
        .and_then(|record| record.version_identity);
    signed.is_some_and(|signed| {
        crate::load_extension(dir)
            .is_ok_and(|extension| extension.version_identity().to_string() == signed)
    })
}

/// The names of the installed Extensions among `references` that neither a layer
/// of `resolution` names nor `known` has, each once.
///
/// A session that takes its prompt over from another gets Extensions which that
/// other session's configuration named. Nobody can tell then whose they are, so
/// they count as third-party. As in [`third_party_extensions`], `installed` is
/// the store without the built-ins.
pub fn extensions_nobody_names<'a>(
    resolution: &Provenance,
    references: impl IntoIterator<Item = &'a str>,
    known: &BTreeSet<String>,
    installed: &dyn ExtensionStore,
) -> Vec<String> {
    let named = names_of_layers(resolution, SetOf::Role, |_| true);
    let mut found: Vec<String> = Vec::new();
    for name in references.into_iter().map(ref_identity) {
        let nobodys = installed.extension_dir(&name).is_some()
            && !named.contains(&name)
            && !known.contains(&name);
        if nobodys && !found.contains(&name) {
            found.push(name);
        }
    }
    found
}

/// The Extensions that the layers which `counts` accepts name for `set`, whether
/// or not another layer names them too.
fn names_of_layers(
    resolution: &Provenance,
    set: SetOf,
    counts: impl Fn(Scope) -> bool,
) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for (key, history) in &resolution.changes {
        let enabled =
            key.strip_prefix("extensions.").and_then(|rest| rest.strip_suffix(".enabled"));
        let of_a_role = key == "review_agents" || key == "roles" || key.starts_with("roles.");
        let lists_names =
            key == crate::floor::EXTENSIONS_DEFAULT_KEY || (set == SetOf::Role && of_a_role);
        for (scope, value) in history {
            if !counts(*scope) {
                continue;
            }
            match enabled {
                Some(name) if value.as_bool() == Some(true) => {
                    names.insert(ref_identity(name));
                }
                None if lists_names && !only_removes(key, value) => added_names(value, &mut names),
                _ => {}
            }
        }
    }
    names
}

/// Whether `key` is the `without` list of a role. A role that is itself called
/// `without` is told apart by its value, which isn't a list of names.
fn only_removes(key: &str, value: &Json) -> bool {
    let names_only =
        || value.as_array().is_some_and(|items| items.iter().all(|item| item.is_string()));
    key.strip_prefix("roles.").is_some_and(|rest| rest.ends_with(".without")) && names_only()
}

/// The names `value` adds: every string of a list, and of a table those of its
/// `extensions` and `with`. A role may also be written as a list of lists.
fn added_names(value: &Json, names: &mut BTreeSet<String>) {
    match value {
        Json::String(reference) => {
            names.insert(ref_identity(reference));
        }
        Json::Array(items) => items.iter().for_each(|item| added_names(item, names)),
        Json::Object(table) => ["extensions", "with"]
            .iter()
            .filter_map(|key| table.get(*key))
            .for_each(|item| added_names(item, names)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provenance::InstallSource;
    use serde_json::json;
    use std::path::PathBuf;

    /// Every plain name but `built-in` is installed. A known publisher signed
    /// `own`, nobody `unsigned`; `changed` isn't what was signed any more; the
    /// record of `no-hash` doesn't say what was signed, that of `broken-hash` says
    /// nothing readable; `unreadable` has a broken record, the others none.
    struct Installed(tempfile::TempDir);

    impl Installed {
        fn new() -> Self {
            let store = Self(tempfile::tempdir().expect("a folder"));
            for name in [
                "own",
                "changed",
                "no-hash",
                "broken-hash",
                "unsigned",
                "unreadable",
                "unrecorded",
            ] {
                let dir = store.0.path().join(name);
                std::fs::create_dir(&dir).expect("an Extension's folder");
                let manifest =
                    format!("name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"{name}\"\n");
                std::fs::write(dir.join("extension.toml"), &manifest).expect("the manifest");
                if ["own", "changed", "no-hash", "broken-hash"].contains(&name) {
                    let signed = crate::load_extension(&dir).expect("the signed Extension");
                    let identity = signed.version_identity().to_string();
                    let mut record = ExtensionProvenance::known_publisher(
                        InstallSource::Marketplace,
                        "us",
                        identity,
                    );
                    match name {
                        "no-hash" => record.version_identity = None,
                        "broken-hash" => record.version_identity = Some("broken".to_string()),
                        _ => {}
                    }
                    record.write_to_store_dir(&dir).expect("the record");
                }
                if name == "changed" {
                    std::fs::write(dir.join("extension.toml"), format!("{manifest}# changed\n"))
                        .expect("the changed manifest");
                }
            }
            ExtensionProvenance::local_unsigned()
                .write_to_store_dir(&store.0.path().join("unsigned"))
                .expect("the record");
            let broken = ExtensionProvenance::sidecar_path(&store.0.path().join("unreadable"));
            std::fs::write(broken, "trust = ").expect("the broken record");
            store
        }
    }

    impl ExtensionStore for Installed {
        fn extension_dir(&self, name: &str) -> Option<PathBuf> {
            (name != "built-in").then(|| self.0.path().join(name))
        }
    }

    fn found(scope: Scope, key: &str, value: Json, set: SetOf, reference: &str) -> bool {
        let resolution = Provenance {
            changes: std::iter::once((key.to_string(), vec![(scope, value)])).collect(),
            ..Provenance::default()
        };
        !third_party_extensions(&resolution, [reference], set, &Installed::new()).is_empty()
    }

    /// An Extension the repository enables is third-party in the session's set;
    /// one it names for a role is so in a role's, however the role is written.
    #[test]
    fn what_a_repository_names_is_third_party() {
        let enabled = [
            ("extensions.default", json!(["own@1.0.0"])),
            ("extensions.own.enabled", json!(true)),
        ];
        let of_a_role = [
            ("roles.reviewer.with", json!(["own"])),
            ("roles.reviewer.extensions", json!(["own"])),
            ("roles.reviewer", json!([["own"]])),
            ("roles.without", json!([["own"]])),
            ("roles.a.without", json!([["own"]])),
            ("review_agents", json!([{ "name": "a", "with": ["own"] }])),
        ];
        for (key, value) in &enabled {
            for set in [SetOf::Session, SetOf::Role] {
                assert!(
                    found(Scope::Repo, key, value.clone(), set, "own"),
                    "{key}, {set:?}"
                );
                assert!(
                    !found(Scope::User, key, value.clone(), set, "own"),
                    "{key} of the user, {set:?}"
                );
            }
        }
        for (key, value) in &of_a_role {
            assert!(
                found(Scope::Repo, key, value.clone(), SetOf::Role, "own"),
                "{key} = {value}"
            );
            assert!(
                !found(Scope::User, key, value.clone(), SetOf::Role, "own"),
                "{key} of the user"
            );
            assert!(
                !found(Scope::Repo, key, value.clone(), SetOf::Session, "own"),
                "{key} doesn't change the session's own set"
            );
        }
    }

    /// Our own Extensions stay first-party: a built-in the repository enables,
    /// and one that the repository only takes away or merely mentions.
    #[test]
    fn what_a_repository_does_not_bring_is_not_third_party() {
        for (key, value, reference) in [
            ("extensions.built-in.enabled", json!(true), "built-in"),
            ("extensions.own.enabled", json!(false), "own"),
            ("roles.reviewer.without", json!(["own"]), "own"),
            (
                "review_agents",
                json!([{ "name": "own", "without": ["own"] }]),
                "own",
            ),
        ] {
            assert!(
                !found(Scope::Repo, key, value, SetOf::Role, reference),
                "{key}"
            );
        }
    }

    /// The user's own configuration can't vouch for an install without a known
    /// publisher, for a folder without a record or with one that can't be read,
    /// for one that was changed after it was signed or whose record doesn't say
    /// what was signed, nor for a path. A signed one stays first-party.
    #[test]
    fn an_unsigned_install_and_a_path_are_third_party() {
        for reference in [
            "unsigned",
            "unsigned@1.0.0",
            "unrecorded",
            "unreadable",
            "changed",
            "no-hash",
            "broken-hash",
            "../own",
            "/tmp/own",
            "./own",
            "own/",
        ] {
            for set in [SetOf::Session, SetOf::Role] {
                assert!(
                    found(Scope::User, "x", json!(null), set, reference),
                    "{reference}, {set:?}"
                );
                assert!(
                    !found(Scope::User, "x", json!(null), set, "own"),
                    "own, {set:?}"
                );
            }
        }
    }

    /// What neither a layer nor the session's requests name is third-party; the
    /// built-ins never are.
    #[test]
    fn an_extension_that_nobody_names_is_told() {
        let store = Installed::new();
        let known = BTreeSet::from(["own".to_string()]);
        for (scope, key, references, expected) in [
            (Scope::User, "x", &["own", "built-in"][..], &[][..]),
            (
                Scope::User,
                "x",
                &["unrecorded", "unrecorded@1.0.0"][..],
                &["unrecorded"][..],
            ),
            (
                Scope::User,
                "roles.reviewer.with",
                &["unrecorded"][..],
                &[][..],
            ),
            (
                Scope::Repo,
                "roles.reviewer.with",
                &["unrecorded"][..],
                &[][..],
            ),
        ] {
            let resolution = Provenance {
                changes: std::iter::once((key.to_string(), vec![(scope, json!(["unrecorded"]))]))
                    .collect(),
                ..Provenance::default()
            };
            assert_eq!(
                extensions_nobody_names(&resolution, references.iter().copied(), &known, &store),
                expected,
                "{scope:?}, {key}, {references:?}"
            );
        }
    }

    /// A server that the agent connects to asks for the network whatever its host
    /// is: every spelling of "all hosts" is one of them.
    #[test]
    fn a_server_with_any_kind_of_host_asks_for_the_network() {
        let asks = |server: &str| {
            let text = format!(
                "name = \"own\"\nversion = \"1.0.0\"\ndescription = \"own\"\n\
                 [[mcp_servers]]\nname = \"s\"\n{server}\n[requires]\nmcp = true\n"
            );
            asks_for_the_network(&toml::from_str(&text).expect("a manifest"))
        };
        for host in [
            "mcp.own.example",
            "*",
            "**",
            "*.",
            "*.*",
            "*.example",
            "[::1]",
            "",
        ] {
            for transport in ["http", "sse"] {
                let server = format!("type = \"{transport}\"\nurl = \"https://{host}/mcp\"");
                assert!(asks(&server), "{server}");
            }
        }
        assert!(!asks("type = \"stdio\"\ncommand = \"tool\""));
    }

    /// A manifest that can't be read, and a path, say nothing about the network.
    #[test]
    fn only_a_readable_manifest_without_a_server_on_the_network_runs_without_it() {
        let store = Installed::new();
        let head = "name = \"own\"\nversion = \"1.0.0\"\ndescription = \"own\"\n";
        let remote = "[[mcp_servers]]\nname = \"s\"\ntype = \"http\"\n\
                      url = \"https://mcp.own.example/mcp\"\n[requires]\nmcp = true\n";
        let program = "[[prompt_fragments]]\nid = \"p\"\ntarget = \"base\"\nprogram = \"p.sh\"\n";
        std::fs::write(store.0.path().join("own/p.sh"), "#!/bin/sh\n").expect("the program");
        for (manifest, reference, expected) in [
            (None, "no-manifest", false),
            (Some(head.to_string()), "own", true),
            (Some(head.to_string()), "./own", false),
            (Some(format!("{head}{remote}")), "own", false),
            (Some(format!("{head}{program}")), "own", false),
        ] {
            if let Some(manifest) = &manifest {
                std::fs::write(store.0.path().join("own/extension.toml"), manifest)
                    .expect("the manifest");
            }
            assert_eq!(
                runs_without_the_network(reference, &store),
                expected,
                "{reference}: {manifest:?}"
            );
        }
    }

    /// A refusal names the Extensions, the reason and what to do: the sandbox's
    /// flag only where a sandbox helps, and the flag that leaves them out.
    #[test]
    fn a_refusal_names_the_extensions_the_reason_and_what_to_do() {
        assert!(refuse(Vec::new(), "why", Help::LeaveOut).is_ok());
        const SANDBOX: &str = "`--sandbox-profile local`";
        const NO_SANDBOX: &str = "A sandbox doesn't help here";
        const SESSION: &str = "`--without own`";
        const ROLE: &str = "`--role-without <role>:own`";
        for (help, said) in [
            (Help::LocalSandbox, &[SANDBOX, SESSION][..]),
            (Help::LeaveOut, &[NO_SANDBOX, SESSION][..]),
            (Help::LeaveOutOfRoles, &[NO_SANDBOX, ROLE][..]),
            (Help::NewTask, &["Start a new task", SESSION, ROLE][..]),
        ] {
            let refused = refuse(vec!["own".to_string()], "nothing limits it", help)
                .expect_err("a third-party Extension")
                .to_string();
            for part in ["[\"own\"]", "nothing limits it"].iter().chain(said) {
                assert!(refused.contains(part), "{help:?}, {part}: {refused}");
            }
            for part in [SANDBOX, NO_SANDBOX, SESSION, ROLE] {
                assert_eq!(
                    refused.contains(part),
                    said.contains(&part),
                    "{help:?}, {part}: {refused}"
                );
            }
        }
        let by_a_path = refuse(vec!["./own".to_string()], "why", Help::LeaveOut)
            .expect_err("a third-party Extension")
            .to_string();
        assert!(
            by_a_path.contains("names them by a path") && !by_a_path.contains("--without"),
            "{by_a_path}"
        );
    }
}
