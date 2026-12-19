// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Builds of a consumer crate that a single test binary cannot be: the
//! compile-fail cases of L10N.T5 `ah_l10n_compile_fail`, and the feature sets
//! of `ah_l10n_provider_layering` (no `static`: English; no `files`: no file
//! loader linked).
//!
//! The fixture `compile-fail/` is copied into a scratch directory with its own
//! `[workspace]` and the workspace's `Cargo.lock`, and built with the cargo
//! running these tests, offline. Each cargo run writes its own log under
//! `target/ah-l10n-build-matrix/logs/`; a failure prints the log's path.

use std::path::{Path, PathBuf};
use std::process::Command;

use ah_process_output::ReliableOutput as _;
use std::sync::OnceLock;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root")
}

fn matrix_dir() -> PathBuf {
    workspace_root().join("target/ah-l10n-build-matrix")
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("create fixture dir");
    for entry in std::fs::read_dir(from).expect("read fixture") {
        let entry = entry.expect("fixture entry");
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("copy fixture file");
        }
    }
}

/// The fixture crate in a scratch directory, prepared once per test binary.
fn fixture() -> &'static Path {
    static FIXTURE: OnceLock<PathBuf> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        let root = workspace_root();
        let dir = matrix_dir().join("crate");
        let _ = std::fs::remove_dir_all(&dir);
        copy_tree(&root.join("crates/ah-l10n-tests/compile-fail"), &dir);
        let manifest =
            std::fs::read_to_string(dir.join("Cargo.toml.in")).expect("manifest template");
        let ah_l10n = root.join("crates/ah-l10n");
        std::fs::write(
            dir.join("Cargo.toml"),
            manifest.replace("@AH_L10N@", &ah_l10n.display().to_string()),
        )
        .expect("write manifest");
        std::fs::copy(root.join("Cargo.lock"), dir.join("Cargo.lock")).expect("copy Cargo.lock");
        dir
    })
}

struct Run {
    success: bool,
    output: String,
    log: PathBuf,
}

/// Runs cargo in the fixture with its own target directory per test
/// (`target`), so parallel tests never rebuild a binary another one reads;
/// `name` names the log file.
fn cargo(target: &str, name: &str, args: &[&str]) -> Run {
    let logs = matrix_dir().join("logs");
    std::fs::create_dir_all(&logs).expect("log dir");
    let log = logs.join(format!("{name}.log"));
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let output = Command::new(cargo)
        .args(args)
        .args(["--offline", "--color", "never", "--message-format", "short"])
        .current_dir(fixture())
        .env("CARGO_TARGET_DIR", matrix_dir().join(target))
        .env_remove("RUSTFLAGS")
        .env("AH_LOCALE", "en")
        .reliable_output()
        .expect("cargo runs");
    let text = format!(
        "$ cargo {}\nexit: {:?}\n--- stdout\n{}\n--- stderr\n{}",
        args.join(" "),
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    std::fs::write(&log, &text).expect("write log");
    Run {
        success: output.status.success(),
        output: text,
        log,
    }
}

fn expectations(case: &str) -> Vec<String> {
    let source = std::fs::read_to_string(fixture().join("src/bin").join(format!("{case}.rs")))
        .expect("case source");
    source
        .lines()
        .filter_map(|l| l.strip_prefix("// expect: "))
        .map(str::to_string)
        .collect()
}

#[test]
fn ah_l10n_compile_fail() {
    let mut cases: Vec<String> = std::fs::read_dir(fixture().join("src/bin"))
        .expect("cases")
        .filter_map(|e| e.ok()?.file_name().to_str()?.strip_suffix(".rs").map(str::to_string))
        .filter(|name| name.starts_with("pass_") || name.starts_with("fail_"))
        .collect();
    cases.sort();
    let failing = cases.iter().filter(|c| c.starts_with("fail_")).count();
    let passing = cases.len() - failing;
    // Vacuity guard: every named compile-fail case is present, with passing twins.
    assert!(failing >= 7 && passing >= 4, "cases: {cases:?}");
    let mut problems = Vec::new();
    for case in &cases {
        let run = cargo(
            "target-cases",
            &format!("case-{case}"),
            &["check", "--bin", case],
        );
        if case.starts_with("pass_") {
            if !run.success {
                problems.push(format!(
                    "{case} must compile; log {} ({} bytes)",
                    run.log.display(),
                    run.output.len()
                ));
            }
            continue;
        }
        let expected = expectations(case);
        assert!(!expected.is_empty(), "{case} names no expected message");
        if run.success {
            problems.push(format!(
                "{case} compiled but must not; log {}",
                run.log.display()
            ));
        }
        for text in expected {
            if !run.output.contains(&text) {
                problems.push(format!(
                    "{case}: no `{text}` in the compiler output; log {}",
                    run.log.display()
                ));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn ah_l10n_build_without_static_renders_english() {
    let compiled = cargo(
        "target-source",
        "render-static",
        &["run", "--bin", "render", "--features", "ah-l10n/static"],
    );
    assert!(compiled.success, "log {}", compiled.log.display());
    // Vacuity guard: the same fixture renders German when `static` is built.
    assert!(
        compiled.output.contains("Entwurf speichern\nHallo, Ana!"),
        "log {}",
        compiled.log.display()
    );
    let source = cargo(
        "target-source",
        "render-source",
        &["run", "--bin", "render"],
    );
    assert!(source.success, "log {}", source.log.display());
    assert!(
        source.output.contains("Save draft\nHello, Ana!"),
        "log {}",
        source.log.display()
    );
}

#[test]
fn ah_l10n_files_loader_linked_only_with_feature() {
    const SYMBOL: &[u8] = b"ah_l10n_files_provider_load";
    let binary = matrix_dir().join("target-files/debug/render");
    let contains = |bytes: &[u8]| bytes.windows(SYMBOL.len()).any(|w| w == SYMBOL);

    let with = cargo(
        "target-files",
        "build-files",
        &[
            "build",
            "--bin",
            "render",
            "--features",
            "ah-l10n/static,ah-l10n/files",
        ],
    );
    assert!(with.success, "log {}", with.log.display());
    // Vacuity guard: the check finds the loader where it is built.
    assert!(
        contains(&std::fs::read(&binary).expect("binary")),
        "loader not found with `files`"
    );

    let without = cargo(
        "target-files",
        "build-no-files",
        &["build", "--bin", "render", "--features", "ah-l10n/static"],
    );
    assert!(without.success, "log {}", without.log.display());
    assert!(
        !contains(&std::fs::read(&binary).expect("binary")),
        "a build without `files` links the loader"
    );
}
