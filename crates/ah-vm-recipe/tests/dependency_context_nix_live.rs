// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Non-skipping live evaluation of the actual compact dependency context.

use std::{
    any::Any,
    fs::{self, File, OpenOptions},
    io::Write,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    process::{Command, Output},
    time::{SystemTime, UNIX_EPOCH},
};

use ah_vm_recipe::{Recipe, materialize_layer3_dependency_context};
use anyhow::{Context, Result, bail, ensure};

#[test]
fn production_dependency_context_evaluates_ci_devshell() {
    let log_path = new_log_path();
    let mut log =
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .unwrap_or_else(|error| {
                panic!(
                    "create Nix context test log {}: {error}",
                    log_path.display()
                )
            });
    let root = unique_context_root();

    let result = catch_unwind(AssertUnwindSafe(|| -> Result<()> {
        fs::create_dir_all(&root)
            .with_context(|| format!("create live Nix context root {}", root.display()))?;
        let repo = repo_root();
        let recipe_path = repo.join(".ah/devcontainer-recipe.toml");
        let recipe = Recipe::from_str(
            &fs::read_to_string(&recipe_path)
                .with_context(|| format!("read {}", recipe_path.display()))?,
        )
        .with_context(|| format!("parse {}", recipe_path.display()))?;
        let dependency_root = root.join("dependency-context");
        writeln!(
            log,
            "=== MATERIALIZE PRODUCTION DEPENDENCY CONTEXT START ==="
        )?;
        log.flush()?;
        materialize_layer3_dependency_context(&recipe, &repo, &dependency_root)
            .context("materialize production dependency-first context")?;
        writeln!(log, "=== MATERIALIZE PRODUCTION DEPENDENCY CONTEXT END ===")?;
        log.flush()?;
        for path in [
            "flake.nix",
            "flake.lock",
            "nix/sc15-role-images.nix",
            "tests/sc15-incus/nixos-configs/common.nix",
            "platform/Cargo.toml",
            "platform/package.json",
        ] {
            ensure!(
                dependency_root.join(path).is_file(),
                "production bounded dependency context omitted {path}"
            );
        }
        let (file_count, total_bytes) = context_file_count_and_bytes(&dependency_root)?;
        writeln!(
            log,
            "dependency_context_files={file_count} dependency_context_bytes={total_bytes}"
        )?;
        log.flush()?;
        for absent in [
            "crates/ah-cli/src/system.rs",
            "platform/crates/ah-billing/src/stripe_client.rs",
            "target",
            ".git",
        ] {
            ensure!(
                !dependency_root.join(absent).exists(),
                "production bounded dependency context unexpectedly contains {absent}; \\
                 dependency warmup must not receive full project source, host build artifacts, or Git administration state"
            );
        }
        let flake = format!("{}#ci", dependency_root.display());
        run_logged(
            &mut log,
            "nix",
            &[
                "develop",
                &flake,
                "--accept-flake-config",
                "--command",
                "true",
            ],
        )?;
        Ok(())
    }))
    .unwrap_or_else(|payload| {
        Err(anyhow::anyhow!(
            "test panicked: {}",
            panic_payload_message(payload.as_ref())
        ))
    });

    let cleanup = remove_context_root(&root);
    let outcome = match (result, cleanup) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(primary), Ok(())) => Err(primary),
        (Ok(()), Err(cleanup)) => Err(cleanup),
        (Err(primary), Err(cleanup)) => {
            Err(anyhow::anyhow!("{primary:#}; cleanup failure: {cleanup:#}"))
        }
    };
    if let Err(error) = outcome {
        writeln!(log, "failure={error:#}").ok();
        log.flush().ok();
        let bytes = fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
        panic!(
            "{error:#}; full live Nix context test log: {} ({bytes} bytes)",
            log_path.display()
        );
    }
    writeln!(log, "result=passed").expect("write Nix context test result");
    log.flush().expect("flush Nix context test log");
}

fn panic_payload_message(payload: &(dyn Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("non-string panic payload")
}

fn context_file_count_and_bytes(root: &Path) -> Result<(u64, u64)> {
    let mut directories = vec![root.to_path_buf()];
    let mut file_count = 0_u64;
    let mut total_bytes = 0_u64;
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(&directory)
            .with_context(|| format!("read compact context directory {}", directory.display()))?
        {
            let entry = entry?;
            let metadata = fs::symlink_metadata(entry.path()).with_context(|| {
                format!("stat compact context entry {}", entry.path().display())
            })?;
            if metadata.file_type().is_dir() {
                directories.push(entry.path());
                continue;
            }
            file_count = file_count
                .checked_add(1)
                .context("compact dependency context file count overflow")?;
            total_bytes = total_bytes
                .checked_add(metadata.len())
                .context("compact dependency context byte total overflow")?;
        }
    }
    Ok((file_count, total_bytes))
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("workspace root is two levels above crate manifest")
        .to_path_buf()
}

fn remove_context_root(root: &Path) -> Result<()> {
    match fs::remove_dir_all(root) {
        Ok(()) if !root.exists() => Ok(()),
        Ok(()) => bail!("remove Nix context root {} left it present", root.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => {
            Err(error).with_context(|| format!("remove Nix context root {}", root.display()))
        }
    }
}

fn run_logged(log: &mut File, program: &str, args: &[&str]) -> Result<Output> {
    writeln!(log, "$ {program} {}", args.join(" "))?;
    log.flush()?;
    let output = Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("spawn {program} {:?}", args))?;
    writeln!(log, "status={}", output.status)?;
    log.write_all(b"stdout:\n")?;
    log.write_all(&output.stdout)?;
    if !output.stdout.ends_with(b"\n") {
        log.write_all(b"\n")?;
    }
    log.write_all(b"stderr:\n")?;
    log.write_all(&output.stderr)?;
    if !output.stderr.ends_with(b"\n") {
        log.write_all(b"\n")?;
    }
    log.flush()?;
    if output.status.success() {
        Ok(output)
    } else {
        bail!(
            "{program} {:?} failed with {}; stderr: {}",
            args,
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
}

fn unique_context_root() -> PathBuf {
    std::env::temp_dir().join(format!("ah-m68-nix-context-{}", unique_suffix()))
}

fn new_log_path() -> PathBuf {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-logs/ah-vm-recipe/live-nix-context");
    fs::create_dir_all(&directory).unwrap_or_else(|error| {
        panic!(
            "create Nix context log directory {}: {error}",
            directory.display()
        )
    });
    directory.join(format!("dependency-context-{}.log", unique_suffix()))
}

fn unique_suffix() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before Unix epoch")
            .as_nanos()
    )
}
