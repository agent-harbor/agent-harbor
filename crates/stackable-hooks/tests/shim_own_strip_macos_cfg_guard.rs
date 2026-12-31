// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Contract guard: nothing in the repository enables `cfg(ah_shim_own_strip_macos)`.
//!
//! macOS own-library stripping is gated behind `cfg(ah_shim_own_strip_macos)`;
//! default builds keep standard macOS behavior. This
//! integration test runs automatically with `cargo nextest run -p stackable-hooks`
//! (and `cargo test -p stackable-hooks`) so CI and local runs enforce the guard
//! on every build, mirroring `tests/shim_own_strip_macos_cfg_guard_test.py`.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const FLAG: &str = "ah_shim_own_strip_macos";

const SCAN_DIRS: &[&str] = &[
    ".cargo",
    ".github/actions",
    ".github/workflows",
    "adapters",
    "bin",
    "dev-bin",
    "nix",
    "packaging",
    "scripts",
];

const SCAN_ROOT_FILES: &[&str] = &[".envrc", "Cargo.toml", "Justfile"];

const SKIP_WALK_DIRS: &[&str] = &[
    ".git",
    ".jj",
    ".direnv",
    "target",
    "node_modules",
    ".next",
    "dist",
];

const EXPECTED_CHECK_CFG_BUILD_RS: &[&str] = &[
    "crates/stackable-hooks/build.rs",
    "crates/ah-command-trace-shim/build.rs",
];

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "shim-cfg-rs-guard-{}-{}-{}",
            label,
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir for cfg guard mutant");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("stackable-hooks lives under <repo>/crates/stackable-hooks")
        .to_path_buf()
}

fn walk_files(root: &Path, out: &mut Vec<PathBuf>) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        children.sort();
        for path in children {
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                let skip = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| SKIP_WALK_DIRS.contains(&name));
                if !skip {
                    stack.push(path);
                }
            } else if meta.is_file() {
                out.push(path);
            }
        }
    }
}

fn rel_posix(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .expect("path inside repo root")
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn iter_candidate_files(root: &Path) -> BTreeMap<String, PathBuf> {
    let mut seen = BTreeMap::new();

    for name in SCAN_ROOT_FILES {
        let path = root.join(name);
        if fs::symlink_metadata(&path).map(|m| m.is_file()).unwrap_or(false) {
            seen.insert((*name).to_string(), path);
        }
    }

    for rel_dir in SCAN_DIRS {
        let base = root.join(rel_dir);
        if !base.is_dir() {
            continue;
        }
        let mut files = Vec::new();
        walk_files(&base, &mut files);
        for path in files {
            seen.insert(rel_posix(root, &path), path);
        }
    }

    let mut all_files = Vec::new();
    walk_files(root, &mut all_files);
    for path in all_files {
        let is_nix = path.extension().and_then(|e| e.to_str()) == Some("nix");
        let is_cargo_or_build = matches!(
            path.file_name().and_then(|n| n.to_str()),
            Some("Cargo.toml" | "build.rs")
        );
        if is_nix || is_cargo_or_build {
            seen.insert(rel_posix(root, &path), path);
        }
    }

    seen
}

fn contains_word(haystack: &str, needle: &str) -> bool {
    let bytes = haystack.as_bytes();
    let needle_bytes = needle.as_bytes();
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        let abs = start + pos;
        let before_ok =
            abs == 0 || !(bytes[abs - 1].is_ascii_alphanumeric() || bytes[abs - 1] == b'_');
        let after = abs + needle_bytes.len();
        let after_ok =
            after == bytes.len() || !(bytes[after].is_ascii_alphanumeric() || bytes[after] == b'_');
        if before_ok && after_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

fn contains_rustc_cfg_emit(code: &str) -> bool {
    let mut rest = code;
    while let Some(pos) = rest.find("rustc-cfg") {
        let after = rest[pos + "rustc-cfg".len()..].trim_start();
        if let Some(after_eq) = after.strip_prefix('=') {
            let val = after_eq.trim_start();
            if val.starts_with(FLAG)
                && val[FLAG.len()..]
                    .bytes()
                    .next()
                    .is_none_or(|b| !(b.is_ascii_alphanumeric() || b == b'_'))
            {
                return true;
            }
        }
        rest = &rest[pos + 1..];
    }
    false
}

fn contains_dash_cfg_flag(code: &str) -> bool {
    let mut rest = code;
    while let Some(pos) = rest.find("--cfg") {
        let after = &rest[pos + "--cfg".len()..];
        let trimmed = after.trim_start();
        if trimmed.len() < after.len()
            && trimmed.starts_with(FLAG)
            && trimmed[FLAG.len()..]
                .bytes()
                .next()
                .is_none_or(|b| !(b.is_ascii_alphanumeric() || b == b'_'))
        {
            return true;
        }
        rest = &rest[pos + 1..];
    }
    false
}

fn check_repo(root: &Path) -> Vec<String> {
    let mut violations = Vec::new();
    let expected_check_cfg = format!("cargo:rustc-check-cfg=cfg({FLAG})");

    for rel in EXPECTED_CHECK_CFG_BUILD_RS {
        let path = root.join(rel);
        match fs::read_to_string(&path) {
            Ok(text) => {
                if !text.contains(&expected_check_cfg) {
                    violations.push(format!("{rel}: missing `{expected_check_cfg}` declaration"));
                }
            }
            Err(_) => violations.push(format!("{rel}: expected build script missing")),
        }
    }

    for (rel, path) in iter_candidate_files(root) {
        let Ok(bytes) = fs::read(&path) else {
            violations.push(format!("{rel}: could not read file"));
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let is_build_rs = path.file_name().and_then(|n| n.to_str()) == Some("build.rs");
        for (idx, line) in text.lines().enumerate() {
            let lineno = idx + 1;
            if is_build_rs {
                let code = line.split("//").next().unwrap_or("");
                if contains_rustc_cfg_emit(code) {
                    violations.push(format!(
                        "{rel}:{lineno}: build script emits `rustc-cfg={FLAG}`"
                    ));
                }
                if contains_dash_cfg_flag(code) {
                    violations.push(format!(
                        "{rel}:{lineno}: build script passes `--cfg {FLAG}`"
                    ));
                }
            } else {
                if line.trim_start().starts_with('#') {
                    continue;
                }
                if contains_word(line, FLAG) {
                    violations.push(format!(
                        "{rel}:{lineno}: references `{FLAG}` in build/CI/script config"
                    ));
                }
            }
        }
    }

    violations
}

fn copy_scanned_tree(src_root: &Path, dst_root: &Path) {
    for (rel, src) in iter_candidate_files(src_root) {
        let dst = dst_root.join(&rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).expect("create parent dir in mutant copy");
        }
        fs::copy(&src, &dst).expect("copy scanned file into mutant copy");
    }
}

fn append_text(path: &Path, suffix: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dir for mutant file");
    }
    let existing = fs::read_to_string(path).unwrap_or_default();
    fs::write(path, format!("{existing}{suffix}")).expect("write mutant file");
}

#[test]
fn nothing_in_repository_enables_ah_shim_own_strip_macos_and_mutants_fail_red() {
    let root = repo_root();
    assert!(
        root.join("tests/shim_own_strip_macos_cfg_guard_test.py").is_file(),
        "Python contract guard script must remain present"
    );

    let violations = check_repo(&root);
    assert!(
        violations.is_empty(),
        "Repository must not enable `cfg({FLAG})`; violations:\n{}",
        violations.join("\n")
    );

    type MutantFn = fn(&Path);
    let mutants: &[(&str, MutantFn)] = &[
        ("mutant_cargo_config_sets_flag", |r| {
            append_text(
                &r.join(".cargo/config.toml"),
                &format!("\n[target.aarch64-apple-darwin]\nrustflags = [\"--cfg\", \"{FLAG}\"]\n"),
            );
        }),
        ("mutant_cargo_toml_profile_or_rustflags_sets_flag", |r| {
            append_text(
                &r.join("crates/stackable-hooks/Cargo.toml"),
                &format!("\n[package.metadata.build]\nrustflags = [\"--cfg\", \"{FLAG}\"]\n"),
            );
        }),
        ("mutant_nix_derivation_sets_flag", |r| {
            append_text(
                &r.join("flake.nix"),
                &format!("\n# injected\nRUSTFLAGS = \"--cfg {FLAG}\";\n"),
            );
        }),
        ("mutant_workflow_sets_flag", |r| {
            append_text(
                &r.join(".github/workflows/release.yml"),
                &format!("\n      RUSTFLAGS: \"--cfg {FLAG}\"\n"),
            );
        }),
        ("mutant_release_script_sets_flag", |r| {
            append_text(
                &r.join("scripts/shim-cfg-mutant-release.sh"),
                &format!("#!/usr/bin/env bash\nexport RUSTFLAGS=\"--cfg {FLAG}\"\n"),
            );
        }),
        ("mutant_build_rs_emits_rustc_cfg", |r| {
            let p = r.join("crates/stackable-hooks/build.rs");
            let text = fs::read_to_string(&p).expect("read build.rs");
            let needle = format!("println!(\"cargo:rustc-check-cfg=cfg({FLAG})\");");
            let replacement = format!("println!(\"cargo:rustc-cfg={FLAG}\");\n    {needle}");
            assert!(text.contains(&needle));
            fs::write(&p, text.replacen(&needle, &replacement, 1)).expect("write build.rs");
        }),
        ("mutant_envrc_sets_flag", |r| {
            append_text(
                &r.join(".envrc"),
                &format!("\nexport RUSTFLAGS=\"--cfg {FLAG}\"\n"),
            );
        }),
        ("mutant_github_action_sets_flag", |r| {
            append_text(
                &r.join(".github/actions/shim-cfg-mutant/action.yml"),
                &format!(
                    "name: mutant\nruns:\n  using: composite\n  steps:\n    - run: RUSTFLAGS=\"--cfg {FLAG}\" cargo build\n"
                ),
            );
        }),
        ("mutant_packaging_sets_flag", |r| {
            append_text(
                &r.join("packaging/macos/shim-cfg-mutant.sh"),
                &format!("#!/usr/bin/env bash\nexport RUSTFLAGS=\"--cfg {FLAG}\"\n"),
            );
        }),
        ("mutant_root_nix_sets_flag", |r| {
            append_text(
                &r.join("shim-cfg-mutant.nix"),
                &format!("{{ RUSTFLAGS = \"--cfg {FLAG}\"; }}\n"),
            );
        }),
        ("mutant_tests_workspace_member_sets_flag", |r| {
            append_text(
                &r.join("tests/e2e-auto-propagation-shim/Cargo.toml"),
                &format!("\n[package.metadata.build]\nrustflags = [\"--cfg\", \"{FLAG}\"]\n"),
            );
        }),
    ];

    for (name, mutate) in mutants {
        let tmp = TempDirGuard::new(name);
        copy_scanned_tree(&root, tmp.path());
        mutate(tmp.path());
        let found = check_repo(tmp.path());
        assert!(
            !found.is_empty(),
            "MUTANT SURVIVED ({name}): Rust cfg guard failed to reject mutation"
        );
        let _ = writeln!(
            std::io::stdout(),
            "MUTANT_RED {name}: rejected ({})",
            found[0]
        );
    }
}
