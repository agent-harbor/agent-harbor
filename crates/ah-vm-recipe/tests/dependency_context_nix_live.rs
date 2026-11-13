// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Non-skipping live evaluation of the actual compact dependency context.

use ah_process_output::ReliableOutput;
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
fn production_dependency_context_supports_noninteractive_ci_devshell_commands() {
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
            "Justfile",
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

        let home = root.join("home");
        let devshell_dir = root.join("devshells");
        let interactive_root = root.join("interactive-workspace");
        let instrumentation = root.join("instrumentation");
        for directory in [
            &home,
            &devshell_dir,
            &interactive_root,
            &instrumentation,
        ] {
            fs::create_dir_all(directory)
                .with_context(|| format!("create {}", directory.display()))?;
        }
        fs::write(interactive_root.join("Justfile"), "interactive-fixture:\n    true\n")
            .context("write interactive Justfile fixture")?;
        fs::create_dir_all(interactive_root.join("scripts"))
            .context("create interactive workspace scripts fixture")?;
        fs::copy(
            dependency_root.join("scripts/rustc-workspace-wrapper.sh"),
            interactive_root.join("scripts/rustc-workspace-wrapper.sh"),
        )
        .context("copy materialized workspace compiler wrapper into interactive fixture")?;
        let interactive_side_effects = root.join("interactive-side-effects.log");
        let cached_side_effects = root.join("cached-side-effects.log");
        let cached_commands = root.join("cached-commands.log");
        for path in [
            &interactive_side_effects,
            &cached_side_effects,
            &cached_commands,
        ] {
            fs::write(path, "").with_context(|| format!("create {}", path.display()))?;
        }
        write_executable(
            &instrumentation.join("prek"),
            "#!/usr/bin/env bash\nprintf 'prek|%s\\n' \"$*\" >> \"$AH_TEST_WORKSPACE_SIDE_EFFECT_LOG\"\n",
        )?;
        write_executable(
            &instrumentation.join("just"),
            "#!/usr/bin/env bash\nprintf 'just|%s\\n' \"$*\" >> \"$AH_TEST_WORKSPACE_SIDE_EFFECT_LOG\"\n",
        )?;

        let common_script = repo.join("scripts/dev-vm/stages/agent-harbor-project-common.sh");
        let mut command = Command::new("bash");
        command
            .current_dir(&dependency_root)
            .arg("-c")
            .arg(
                r#"
set -euo pipefail
common=$1
project=$2
home=$3
devshell_dir=$4
interactive_root=$5
instrumentation=$6
interactive_side_effects=$7
cached_side_effects=$8
cached_commands=$9

source "$common"
ah_project_can_sudo() { return 1; }
export HOME="$home"
export AH_NIX_DEVSHELL=ci
export AH_AGENT_NIX_DEVSHELL=ci
export AH_PROJECT_NIX_USE_SUDO=0
export AH_AGENT_DEVSHELL_DIR="$devshell_dir"
export AH_AGENT_SANITIZED_TOOL_BIN_DIR="$home/sanitized-bin"
export CARGO_TARGET_DIR="$home/cargo-target"
export CARGO_HOME="$home/cargo-home"

# This is the exact source-light warm path: no Justfile and no instrumentation
# exists in the dependency context yet.
ah_project_warm_nix_develop "$project"
ah_project_install_cached_devshell "$project"
[[ -s "$devshell_dir/ci.sh" ]]

mkdir -p "$interactive_root/dev-bin"
cp "$instrumentation/prek" "$instrumentation/just" "$interactive_root/dev-bin/"
(
  export AH_TEST_WORKSPACE_SIDE_EFFECT_LOG="$interactive_side_effects"
  export AH_DEVSHELL_SKIP_WORKSPACE_SETUP=1
  cd "$interactive_root"
  set +u
  # shellcheck disable=SC1090
  source "$devshell_dir/ci.sh" >/dev/null
  [[ "$AH_DEVSHELL_SKIP_WORKSPACE_SETUP" == "1" ]]
)

# Instrument the source-light workspace only after Nix has captured the exact
# bounded context. Any cached shellHook rerun will now be observable even if a
# future `just` release changes its missing-Justfile error behavior.
mkdir -p "$project/dev-bin"
cp "$instrumentation/prek" "$instrumentation/just" "$project/dev-bin/"
export AH_TEST_WORKSPACE_SIDE_EFFECT_LOG="$cached_side_effects"
for invocation in first second; do
  (
    cd "$project"
    if [[ "$invocation" == "first" ]]; then
      marker_environment=(env -u AH_DEVSHELL_SKIP_WORKSPACE_SETUP)
    else
      marker_environment=(env AH_DEVSHELL_SKIP_WORKSPACE_SETUP=caller-value)
    fi
    "${marker_environment[@]}" "$home/.local/bin/ah-agent-devshell-exec" bash -c '
      printf "cached=%s|pwd=%s|justfile=%s|skip=%s|license=%s\n" \
        "$1" "$PWD" "$([[ -e Justfile ]] && printf present || printf absent)" \
        "${AH_DEVSHELL_SKIP_WORKSPACE_SETUP-<unset>}" "${ADDLICENSE_LICENSE-<unset>}" >> "$2"
    ' -- "$invocation" "$cached_commands"
  )
done
"#,
            )
            .arg("--")
            .arg(&common_script)
            .arg(&dependency_root)
            .arg(&home)
            .arg(&devshell_dir)
            .arg(&interactive_root)
            .arg(&instrumentation)
            .arg(&interactive_side_effects)
            .arg(&cached_side_effects)
            .arg(&cached_commands);
        run_logged(&mut log, "production warmup and cached devshell", &mut command)?;

        let interactive_calls = fs::read_to_string(&interactive_side_effects)
            .context("read interactive workspace side effects")?;
        ensure!(
            interactive_calls
                == "prek|install --install-hooks\njust|setup-git-spell\njust|lychee-seed-cache\n",
            "ordinary unmarked shell entry did not retain the expected workspace setup exactly once: {interactive_calls:?}"
        );
        let cached_calls = fs::read_to_string(&cached_side_effects)
            .context("read cached workspace side effects")?;
        ensure!(
            cached_calls.is_empty(),
            "cached commands reran interactive workspace setup: {cached_calls:?}"
        );
        let cached_command_output =
            fs::read_to_string(&cached_commands).context("read cached command evidence")?;
        let expected_commands = format!(
            "cached=first|pwd={}|justfile=absent|skip=<unset>|license=AGPL-3.0-only\ncached=second|pwd={}|justfile=absent|skip=caller-value|license=AGPL-3.0-only\n",
            dependency_root.display(),
            dependency_root.display()
        );
        ensure!(
            cached_command_output == expected_commands,
            "cached commands did not execute twice from the source-light context: expected {expected_commands:?}, got {cached_command_output:?}"
        );
        ensure!(
            !dependency_root.join("Justfile").exists(),
            "test instrumentation must not add Justfile to the production dependency context"
        );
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

fn write_executable(path: &Path, contents: &str) -> Result<()> {
    fs::write(path, contents).with_context(|| format!("write {}", path.display()))?;
    let output = Command::new("chmod")
        .args(["0755"])
        .arg(path)
        .reliable_output()
        .with_context(|| format!("spawn chmod for {}", path.display()))?;
    ensure!(
        output.status.success(),
        "make {} executable: chmod failed with {}: {}",
        path.display(),
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

fn run_logged(log: &mut File, label: &str, command: &mut Command) -> Result<Output> {
    writeln!(log, "=== {label} ===\n$ {command:?}")?;
    log.flush()?;
    let output = command.reliable_output().with_context(|| format!("spawn {label}"))?;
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
            "{label} failed with {}; stderr: {}",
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
