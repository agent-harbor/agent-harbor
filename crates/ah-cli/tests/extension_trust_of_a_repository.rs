// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whose `[extensions.trust]` an install uses (`specs/Configuration.md` §
//! Monotonic evaluation): a repository's file makes the user's policy stricter
//! and never weaker, and `ah config --explain-security` reports the values that
//! the install uses.
//!
//! The `ah` binary is the real one, in a home of the test's, and the
//! configuration files are the user's and a repository's. The Extension is a
//! local directory with one skill, a source with no signature.
#![cfg(unix)]

use std::path::PathBuf;
use std::process::{Command, Output};

use ah_process_output::ReliableOutput;

const UNSIGNED: &str = "extensions.trust.unsigned";
const REQUIRE_SIGNATURE: &str = "extensions.trust.require-signature";

struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    /// A home whose user file holds `user`, and a repository whose
    /// `.agents/config.toml` holds `repo`, both under `[extensions.trust]`.
    fn new(user: &str, repo: &str) -> Self {
        Self::with_repository(user, &format!("[extensions.trust]\n{repo}\n"))
    }

    /// [`Self::new`] with `repo` as the whole file of the repository.
    fn with_repository(user: &str, repo: &str) -> Self {
        let home = Self {
            dir: tempfile::tempdir().expect("a home"),
        };
        let user = format!("[extensions.trust]\n{user}\n");
        for (file, content) in [
            ("ah/config.toml", user.as_str()),
            ("repo/.agents/config.toml", repo),
        ] {
            let file = home.path(file);
            std::fs::create_dir_all(file.parent().unwrap()).expect("its directory");
            std::fs::write(file, content).expect("its file");
        }
        let source = home.path("source");
        std::fs::create_dir(&source).expect("the source");
        std::fs::write(source.join("SKILL.md"), "# A skill\n").expect("the skill");
        std::fs::write(
            source.join("extra.toml"),
            "name = \"plain\"\nversion = \"1.0.0\"\ndescription = \"a test\"\n\n\
             [[skills]]\npath = \"SKILL.md\"\n",
        )
        .expect("the manifest");
        home
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// `ah --repo <the repository>` with `arguments`.
    fn ah(&self, arguments: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_ah"))
            .arg("--repo")
            .arg(self.path("repo"))
            .args(arguments)
            .current_dir(self.dir.path())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            // Without it, `ah` reads the host's own system file here.
            .env("AH_TEST_HARNESS", "1")
            .env("AH_MANAGED_CONFIG", self.path("no-managed-file"))
            .env("HOME", self.dir.path())
            .env("AH_HOME", self.path("ah"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("XDG_DATA_HOME", self.path("data"))
            .env("XDG_CACHE_HOME", self.path("cache"))
            .env("RUST_LOG", "off")
            .reliable_output()
            .expect("run ah")
    }

    /// The value of `key` in the report of `ah config --explain-security`.
    fn reported(&self, key: &str) -> String {
        let output = self.ah(&["config", "--explain-security"]);
        let report = String::from_utf8_lossy(&output.stdout).into_owned();
        report
            .lines()
            .skip_while(|line| *line != format!("{key}:"))
            .skip(1)
            // The lines of the key's own block.
            .take_while(|line| line.starts_with(' '))
            .find_map(|line| line.trim().strip_prefix("constrained effective value: "))
            .unwrap_or_else(|| panic!("no value of {key} in {report}"))
            .to_string()
    }

    /// What an install of the source does.
    fn install(&self) -> Install {
        let source = self.path("source");
        let output = self.ah(&[
            "extensions",
            "add",
            "plain",
            "--from",
            source.to_str().unwrap(),
        ]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stored = self.path("ah/extensions/plain/SKILL.md").is_file();
        let named = stderr.contains("UNSIGNED");
        match (output.status.success(), stored, named) {
            (false, false, true) => Install::Refused,
            (true, true, true) => Install::Warned,
            (true, true, false) => Install::Silent,
            other => panic!("(succeeded, stored, named) is {other:?}: {stderr}"),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Install {
    Refused,
    Warned,
    Silent,
}

/// With `user` and `repo` in the two files, the report gives `value` for `key`,
/// and the install does `expected`.
#[track_caller]
fn check(user: &str, repo: &str, key: &str, value: &str, expected: Install) {
    check_home(&Home::new(user, repo), user, repo, key, value, expected);
}

#[track_caller]
fn check_home(home: &Home, user: &str, repo: &str, key: &str, value: &str, expected: Install) {
    assert_eq!(home.reported(key), value, "user {user:?}, repo {repo:?}");
    assert_eq!(home.install(), expected, "user {user:?}, repo {repo:?}");
}

#[test]
fn a_repository_does_not_weaken_the_users_unsigned() {
    let allow = "unsigned = \"allow\"";
    check(
        "unsigned = \"refuse\"",
        allow,
        UNSIGNED,
        "\"refuse\"",
        Install::Refused,
    );
    check(
        "unsigned = \"warn\"",
        allow,
        UNSIGNED,
        "\"warn\"",
        Install::Warned,
    );
}

#[test]
fn a_repository_does_not_weaken_the_users_require_signature() {
    check(
        "require-signature = true",
        "require-signature = false",
        REQUIRE_SIGNATURE,
        "true",
        Install::Refused,
    );
}

/// A repository's file that has another value in the place of the table.
#[test]
fn a_repository_without_the_table_keeps_the_users_policy() {
    for repo in [
        "extensions = []",
        "[extensions]\ntrust = []",
        "[extensions]\ntrust = [\"allow\"]",
    ] {
        for (user, key, value) in [
            ("unsigned = \"refuse\"", UNSIGNED, "\"refuse\""),
            ("require-signature = true", REQUIRE_SIGNATURE, "true"),
        ] {
            let home = Home::with_repository(user, repo);
            check_home(&home, user, repo, key, value, Install::Refused);
        }
    }
    // Without a value of the user's, the report has none and an install warns.
    let repo = "[extensions]\ntrust = [\"allow\"]";
    let home = Home::with_repository("", repo);
    check_home(&home, "", repo, UNSIGNED, "(unset)", Install::Warned);
}

#[test]
fn a_repository_can_make_the_users_policy_stricter() {
    let allow = "unsigned = \"allow\"";
    check(
        allow,
        "unsigned = \"refuse\"",
        UNSIGNED,
        "\"refuse\"",
        Install::Refused,
    );
    check(
        allow,
        "require-signature = true",
        REQUIRE_SIGNATURE,
        "true",
        Install::Refused,
    );
}

#[test]
fn the_users_own_policy_holds() {
    check(
        "unsigned = \"allow\"",
        "",
        UNSIGNED,
        "\"allow\"",
        Install::Silent,
    );
}

/// Without a value of the user's, the built-in `warn` is the floor of
/// `unsigned`: a repository's `allow` reads `warn` and an install warns, and its
/// `refuse` stands.
#[test]
fn a_repository_alone_does_not_weaken_the_built_in_unsigned() {
    check(
        "",
        "unsigned = \"allow\"",
        UNSIGNED,
        "\"warn\"",
        Install::Warned,
    );
    check(
        "",
        "unsigned = \"refuse\"",
        UNSIGNED,
        "\"refuse\"",
        Install::Refused,
    );
}

/// The files a repository can write `name` in: under `[extensions.trust]`
/// (`plain`), by a quoted, dotted name (`quoted`: the whole name at the top of the
/// file, or the rest of it under `[extensions]`), or both, in either order where
/// TOML allows one (a key at the top comes before every table).
fn spellings(name: &str, plain: Option<&str>, quoted: Option<&str>) -> Vec<String> {
    let table = |value: &str| format!("[extensions.trust]\n{name} = {value}\n");
    let top = |value: &str| format!("\"extensions.trust.{name}\" = {value}\n");
    let under = |value: &str| format!("[extensions]\n\"trust.{name}\" = {value}\n");
    match (plain, quoted) {
        (Some(plain), None) => vec![table(plain)],
        (None, Some(quoted)) => vec![top(quoted), under(quoted)],
        (Some(plain), Some(quoted)) => vec![
            format!("{}{}", top(quoted), table(plain)),
            format!("{}{}", under(quoted), table(plain)),
            format!("{}{}", table(plain), under(quoted)),
        ],
        (None, None) => Vec::new(),
    }
}

/// Whatever a repository writes for `name`, plainly, by a quoted name or both:
/// with the user's `strict` value the install does what that value says
/// (`users_install`) and the report gives that value; with no value of the
/// user's, an unsigned source never installs without the warning.
#[track_caller]
fn a_repository_never_weakens_it(name: &str, weak: &str, strict: &str, users_install: Install) {
    let key = format!("extensions.trust.{name}");
    let values = [None, Some(weak), Some(strict)];
    for plain in values {
        for quoted in values {
            for repo in spellings(name, plain, quoted) {
                let home = Home::with_repository(&format!("{name} = {strict}"), &repo);
                assert_eq!(
                    home.install(),
                    users_install,
                    "the user's {strict}, {repo:?}"
                );
                assert_eq!(home.reported(&key), strict, "the user's {strict}, {repo:?}");
                let home = Home::with_repository("", &repo);
                assert_ne!(
                    home.install(),
                    Install::Silent,
                    "no value of the user's, {repo:?}"
                );
            }
        }
    }
}

#[test]
fn a_repository_never_weakens_unsigned_however_it_spells_it() {
    a_repository_never_weakens_it("unsigned", "\"allow\"", "\"refuse\"", Install::Refused);
}

#[test]
fn a_repository_never_weakens_require_signature_however_it_spells_it() {
    a_repository_never_weakens_it("require-signature", "false", "true", Install::Refused);
}
