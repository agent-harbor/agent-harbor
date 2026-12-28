// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An **untrusted** layer's pins (`enforced` in a repository's
//! `.agents/config.toml` or `.agents/config.user.toml`) bind only the
//! non-security-critical keys that layer sets (`specs/Configuration.md`
//! §"Non-overridable pins (generalized)").
//!
//! The measured defect (Plugin Framework X10 slice 2a review): a repository
//! file holding nothing but `enforced = ["plugin-host"]` masked the whole table
//! out of the database repository layer, `--config` and flags, so their values
//! vanished without the repository stating one of its own — and, the table
//! being pinned rather than a leaf, `provenance.dropped` stayed empty, so
//! nothing reported it. Every consumer that refuses an untrusted scope's values
//! reads the post-mask history, so none saw it either.
//!
//! These tests read only the resolved document and the provenance maps that
//! existed before the fix (`json`, `winner`, `changes`, `pinned_by`,
//! `dropped`), so each fails against the unfixed engine on its assertions
//! rather than on compilation. The refusal record itself
//! (`Provenance::refused_pins`) is covered by `pin_refusals.rs`.

mod support;

use config_core::paths::Paths;
use config_core::{FileLayerPolicy, InjectedLayer, Resolved, Scope};
use serde_json::{Value, json};
use support::{TestLog, logged};

/// A temporary configuration tree with every file scope at its real location.
struct Tree {
    dir: tempfile::TempDir,
}

impl Tree {
    fn new() -> Self {
        Self {
            dir: tempfile::Builder::new()
                .prefix("cfg-untrusted-pin-")
                .tempdir()
                .expect("temporary directory"),
        }
    }

    fn system(&self) -> std::path::PathBuf {
        self.dir.path().join("system.toml")
    }
    fn user(&self) -> std::path::PathBuf {
        self.dir.path().join("user.toml")
    }
    fn repo(&self) -> std::path::PathBuf {
        self.dir.path().join("repo").join(".agents").join("config.toml")
    }
    fn repo_user(&self) -> std::path::PathBuf {
        self.dir.path().join("repo").join(".agents").join("config.user.toml")
    }
    fn cli(&self) -> std::path::PathBuf {
        self.dir.path().join("cli.toml")
    }

    fn write(&self, path: std::path::PathBuf, text: &str) -> &Self {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("create directory");
        std::fs::write(&path, text).expect("write layer");
        self
    }

    /// Resolve strictly (every present layer must load), logging the result.
    fn resolve(
        &self,
        log: &TestLog,
        flags: Option<&Value>,
        injected: &[InjectedLayer],
    ) -> Result<Resolved, String> {
        let cli = self.cli();
        let paths = Paths {
            system: self.system(),
            user: self.user(),
            repo: Some(self.repo()),
            repo_user: Some(self.repo_user()),
            cli_config: cli.exists().then_some(cli),
        };
        let resolved = config_core::load_all_with_policy(
            &paths,
            flags,
            injected,
            FileLayerPolicy::RejectInvalid,
        )
        .map_err(|error| format!("the configuration did not resolve: {error:#}"))?;
        log.line(format!(
            "resolved: json {}; pinned_by {:?}; dropped {:?}",
            resolved.json, resolved.provenance.pinned_by, resolved.provenance.dropped
        ));
        Ok(resolved)
    }
}

fn at<'a>(resolved: &'a Resolved, pointer: &str) -> Option<&'a Value> {
    resolved.json.pointer(pointer)
}

/// The reviewer's three shapes, generalised off `[plugin-host]`: an untrusted
/// layer pinning a table or key it does not set vetoes nothing.
#[test]
fn an_untrusted_pin_on_a_key_it_does_not_set_masks_nothing() {
    logged(
        "an_untrusted_pin_on_a_key_it_does_not_set_masks_nothing",
        |log| {
            log.line("flags set a value in the table; the repository pins the whole table");
            let tree = Tree::new();
            tree.write(tree.repo(), "enforced = [\"repo.init\"]\n");
            let flags = json!({"repo": {"init": {"vcs": "flags-vcs"}}});
            let resolved = tree.resolve(log, Some(&flags), &[])?;
            ensure_eq!(
                log,
                at(&resolved, "/repo/init/vcs"),
                Some(&json!("flags-vcs")),
                "the repository's table pin vetoed the flags' value"
            );
            ensure_eq!(
                log,
                resolved.provenance.winner.get("repo.init.vcs"),
                Some(&Scope::Flags),
                "winner"
            );
            ensure!(
                log,
                resolved.provenance.pinned_by.is_empty(),
                "a pin on an unset table bound something"
            );

            log.line("the database repository layer sets a key; the repository pins that key");
            let tree = Tree::new();
            tree.write(tree.repo(), "enforced = [\"repo.init.task-runner\"]\n");
            let db = InjectedLayer::new(
                Scope::DbRepo,
                json!({"repo": {"init": {"task-runner": "just"}}}),
            );
            let resolved = tree.resolve(log, None, &[db])?;
            ensure_eq!(
                log,
                at(&resolved, "/repo/init/task-runner"),
                Some(&json!("just")),
                "the repository's key pin vetoed the database repository value"
            );
            ensure!(log, resolved.provenance.pinned_by.is_empty(), "a pin bound");
            ensure!(
                log,
                resolved.provenance.dropped.is_empty(),
                "a value was dropped"
            );

            log.line("--config sets a key; repo-user pins the table");
            let tree = Tree::new();
            tree.write(tree.cli(), "[repo.init]\ntask-runner = \"cli-runner\"\n");
            tree.write(tree.repo_user(), "enforced = [\"repo.init\"]\n");
            let resolved = tree.resolve(log, None, &[])?;
            ensure_eq!(
                log,
                at(&resolved, "/repo/init/task-runner"),
                Some(&json!("cli-runner")),
                "repo-user's table pin vetoed --config's value"
            );
            ensure!(log, resolved.provenance.pinned_by.is_empty(), "a pin bound");

            log.line("repo-user cannot pin what only the repository below it set");
            let tree = Tree::new();
            tree.write(tree.repo(), "editor = \"repo-editor\"\n");
            tree.write(tree.repo_user(), "enforced = [\"editor\"]\n");
            let resolved = tree.resolve(log, Some(&json!({"editor": "flag-editor"})), &[])?;
            ensure_eq!(
                log,
                at(&resolved, "/editor"),
                Some(&json!("flag-editor")),
                "repo-user pinned the repository's value"
            );
            ensure!(log, resolved.provenance.pinned_by.is_empty(), "a pin bound");

            log.line("nor can a repository pin the pin list itself");
            let tree = Tree::new();
            tree.write(tree.repo(), "enforced = [\"enforced\"]\n");
            let resolved = tree.resolve(log, Some(&json!({"editor": "flag-editor"})), &[])?;
            ensure!(log, resolved.provenance.pinned_by.is_empty(), "a pin bound");
            Ok(())
        },
    );
}

/// An untrusted table pin binds only the leaves the layer sets under it: the
/// table's other keys stay overridable, while the leaf it set stays pinned —
/// for an ordinary key that is the spec's developer use ("a developer pins
/// repo/user values their sessions and agents cannot override").
#[test]
fn an_untrusted_table_pin_narrows_to_the_leaves_it_sets() {
    logged(
        "an_untrusted_table_pin_narrows_to_the_leaves_it_sets",
        |log| {
            let tree = Tree::new();
            tree.write(
                tree.repo(),
                "enforced = [\"repo.init\"]\n[repo.init]\nvcs = \"git\"\n",
            );
            let flags = json!({"repo": {"init": {"vcs": "hg", "task-runner": "make"}}});
            let resolved = tree.resolve(log, Some(&flags), &[])?;
            ensure_eq!(
                log,
                at(&resolved, "/repo/init/vcs"),
                Some(&json!("git")),
                "the leaf the repository set is not pinned"
            );
            ensure_eq!(
                log,
                at(&resolved, "/repo/init/task-runner"),
                Some(&json!("make")),
                "a key the repository did not set was masked"
            );
            ensure_eq!(
                log,
                resolved.provenance.pinned_by.get("repo.init.vcs"),
                Some(&Scope::Repo),
                "pinned_by"
            );
            ensure!(
                log,
                !resolved.provenance.pinned_by.contains_key("repo.init"),
                "the declared table itself was pinned"
            );
            ensure_eq!(
                log,
                resolved.provenance.dropped.get("repo.init.vcs"),
                Some(&vec![(Scope::Flags, json!("hg"))]),
                "dropped"
            );
            Ok(())
        },
    );
}

/// An untrusted layer cannot pin a security-critical key even when it sets it:
/// the pin would mask a stricter request from a higher layer — here the
/// database repository layer's and the flags' `sandbox.debug = false` — before
/// the monotonic floor saw it, leaving the floor only the repository's own
/// `true` and a trusted `true` below it to choose between.
#[test]
fn an_untrusted_pin_cannot_hide_a_security_critical_request() {
    logged(
        "an_untrusted_pin_cannot_hide_a_security_critical_request",
        |log| {
            for pin in ["sandbox.debug", "sandbox"] {
                log.line(format!("repository pins {pin}"));
                let tree = Tree::new();
                let user = InjectedLayer::new(Scope::User, json!({"sandbox": {"debug": true}}));
                let repo = InjectedLayer::new(
                    Scope::Repo,
                    json!({"enforced": [pin], "sandbox": {"debug": true}}),
                );
                let db = InjectedLayer::new(Scope::DbRepo, json!({"sandbox": {"debug": false}}));
                let flags = json!({"sandbox": {"debug": false}});
                let resolved = tree.resolve(log, Some(&flags), &[user, repo, db])?;
                ensure_eq!(
                    log,
                    resolved.provenance.changes.get("sandbox.debug").cloned().unwrap_or_default(),
                    vec![
                        (Scope::User, json!(true)),
                        (Scope::Repo, json!(true)),
                        (Scope::DbRepo, json!(false)),
                        (Scope::Flags, json!(false)),
                    ],
                    "pin {pin}: the floor's input lost a request"
                );
                ensure_eq!(
                    log,
                    at(&resolved, "/sandbox/debug"),
                    Some(&json!(false)),
                    "pin {pin}: merged value"
                );
                ensure!(
                    log,
                    resolved.provenance.pinned_by.is_empty(),
                    "pin {pin} bound something"
                );
            }
            Ok(())
        },
    );
}

/// The same for a sandbox setting the floor has no row for, and for a field of a
/// sandbox profile: the layers above an untrusted one keep their value.
#[test]
fn an_untrusted_pin_hides_no_sandbox_setting_of_another_layer() {
    logged(
        "an_untrusted_pin_hides_no_sandbox_setting_of_another_layer",
        |log| {
            for (pin, theirs, users, pointer, value) in [
                (
                    "sandbox.allow-escape",
                    json!({"sandbox": {"allow-escape": true}}),
                    json!({"sandbox": {"allow-escape": false}}),
                    "/sandbox/allow-escape",
                    json!(false),
                ),
                (
                    "sandbox-profiles",
                    json!({"sandbox-profiles": {"p": {"host-view": "full"}}}),
                    json!({"sandbox-profiles": {"p": {"host-view": "system"}}}),
                    "/sandbox-profiles/p/host-view",
                    json!("system"),
                ),
            ] {
                let mut layer = theirs.clone();
                layer["enforced"] = json!([pin]);
                let tree = Tree::new();
                let repo = InjectedLayer::new(Scope::Repo, layer);
                let db = InjectedLayer::new(Scope::DbRepo, users);
                let resolved = tree.resolve(log, None, &[repo, db])?;
                ensure_eq!(log, at(&resolved, pointer), Some(&value), "pin {pin}");
                ensure!(
                    log,
                    resolved.provenance.pinned_by.is_empty(),
                    "pin {pin} bound something"
                );
            }
            Ok(())
        },
    );
}

/// The restriction is the untrusted tier's alone. A trusted layer may still pin
/// a key it leaves unset — the documented `enforced = ["agent-session-user"]`
/// at the user scope — and a trusted table pin still masks the whole table,
/// with every masked value now reported at its own path.
#[test]
fn trusted_pins_are_unchanged_and_table_drops_are_reported() {
    logged(
        "trusted_pins_are_unchanged_and_table_drops_are_reported",
        |log| {
            log.line("user pins agent-session-user at its default; the repository names one");
            let tree = Tree::new();
            tree.write(tree.user(), "enforced = [\"agent-session-user\"]\n");
            tree.write(tree.repo(), "agent-session-user = \"mallory\"\n");
            let resolved = tree.resolve(log, None, &[])?;
            ensure_eq!(
                log,
                at(&resolved, "/agent-session-user"),
                None,
                "the pin at the default did not bind"
            );
            ensure_eq!(
                log,
                resolved.provenance.pinned_by.get("agent-session-user"),
                Some(&Scope::User),
                "pinned_by"
            );
            ensure_eq!(
                log,
                resolved.provenance.dropped.get("agent-session-user"),
                Some(&vec![(Scope::Repo, json!("mallory"))]),
                "dropped"
            );

            log.line("system pins a table it partly sets; flags set two keys under it");
            let tree = Tree::new();
            tree.write(
                tree.system(),
                "enforced = [\"repo.init\"]\n[repo.init]\nvcs = \"git\"\n",
            );
            let flags = json!({"repo": {"init": {"vcs": "hg", "task-runner": "make"}}});
            let resolved = tree.resolve(log, Some(&flags), &[])?;
            ensure_eq!(
                log,
                at(&resolved, "/repo/init/vcs"),
                Some(&json!("git")),
                "vcs"
            );
            ensure_eq!(
                log,
                at(&resolved, "/repo/init/task-runner"),
                None,
                "task-runner"
            );
            ensure_eq!(
                log,
                resolved.provenance.pinned_by.get("repo.init"),
                Some(&Scope::System),
                "pinned_by"
            );
            ensure_eq!(
                log,
                resolved.provenance.dropped.get("repo.init.vcs"),
                Some(&vec![(Scope::Flags, json!("hg"))]),
                "dropped vcs"
            );
            ensure_eq!(
                log,
                resolved.provenance.dropped.get("repo.init.task-runner"),
                Some(&vec![(Scope::Flags, json!("make"))]),
                "a value a table pin masked was not reported"
            );
            Ok(())
        },
    );
}
