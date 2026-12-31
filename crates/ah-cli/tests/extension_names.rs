// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An Extension is found in the store by its name alone: whoever names it (a
//! repository's list or key, the user's list, `--with`), an entry that is no
//! name, or the name of an entry of the store that is a link, takes nothing
//! from the folder it would lead to. `ah extensions remove --purge` with such
//! an entry deletes nothing.
//!
//! Every test runs in a home made for it: `<tmp>/repo` is the repository,
//! `<tmp>/ah` is `AH_HOME` (the user's `config.toml`, the store
//! `extensions/`).

#![cfg(unix)]

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::path::PathBuf;
use std::process::Command;

use ah_process_output::ReliableOutput;
use serde_json::{Value as J, json};

/// A made home: a repository and an `AH_HOME`, named in this process's
/// environment, which the caller's `EnvSnapshot` restores.
struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    /// A home whose user configuration is `user` and whose repository
    /// configuration is `repo`.
    fn new(user: &str, repo: &str) -> Self {
        let dir = tempfile::tempdir().expect("a directory");
        let home = Self { dir };
        for folder in ["repo/.git", "repo/.agents", "ah/extensions"] {
            std::fs::create_dir_all(home.path(folder)).expect("a directory");
        }
        std::fs::write(home.path("ah/config.toml"), user).expect("a file");
        std::fs::write(home.path("repo/.agents/config.toml"), repo).expect("a file");
        std::env::set_var("AH_HOME", home.path("ah"));
        std::env::set_var("HOME", home.path("ah"));
        home
    }

    /// `relative` below the home.
    fn path(&self, relative: &str) -> PathBuf {
        self.dir.path().join(relative)
    }

    /// The configuration a launch in the repository resolves.
    fn load(&self) -> ah_cli::config::ConfigResult {
        let repo = self.path("repo");
        ah_cli::config::load_config(Some(repo.to_str().expect("a UTF-8 path")), None, None)
            .expect("the configuration loads")
    }

    /// What `ah` prints with `arguments`.
    fn ah(&self, arguments: &[&str]) -> String {
        self.ah_with_warnings(arguments).0
    }

    /// What `ah` prints with `arguments`, and its warnings.
    fn ah_with_warnings(&self, arguments: &[&str]) -> (String, String) {
        let output = self.run(arguments);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        (stdout, stderr.into_owned())
    }

    /// `ah` run with `arguments` in the repository, with this home only: the
    /// computer's own configuration and its managed file are not read.
    fn run(&self, arguments: &[&str]) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_ah"))
            .arg("--repo")
            .arg(self.path("repo"))
            .args(arguments)
            .current_dir(self.dir.path())
            .env_clear()
            .env("AH_TEST_HARNESS", "1")
            .env("AH_MANAGED_CONFIG", self.path("no-managed-config.toml"))
            .env("AH_HOME", self.path("ah"))
            .env("HOME", self.path("ah"))
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .reliable_output()
            .expect("run ah")
    }
}

/// Write the Extension `name`, a skill, into the folder `dir`.
fn write_extension(dir: &std::path::Path, name: &str) {
    std::fs::create_dir_all(dir.join("skills")).expect("a directory");
    let manifest = format!(
        "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"a skill\"\n\n\
         [[skills]]\npath = \"skills/note.md\"\n"
    );
    std::fs::write(dir.join("extension.toml"), manifest).expect("a manifest");
    std::fs::write(dir.join("skills/note.md"), "# A note\n").expect("a skill");
}

/// The folders of the Extensions that a launch with `--with with` takes in the
/// repository of `home`, or why it is refused. The caller holds an `EnvSnapshot`.
fn launched(home: &Home, with: &[String]) -> Result<Vec<PathBuf>, String> {
    use ah_cli::agent::extensions_launch::resolve_launch_enablement;
    use ah_cli::extensions_resolve::{layered_default_contributions, resolution_store};

    let loaded = home.load();
    assert!(loaded.layer_errors.is_empty(), "{:?}", loaded.layer_errors);
    resolve_launch_enablement(
        &loaded.resolved_json,
        &layered_default_contributions(&loaded.provenance),
        &loaded.provenance,
        with,
        &[],
        &resolution_store(&loaded),
        &ah_extensions::RevocationList::empty(),
        &ah_extensions::InMemoryEntitlementSource::new(),
        None,
        &|scope| format!("{scope:?}"),
    )
    .map(|launch| launch.resolved.into_iter().map(|one| one.dir).collect())
    .map_err(|error| format!("{error:#}"))
}

/// A launch takes an Extension that the user has installed, by its name. Any
/// other entry of a list refuses it, whoever names it, and `ah extensions list`
/// reports a repository's. A name that is a link in the store is said to be one.
#[test]
#[serial_test::serial(env)]
fn an_extension_is_named_not_located() {
    let _env = env_snapshot::EnvSnapshot::take();
    let home = Home::new("", "");
    let theirs = home.path("repo/theirs");
    let store = home.path("ah/extensions");
    for (dir, name) in [
        (theirs.clone(), "theirs"),
        (home.path("repo/floor-own"), "floor-own"),
        (home.path("repo/.agents/extensions/theirs"), "theirs"),
        (home.path("ah"), "theirs"),
        (store.clone(), "theirs"),
        (store.join("floor-own"), "floor-own"),
        (store.join("group/nested"), "nested"),
        (store.join("floor-own:stream"), "floor-own:stream"),
        (store.join("CON"), "CON"),
        (store.join("their\u{202e}s"), "their\u{202e}s"),
        (store.join("other"), "floor-own"),
        (home.path("repo/linked"), "linked"),
    ] {
        write_extension(&dir, name);
    }
    // The second has the name of a built-in Extension.
    for name in ["linked", "legal-suite"] {
        std::os::unix::fs::symlink(home.path("repo/linked"), store.join(name)).expect("a link");
    }

    let list = |entry: &str| format!("extensions.default = [{}]\n", json!(entry));
    let write = |file: &str, text: String| std::fs::write(home.path(file), text).expect("a file");
    // Each entry, and whether it is spelled as a name.
    let entries = [
        (theirs.to_str().expect("a UTF-8 path"), false),
        ("", false),
        (".", false),
        ("..", false),
        ("../../repo/theirs", false),
        ("floor-own/../../../repo/theirs", false),
        ("group/nested", false),
        ("\\\\localhost\\share\\theirs", false),
        ("C:theirs", false),
        ("floor-own:stream", false),
        ("CON", false),
        ("their\u{202e}s", false),
        ("FLOOR-OWN", true),
        ("linked", true),
        ("linked@\u{1b}[2J", true),
        ("other", true),
        ("theirs", true),
    ];
    let link = " is a link in the Extension store and is not used. Copy the folder there, or make \
                the whole store a link.";
    let linked = format!("linked{link}");
    // Whether a refusal says that of a link, and never where it leads.
    let told = |why: &str, entry: &str| {
        why.contains(&linked) == entry.starts_with("linked") && !why.contains("repo/linked")
    };
    let mut wrong = Vec::new();
    for (entry, is_name) in entries {
        write("repo/.agents/config.toml", list(entry));
        match launched(&home, &[]) {
            Err(why)
                if why.contains("extensions.default")
                    && why.contains("repo scope")
                    && why.contains("is not the name of an Extension") != is_name
                    && !why.contains("repo/theirs")
                    && !why.contains('\u{1b}')
                    && told(&why, entry) => {}
            other => wrong.push(format!("a repository's {entry:?}: {other:?}")),
        }
        let listed: J = serde_json::from_str(&home.ah(&["--json", "extensions", "list"]))
            .expect("the list is JSON");
        let reported = listed["clamped"].as_array().map(Vec::len);
        if (&listed["default"], reported) != (&json!([]), Some(1))
            || listed["installed"] != json!(["floor-own"])
            || listed["clamped"][0].as_str().is_none_or(|why| why.contains('\u{1b}'))
        {
            wrong.push(format!(
                "`ah extensions list` with a repository's {entry:?}: {} {} {}",
                listed["default"], listed["clamped"], listed["installed"]
            ));
        }

        write("repo/.agents/config.toml", String::new());
        match launched(&home, &[entry.to_string()]) {
            Err(why) if told(&why, entry) => {}
            other => wrong.push(format!("--with {entry:?}: {other:?}")),
        }
        write("ah/config.toml", list(entry));
        match launched(&home, &[]) {
            Err(why) if told(&why, entry) => {}
            other => wrong.push(format!("the user's {entry:?}: {other:?}")),
        }
        write("ah/config.toml", String::new());
    }
    write(
        "repo/.agents/config.toml",
        list("floor-own@\u{1b}[2J+build"),
    );
    let (listed, warnings) = home.ah_with_warnings(&["extensions", "list"]);
    if !listed.contains("  - floor-own@") || listed.contains('\u{1b}') {
        wrong.push(format!("a version in `ah extensions list`: {listed:?}"));
    }
    for name in ["linked", "legal-suite"] {
        if warnings.matches(&format!("warning: {name}{link}")).count() != 1 {
            wrong.push(format!("`ah extensions list` on {name}: {warnings:?}"));
        }
    }
    if warnings.contains("repo/linked") {
        wrong.push(format!("the links of `ah extensions list`: {warnings:?}"));
    }

    // The repository's own folder of an installed Extension's name is not read.
    write("repo/.agents/config.toml", list("floor-own"));
    match launched(&home, &[]) {
        Ok(dirs) if dirs.contains(&store.join("floor-own")) => {
            if dirs.iter().any(|dir| dir.starts_with(home.path("repo"))) {
                wrong.push(format!("floor-own: {dirs:?}"));
            }
        }
        other => wrong.push(format!("floor-own: {other:?}")),
    }

    // The keys of an Extension's own table name it too.
    let key = json!(theirs.to_str().expect("a UTF-8 path"));
    let table = format!("[extensions.{key}]\nenabled = true\n");
    write("repo/.agents/config.toml", table);
    match launched(&home, &[]) {
        Err(why) if why.contains("extensions.<name>.enabled") && !why.contains("repo/theirs") => {}
        other => wrong.push(format!("a repository's key: {other:?}")),
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// `ah extensions remove --purge` with an entry that is no name deletes no
/// folder, wherever the entry would lead.
#[test]
#[serial_test::serial(env)]
fn removing_an_entry_that_is_no_name_purges_nothing() {
    let _env = env_snapshot::EnvSnapshot::take();
    let home = Home::new("", "");
    let beside = home.path("ah/beside");
    let outside = home.path("outside");
    write_extension(&beside, "beside");
    write_extension(&outside, "outside");
    write_extension(&home.path("ah/extensions/kept"), "kept");
    for entry in ["../beside", outside.to_str().expect("a UTF-8 path")] {
        let output = home.run(&["extensions", "remove", entry, "--purge"]);
        tracing::info!("remove {entry:?} --purge: {}", output.status);
    }
    for dir in [&beside, &outside, &home.path("ah/extensions/kept")] {
        assert!(
            dir.join("extension.toml").is_file(),
            "{} is still there",
            dir.display()
        );
    }
}

/// `ah extensions remove --purge` that cannot delete the files fails and says
/// what is left, where, and that it is deleted by hand; it changes nothing.
/// Once that is done, the same command succeeds. Control: it deletes an
/// installed Extension.
#[test]
#[serial_test::serial(env)]
fn a_purge_that_would_delete_nothing_says_so_and_fails() {
    let _env = env_snapshot::EnvSnapshot::take();
    let user = "[extensions]\ndefault = [\"linked\", \"kept\"]\n";
    let home = Home::new(user, "");
    let store = home.path("ah/extensions");
    let outside = home.path("outside");
    write_extension(&outside, "linked");
    write_extension(&store.join("kept"), "kept");
    std::os::unix::fs::symlink(&outside, store.join("linked")).expect("a link");

    let purge = |name: &str| {
        let output = home.run(&["extensions", "remove", name, "--purge"]);
        let said = String::from_utf8_lossy(&output.stderr).into_owned();
        (output.status.success(), said)
    };
    let (done, said) = purge("linked");
    assert!(
        !done
            && said.contains("nothing was changed")
            && said.contains("delete linked in the Extension store")
            && said.contains(store.to_str().expect("a UTF-8 path")),
        "the purge of a link: success {done}, {said}"
    );
    let configured = std::fs::read_to_string(home.path("ah/config.toml")).expect("a file");
    assert_eq!(configured, user, "the configuration");

    std::fs::remove_file(store.join("linked")).expect("delete the link");
    let (done, said) = purge("linked");
    assert!(done, "after the link was deleted: {said}");
    let (done, said) = purge("kept");
    assert!(done && !store.join("kept").exists(), "{said}");
}
