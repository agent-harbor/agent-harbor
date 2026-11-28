// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX5 verification for the `ah extensions` CLI surface.
//!
//! - [`verify_ah_extras_subcommands`] drives the REAL `ah extensions
//!   add/remove/list/info` binary end-to-end against an isolated `AH_HOME`,
//!   asserting that `add --from` lands the store tree AND appends to the
//!   `[extensions] default` set at the chosen scope, that `remove` removes it, that
//!   `list`/`info` report the set + installed store, and that dedup-by-name
//!   holds (adding `name@version` over a bare `name` collapses to one entry).
//! - [`verify_launch_flags_override_after_merge`] asserts the launch overrides
//!   `--with`/`--without` apply AFTER the config layers merge, matching the
//!   `manager.auto-answer` resolution order (layered default from a lower +
//!   higher scope, then the flags on top; removals always win).

use ah_process_output::ReliableOutput;
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

#[path = "../../ah-extensions/tests/support/active_proxy_fixture.rs"]
mod active_proxy_fixture;
#[path = "../../ah-extensions/tests/support/mod.rs"]
mod active_proxy_log;

fn is_git_variable(name: &std::ffi::OsStr) -> bool {
    name.to_string_lossy().to_ascii_uppercase().starts_with("GIT_")
}

/// A fixture's cwd does not override Git's inherited repository or config
/// routing. Remove ambient and explicitly supplied Git variables per command;
/// never perturb the parallel test process's global environment.
fn scrub_git_environment(command: &mut Command) -> &mut Command {
    let keys: Vec<_> = std::env::vars_os()
        .map(|(key, _)| key)
        .chain(command.get_envs().map(|(key, _)| key.to_os_string()))
        .filter(|key| is_git_variable(key))
        .collect();
    for key in keys {
        command.env_remove(key);
    }
    command
}

/// Deliberately redirect only a disposable command to another disposable repo.
fn poison_git_routing<'a>(command: &'a mut Command, decoy: &Path) -> &'a mut Command {
    command
        .env("GIT_DIR", decoy.join(".git"))
        .env("GIT_WORK_TREE", decoy)
        .env("GIT_COMMON_DIR", decoy.join(".git"))
        .env("GIT_INDEX_FILE", decoy.join(".git/index"))
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "safe.directory")
        .env("GIT_CONFIG_VALUE_0", decoy)
        // Windows environment names are case-insensitive. Unknown Git keys
        // must be scrubbed too, without a fragile allowlist of today's keys.
        .env("gIt_Review_Probe", "must-not-reach-child")
}

#[test]
fn test_active_proxy_strict_schema_and_inert_install() {
    use ah_extensions::{PublisherIdentity, Registry, load_extension};
    use std::io::Write;
    active_proxy_log::logged("active_proxy_real_cli_probe", |log| {
        let temp = tempfile::tempdir()?;
        let ah_home = temp.path().join("home");
        let src = write_extra_source(temp.path(), "proxy-cli", "1.0.0");
        let mut manifest = active_proxy_fixture::append_parts(&src)?;
        // Compile a genuine native hermetic marker executable. No script or
        // ambient interpreter is confused with proof of native execution.
        let probe_source = temp.path().join("probe.rs");
        fs::write(
            &probe_source,
            r#"fn main() { std::fs::write(std::env::args_os().nth(1).expect("marker"), b"executed").unwrap(); }"#,
        )?;
        let probe = src.join("active/plugin.exe");
        let output = Command::new("rustc")
            .arg("--edition=2024")
            .arg(&probe_source)
            .arg("-o")
            .arg(&probe)
            .reliable_output()?;
        writeln!(log, "native probe compilation: {output:?}")?;
        assert!(output.status.success());
        let marker = temp.path().join("execution-marker");
        let positive = Command::new(&probe).arg(&marker).reliable_output()?;
        writeln!(log, "independent positive execution control: {positive:?}")?;
        assert!(positive.status.success());
        assert_eq!(fs::read(&marker)?, b"executed");
        fs::remove_file(&marker)?;
        manifest.entrypoints[0].digest =
            ah_extensions::active_proxy::payload_digest(&fs::read(&probe)?);
        manifest.entrypoints[0].argv = vec![marker.to_string_lossy().into_owned()];
        fs::write(src.join("active/plugin.toml"), toml::to_string(&manifest)?)?;
        let registry = Registry::new(temp.path().join("market"));
        let publisher = PublisherIdentity::from_seed("probe-publisher", [83; 32]);
        registry.publish(&load_extension(&src)?, &src, &publisher)?;
        let verified = registry.verify("proxy-cli", "1.0.0")?;
        assert!(!marker.exists(), "capture/publish/verify executed plugin");
        let (ok, out, err) = run_extras(
            &ah_home,
            &[
                "extensions",
                "install",
                "proxy-cli",
                "--marketplace",
                temp.path().join("market").to_str().unwrap(),
                "--yes",
            ],
        );
        writeln!(log, "install ok={ok}\nstdout={out}\nstderr={err}")?;
        assert!(ok);
        assert!(!marker.exists(), "install executed plugin");
        let (ok, out, err) = run_extras(&ah_home, &["extensions", "--json", "info", "proxy-cli"]);
        writeln!(log, "info JSON ok={ok}\nstdout={out}\nstderr={err}")?;
        assert!(ok);
        let info: Value = serde_json::from_str(&out)?;
        assert_eq!(
            info["active_proxy_plugins"],
            serde_json::to_value(verified.info().active_proxy_plugins)?
        );
        assert_eq!(info["privileged"], true);
        assert_eq!(info["affects_sessions"], true);
        let (ok, out, err) = run_extras(&ah_home, &["extensions", "info", "proxy-cli"]);
        writeln!(log, "info human ok={ok}\nstdout={out}\nstderr={err}")?;
        assert!(ok);
        assert!(out.contains("requests security-sensitive access"));
        for needle in [
            "Active Proxy",
            "grant-blocked",
            "response-mutation",
            "code-execution",
            "/command",
            "deadline_ms",
            &manifest.entrypoints[0].digest,
        ] {
            assert!(out.contains(needle), "missing inspection {needle}");
        }
        assert!(!marker.exists(), "info executed plugin");

        let repo = temp.path().join("repo");
        fs::create_dir(&repo)?;
        let decoy = temp.path().join("decoy");
        fs::create_dir(&decoy)?;
        let decoy_init = scrub_git_environment(
            Command::new("git").args(["init", "--quiet"]).current_dir(&decoy),
        )
        .reliable_output()?;
        writeln!(log, "disposable decoy initialization: {decoy_init:?}")?;
        assert!(decoy_init.status.success());
        let decoy_config = fs::read(decoy.join(".git/config"))?;

        // The unsanitized control is read-only and points only at the decoy.
        // It proves cwd alone does not isolate Git before testing our scrubber.
        let routed = poison_git_routing(
            scrub_git_environment(
                Command::new("git").args(["rev-parse", "--show-toplevel"]).current_dir(&repo),
            ),
            &decoy,
        )
        .reliable_output()?;
        writeln!(log, "read-only poisoned routing control: {routed:?}")?;
        assert!(routed.status.success());
        assert_eq!(
            Path::new(std::str::from_utf8(&routed.stdout)?.trim()).canonicalize()?,
            decoy.canonicalize()?
        );

        let mut init_command = Command::new("git");
        init_command.args(["init", "--quiet"]).current_dir(&repo);
        scrub_git_environment(poison_git_routing(&mut init_command, &decoy));
        // Fail before any write if a regression leaves explicit poison active.
        assert!(
            !init_command
                .get_envs()
                .any(|(key, value)| is_git_variable(key) && value.is_some())
        );
        let init = init_command.reliable_output()?;
        writeln!(log, "isolated repository initialization: {init:?}")?;
        assert!(init.status.success());
        assert!(repo.join(".git").is_dir());
        let actual_root = scrub_git_environment(poison_git_routing(
            Command::new("git").args(["rev-parse", "--show-toplevel"]).current_dir(&repo),
            &decoy,
        ))
        .reliable_output()?;
        writeln!(log, "sanitized repository selection: {actual_root:?}")?;
        assert!(actual_root.status.success());
        assert_eq!(
            Path::new(std::str::from_utf8(&actual_root.stdout)?.trim()).canonicalize()?,
            repo.canonicalize()?
        );

        let scoped = scrub_git_environment(poison_git_routing(
            Command::new(env!("CARGO_BIN_EXE_ah"))
                .env("AH_HOME", &ah_home)
                .current_dir(&repo)
                // Configuration discovery takes the explicit root --repo option;
                // merely changing cwd does not populate repository-scope paths.
                .arg("--repo")
                .arg(&repo)
                .args(["extensions", "add", "proxy-cli", "--scope", "repo", "--yes"]),
            &decoy,
        ))
        .reliable_output()?;
        writeln!(log, "untrusted-scope add: {scoped:?}")?;
        assert!(scoped.status.success());
        let warning = String::from_utf8_lossy(&scoped.stderr);
        assert!(warning.contains("requests security-sensitive access; not authority"));
        assert!(!warning.contains("grants secret/MCP/plugin access"));
        assert!(!marker.exists(), "untrusted-scope add executed plugin");
        assert_eq!(fs::read(decoy.join(".git/config"))?, decoy_config);
        assert!(!decoy.join(".git/index").exists());
        assert!(!decoy.join(".agents").exists());

        let observer_src = write_extra_source(temp.path(), "observer-cli", "1.0.0");
        active_proxy_fixture::append_parts(&observer_src)?;
        fs::copy(&probe, observer_src.join("active/plugin.exe"))?;
        let mut observer = manifest.clone();
        observer.rules[0].role = ah_extensions::active_proxy::RuleRole::ObserveOriginal;
        observer.rules[0].policy.risk_class = ah_extensions::active_proxy::RiskClass::ObserveOnly;
        observer.rules[0].write_set.clear();
        observer.rules[0].stages.transformer = None;
        fs::write(
            observer_src.join("active/plugin.toml"),
            toml::to_string(&observer)?,
        )?;
        let (ok, out, err) = run_extras(
            &ah_home,
            &[
                "extensions",
                "install",
                "observer-cli",
                "--from",
                observer_src.to_str().unwrap(),
                "--yes",
            ],
        );
        writeln!(log, "observer install ok={ok}\nstdout={out}\nstderr={err}")?;
        assert!(ok);
        let (ok, out, err) = run_extras(&ah_home, &["extensions", "info", "observer-cli"]);
        writeln!(log, "observer info ok={ok}\nstdout={out}\nstderr={err}")?;
        assert!(ok);
        assert!(out.contains("code-execution / response-inspection requests"));
        assert!(!out.contains("response-mutation"));
        assert!(!marker.exists(), "observer install/info executed plugin");

        let stored_proxy = if ah_home.join("extensions/proxy-cli/extra.toml").exists() {
            ah_home.join("extensions/proxy-cli/extra.toml")
        } else if ah_home.join("extensions/proxy-cli/extension.toml").exists() {
            ah_home.join("extensions/proxy-cli/extension.toml")
        } else if ah_home.join("extras/proxy-cli/extra.toml").exists() {
            ah_home.join("extras/proxy-cli/extra.toml")
        } else {
            ah_home.join("extras/proxy-cli/extension.toml")
        };
        let stored_before = fs::read(&stored_proxy)?;
        let config_before = fs::read(ah_home.join("config.toml"))?;
        let good_nested = toml::to_string(&manifest)?;
        let mut incompatible = manifest.clone();
        incompatible.protocol_range = ">=99".into();
        let mut future_host = manifest.clone();
        future_host.minimum_host_version = "999.0.0".into();
        let mut wrong_platform = manifest.clone();
        let other = if manifest.platforms[0] == ah_extensions::active_proxy::Platform::LinuxX86_64 {
            ah_extensions::active_proxy::Platform::WindowsX86_64
        } else {
            ah_extensions::active_proxy::Platform::LinuxX86_64
        };
        wrong_platform.platforms = vec![other];
        wrong_platform.entrypoints[0].platform = other;
        for invalid in [
            format!("unknown=true\n{good_nested}"),
            good_nested.replace("active/plugin.exe", "../escape.exe"),
            toml::to_string(&incompatible)?,
            toml::to_string(&future_host)?,
            toml::to_string(&wrong_platform)?,
        ] {
            fs::write(src.join("active/plugin.toml"), invalid)?;
            let (ok, out, err) = run_extras(
                &ah_home,
                &[
                    "extensions",
                    "install",
                    "proxy-cli",
                    "--from",
                    src.to_str().unwrap(),
                    "--yes",
                ],
            );
            writeln!(
                log,
                "invalid mixed install ok={ok}\nstdout={out}\nstderr={err}"
            )?;
            assert!(!ok);
            assert!(!marker.exists());
            assert_eq!(fs::read(&stored_proxy)?, stored_before);
            assert_eq!(fs::read(ah_home.join("config.toml"))?, config_before);
        }
        // A valid signed source remains available after every negative control.
        assert_eq!(
            registry.verify("proxy-cli", "1.0.0")?.info().active_proxy_plugins[0].manifest,
            manifest
        );
        Ok(())
    });
}

/// Write a minimal, non-privileged (skills-only) Extension source tree at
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

/// Run `ah extensions ...` against an isolated `AH_HOME` and return
/// `(success, stdout, stderr)`.
fn run_extras(ah_home: &Path, args: &[&str]) -> (bool, String, String) {
    let output = scrub_git_environment(
        Command::new(env!("CARGO_BIN_EXE_ah")).env("AH_HOME", ah_home).args(args),
    )
    .reliable_output()
    .expect("run ah binary");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

/// Read the `[extensions] default` list from the user config at `$AH_HOME/config.toml`.
fn read_user_default(ah_home: &Path) -> Vec<String> {
    let path = ah_home.join("config.toml");
    if !path.exists() {
        return Vec::new();
    }
    let doc: toml::Value = fs::read_to_string(&path).unwrap().parse().unwrap();
    doc.get("extensions")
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

    // 1. `add --from` lands the store tree AND appends to `[extensions] default`.
    let (ok, _out, err) = run_extras(
        &ah_home,
        &[
            "extensions",
            "add",
            "my-extra",
            "--from",
            my_src.to_str().unwrap(),
        ],
    );
    assert!(ok, "add --from should succeed; stderr: {err}");
    let stored = if ah_home.join("extensions/my-extra").exists() {
        ah_home.join("extensions/my-extra")
    } else {
        ah_home.join("extras/my-extra")
    };
    assert!(
        stored.join("extra.toml").is_file() || stored.join("extension.toml").is_file(),
        "the Extension tree must land in the store at {}",
        stored.display()
    );
    assert!(
        stored.join("SKILL.md").is_file(),
        "the Extension payload (skill file) must be copied into the store"
    );
    assert_eq!(
        read_user_default(&ah_home),
        vec!["my-extra".to_string()],
        "add --from must append the name to the user [extensions] default set"
    );

    // 2. `add` a second Extension at the (default) user scope.
    let (ok, _o, err) = run_extras(
        &ah_home,
        &[
            "extensions",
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
        "both Extensions present in declaration order"
    );

    // 3. Dedup-by-name: re-adding `my-extra` does not duplicate it.
    let (ok, _o, err) = run_extras(
        &ah_home,
        &[
            "extensions",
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
    let (ok, out, err) = run_extras(&ah_home, &["extensions", "--json", "list"]);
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
        "list default reports both Extensions: {default:?}"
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
    let (ok, out, err) = run_extras(&ah_home, &["extensions", "--json", "info", "my-extra"]);
    assert!(ok, "info should succeed; stderr: {err}");
    let info: Value = serde_json::from_str(&out).expect("info emits JSON");
    assert_eq!(info["name"], "my-extra");
    assert_eq!(info["version"], "1.0.0");
    assert_eq!(
        info["privileged"], false,
        "skills-only Extension is non-privileged"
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

    // 6. `remove` drops the Extension from the default set.
    let (ok, _o, err) = run_extras(&ah_home, &["extensions", "remove", "my-extra"]);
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
            "extensions",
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
    use ah_cli::extensions_resolve::{
        compose_layered_default_with_floor, layered_default_contributions, resolve_extras,
    };
    use config_core::{load_all, paths::Paths};

    let temp = tempfile::TempDir::new().unwrap();
    let repo_root = temp.path().join("repo");
    fs::create_dir_all(&repo_root).unwrap();

    // Lower scope (user): default = [a, b].
    let user_config = temp.path().join("config.toml");
    fs::write(&user_config, "[extensions]\ndefault = [\"a\", \"b\"]\n").unwrap();

    // Higher scope (repo): default = [a, b, c] — adds `c` on top of the user
    // list. All non-privileged, so the floor keeps every entry; the point here
    // is the post-merge override ordering, not the floor.
    let repo_config = repo_root.join(".agents").join("config.toml");
    fs::create_dir_all(repo_config.parent().unwrap()).unwrap();
    fs::write(
        &repo_config,
        "[extensions]\ndefault = [\"a\", \"b\", \"c\"]\n",
    )
    .unwrap();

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
    // Extension (the auto-answer rule: a per-invocation removal is not resurrected).
    let removal_wins = resolve_extras(&composed.effective, &["b".to_string()], &["b".to_string()]);
    assert!(
        !removal_wins.contains(&"b".to_string()),
        "a `--without` beats a simultaneous `--with` of the same Extension: {removal_wins:?}"
    );
}

/// D8: the FIRST-CLASS `figma-wireframing` Extension that `ah` ships in its
/// standard library (`ah-lib/extensions/figma-wireframing/`) installs through the
/// REAL `ah extensions add --from` binary path — the same add-from-file primitive
/// the Marketplace install reduces to. This proves the shipped worked-example
/// Extension (official Figma MCP + `figma-pat` credential + skill) genuinely
/// replaces the hand-wired plaintext `.mcp.json` setup: it lands the store
/// tree AND appends to the `[extensions] default` set. No real Figma token or
/// network is involved — the credential is sealed into the vault out-of-band.
#[test]
fn verify_shipped_figma_wireframing_extra_installs_via_add_from() {
    // The shipped Extension directory, relative to this crate (crates/ah-cli).
    let shipped = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../ah-lib/extensions/figma-wireframing")
        .canonicalize()
        .expect("shipped figma-wireframing Extension exists under ah-lib/");

    let temp = tempfile::TempDir::new().unwrap();
    let ah_home = temp.path().join("ah-home");
    fs::create_dir_all(&ah_home).unwrap();

    // `add --from` the shipped dir. The Extension is PRIVILEGED (MCP + credential),
    // so pass `--yes` to auto-approve the EX7 confirm-before-install gate
    // deterministically in this non-interactive context.
    let (ok, _out, err) = run_extras(
        &ah_home,
        &[
            "extensions",
            "add",
            "figma-wireframing",
            "--from",
            shipped.to_str().unwrap(),
            "--yes",
        ],
    );
    assert!(
        ok,
        "add --from the shipped Extension should succeed; stderr: {err}"
    );

    // The Extension tree (manifest + skill payload) lands in the store.
    let stored = if ah_home.join("extensions/figma-wireframing").exists() {
        ah_home.join("extensions/figma-wireframing")
    } else {
        ah_home.join("extras/figma-wireframing")
    };
    assert!(
        stored.join("extra.toml").is_file() || stored.join("extension.toml").is_file(),
        "the shipped Extension must land in the store at {}",
        stored.display()
    );
    assert!(
        stored.join("skills").join("figma-wireframing.md").is_file(),
        "the shipped Extension's skill payload must be copied into the store"
    );

    // The name is appended to the `[extensions] default` set.
    assert_eq!(
        read_user_default(&ah_home),
        vec!["figma-wireframing".to_string()],
        "add --from must append the shipped Extension to the user [extensions] default set"
    );

    // `info --json` reports the parsed manifest, including the figma MCP + the
    // figma-pat credential injected as env FIGMA_API_KEY (the capability-audit
    // surface EX7 exposes).
    let (ok, out, err) = run_extras(
        &ah_home,
        &["extensions", "--json", "info", "figma-wireframing"],
    );
    assert!(ok, "info should succeed; stderr: {err}");
    let info: Value = serde_json::from_str(&out).expect("info emits JSON");
    assert_eq!(info["name"], "figma-wireframing");
    let text = out.to_ascii_lowercase();
    assert!(
        text.contains("figma") && text.contains("figma-pat"),
        "info surfaces the figma MCP + figma-pat credential: {out}"
    );
}
