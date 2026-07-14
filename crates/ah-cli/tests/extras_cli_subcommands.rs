// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX5 verification for the `ah extras` CLI surface.
//!
//! - [`verify_ah_extras_subcommands`] drives the REAL `ah extras
//!   add/remove/list/info` binary end-to-end against an isolated `AH_HOME`,
//!   asserting that `add --from` lands the store tree AND appends to the
//!   `[extras] default` set at the chosen scope, that `remove` removes it, that
//!   `list`/`info` report the set + installed store, and that dedup-by-name
//!   holds (adding `name@version` over a bare `name` collapses to one entry).
//! - [`verify_launch_flags_override_after_merge`] asserts the launch overrides
//!   `--with`/`--without` apply AFTER the config layers merge, matching the
//!   `manager.auto-answer` resolution order (layered default from a lower +
//!   higher scope, then the flags on top; removals always win).

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

/// Write a minimal, non-privileged (skills-only) Extra source tree at
/// `<parent>/<name>/` and return its directory.
fn write_extra_source(parent: &Path, name: &str, version: &str) -> std::path::PathBuf {
    let dir = parent.join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("extra.toml"),
        format!(
            "name = \"{name}\"\nversion = \"{version}\"\ndescription = \"test extra {name}\"\n\n\
             [[skills]]\npath = \"SKILL.md\"\n"
        ),
    )
    .unwrap();
    fs::write(dir.join("SKILL.md"), format!("# {name}\n\nA test skill.\n")).unwrap();
    dir
}

/// Run `ah extras ...` against an isolated `AH_HOME` and return
/// `(success, stdout, stderr)`.
fn run_extras(ah_home: &Path, args: &[&str]) -> (bool, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_ah"))
        .env("AH_HOME", ah_home)
        .args(args)
        .output()
        .expect("run ah binary");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

/// Read the `[extras] default` list from the user config at `$AH_HOME/config.toml`.
fn read_user_default(ah_home: &Path) -> Vec<String> {
    let path = ah_home.join("config.toml");
    if !path.exists() {
        return Vec::new();
    }
    let doc: toml::Value = fs::read_to_string(&path).unwrap().parse().unwrap();
    doc.get("extras")
        .and_then(|e| e.get("default"))
        .and_then(|d| d.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

#[test]
fn verify_ah_extras_subcommands() {
    let temp = tempfile::TempDir::new().unwrap();
    let ah_home = temp.path().join("ah-home");
    fs::create_dir_all(&ah_home).unwrap();
    let sources = temp.path().join("sources");
    fs::create_dir_all(&sources).unwrap();

    let my_src = write_extra_source(&sources, "my-extra", "1.0.0");
    let other_src = write_extra_source(&sources, "other-extra", "2.0.0");

    // 1. `add --from` lands the store tree AND appends to `[extras] default`.
    let (ok, _out, err) = run_extras(
        &ah_home,
        &[
            "extras",
            "add",
            "my-extra",
            "--from",
            my_src.to_str().unwrap(),
        ],
    );
    assert!(ok, "add --from should succeed; stderr: {err}");
    let stored = ah_home.join("extras").join("my-extra");
    assert!(
        stored.join("extra.toml").is_file(),
        "the Extra tree must land in the store at {}",
        stored.display()
    );
    assert!(
        stored.join("SKILL.md").is_file(),
        "the Extra payload (skill file) must be copied into the store"
    );
    assert_eq!(
        read_user_default(&ah_home),
        vec!["my-extra".to_string()],
        "add --from must append the name to the user [extras] default set"
    );

    // 2. `add` a second Extra at the (default) user scope.
    let (ok, _o, err) = run_extras(
        &ah_home,
        &[
            "extras",
            "add",
            "other-extra",
            "--from",
            other_src.to_str().unwrap(),
        ],
    );
    assert!(ok, "second add should succeed; stderr: {err}");
    assert_eq!(
        read_user_default(&ah_home),
        vec!["my-extra".to_string(), "other-extra".to_string()],
        "both Extras present in declaration order"
    );

    // 3. Dedup-by-name: re-adding `my-extra` does not duplicate it.
    let (ok, _o, err) = run_extras(
        &ah_home,
        &[
            "extras",
            "add",
            "my-extra",
            "--from",
            my_src.to_str().unwrap(),
        ],
    );
    assert!(ok, "re-add should succeed; stderr: {err}");
    let after_readd = read_user_default(&ah_home);
    assert_eq!(
        after_readd.iter().filter(|n| n.as_str() == "my-extra").count(),
        1,
        "dedup-by-name: my-extra appears exactly once: {after_readd:?}"
    );

    // 4. `list --json` reports the effective default set + the installed store.
    let (ok, out, err) = run_extras(&ah_home, &["extras", "--json", "list"]);
    assert!(ok, "list should succeed; stderr: {err}");
    let list: Value = serde_json::from_str(&out).expect("list emits JSON");
    let default: Vec<String> = list["default"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert!(
        default.contains(&"my-extra".to_string()) && default.contains(&"other-extra".to_string()),
        "list default reports both Extras: {default:?}"
    );
    let installed: Vec<String> = list["installed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert!(
        installed.contains(&"my-extra".to_string())
            && installed.contains(&"other-extra".to_string()),
        "list installed reports the store: {installed:?}"
    );

    // 5. `info --json` reports the parsed manifest.
    let (ok, out, err) = run_extras(&ah_home, &["extras", "--json", "info", "my-extra"]);
    assert!(ok, "info should succeed; stderr: {err}");
    let info: Value = serde_json::from_str(&out).expect("info emits JSON");
    assert_eq!(info["name"], "my-extra");
    assert_eq!(info["version"], "1.0.0");
    assert_eq!(
        info["privileged"], false,
        "skills-only Extra is non-privileged"
    );
    let skills: Vec<String> = info["skills"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        skills,
        vec!["SKILL.md".to_string()],
        "info lists the skill path"
    );

    // 6. `remove` drops the Extra from the default set.
    let (ok, _o, err) = run_extras(&ah_home, &["extras", "remove", "my-extra"]);
    assert!(ok, "remove should succeed; stderr: {err}");
    assert_eq!(
        read_user_default(&ah_home),
        vec!["other-extra".to_string()],
        "remove drops my-extra, leaving other-extra"
    );

    // 7. Dedup-by-name across versions: install a pinned ref over a bare name.
    let (ok, _o, err) = run_extras(
        &ah_home,
        &[
            "extras",
            "install",
            "other-extra@2.0.0",
            "--from",
            other_src.to_str().unwrap(),
        ],
    );
    assert!(ok, "install --from should succeed; stderr: {err}");
    let after_install = read_user_default(&ah_home);
    assert_eq!(
        after_install,
        vec!["other-extra@2.0.0".to_string()],
        "install collapses the bare `other-extra` and pinned `other-extra@2.0.0` to one entry"
    );
}

#[test]
fn verify_launch_flags_override_after_merge() {
    use ah_cli::extras_resolve::{
        compose_layered_default_with_floor, layered_default_contributions, resolve_extras,
    };
    use config_core::{load_all, paths::Paths};

    let temp = tempfile::TempDir::new().unwrap();
    let repo_root = temp.path().join("repo");
    fs::create_dir_all(&repo_root).unwrap();

    // Lower scope (user): default = [a, b].
    let user_config = temp.path().join("config.toml");
    fs::write(&user_config, "[extras]\ndefault = [\"a\", \"b\"]\n").unwrap();

    // Higher scope (repo): default = [a, b, c] — adds `c` on top of the user
    // list. All non-privileged, so the floor keeps every entry; the point here
    // is the post-merge override ordering, not the floor.
    let repo_config = repo_root.join(".agents").join("config.toml");
    fs::create_dir_all(repo_config.parent().unwrap()).unwrap();
    fs::write(&repo_config, "[extras]\ndefault = [\"a\", \"b\", \"c\"]\n").unwrap();

    let paths = Paths {
        system: temp.path().join("absent-system.toml"),
        user: user_config,
        repo: Some(repo_config),
        repo_user: None,
        cli_config: None,
    };

    let resolved = load_all(&paths, None).unwrap();
    let per_scope = layered_default_contributions(&resolved.provenance);

    // The layers merge FIRST (under the floor). Everything is non-privileged.
    let composed = compose_layered_default_with_floor(&per_scope, |_| Some(false));
    assert_eq!(
        composed.effective,
        vec!["a".to_string(), "b".to_string(), "c".to_string()],
        "layered default merges the lower + higher scope before any launch flag applies"
    );

    // THEN the launch flags apply on top: `--with d` appends after the merged
    // set, `--without b` removes b — mirroring `manager.auto-answer` (config
    // layers merge, then the per-invocation override wins).
    let effective = resolve_extras(&composed.effective, &["d".to_string()], &["b".to_string()]);
    assert_eq!(
        effective,
        vec!["a".to_string(), "c".to_string(), "d".to_string()],
        "override applies after the merge: b removed, d appended after the merged default"
    );

    // Removals always win even against a simultaneous `--with` of the same
    // Extra (the auto-answer rule: a per-invocation removal is not resurrected).
    let removal_wins = resolve_extras(&composed.effective, &["b".to_string()], &["b".to_string()]);
    assert!(
        !removal_wins.contains(&"b".to_string()),
        "a `--without` beats a simultaneous `--with` of the same Extra: {removal_wins:?}"
    );
}

/// D8: the FIRST-CLASS `figma-wireframing` Extra that `ah` ships in its
/// standard library (`ah-lib/extras/figma-wireframing/`) installs through the
/// REAL `ah extras add --from` binary path — the same add-from-file primitive
/// the Marketplace install reduces to. This proves the shipped worked-example
/// Extra (official Figma MCP + `figma-pat` credential + skill) genuinely
/// replaces the hand-wired plaintext `.mcp.json` setup: it lands the store
/// tree AND appends to the `[extras] default` set. No real Figma token or
/// network is involved — the credential is sealed into the vault out-of-band.
#[test]
fn verify_shipped_figma_wireframing_extra_installs_via_add_from() {
    // The shipped Extra directory, relative to this crate (crates/ah-cli).
    let shipped = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../ah-lib/extras/figma-wireframing")
        .canonicalize()
        .expect("shipped figma-wireframing Extra exists under ah-lib/");

    let temp = tempfile::TempDir::new().unwrap();
    let ah_home = temp.path().join("ah-home");
    fs::create_dir_all(&ah_home).unwrap();

    // `add --from` the shipped dir. The Extra is PRIVILEGED (MCP + credential),
    // so pass `--yes` to auto-approve the EX7 confirm-before-install gate
    // deterministically in this non-interactive context.
    let (ok, _out, err) = run_extras(
        &ah_home,
        &[
            "extras",
            "add",
            "figma-wireframing",
            "--from",
            shipped.to_str().unwrap(),
            "--yes",
        ],
    );
    assert!(
        ok,
        "add --from the shipped Extra should succeed; stderr: {err}"
    );

    // The Extra tree (manifest + skill payload) lands in the store.
    let stored = ah_home.join("extras").join("figma-wireframing");
    assert!(
        stored.join("extra.toml").is_file(),
        "the shipped Extra must land in the store at {}",
        stored.display()
    );
    assert!(
        stored.join("skills").join("figma-wireframing.md").is_file(),
        "the shipped Extra's skill payload must be copied into the store"
    );

    // The name is appended to the `[extras] default` set.
    assert_eq!(
        read_user_default(&ah_home),
        vec!["figma-wireframing".to_string()],
        "add --from must append the shipped Extra to the user [extras] default set"
    );

    // `info --json` reports the parsed manifest, including the figma MCP + the
    // figma-pat credential injected as env FIGMA_API_KEY (the capability-audit
    // surface EX7 exposes).
    let (ok, out, err) = run_extras(&ah_home, &["extras", "--json", "info", "figma-wireframing"]);
    assert!(ok, "info should succeed; stderr: {err}");
    let info: Value = serde_json::from_str(&out).expect("info emits JSON");
    assert_eq!(info["name"], "figma-wireframing");
    let text = out.to_ascii_lowercase();
    assert!(
        text.contains("figma") && text.contains("figma-pat"),
        "info surfaces the figma MCP + figma-pat credential: {out}"
    );
}
