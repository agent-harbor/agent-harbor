// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VAM-M3: `ah vcs-activity authors add|link|unlink|list|conflicts`
//! (`specs/VCS-Activity-Metrics.md` § "The registry"), the real `ah` binary
//! over a private Agent Harbor home: its user configuration declares an
//! author (the configuration source), a private global Git configuration
//! gives the user's `user.email` (the self source), and the commands write
//! and read the daemon database under that home.
//!
//! # Mocks
//!
//! One stand-in: the last pass's report, which `conflicts` prints, is stored
//! in the database by the test through the consumer's own store
//! (`VcsActivityStore::store_report`) instead of by a daemon pass, because
//! running a daemon with mirrors is the counting tests' subject
//! (`crates/ah-vcs-activity/tests/registry.rs`), not this command's.
//!
//! @spec specs/VCS-Activity-Metrics.md

use std::path::{Path, PathBuf};
use std::process::Command;

use ah_process_output::ReliableOutput;

struct Home {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Home {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonical");
        for sub in ["home/.config", "ah", "work"] {
            std::fs::create_dir_all(root.join(sub)).expect("mkdir");
        }
        std::fs::write(
            root.join("ah/config.toml"),
            "[vcs-activity-metrics.authors.zahary]\ndisplay-name = \"Zahary\"\n\
             emails = [\"zahary@work.example\"]\n",
        )
        .expect("user configuration");
        std::fs::write(
            root.join("home/gitconfig"),
            "[user]\n\temail = Me@Home.Example\n",
        )
        .expect("global git configuration");
        Self { _dir: dir, root }
    }

    fn database(&self) -> PathBuf {
        self.root.join("ah/daemon.sqlite")
    }

    /// Run `ah --json vcs-activity authors <args>`; answers success, stdout
    /// and stderr.
    fn ah(&self, args: &[&str]) -> (bool, String, String) {
        let home = self.root.join("home");
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        command
            .args(["--json", "vcs-activity", "authors"])
            .args(args)
            .current_dir(self.root.join("work"))
            .env_remove("AH_DAEMON_DB_PATH")
            .env_remove("AH_USER_CONFIG_LOCATION")
            .env_remove("GIT_DIR")
            .env("HOME", &home)
            .env("_AH_TEST_HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("AH_HOME", self.root.join("ah"))
            .env("GIT_CONFIG_GLOBAL", home.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1");
        let output = command.reliable_output().expect("run ah");
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).to_string(),
            String::from_utf8_lossy(&output.stderr).to_string(),
        )
    }

    fn json(&self, args: &[&str]) -> serde_json::Value {
        let (ok, stdout, stderr) = self.ah(args);
        assert!(ok, "ah {args:?} failed: {stderr}\n{stdout}");
        serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("{e}: {stdout}"))
    }
}

/// The features of `author` in a `list` document, as `(kind, value,
/// source)`.
fn features_of(list: &serde_json::Value, author: &str) -> Vec<(String, String, String)> {
    list["authors"]
        .as_array()
        .expect("authors")
        .iter()
        .filter(|a| a["key"] == author)
        .flat_map(|a| a["features"].as_array().cloned().unwrap_or_default())
        .map(|f| {
            (
                f["kind"].as_str().unwrap_or_default().to_string(),
                f["value"].as_str().unwrap_or_default().to_string(),
                f["source"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

async fn store_report(database: &Path) {
    let db = ah_local_db::Database::open_sqlite_path(database, &ah_local_db::PoolConfig::default())
        .await
        .expect("open");
    let report = serde_json::json!({
        "computed_at": 1_800_000_000u64,
        "file_type_map": 1,
        "counting_rules": 2,
        "series": [],
        "pending": {},
        "skipped": {},
        "remotes": [],
        "identity_conflicts": 1,
        "conflicts": [{
            "repo": "github.com/acme/widget",
            "commit_id": "a".repeat(40),
            "author": "zahary",
            "decided_by": "ssh_key",
            "other_author": "bob",
            "other_feature": "email"
        }]
    });
    ah_local_db::VcsActivityStore::new(db.pool())
        .store_report(1_800_000_000, &report)
        .await
        .expect("store the report");
    db.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn vam_authors_cli_manages_the_registry_below_the_host_configuration() {
    let home = Home::new();

    // Before anything is stored: the configured author and `self`, from the
    // database-less registry.
    let list = home.json(&["list"]);
    assert_eq!(
        features_of(&list, "zahary"),
        vec![(
            "email".into(),
            "zahary@work.example".into(),
            "config".into()
        )]
    );
    assert_eq!(
        features_of(&list, "self"),
        vec![("email".into(), "me@home.example".into(), "self".into())]
    );

    // add (a derived key), link, and a move between CLI authors.
    let added = home.json(&[
        "add",
        "--display-name",
        "Carol",
        "--email",
        "Carol@Example.com",
    ]);
    assert_eq!(added["author"], "carol");
    assert_eq!(added["features"][0]["outcome"], "linked");
    let added = home.json(&[
        "add",
        "bob",
        "--ssh-key",
        "SHA256:6ETA5mcqxLoF4kKOUNva6H7SW823AcZ12RHaN/D3kKM",
    ]);
    assert_eq!(added["author"], "bob");
    let moved = home.json(&["link", "bob", "--email", "carol@example.com"]);
    assert_eq!(moved["features"][0]["outcome"], "moved");
    assert_eq!(moved["features"][0]["from"], "carol");
    let list = home.json(&["list"]);
    let mut bob = features_of(&list, "bob");
    bob.sort();
    assert_eq!(
        bob,
        vec![
            ("email".into(), "carol@example.com".into(), "cli".into()),
            (
                "ssh_key".into(),
                "SHA256:6ETA5mcqxLoF4kKOUNva6H7SW823AcZ12RHaN/D3kKM".into(),
                "cli".into()
            ),
        ]
    );

    // The higher sources are not the CLI's to change.
    for args in [
        &["link", "bob", "--email", "zahary@work.example"][..],
        &["link", "bob", "--email", "me@home.example"][..],
        &["unlink", "--email", "zahary@work.example"][..],
        &["add", "zahary"][..],
        &["link", "nobody", "--email", "n@example.com"][..],
        &["add", "x", "--openpgp-key", "41C919BA"][..],
    ] {
        let (ok, stdout, stderr) = home.ah(args);
        assert!(!ok, "ah {args:?} must fail: {stdout}");
        assert!(!stderr.is_empty(), "ah {args:?} says why");
    }

    let unlinked = home.json(&["unlink", "--email", "carol@example.com"]);
    assert_eq!(unlinked["unlinked"][0]["from"], "bob");
    assert!(features_of(&home.json(&["list"]), "bob").iter().all(|f| f.0 != "email"));

    // conflicts: the last pass's commits, and nothing shadowed.
    store_report(&home.database()).await;
    let conflicts = home.json(&["conflicts"]);
    assert_eq!(conflicts["identity_conflicts"], 1);
    assert_eq!(conflicts["conflicts"][0]["other_author"], "bob");
    assert_eq!(conflicts["shadowed"], serde_json::json!([]));
}
