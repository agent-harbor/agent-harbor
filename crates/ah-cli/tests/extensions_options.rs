// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX13 verification for the `ah extensions options` CLI surface.
//!
//! [`verify_cli_options_set_and_per_task_override`] drives the REAL `ah extensions
//! options` binary end-to-end against an isolated `AH_HOME` + a test vault:
//!
//! - `--set key=value --scope org` writes the stored option into the EX11
//!   `extensions` fragment at the chosen scope, validated against the Extension's
//!   `[[options]]` schema (an out-of-enum value is rejected);
//! - the resolve view fills declared defaults and reports the winning scope;
//! - `--with <name>:key=value` overrides the stored scope option for that one
//!   task (EX12 override layering), beating the stored value;
//! - a `secret-ref` option stores only the vault credential REFERENCE — the
//!   plaintext secret never lands in the config or the database — and
//!   `--resolve` materializes it through the vault to the real credential value.

use ah_process_output::ReliableOutput;
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

/// The distinctive plaintext secret sealed into the test vault. The invariant
/// under test is that this string NEVER appears in any on-disk config or
/// database file — only its vault-credential reference (`figma-pat`) is stored.
const SECRET_PLAINTEXT: &str = "figd_SUPER_SECRET_TOKEN_9Z_do_not_persist";
const VAULT_PASSPHRASE: &str = "extras-options-test-passphrase";

/// Write a skills-only Extension source declaring a typed `[[options]]` schema (a
/// `string` with a default, a `secret-ref`, and an `enum` with a default).
fn write_extra_with_options(store: &Path, name: &str) {
    let dir = store.join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("extra.toml"),
        format!(
            r#"name = "{name}"
version = "1.0.0"
description = "test extra {name}"

[[skills]]
path = "SKILL.md"

[[options]]
key = "window"
type = "string"
default = "7d"

[[options]]
key = "api-token"
type = "secret-ref"
required = true

[[options]]
key = "format"
type = "enum"
enum = ["json", "csv"]
default = "json"
"#
        ),
    )
    .unwrap();
    fs::write(dir.join("SKILL.md"), format!("# {name}\n\nA test skill.\n")).unwrap();
}

/// Run `ah extensions ...` against an isolated `AH_HOME` and return
/// `(success, stdout, stderr)`.
fn run(ah_home: &Path, args: &[&str]) -> (bool, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_ah"))
        .env("AH_HOME", ah_home)
        .env("AH_VAULT_PASSPHRASE", VAULT_PASSPHRASE)
        .args(args)
        .reliable_output()
        .expect("run ah binary");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

/// Recursively collect every regular file's bytes under `root`.
fn walk_files(root: &Path, out: &mut Vec<(std::path::PathBuf, Vec<u8>)>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk_files(&path, out);
        } else if let Ok(bytes) = fs::read(&path) {
            out.push((path, bytes));
        }
    }
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle.as_bytes())
}

#[test]
fn verify_cli_options_set_and_per_task_override() {
    let temp = tempfile::TempDir::new().unwrap();
    let ah_home = temp.path().join("ah-home");
    fs::create_dir_all(&ah_home).unwrap();

    // 1. Enroll a test vault and seal the `figma-pat` service credential holding
    //    the plaintext secret. The stored option will reference `figma-pat`; the
    //    secret itself lives (sealed) only in the vault.
    let credentials_dir = ah_home.join("credentials");
    fs::create_dir_all(&credentials_dir).unwrap();
    {
        let mut vault = ah_vault::Vault::open(&credentials_dir);
        vault.create(VAULT_PASSPHRASE).expect("create vault");
        vault.unlock(VAULT_PASSPHRASE).expect("unlock vault");
        let payload = serde_json::json!({
            "name": "figma-pat",
            "service": "figma",
            "kind": "bearer_token",
            "secret": SECRET_PLAINTEXT,
        });
        vault
            .seal_service_credential("figma-pat", "figma", &serde_json::to_vec(&payload).unwrap())
            .expect("seal service credential");
    }

    // 2. Install the Extension source with a typed options schema into the store.
    write_extra_with_options(&ah_home.join("extras"), "repo-stats");

    // 3. `--set window=90d --scope org` writes the stored string option.
    let (ok, _o, err) = run(
        &ah_home,
        &[
            "extensions",
            "options",
            "repo-stats",
            "--set",
            "window=90d",
            "--scope",
            "org",
        ],
    );
    assert!(ok, "set window should succeed; stderr: {err}");

    // 4. An out-of-enum value is rejected by the schema-driven validation.
    let (ok, _o, err) = run(
        &ah_home,
        &[
            "extensions",
            "options",
            "repo-stats",
            "--set",
            "format=xml",
            "--scope",
            "org",
        ],
    );
    assert!(!ok, "an out-of-enum value must be rejected");
    assert!(
        err.contains("enum") || err.to_lowercase().contains("not one of"),
        "the rejection explains the enum constraint; stderr: {err}"
    );

    // 5. `--set api-token=figma-pat` stores the vault credential REFERENCE for
    //    the secret-ref option — never a plaintext secret.
    let (ok, _o, err) = run(
        &ah_home,
        &[
            "extensions",
            "options",
            "repo-stats",
            "--set",
            "api-token=figma-pat",
            "--scope",
            "org",
        ],
    );
    assert!(ok, "set secret-ref option should succeed; stderr: {err}");

    // 6. The plaintext secret NEVER appears in any config or database file under
    //    AH_HOME; the reference `figma-pat` DOES appear in the database.
    let mut files = Vec::new();
    walk_files(&ah_home, &mut files);
    for (path, bytes) in &files {
        assert!(
            !contains(bytes, SECRET_PLAINTEXT),
            "plaintext secret leaked into {}",
            path.display()
        );
    }
    assert!(
        files.iter().any(|(_, bytes)| contains(bytes, "figma-pat")),
        "the secret-ref REFERENCE (figma-pat) must be stored (in the database fragment)"
    );

    // 7. The resolve view fills the stored value + default, and shows the
    //    secret-ref as an UNRESOLVED reference (no --resolve).
    let (ok, out, err) = run(&ah_home, &["extensions", "--json", "options", "repo-stats"]);
    assert!(ok, "options view should succeed; stderr: {err}");
    let view: Value = serde_json::from_str(&out).expect("options view emits JSON");
    let opts = &view["options"];
    assert_eq!(opts["window"]["value"], "90d", "stored org value shown");
    assert_eq!(opts["window"]["source"], "org");
    assert_eq!(
        opts["format"]["value"], "json",
        "declared default filled in"
    );
    assert_eq!(opts["format"]["source"], "default");
    assert_eq!(opts["api-token"]["secretRef"], true);
    assert_eq!(opts["api-token"]["reference"], "figma-pat");
    assert_eq!(
        opts["api-token"]["resolved"], false,
        "without --resolve the secret is not materialized"
    );
    assert!(
        opts["api-token"].get("value").is_none(),
        "no plaintext secret in the unresolved view: {out}"
    );

    // 8. `--resolve` materializes the secret-ref through the vault to the real
    //    credential value (in memory / on stdout only, never persisted).
    let (ok, out, err) = run(
        &ah_home,
        &["extensions", "--json", "options", "repo-stats", "--resolve"],
    );
    assert!(ok, "resolve view should succeed; stderr: {err}");
    let view: Value = serde_json::from_str(&out).expect("resolve view emits JSON");
    assert_eq!(view["options"]["api-token"]["resolved"], true);
    assert_eq!(
        view["options"]["api-token"]["value"], SECRET_PLAINTEXT,
        "the secret-ref resolves to the vault credential value"
    );

    // 9. Per-task `--with repo-stats:window=30d` overrides the stored org value
    //    for that one task (EX12 override layering) — 30d beats the stored 90d.
    let (ok, out, err) = run(
        &ah_home,
        &[
            "extensions",
            "--json",
            "options",
            "repo-stats",
            "--with",
            "repo-stats:window=30d",
        ],
    );
    assert!(ok, "per-task override view should succeed; stderr: {err}");
    let view: Value = serde_json::from_str(&out).expect("override view emits JSON");
    assert_eq!(
        view["options"]["window"]["value"], "30d",
        "the per-task override beats the stored scope value"
    );
    assert_eq!(view["options"]["window"]["source"], "per-task");

    // 10. Re-confirm the invariant after resolution: still no plaintext secret
    //     on disk anywhere under AH_HOME.
    let mut files = Vec::new();
    walk_files(&ah_home, &mut files);
    for (path, bytes) in &files {
        assert!(
            !contains(bytes, SECRET_PLAINTEXT),
            "plaintext secret leaked into {} after resolve",
            path.display()
        );
    }
}

/// The `window` option of `repo-stats` stored at the organization scope of the
/// SQLite database at `path`, read back from its `config_fragments` table (the
/// fragment launches resolve), or `None` when that database holds none.
fn stored_window(path: &Path) -> Option<String> {
    if !path.exists() {
        return None;
    }
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let db = ah_local_db::Database::open_sqlite_path(path, &ah_local_db::PoolConfig::default())
            .await
            .expect("open the database");
        // The `extensions` fragment of the organization scope, as the
        // configuration layers read it (`config_fragments`, CFG3).
        let documents: Vec<String> = sqlx::query_scalar(
            "SELECT CAST(document AS TEXT) FROM config_fragments \
             WHERE scope = 'org' AND scope_key = '' AND fragment_name = 'extensions'",
        )
        .fetch_all(db.pool())
        .await
        .unwrap_or_default();
        documents.iter().find_map(|document| {
            let document: Value = serde_json::from_str(document).ok()?;
            document["extensions"]["repo-stats"]["options"]["window"]
                .as_str()
                .map(str::to_string)
        })
    })
}

/// A stored option reaches the database a launch reads: `--set` writes it into
/// the daemon database (`AH_DAEMON_DB_PATH`, else `AH_HOME/daemon.sqlite`),
/// which the REST server and `ah agent start` read their database layers from,
/// and not into the CLI's own `state.db`, where no launch would ever see it.
#[test]
fn verify_cli_options_land_in_the_database_launches_read() {
    let temp = tempfile::TempDir::new().unwrap();
    let ah_home = temp.path().join("ah-home");
    fs::create_dir_all(&ah_home).unwrap();
    write_extra_with_options(&ah_home.join("extras"), "repo-stats");

    // Without `AH_DAEMON_DB_PATH`, which the test suite sets for every test
    // (scripts/run-test-suite.sh), the daemon database is `AH_HOME`'s.
    let output = Command::new(env!("CARGO_BIN_EXE_ah"))
        .env("AH_HOME", &ah_home)
        .env_remove("AH_DAEMON_DB_PATH")
        .env("AH_VAULT_PASSPHRASE", VAULT_PASSPHRASE)
        .args([
            "extensions",
            "options",
            "repo-stats",
            "--set",
            "window=90d",
            "--scope",
            "org",
        ])
        .reliable_output()
        .expect("run ah binary");
    assert!(
        output.status.success(),
        "set window should succeed; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        stored_window(&ah_home.join("daemon.sqlite")).as_deref(),
        Some("90d"),
        "the option is in the daemon database"
    );
    assert_eq!(
        stored_window(&ah_home.join("state.db")),
        None,
        "the option is not in the CLI's own state.db"
    );

    // An explicit daemon database path is honoured as the server honours it.
    let elsewhere = temp.path().join("server-db").join("daemon.sqlite");
    fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_ah"))
        .env("AH_HOME", &ah_home)
        .env("AH_DAEMON_DB_PATH", &elsewhere)
        .env("AH_VAULT_PASSPHRASE", VAULT_PASSPHRASE)
        .args([
            "extensions",
            "options",
            "repo-stats",
            "--set",
            "window=7d",
            "--scope",
            "org",
        ])
        .reliable_output()
        .expect("run ah binary");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(stored_window(&elsewhere).as_deref(), Some("7d"));
    assert_eq!(
        stored_window(&ah_home.join("daemon.sqlite")).as_deref(),
        Some("90d")
    );
}
