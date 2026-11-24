// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream, libc mmap/iovec);
// nothing here runs on Windows in practice, so gate the whole test
// target on unix to keep the Windows workspace build green.
#![cfg(unix)]

//
// SC5 deliverable: the repo's `.ah/vm-recipe.toml` is a real file and
// parses cleanly through the SC4 `ah-vm-recipe` crate.
//
// Spec: AH-Server-Consolidation.plan.org §SC5 (test name
// `agent_harbor_recipe_parses_and_keys`).
//
// The check is intentionally narrow: parse + key-stability + a couple
// of structural assertions that pin the recipe to the spec's
// agent-harbor example shape. Live-build coverage lives in
// `crates/ah-harness-vm/tests/dogfood_recipe_e2e.rs` (gated behind
// `feature = "real-tart"`).

use ah_process_output::ReliableOutput;
use std::{
    any::Any,
    collections::{BTreeMap, BTreeSet},
    fs,
    fs::File,
    io::{Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixListener},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Component, Path, PathBuf},
    process::Command,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use ah_vm_recipe::{
    BaseKind, BootstrapCarrierPolicy, BuildOptions, CacheInputs, DockerBuildOptions, ExprContext,
    ImageCache, MockOrchestrator, Recipe, RecipeDriver, build_devcontainer_image,
    compute_cache_key, compute_layer3_project_input_key, materialize_layer3_dependency_context,
};
use flate2::read::MultiGzDecoder;
use tar::Archive;

// `FileTypeExt::is_socket` is only reached from the
// `#[cfg(target_os = "linux")]` VM-bootstrap regression below, which asserts
// that the AgentHarborFS daemon really created its Unix socket. Importing the
// trait unconditionally trips `-D unused-imports` on macOS, so gate the import
// on the same predicate as its sole user instead of dropping it (which would
// break the Linux CI leg).
#[cfg(target_os = "linux")]
use std::os::unix::fs::FileTypeExt;

const OVERLAY2_MAX_DEPTH: u64 = 128;
const DOCKER_RUNNABLE_IMAGE_MAX_LAYERS: u64 = 125;
const NIXOS_LAYER2_MAX_LAYERS: u64 = 48;
const NIXOS_DOWNSTREAM_LAYER_RESERVE: u64 =
    DOCKER_RUNNABLE_IMAGE_MAX_LAYERS - NIXOS_LAYER2_MAX_LAYERS;
const LAYER2_MAX_LABEL: &str = "com.agent-harbor.layer-budget.layer2-max-layers";
const DOWNSTREAM_RESERVE_LABEL: &str = "com.agent-harbor.layer-budget.downstream-reserved-layers";
const SUPPORTED_DEPTH_LABEL: &str = "com.agent-harbor.layer-budget.supported-image-max-layers";
const OVERLAY2_DEPTH_LABEL: &str = "com.agent-harbor.layer-budget.overlay2-max-depth";
const MAX_ARCHIVE_JSON_BYTES: u64 = 16 * 1024 * 1024;

const REQUIRED_REVIEW_DEVSHELL_TOOLS: &[&str] = &[
    "codex",
    "cargo",
    "cargo-sort",
    "cargo-nextest",
    "just",
    "rg",
    "prek",
    "prettier",
    "addlicense",
    "yarn",
    "cspell",
    "markdownlint-cli2",
    "nixfmt",
    "shfmt",
    "taplo",
];

fn repo_root() -> PathBuf {
    // CARGO_MANIFEST_DIR points at crates/ah-vm-recipe/; walk up two
    // levels to reach the workspace root.
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.pop();
    p.pop();
    p
}

fn run_logged_dependency_recipe_test(
    name: &str,
    test: impl FnOnce(&mut Vec<u8>) -> anyhow::Result<()>,
) {
    let mut log = Vec::new();
    writeln!(log, "test={name}").expect("write dependency recipe test log header");
    let outcome = catch_unwind(AssertUnwindSafe(|| test(&mut log)));
    let failure = match outcome {
        Ok(Ok(())) => None,
        Ok(Err(error)) => {
            writeln!(log, "error={error:#}").ok();
            Some(format!("{error:#}"))
        }
        Err(payload) => {
            let message = panic_payload_message(payload.as_ref()).to_string();
            writeln!(log, "panic={message}").ok();
            Some(message)
        }
    };
    let log_path = write_test_evidence_log(name, &log);
    if let Some(failure) = failure {
        let bytes = fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
        panic!(
            "{failure}; full test log: {} ({bytes} bytes)",
            log_path.display()
        );
    }
}

fn panic_payload_message(payload: &(dyn Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("non-string panic payload")
}

fn active_fuse_allow_other_directives(text: &str) -> usize {
    text.lines()
        .filter(|line| {
            let trimmed = line.trim();
            !trimmed.starts_with('#')
                && trimmed.split_whitespace().next() == Some("user_allow_other")
        })
        .count()
}

fn docker_run_block_containing(dockerfile: &str, needle: &str, source: &Path) -> String {
    let lines: Vec<&str> = dockerfile.lines().collect();
    let needle_index = lines
        .iter()
        .position(|line| line.contains(needle))
        .unwrap_or_else(|| panic!("expected {needle:?} in {}", source.display()));
    let start = (0..=needle_index)
        .rev()
        .find(|index| lines[*index].trim_start().starts_with("RUN "))
        .unwrap_or_else(|| {
            panic!(
                "expected a Docker RUN instruction before {needle:?} in {}",
                source.display()
            )
        });
    let mut end = start;
    while lines[end].trim_end().ends_with('\\') {
        end += 1;
        assert!(
            end < lines.len(),
            "unterminated Docker RUN instruction in {}",
            source.display()
        );
    }
    assert!(
        end >= needle_index,
        "{needle:?} must be part of one Docker RUN instruction in {}",
        source.display()
    );

    let block = lines[start..=end].join("\n");
    block
        .strip_prefix("RUN ")
        .unwrap_or_else(|| {
            panic!(
                "RUN instruction in {} has unexpected indentation",
                source.display()
            )
        })
        .to_owned()
}

fn extract_shell_here_doc_assignment(script: &str, variable: &str) -> String {
    let start_marker = format!("{variable}=\"$(\n    cat <<'EOF'\n");
    let (_, remainder) = script
        .split_once(&start_marker)
        .unwrap_or_else(|| panic!("expected {variable} here-doc assignment in stage script"));
    let (body, _) = remainder
        .split_once("\nEOF\n  )\"")
        .unwrap_or_else(|| panic!("expected {variable} here-doc terminator in stage script"));
    body.to_owned()
}

fn append_command_output(
    log: &mut Vec<u8>,
    label: &str,
    command: &mut Command,
) -> anyhow::Result<std::process::Output> {
    writeln!(log, "\ncommand[{label}]={command:?}")?;
    let output = command
        .reliable_output()
        .map_err(|error| anyhow::anyhow!("failed to execute {label}: {error}"))?;
    writeln!(log, "status[{label}]={}", output.status)?;
    writeln!(log, "stdout[{label}]:")?;
    log.extend_from_slice(&output.stdout);
    writeln!(log, "stderr[{label}]:")?;
    log.extend_from_slice(&output.stderr);
    anyhow::ensure!(
        output.status.success(),
        "{label} failed with {}",
        output.status
    );
    Ok(output)
}

#[derive(Debug)]
struct LayeredArchiveMember {
    size: u64,
    is_regular_file: bool,
}

struct LayeredArchiveIndex {
    members: BTreeMap<String, LayeredArchiveMember>,
    top_level_json: BTreeMap<String, Vec<u8>>,
}

fn validated_archive_member_name(path: &Path) -> anyhow::Result<String> {
    anyhow::ensure!(
        !path.as_os_str().is_empty(),
        "archive member name was empty"
    );
    anyhow::ensure!(
        !path.is_absolute(),
        "archive member path was absolute: {path:?}"
    );
    anyhow::ensure!(
        path.components().all(|component| matches!(component, Component::Normal(_))),
        "archive member path was not a normalized relative path: {path:?}"
    );
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| anyhow::anyhow!("archive member name was not UTF-8: {path:?}"))
}

fn read_layered_archive_index(
    archive_path: &Path,
    log: &mut Vec<u8>,
) -> anyhow::Result<LayeredArchiveIndex> {
    let file = File::open(archive_path)?;
    let decoder = MultiGzDecoder::new(file);
    let mut archive = Archive::new(decoder);
    let mut members = BTreeMap::new();
    let mut top_level_json = BTreeMap::new();
    let mut entries_seen = 0_u64;
    for entry in archive.entries()? {
        let mut entry = entry?;
        entries_seen += 1;
        let path = entry.path()?.into_owned();
        let member_name = validated_archive_member_name(&path)?;
        let member = LayeredArchiveMember {
            size: entry.size(),
            is_regular_file: entry.header().entry_type().is_file(),
        };
        anyhow::ensure!(
            members.insert(member_name.clone(), member).is_none(),
            "archive contained duplicate member {member_name}"
        );
        if path.components().count() == 1 && path.extension().is_some_and(|ext| ext == "json") {
            anyhow::ensure!(
                entry.size() <= MAX_ARCHIVE_JSON_BYTES,
                "archive JSON member {member_name} exceeded the {MAX_ARCHIVE_JSON_BYTES}-byte limit"
            );
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes)?;
            top_level_json.insert(member_name, bytes);
        }
    }
    // tar terminates at its zero blocks; explicitly drain the gzip stream so
    // its trailer and any concatenated members are checksum-validated too.
    let mut decoder = archive.into_inner();
    std::io::copy(&mut decoder, &mut std::io::sink())?;
    writeln!(log, "archive-entries={entries_seen}")?;
    writeln!(
        log,
        "archive-top-level-json={:?}",
        top_level_json.keys().collect::<Vec<_>>()
    )?;
    Ok(LayeredArchiveIndex {
        members,
        top_level_json,
    })
}

struct AhTestGuestResourceProfile {
    cpus: u32,
    memory_mb: u32,
    disk_gb: u32,
    source: PathBuf,
}

fn ah_test_guest_resource_profile(repo: &Path) -> AhTestGuestResourceProfile {
    let source = repo
        .join("nix")
        .join("vm-recipes")
        .join("ah-test-guest")
        .join("configuration.nix");
    let text = fs::read_to_string(&source)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", source.display()));
    let disk_mib = parse_nix_let_u32(&text, "defaultDiskSizeMiB", &source);
    assert_eq!(
        disk_mib % 1024,
        0,
        "{} defaultDiskSizeMiB must convert cleanly to GiB for recipe [base].disk_gb",
        source.display()
    );

    AhTestGuestResourceProfile {
        cpus: parse_nix_let_u32(&text, "defaultVcpus", &source),
        memory_mb: parse_nix_let_u32(&text, "defaultMemoryMiB", &source),
        disk_gb: disk_mib / 1024,
        source,
    }
}

fn parse_nix_let_u32(text: &str, binding: &str, source: &Path) -> u32 {
    let prefix = format!("{binding} =");
    let line = text
        .lines()
        .find(|line| line.trim_start().starts_with(&prefix))
        .unwrap_or_else(|| panic!("expected {binding} binding in {}", source.display()));
    let value = line.trim_start().strip_prefix(&prefix).expect("prefix already matched").trim();
    let value = value.strip_suffix(';').unwrap_or(value).trim();
    value.parse::<u32>().unwrap_or_else(|error| {
        panic!(
            "failed to parse {binding}={value:?} from {} as u32: {error}",
            source.display()
        )
    })
}

fn write_fake_executable(dir: &Path, name: &str) {
    let path = dir.join(name);
    write_executable_script(&path, "#!/bin/sh\nexit 0\n");
}

fn write_executable_script(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap_or_else(|error| {
        panic!(
            "failed to write executable fixture {}: {error}",
            path.display()
        )
    });
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap_or_else(|error| {
        panic!(
            "failed to chmod executable fixture {}: {error}",
            path.display()
        )
    });
}

fn write_fake_required_review_devshell_tools_except(dir: &Path, missing: Option<&str>) {
    for cmd in REQUIRED_REVIEW_DEVSHELL_TOOLS {
        if Some(*cmd) == missing {
            continue;
        }
        write_fake_executable(dir, cmd);
    }
}

fn write_fake_cached_devshell_exec(dir: &Path) {
    let path = dir.join("ah-agent-devshell-exec");
    fs::write(
        &path,
        r#"#!/usr/bin/env bash
set -euo pipefail

bash_path="${BASH:-}"
if [[ "$bash_path" != /* ]]; then
  bash_path="$(command -v bash)"
fi

if [[ "${1:-}" == "bash" ]]; then
  shift
  PATH="${AH_TEST_FAKE_DEVSHELL_PATH:-/bin:/usr/bin}" exec "$bash_path" "$@"
fi

PATH="${AH_TEST_FAKE_DEVSHELL_PATH:-/bin:/usr/bin}" exec "$@"
"#,
    )
    .unwrap_or_else(|error| {
        panic!(
            "failed to write fake cached devshell wrapper {}: {error}",
            path.display()
        )
    });
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap_or_else(|error| {
        panic!(
            "failed to chmod fake cached devshell wrapper {}: {error}",
            path.display()
        )
    });
}

fn write_fake_nix_print_dev_env(dir: &Path) {
    let path = dir.join("nix");
    fs::write(
        &path,
        r#"#!/usr/bin/env bash
set -euo pipefail

if [[ "$#" -ne 3 || "${1:-}" != "print-dev-env" || "${2:-}" != "path:.#default" || "${3:-}" != "--accept-flake-config" ]]; then
  if [[ "$#" -eq 3 && "${1:-}" == "print-dev-env" && "${2:-}" == path:.* && "${3:-}" == "--accept-flake-config" ]]; then
    :
  else
    echo "FAIL: fake nix expected 'print-dev-env path:. --accept-flake-config', got: $*" >&2
    exit 64
  fi
fi

cat <<'ENV'
export PATH="${AH_TEST_FAKE_DEVSHELL_PATH:?}:$PATH"
export IN_NIX_SHELL="${IN_NIX_SHELL:-impure}"
ENV
"#,
    )
    .unwrap_or_else(|error| panic!("failed to write fake nix {}: {error}", path.display()));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
        .unwrap_or_else(|error| panic!("failed to chmod fake nix {}: {error}", path.display()));
}

fn install_starting_point_stage_common_script(repo_path: &Path, common_script: &Path) {
    fs::create_dir_all(repo_path).unwrap_or_else(|error| {
        panic!(
            "create stage test directory {}: {error}",
            repo_path.display()
        )
    });
    let common_dest = repo_path.join("scripts/dev-vm/stages/agent-harbor-project-common.sh");
    fs::create_dir_all(common_dest.parent().expect("common script parent")).unwrap_or_else(
        |error| {
            panic!(
                "create stage test script dir {}: {error}",
                common_dest.display()
            )
        },
    );
    fs::copy(common_script, &common_dest).unwrap_or_else(|error| {
        panic!(
            "copy common script fixture {} -> {}: {error}",
            common_script.display(),
            common_dest.display()
        )
    });
}

fn init_starting_point_stage_repo(repo_path: &Path, common_script: &Path) {
    fs::create_dir_all(repo_path)
        .unwrap_or_else(|error| panic!("create stage test repo {}: {error}", repo_path.display()));
    run_command_for_test(
        "git init stage test repo",
        Command::new("git").arg("-C").arg(repo_path).arg("init"),
    );
    install_starting_point_stage_common_script(repo_path, common_script);
}

fn git_binary_path() -> PathBuf {
    PathBuf::from(
        command_stdout_for_test(
            "resolve git binary",
            Command::new("sh").args(["-c", "command -v git"]),
        )
        .trim(),
    )
}

fn write_fake_git_wrapper(dir: &Path) {
    let path = dir.join("git");
    let real_git = git_binary_path();
    fs::write(
        &path,
        format!(
            r#"#!/usr/bin/env bash
set -euo pipefail

real_git={real_git:?}
subcommand=""
args=("$@")
index=0
while (( index < $# )); do
  case "${{args[index]}}" in
    -C|-c|--git-dir|--work-tree|--namespace|--super-prefix|--config-env)
      (( index += 2 ))
      ;;
    --)
      (( index += 1 ))
      break
      ;;
    -*)
      (( index += 1 ))
      ;;
    *)
      subcommand="${{args[index]}}"
      break
      ;;
  esac
done
if [[ "$subcommand" == "status" && "${{AH_TEST_FAIL_GIT_STATUS:-0}}" == "1" ]]; then
  echo "synthetic git status failure for testing" >&2
  exit 91
fi

if [[ "$subcommand" == "config" && "${{AH_TEST_FAIL_GIT_SUBMODULE_PATH_CONFIG:-0}}" == "1" ]]; then
  saw_nul_output=0
  saw_gitmodules_file=0
  saw_get_regexp=0
  config_pattern=""
  index=0
  while (( index < $# )); do
    case "${{args[index]}}" in
      -z)
        saw_nul_output=1
        (( index += 1 ))
        ;;
      -f)
        if (( index + 1 < $# )) && [[ "${{args[index + 1]}}" == ".gitmodules" ]]; then
          saw_gitmodules_file=1
        fi
        (( index += 2 ))
        ;;
      --get-regexp)
        saw_get_regexp=1
        if (( index + 1 < $# )); then
          config_pattern="${{args[index + 1]}}"
        fi
        (( index += 2 ))
        ;;
      *)
        (( index += 1 ))
        ;;
    esac
  done
  if [[ "$saw_nul_output" == "1" && "$saw_gitmodules_file" == "1" && "$saw_get_regexp" == "1" &&
    "$config_pattern" == '^submodule\..*\.path$' ]]; then
    echo "synthetic git config failure for testing" >&2
    exit 92
  fi
fi

exec "$real_git" "$@"
"#
        ),
    )
    .unwrap_or_else(|error| panic!("failed to write fake git {}: {error}", path.display()));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
        .unwrap_or_else(|error| panic!("failed to chmod fake git {}: {error}", path.display()));
}

#[test]
fn fake_cached_devshell_exec_preserves_bash_c_semantics() {
    let temp = tempfile::tempdir().expect("create temp dir");
    let bin_dir = temp.path().join("bin");
    let devshell_bin_dir = temp.path().join("devshell-bin");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    fs::create_dir_all(&devshell_bin_dir).expect("create fake devshell bin dir");
    write_fake_cached_devshell_exec(&bin_dir);

    let output = Command::new(bin_dir.join("ah-agent-devshell-exec"))
        .args([
            "bash",
            "-c",
            r#"set -euo pipefail
[[ "${AH_TEST_BASH_SEMANTICS:-}" == "ok" ]]
printf 'bash-c-ok\n'
"#,
        ])
        .env("AH_TEST_FAKE_DEVSHELL_PATH", &devshell_bin_dir)
        .env("AH_TEST_BASH_SEMANTICS", "ok")
        .reliable_output()
        .expect("run fake cached devshell wrapper");

    if !output.status.success() {
        let log = write_test_log(
            "fake_cached_devshell_exec_preserves_bash_c_semantics",
            &output,
        );
        panic!(
            "fake cached devshell wrapper failed; full output written to {}",
            log.display()
        );
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout, "bash-c-ok\n",
        "fake cached wrapper must run bash -c payloads with bash semantics"
    );
}

#[test]
fn project_chown_skips_owned_cache_and_repairs_mismatched_cache() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let bin_dir = temp.path().join("bin");
    let cache_dir = temp.path().join("target");
    let sudo_log = temp.path().join("sudo.log");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    fs::create_dir_all(&cache_dir).expect("create fake target dir");

    let id_script = bin_dir.join("id");
    fs::write(
        &id_script,
        "#!/usr/bin/env bash\ncase \"${1:-}\" in -u) echo 605;; -g) echo 605;; *) exit 2;; esac\n",
    )
    .expect("write fake id");
    fs::set_permissions(&id_script, fs::Permissions::from_mode(0o755)).expect("chmod fake id");

    let stat_script = bin_dir.join("stat");
    fs::write(
        &stat_script,
        "#!/usr/bin/env bash\nprintf '%s\\n' \"${AH_TEST_OWNER_IDS:?}\"\n",
    )
    .expect("write fake stat");
    fs::set_permissions(&stat_script, fs::Permissions::from_mode(0o755)).expect("chmod fake stat");

    let sudo_script = bin_dir.join("sudo");
    fs::write(
        &sudo_script,
        "#!/usr/bin/env bash\nprintf '%s\\n' \"$*\" >>\"${AH_TEST_SUDO_LOG:?}\"\n",
    )
    .expect("write fake sudo");
    fs::set_permissions(&sudo_script, fs::Permissions::from_mode(0o755)).expect("chmod fake sudo");

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
export AH_TEST_OWNER_IDS=605:605
ah_project_chown_if_needed "$2"
export AH_TEST_OWNER_IDS=0:0
ah_project_chown_if_needed "$2"
"#,
        )
        .arg("--")
        .arg(&common_script)
        .arg(&cache_dir)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("AH_TEST_SUDO_LOG", &sudo_log)
        .reliable_output()
        .expect("run chown helper fixture");
    let log = write_test_log(
        "project_chown_skips_owned_cache_and_repairs_mismatched_cache",
        &output,
    );
    assert!(
        output.status.success(),
        "chown helper fixture failed; full output written to {}",
        log.display()
    );

    let sudo_calls = fs::read_to_string(&sudo_log).expect("read fake sudo log");
    assert_eq!(
        sudo_calls,
        format!("-n true\n-n chown -R 605:605 {}\n", cache_dir.display()),
        "owned caches must avoid sudo and recursive traversal while mismatched caches are repaired; log={}",
        log.display()
    );
}

fn assert_cached_devshell_missing_tool_is_reported(missing: &str) {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let bin_dir = temp.path().join("bin");
    let devshell_bin_dir = temp.path().join("devshell-bin");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    fs::create_dir_all(&devshell_bin_dir).expect("create fake devshell bin dir");

    write_fake_cached_devshell_exec(&bin_dir);
    write_fake_required_review_devshell_tools_except(&devshell_bin_dir, Some(missing));

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
ah_project_verify_cached_devshell_agent_clis
printf 'unexpected success\n'
"#,
        )
        .arg("--")
        .arg(&common_script)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("AH_TEST_FAKE_DEVSHELL_PATH", &devshell_bin_dir)
        .reliable_output()
        .expect("run helper with fake devshell wrapper");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr_lines: Vec<&str> = stderr.lines().collect();
    assert!(
        !output.status.success(),
        "cached devshell verification must fail when {missing} is missing; stdout={stdout:?} stderr={stderr:?}"
    );
    let missing_line = format!("FAIL: cached agent devshell cannot resolve {missing}");
    assert!(
        stderr_lines.contains(&missing_line.as_str()),
        "failure should name the missing required agent devshell tool {missing}; stderr={stderr:?}"
    );
    for cmd in REQUIRED_REVIEW_DEVSHELL_TOOLS {
        if *cmd == missing {
            continue;
        }
        let unexpected_line = format!("FAIL: cached agent devshell cannot resolve {cmd}");
        assert!(
            !stderr_lines.contains(&unexpected_line.as_str()),
            "fake tool {cmd} should prove this failure is specifically for {missing}; stderr={stderr:?}"
        );
    }
    assert!(
        !stdout.contains("unexpected success"),
        "caller must stop after the verifier failure; stdout={stdout:?}"
    );
}

#[test]
fn agent_harbor_recipe_parses_and_keys() {
    let repo = repo_root();
    let recipe_path = repo.join(".ah").join("vm-recipe.toml");
    assert!(
        recipe_path.exists(),
        "expected .ah/vm-recipe.toml at {}",
        recipe_path.display()
    );

    let bytes = std::fs::read(&recipe_path).expect("read recipe");
    let text = std::str::from_utf8(&bytes).expect("recipe is utf-8");
    let recipe = Recipe::from_str(text).expect("recipe parses");

    // Pin the spec-aligned shape: name, family, output template, first
    // stage's invariants. Done this way (vs deep-equal) so a recipe
    // author can extend the file without touching the test.
    assert_eq!(recipe.recipe.name, "agent-harbor");
    assert_eq!(recipe.base.family, "macos-tahoe");
    assert_eq!(recipe.recipe.output_image_pattern, "ah-{family}-{project}");
    assert!(
        !recipe.stages.is_empty(),
        "recipe must declare at least one stage"
    );
    let bootstrap = &recipe.stages[0];
    assert_eq!(bootstrap.name, "bootstrap-from-host-share");
    assert_eq!(
        bootstrap.script,
        "scripts/dev-vm/stages/agent-harbor-bootstrap.sh"
    );
    assert_eq!(bootstrap.user.as_deref(), Some("admin"));
    assert!(
        bootstrap
            .cache_key_inputs
            .iter()
            .any(|g| g == "scripts/dev-vm/stages/agent-harbor-bootstrap.sh"),
        "stage script path MUST appear in cache_key_inputs so edits invalidate the cache"
    );
    assert!(
        bootstrap
            .cache_key_inputs
            .iter()
            .any(|g| g == "scripts/dev-vm/stages/agent-harbor-project-common.sh"),
        "shared Agent Harbor project component MUST appear in cache_key_inputs"
    );
    assert!(
        bootstrap.shares.iter().any(|s| s.host == "." && s.tag == "host-ah"),
        "bootstrap stage must mount the repo root at tag=host-ah"
    );
    assert!(
        recipe.output.tags.iter().any(|t| t == "latest"),
        "output.tags must include 'latest'"
    );
}

#[test]
fn agent_harbor_recipe_cache_key_is_stable() {
    let repo = repo_root();
    let recipe_path = repo.join(".ah").join("vm-recipe.toml");
    let bytes = std::fs::read(&recipe_path).expect("read recipe");
    let text = std::str::from_utf8(&bytes).expect("recipe is utf-8");
    let recipe = Recipe::from_str(text).expect("recipe parses");

    let ctx = ExprContext {
        platform: "macos".into(),
        family: "macos-tahoe".into(),
        arch: "aarch64".into(),
        backend: "tart".into(),
    };
    let inputs = CacheInputs {
        recipe: &recipe,
        recipe_toml_bytes: &bytes,
        base_image_digest: "sha256:base-digest-fixture",
        recipe_root: &repo,
        ah_self_digest: "sha256:ah-self-digest-fixture",
        arch: "aarch64",
        backend: "tart",
        expr_context: &ctx,
    };

    let k1 = compute_cache_key(&inputs).expect("compute key #1");
    let k2 = compute_cache_key(&inputs).expect("compute key #2");
    assert_eq!(k1, k2, "cache key must be stable across runs");
    assert_eq!(k1.len(), 64, "cache key is a hex sha256");
}

#[test]
fn agent_harbor_linux_vm_recipe_parses_and_uses_shared_project_bootstrap() {
    let repo = repo_root();
    let recipe_path = repo.join(".ah").join("vm-recipe-linux.toml");
    let text = std::fs::read_to_string(&recipe_path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", recipe_path.display()));
    let recipe = Recipe::from_str(&text)
        .unwrap_or_else(|error| panic!("failed to parse {}: {error}", recipe_path.display()));
    let full_test_profile = ah_test_guest_resource_profile(&repo);

    assert_eq!(recipe.recipe.name, "agent-harbor");
    assert_eq!(recipe.base.kind, BaseKind::Vm);
    assert_eq!(recipe.base.family, "linux-nixos-24.11");
    assert_eq!(
        recipe.base.bootstrap_carrier_policy,
        BootstrapCarrierPolicy::AllowMissingForLocalImageBuild,
        "the Agent Harbor local QEMU image builder must explicitly opt into its carrierless first boot"
    );
    assert_eq!(
        recipe.base.effective_flavor().map(|flavor| flavor.to_string()),
        Some("nixos".to_string())
    );
    assert_eq!(
        recipe.base.ssh_user.as_deref(),
        Some("agent"),
        "Linux VM project recipes must use the base image's sudo-capable agent user"
    );
    let cpus = recipe.base.cpus.expect("Linux VM recipe must declare [base].cpus");
    assert!(
        cpus >= full_test_profile.cpus,
        "Linux VM recipe [base].cpus={cpus} is below the documented full-test \
         AH guest profile {} from {}",
        full_test_profile.cpus,
        full_test_profile.source.display()
    );
    let memory_mb = recipe.base.memory_mb.expect("Linux VM recipe must declare [base].memory_mb");
    assert!(
        memory_mb >= full_test_profile.memory_mb,
        "Linux VM recipe [base].memory_mb={memory_mb} is below the documented \
         full-test AH guest profile {} from {}",
        full_test_profile.memory_mb,
        full_test_profile.source.display()
    );
    let disk_gb = recipe.base.disk_gb.expect("Linux VM recipe must declare [base].disk_gb");
    assert!(
        disk_gb >= full_test_profile.disk_gb,
        "Linux VM recipe [base].disk_gb={disk_gb} is below the documented \
         full-test AH guest profile {} from {}",
        full_test_profile.disk_gb,
        full_test_profile.source.display()
    );
    assert_eq!(recipe.recipe.output_image_pattern, "ah-{family}-{project}");
    let source = recipe
        .layer3_source
        .as_ref()
        .expect("Linux VM recipe must opt into dependency-first source provisioning");
    assert_eq!(source.share, "workspaces");
    assert_eq!(source.destination, "/home/agent/agent-harbor");
    assert_eq!(source.warmup_through, "agent-harbor-dependency-warmup");

    assert_eq!(
        recipe.stages.len(),
        0,
        "Linux VM recipe must not retain legacy Layer-3 stages"
    );
    assert_eq!(recipe.layer3_stages().len(), 1);
    assert_eq!(recipe.layer4_stages().len(), 2);
    let warmup = &recipe.layer3_stages()[0];
    let starting_point = &recipe.layer4_stages()[0];
    let stage = &recipe.layer4_stages()[1];
    assert_eq!(warmup.name, "agent-harbor-dependency-warmup");
    assert_eq!(
        warmup.script,
        "scripts/dev-vm/stages/agent-harbor-dependency-warmup.sh"
    );
    assert_eq!(starting_point.name, "agent-harbor-starting-point");
    assert_eq!(
        starting_point.script,
        "scripts/dev-vm/stages/agent-harbor-starting-point.sh"
    );
    let project_common = starting_point
        .host_files
        .iter()
        .find(|host_file| {
            host_file.source == "scripts/dev-vm/stages/agent-harbor-project-common.sh"
        })
        .expect("Agent Harbor Layer 4 must carry its project-specific helper explicitly");
    assert_eq!(
        project_common.dest,
        "/tmp/ah-vm-build/scripts/dev-vm/stages/agent-harbor-project-common.sh"
    );
    assert_eq!(project_common.mode, "0755");
    assert!(!project_common.optional);
    assert_eq!(stage.name, "agent-harbor-linux-vm-bootstrap");
    assert_eq!(
        stage.script,
        "scripts/dev-vm/stages/agent-harbor-linux-vm-bootstrap.sh"
    );
    assert_eq!(stage.user.as_deref(), Some("agent"));
    let source_root = stage
        .env
        .0
        .get("AH_PROJECT_SOURCE_ROOT")
        .expect("Linux VM finalizer must declare AH_PROJECT_SOURCE_ROOT");
    let build_root = stage
        .env
        .0
        .get("AH_PROJECT_BUILD_ROOT")
        .expect("Linux VM finalizer must declare AH_PROJECT_BUILD_ROOT");
    assert_eq!(source_root, build_root);
    assert_eq!(build_root, &source.destination);
    assert!(
        recipe.layer4_stages().iter().all(|layer4_stage| layer4_stage.shares.is_empty()),
        "Linux VM Layer 4 must not expose a host share to the guest-local checkout"
    );
    assert_eq!(
        warmup.timeout_secs, 0,
        "Linux VM recipe bootstrap warms the CI devshell and dependency graph; \
         it must opt out of the static stage execution timeout"
    );
    assert!(
        warmup
            .shares
            .iter()
            .any(|share| { share.host == "." && share.tag == "workspaces" && share.mode == "ro" }),
        "Linux VM recipe must mount the host checkout read-only"
    );
    assert!(
        warmup
            .cache_key_inputs
            .iter()
            .any(|path| path == "scripts/dev-vm/stages/agent-harbor-project-common.sh"),
        "shared project bootstrap helper must participate in the Linux VM cache key"
    );
    for path in [
        "Cargo.lock",
        "Cargo.toml",
        "nix/**/*",
        "yarn.lock",
        "package.json",
    ] {
        assert!(
            warmup.cache_key_inputs.iter().any(|input| input == path),
            "Linux VM recipe must include {path} in the declared dependency surface"
        );
    }
    assert!(
        stage.host_files.iter().any(|host_file| {
            host_file.source == "${CARGO_TARGET_DIR:-target}/debug/ah"
                && host_file.dest == "/tmp/ah-vm-build/host-ah"
                && host_file.strip
                && host_file.optional
        }),
        "Linux VM recipe must inject a stripped host-built ah binary without copying target/"
    );
    assert!(
        stage.host_files.iter().any(|host_file| {
            host_file.source == "${CARGO_TARGET_DIR:-target}/debug/agentharborfs-daemon"
                && host_file.dest == "/tmp/ah-vm-build/host-agentharborfs-daemon"
                && host_file.strip
                && host_file.optional
        }),
        "Linux VM recipe must optionally inject a stripped host-built agentharborfs-daemon \
         so stale Layer-2 systemd units can be repaired without rebuilding the base image"
    );
    assert_eq!(
        stage.env.0.get("AH_NIX_DEVSHELL").map(String::as_str),
        Some("ci"),
        "Linux VM recipe must use the test-capable CI devshell"
    );
    assert_eq!(
        stage.env.0.get("AH_AGENT_NIX_DEVELOP").map(String::as_str),
        Some("always"),
        "Linux VM recipe must require runtime agent launches to enter the cached agent devshell"
    );
    assert!(
        !warmup.env.0.contains_key("AH_PROJECT_SOURCE_IS_EMBEDDED_CONTEXT"),
        "Linux VM dependency warmup must not accept an embedded/full source checkout"
    );
    assert_eq!(
        stage.env.0.get("AH_PROJECT_SOURCE_IS_EMBEDDED_CONTEXT").map(String::as_str),
        Some("0"),
        "post-warmup VM source refresh must preserve guest-local dependency caches"
    );
    assert_eq!(
        stage.env.0.get("AH_PROJECT_DEPENDENCIES_PRIMED").map(String::as_str),
        Some("1"),
        "post-warmup VM bootstrap must verify rather than repeat dependency realization"
    );
    assert_eq!(
        stage.env.0.get("AH_PROJECT_FROZEN_CHECKOUT_MATERIALIZED").map(String::as_str),
        Some("1"),
        "Linux VM finalizer must explicitly identify equal roots as the provider-materialized Layer-4 checkout"
    );
    assert_eq!(
        stage.env.0.get("CARGO_BUILD_JOBS").map(String::as_str),
        Some("2"),
        "Linux VM recipe must cap cargo parallelism so starting-point warmups stay bounded"
    );
    assert_eq!(
        stage.env.0.get("CARGO_PROFILE_DEV_DEBUG").map(String::as_str),
        Some("0"),
        "Linux VM recipe must disable dev debuginfo for starting-point warmups to reduce guest I/O and memory pressure"
    );
    let build_command = starting_point
        .env
        .0
        .get("AH_STARTING_POINT_BUILD_COMMAND")
        .expect("Linux VM recipe must declare a starting-point build command");
    assert!(
        build_command.contains("scripts/run-test-suite.sh cargo check"),
        "Linux VM recipe must prime package targets through the resource-isolated cargo check wrapper; got {build_command}"
    );
    assert!(
        build_command.contains("CARGO_BUILD_JOBS=2"),
        "Linux VM recipe must pass the cargo job cap through the generated starting-point command; got {build_command}"
    );
    assert!(
        build_command.contains("CARGO_PROFILE_DEV_DEBUG=0"),
        "Linux VM recipe must pass dev debuginfo suppression through the generated starting-point command; got {build_command}"
    );
    assert!(
        build_command.contains("--lib") && build_command.contains("--bins"),
        "Linux VM recipe must prime library and binary targets without linking every test binary during starting-point materialization; got {build_command}"
    );
    assert!(
        !build_command.contains("cargo test"),
        "Linux VM recipe must not use raw cargo test because the CI devshell resource guard blocks it; got {build_command}"
    );
    for package in ["ah-cli", "ah-rest-server", "ah-vm", "ah-vm-recipe"] {
        assert!(
            build_command.contains(&format!("-p {package}")),
            "Linux VM recipe must prime the review package {package}; got {build_command}"
        );
    }
    assert!(
        !build_command.contains("--workspace"),
        "Linux VM recipe must not warm the full workspace in starting points; got {build_command}"
    );
    let verify_command = starting_point
        .env
        .0
        .get("AH_STARTING_POINT_VERIFY_COMMAND")
        .expect("Linux VM recipe must declare a starting-point verify command");
    assert!(
        verify_command.contains("scripts/run-test-suite.sh cargo check")
            && verify_command.contains("--lib")
            && verify_command.contains("--bins")
            && verify_command.contains("--quiet")
            && verify_command.contains("CARGO_BUILD_JOBS=2")
            && verify_command.contains("CARGO_PROFILE_DEV_DEBUG=0"),
        "Linux VM recipe must verify the primed package targets quietly through cargo check; got {verify_command}"
    );
    assert!(
        !verify_command.contains("cargo test"),
        "Linux VM recipe verify command must not use raw cargo test because the CI devshell resource guard blocks it; got {verify_command}"
    );

    let script_path = repo.join(&stage.script);
    let script = std::fs::read_to_string(&script_path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", script_path.display()));
    assert!(
        script.contains("agent-harbor-project-common.sh")
            && script.contains("ah_project_checkout_from_source")
            && script.contains("ah_project_warm_nix_develop"),
        "Linux VM bootstrap must keep project setup in the shared helper"
    );
    let dependency_script = std::fs::read_to_string(
        repo.join("scripts/dev-vm/stages/agent-harbor-dependency-warmup.sh"),
    )
    .expect("read Agent Harbor dependency warmup script");
    assert!(
        dependency_script.contains("ah_project_warm_nix_develop")
            && dependency_script.contains("ah_project_yarn_install")
            && dependency_script.contains("cargo fetch --locked")
            && dependency_script.contains(".ah-layer3-dependencies-primed")
            && dependency_script.contains(".ah-layer3-dependency-context.json")
            && dependency_script.contains("ah-vm-recipe producer marker")
            && dependency_script.contains("declared dependency digest does not match"),
        "dependency stage must verify the provider-created bounded context before warming Nix, Yarn, and Cargo"
    );
    assert!(
        dependency_script.contains("dependency warmup refuses a Git checkout")
            && !dependency_script.contains("ah_project_checkout_from_source \"$SOURCE_ROOT\""),
        "dependency warmup must fail closed on a full Git checkout rather than bypassing the bounded context"
    );
    assert!(
        !script.contains("/Volumes/My Shared Files") && !script.contains("TART"),
        "Linux VM bootstrap must not depend on Tart/macOS share conventions"
    );
    assert!(
        script.contains("/run/wrappers/bin") && script.contains("/run/current-system/sw/bin"),
        "Linux VM bootstrap must put NixOS setuid wrappers on PATH before using sudo"
    );
    assert!(
        script.contains("ah_linux_vm_systemd_override_root")
            && script.contains("ah_linux_vm_install_local_ah_systemd_overrides")
            && script.contains("ah_linux_vm_install_agentharborfs_daemon_systemd_override")
            && script.contains("local build_policy=\"${1:-build}\"")
            && script.contains("deferring in-VM build until after nix develop warmup")
            && script.contains("/etc/systemd/system.control")
            && script.contains("/etc/systemd/system")
            && script.contains("/run/systemd/system")
            && script.contains("$override_root/ah-bootstrap-from-carrier.service.d")
            && script.contains("$override_root/ah-enrollment-daemon.service.d")
            && script.contains("$override_root/agentharborfs-daemon.service")
            && script.contains("$override_root/multi-user.target.d/50-agentharborfs-daemon.conf")
            && script.contains("Wants=agentharborfs-daemon.service")
            && script.contains("install -d -o root -g root -m 0755 /usr/local/bin")
            && script.contains("install -o root -g root -m 0755")
            && script.contains("install -o root -g root -m 0644 \"$unit_tmp\" \"$unit_path\"")
            && script.contains("ExecStart=/usr/local/bin/agentharborfs-daemon")
            && script.contains("ExecStartPre=/run/current-system/sw/bin/sh -c")
            && script.contains("/run/current-system/sw/bin/chmod g-s /var/lib/agentharborfs-daemon/backstore")
            && script.contains("/run/current-system/sw/bin/rm -f /var/lib/agentharborfs-daemon/agentharborfs.sock")
            && script.contains("UMask=0007")
            && script.contains("agentharborfs_group=ah-enroll-client")
            && script.contains("-m 2750 /var/lib/agentharborfs-daemon")
            && script.contains("show --property=FragmentPath --value agentharborfs-daemon.service")
            && script.contains("enable --runtime agentharborfs-daemon.service")
            && script.contains("restart agentharborfs-daemon.service")
            && script.contains("is-enabled --quiet agentharborfs-daemon.service")
            && script.contains("sudo -n test -S /var/lib/agentharborfs-daemon/agentharborfs.sock")
            && script.contains("sudo -n -u ah-enroll test -w /var/lib/agentharborfs-daemon/agentharborfs.sock")
            && script.contains("deferring strict agentharborfs-daemon verification until after nix develop warmup")
            && script.contains("After=cloud-config.service")
            && script.contains("Wants=cloud-config.service")
            && script.contains("ExecStart=/usr/local/bin/ah server bootstrap-from-carrier")
            && !script.contains("--allow-missing-carrier")
            && script.contains("Environment=AH_BOOTSTRAP_JSON_PATH=/var/lib/ah/enrollment-daemon/bootstrap.json")
            && script.contains("Environment=HOME=/var/lib/ah/enrollment-daemon/bootstrap-runtime")
            && script.contains("ReadWritePaths=/var/lib/ah /var/lib/cloud")
            && script.contains("ExecStart=/usr/local/bin/ah server enrollment-agent --state-dir /var/lib/ah/enrollment-daemon --idle-shutdown never")
            && script.contains("Environment=PATH=/usr/local/bin:/home/agent/.nix-profile/bin:/home/agent/.local/bin:/nix/var/nix/profiles/default/bin:/run/wrappers/bin:/run/current-system/sw/bin:/bin:/usr/bin")
            && script.contains("Environment=AGENTHARBORFS_INTERPOSE_SOCKET=/var/lib/agentharborfs-daemon/agentharborfs.sock")
            && script.contains("Environment=AH_NIX_DEVSHELL=$runtime_nix_devshell")
            && script.contains("Environment=AH_AGENT_NIX_DEVSHELL=$runtime_nix_devshell")
            && script.contains("Environment=AH_AGENT_NIX_DEVELOP=$runtime_nix_develop")
            && script.contains("hash -r 2>/dev/null || true")
            && script.contains("NoNewPrivileges=false")
            && script.contains("ProtectHome=tmpfs")
            && script.contains("StateDirectory=ah/enrollment-daemon")
            && script.contains("ReadWritePaths=/var/lib/ah/enrollment-daemon /home/agent")
            && script.contains("BindPaths=")
            && script.contains("BindPaths=/home/agent")
            && script.contains("ConditionPathExists=")
            && script.contains("SystemCallFilter=@system-service @chown")
            && script.contains("SystemCallFilter=~@resources")
            && script.contains("CapabilityBoundingSet=CAP_CHOWN CAP_DAC_OVERRIDE CAP_SETUID CAP_SETGID")
            && script.contains("AmbientCapabilities=CAP_CHOWN")
            && script.contains("/etc/sudoers.d/ah-enroll-local-ah")
            && script.contains("AH_AGENT_NIX_DEVSHELL AH_AGENT_NIX_DEVELOP")
            && script.contains("AGENTHARBORFS_INTERPOSE_EXE AGENTHARBORFS_INTERPOSE_RUNTIME_DIR AGENTHARBORFS_BRANCH_ID LD_PRELOAD DYLD_INSERT_LIBRARIES")
            && script.contains("ah-enroll ALL=(root) NOPASSWD: SETENV: /usr/local/bin/ah --log-file /dev/null server drop-privs-exec *"),
        "Linux VM bootstrap must repair stale Layer-2 systemd units to use the host-built ah binary and keep the sudo drop-privs bridge authorized and usable"
    );
    let early_agentharborfs_repair = script
        .find("ah_linux_vm_install_agentharborfs_daemon_systemd_override no-build")
        .expect("Linux VM bootstrap must repair agentharborfs-daemon before expensive nix warmup");
    let warm_nix_develop = script
        .find("    ah_project_warm_nix_develop \"$PROJECT_ROOT\"")
        .expect("Linux VM bootstrap must warm the configured nix devshell");
    let fallback_agentharborfs_repair = script
        .rfind("    ah_linux_vm_install_agentharborfs_daemon_systemd_override\n")
        .expect(
            "Linux VM bootstrap must keep the build-capable agentharborfs-daemon repair after nix warmup",
        );
    assert!(
        early_agentharborfs_repair < warm_nix_develop,
        "Linux VM bootstrap must repair stale agentharborfs-daemon.service before nix develop warmup so the service does not crash-loop during slow image materialization"
    );
    assert!(
        warm_nix_develop < fallback_agentharborfs_repair,
        "Linux VM bootstrap must keep a build-capable agentharborfs-daemon repair after nix develop warmup when no host binary was injected"
    );
    assert!(
        !script.contains("/etc/systemd/system/agentharborfs-daemon.service.d"),
        "agentharborfs-daemon repair must use the writable systemd override-root fallback; \
         /etc/systemd/system is read-only in the Linux VM image-build stage"
    );
}

const HOST_FILE_PROBE_SCENARIO_ENV: &str = "AH_VM_RECIPE_HOST_FILE_PROBE_SCENARIO";
const HOST_FILE_PROBE_ROOT_ENV: &str = "AH_VM_RECIPE_HOST_FILE_PROBE_ROOT";
const HOST_FILE_TARGET_SOURCE: &str = "${CARGO_TARGET_DIR:-target}/debug/ah";

#[test]
fn production_host_file_carriers_follow_cargo_target_dir() {
    if let Some(scenario) = std::env::var_os(HOST_FILE_PROBE_SCENARIO_ENV) {
        let scenario = scenario.to_string_lossy();
        run_host_file_resolution_probe(&scenario)
            .unwrap_or_else(|error| panic!("host-file probe {scenario} failed: {error:#}"));
        return;
    }

    run_logged_dependency_recipe_test("production-host-file-target-selection", |log| {
        assert_production_host_file_source_contract(log)?;

        let temp = tempfile::tempdir()?;
        let current_test = std::env::current_exe()?;
        for scenario in ["external", "fallback", "empty", "errors"] {
            let scenario_root = temp.path().join(scenario);
            let mut command = Command::new(&current_test);
            command
                .args([
                    "--exact",
                    "production_host_file_carriers_follow_cargo_target_dir",
                    "--nocapture",
                ])
                .env(HOST_FILE_PROBE_SCENARIO_ENV, scenario)
                .env(HOST_FILE_PROBE_ROOT_ENV, &scenario_root)
                .env_remove("AH_VM_RECIPE_TEST_UNSET");
            if scenario == "external" {
                command.env("CARGO_TARGET_DIR", scenario_root.join("external-target"));
            } else if scenario == "empty" {
                command.env("CARGO_TARGET_DIR", "");
            } else {
                command.env_remove("CARGO_TARGET_DIR");
            }
            let output = command.reliable_output()?;
            writeln!(
                log,
                "scenario={scenario}\nstatus={}\nstdout:\n{}\nstderr:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )?;
            anyhow::ensure!(
                output.status.success(),
                "{scenario} host-file probe failed with {}",
                output.status
            );
        }
        Ok(())
    });
}

fn assert_production_host_file_source_contract(log: &mut Vec<u8>) -> anyhow::Result<()> {
    let repo = repo_root();
    for (relative, expected) in [
        (
            ".ah/vm-recipe-linux.toml",
            vec![
                (
                    "scripts/dev-vm/stages/agent-harbor-project-common.sh",
                    "/tmp/ah-vm-build/scripts/dev-vm/stages/agent-harbor-project-common.sh",
                ),
                (HOST_FILE_TARGET_SOURCE, "/tmp/ah-vm-build/host-ah"),
                (
                    "${CARGO_TARGET_DIR:-target}/debug/agentharborfs-daemon",
                    "/tmp/ah-vm-build/host-agentharborfs-daemon",
                ),
            ],
        ),
        (
            ".ah/devcontainer-recipe.toml",
            vec![
                (
                    "scripts/dev-vm/stages/agent-harbor-project-common.sh",
                    "/tmp/ah-vm-build/scripts/dev-vm/stages/agent-harbor-project-common.sh",
                ),
                (HOST_FILE_TARGET_SOURCE, "/tmp/ah-vm-build/host-ah"),
            ],
        ),
        (
            ".ah/devcontainer-recipe-ubuntu.toml",
            vec![
                (
                    "scripts/dev-vm/stages/agent-harbor-project-common.sh",
                    "/tmp/ah-vm-build/scripts/dev-vm/stages/agent-harbor-project-common.sh",
                ),
                (HOST_FILE_TARGET_SOURCE, "/tmp/ah-vm-build/host-ah"),
            ],
        ),
    ] {
        let text = fs::read_to_string(repo.join(relative))?;
        let recipe = Recipe::from_str(&text)?;
        let actual = recipe
            .execution_stages()
            .into_iter()
            .flat_map(|stage| &stage.host_files)
            .map(|host_file| (host_file.source.as_str(), host_file.dest.as_str()))
            .collect::<Vec<_>>();
        writeln!(log, "recipe={relative} host_files={actual:?}")?;
        anyhow::ensure!(
            actual == expected,
            "{relative} host carriers must exactly match the project helper and target-dir fallback contract"
        );
    }
    Ok(())
}

fn run_host_file_resolution_probe(scenario: &str) -> anyhow::Result<()> {
    let root = PathBuf::from(
        std::env::var_os(HOST_FILE_PROBE_ROOT_ENV)
            .ok_or_else(|| anyhow::anyhow!("{HOST_FILE_PROBE_ROOT_ENV} is missing"))?,
    );
    fs::create_dir_all(&root)?;
    match scenario {
        "external" | "fallback" | "empty" => run_host_file_selection_probe(&root, scenario),
        "errors" => run_host_file_error_probe(&root),
        other => anyhow::bail!("unknown host-file probe scenario {other:?}"),
    }
}

/// The image cache of one probe: inside its `root`, so that a finalized
/// image is never recorded in the developer's cache
/// (`$XDG_CACHE_HOME/agent-harbor/vm-images/index.json`).
fn probe_image_cache(root: &Path) -> anyhow::Result<ImageCache> {
    ImageCache::open_at(root.join("image-cache"))
}

fn run_host_file_selection_probe(root: &Path, scenario: &str) -> anyhow::Result<()> {
    let external_target = root.join("external-target");
    let fallback_target = root.join("target");
    fs::create_dir_all(external_target.join("debug"))?;
    fs::create_dir_all(fallback_target.join("debug"))?;
    fs::write(external_target.join("debug/ah"), b"external-carrier-v1\n")?;
    fs::write(fallback_target.join("debug/ah"), b"fallback-carrier-v1\n")?;
    fs::write(root.join("stage.sh"), b"#!/bin/sh\nexit 0\n")?;

    let (selected, unselected, expected_bytes) = if scenario == "external" {
        (
            external_target.join("debug/ah"),
            fallback_target.join("debug/ah"),
            b"external-carrier-v1\n".as_slice(),
        )
    } else {
        (
            fallback_target.join("debug/ah"),
            external_target.join("debug/ah"),
            b"fallback-carrier-v1\n".as_slice(),
        )
    };

    let vm_toml = host_file_probe_recipe("vm", HOST_FILE_TARGET_SOURCE, false);
    let vm_recipe = Recipe::from_str(&vm_toml)?;
    let initial_key = host_file_probe_cache_key(&vm_recipe, &vm_toml, root, "qemu")?;

    let mock = Arc::new(MockOrchestrator::new());
    let work_dir = tempfile::tempdir_in(root)?;
    RecipeDriver::new(mock.clone(), work_dir.path().to_path_buf())
        .with_cache(probe_image_cache(root)?)
        .build(
            &vm_recipe,
            vm_toml.as_bytes(),
            root.to_path_buf(),
            BuildOptions {
                no_cache: true,
                ..Default::default()
            },
            "sha256:test-ah",
        )?;
    let copied = mock
        .copied_host_files()
        .into_iter()
        .find(|(_, guest)| guest == "/tmp/host-file-probe-ah")
        .ok_or_else(|| anyhow::anyhow!("VM driver did not materialize the host carrier"))?;
    anyhow::ensure!(
        copied.0 == selected,
        "VM selected {}, expected {}",
        copied.0.display(),
        selected.display()
    );

    let docker_toml = host_file_probe_recipe("devcontainer", HOST_FILE_TARGET_SOURCE, false);
    let docker_recipe = Recipe::from_str(&docker_toml)?;
    let context = tempfile::tempdir_in(root)?;
    let outcome = build_devcontainer_image(
        &docker_recipe,
        root,
        "host-file-probe:latest",
        &DockerBuildOptions {
            build_context_dir: Some(context.path().to_path_buf()),
            render_only: true,
            ..Default::default()
        },
    )?;
    let materialized = context.path().join("_ah_host_files/bootstrap/0/ah");
    anyhow::ensure!(
        fs::read(&materialized)? == expected_bytes,
        "Docker materialized bytes from the wrong target directory"
    );
    anyhow::ensure!(
        outcome.dockerfile.contains("_ah_host_files/bootstrap/0/ah"),
        "Dockerfile omitted the selected carrier"
    );

    fs::write(&unselected, b"unselected-carrier-mutated\n")?;
    let after_unselected = host_file_probe_cache_key(&vm_recipe, &vm_toml, root, "qemu")?;
    anyhow::ensure!(
        initial_key == after_unselected,
        "cache key hashed the unselected fallback branch"
    );
    fs::write(&selected, b"selected-carrier-mutated\n")?;
    let after_selected = host_file_probe_cache_key(&vm_recipe, &vm_toml, root, "qemu")?;
    anyhow::ensure!(
        initial_key != after_selected,
        "cache key did not hash the carrier consumed by materialization"
    );

    writeln!(
        std::io::stdout().lock(),
        "scenario={scenario} selected={} vm_copy={} docker_bytes={} cache_tracks_selected=true",
        selected.display(),
        copied.0.display(),
        expected_bytes.len()
    )?;
    Ok(())
}

fn run_host_file_error_probe(root: &Path) -> anyhow::Result<()> {
    fs::write(root.join("stage.sh"), b"#!/bin/sh\nexit 0\n")?;
    fs::create_dir(root.join("directory-carrier"))?;
    fs::write(root.join("unreadable-carrier"), b"must not be consumed\n")?;
    fs::set_permissions(
        root.join("unreadable-carrier"),
        fs::Permissions::from_mode(0o000),
    )?;
    for (label, source, optional) in [
        ("malformed-empty", "${}", true),
        ("malformed-unclosed", "${CARGO_TARGET_DIR", true),
        (
            "malformed-shell-default",
            "${CARGO_TARGET_DIR-target}/debug/ah",
            true,
        ),
        ("malformed-empty-fallback", "${CARGO_TARGET_DIR:-}", true),
        (
            "malformed-expanding-fallback",
            "${CARGO_TARGET_DIR:-$HOME}/debug/ah",
            true,
        ),
        (
            "malformed-nested-fallback",
            "${CARGO_TARGET_DIR:-${HOME}}/debug/ah",
            true,
        ),
        ("malformed-named-home", "~another-user/debug/ah", true),
        (
            "unresolved-required",
            "${AH_VM_RECIPE_TEST_UNSET}/debug/ah",
            false,
        ),
        (
            "missing-required-fallback",
            "${AH_VM_RECIPE_TEST_UNSET:-missing-target}/debug/ah",
            false,
        ),
        ("optional-directory", "directory-carrier", true),
        ("optional-unreadable", "unreadable-carrier", true),
    ] {
        assert_host_file_probe_fails_all_paths(root, label, source, optional)?;
    }

    for (label, source) in [
        ("optional-unresolved", "${AH_VM_RECIPE_TEST_UNSET}/debug/ah"),
        (
            "optional-missing-fallback",
            "${AH_VM_RECIPE_TEST_UNSET:-missing-target}/debug/ah",
        ),
    ] {
        let vm_toml = host_file_probe_recipe("vm", source, true);
        let vm_recipe = Recipe::from_str(&vm_toml)?;
        host_file_probe_cache_key(&vm_recipe, &vm_toml, root, "qemu")?;
        let mock = Arc::new(MockOrchestrator::new());
        RecipeDriver::new(
            mock.clone(),
            tempfile::tempdir_in(root)?.path().to_path_buf(),
        )
        .with_cache(probe_image_cache(root)?)
        .build(
            &vm_recipe,
            vm_toml.as_bytes(),
            root.to_path_buf(),
            BuildOptions {
                no_cache: true,
                ..Default::default()
            },
            "sha256:test-ah",
        )?;
        anyhow::ensure!(
            !mock
                .copied_host_files()
                .iter()
                .any(|(_, guest)| guest == "/tmp/host-file-probe-ah"),
            "{label}: VM copied an absent optional carrier"
        );

        let docker_toml = host_file_probe_recipe("devcontainer", source, true);
        let docker_recipe = Recipe::from_str(&docker_toml)?;
        let context = tempfile::tempdir_in(root)?;
        let outcome = build_devcontainer_image(
            &docker_recipe,
            root,
            "host-file-probe:latest",
            &DockerBuildOptions {
                build_context_dir: Some(context.path().to_path_buf()),
                render_only: true,
                ..Default::default()
            },
        )?;
        anyhow::ensure!(
            !outcome.dockerfile.contains("host-file-probe-ah"),
            "{label}: Dockerfile referenced an absent optional carrier"
        );
    }
    writeln!(
        std::io::stdout().lock(),
        "scenario=errors malformed_and_required_rejected=true optional_absence_skipped=true"
    )?;
    Ok(())
}

fn assert_host_file_probe_fails_all_paths(
    root: &Path,
    label: &str,
    source: &str,
    optional: bool,
) -> anyhow::Result<()> {
    let vm_toml = host_file_probe_recipe("vm", source, optional);
    let vm_recipe = Recipe::from_str(&vm_toml)?;
    let cache_error = host_file_probe_cache_key(&vm_recipe, &vm_toml, root, "qemu")
        .expect_err("cache identity must reject an invalid required/malformed host source");

    let mock = Arc::new(MockOrchestrator::new());
    let driver_error = RecipeDriver::new(mock, tempfile::tempdir_in(root)?.path().to_path_buf())
        .with_cache(probe_image_cache(root)?)
        .build(
            &vm_recipe,
            vm_toml.as_bytes(),
            root.to_path_buf(),
            BuildOptions {
                no_cache: true,
                ..Default::default()
            },
            "sha256:test-ah",
        )
        .expect_err("VM driver must reject an invalid required/malformed host source");

    let docker_toml = host_file_probe_recipe("devcontainer", source, optional);
    let docker_recipe = Recipe::from_str(&docker_toml)?;
    let docker_error = build_devcontainer_image(
        &docker_recipe,
        root,
        "host-file-probe:latest",
        &DockerBuildOptions {
            build_context_dir: Some(tempfile::tempdir_in(root)?.path().to_path_buf()),
            render_only: true,
            ..Default::default()
        },
    )
    .expect_err("Docker lowering must reject an invalid required/malformed host source");

    for (surface, error) in [
        ("cache", format!("{cache_error:#}")),
        ("vm", format!("{driver_error:#}")),
        ("docker", format!("{docker_error:#}")),
    ] {
        anyhow::ensure!(
            error.contains("stage 'bootstrap'") && error.contains(source),
            "{label}: {surface} error lacks stage/source context: {error}"
        );
    }
    Ok(())
}

fn host_file_probe_recipe(kind: &str, source: &str, optional: bool) -> String {
    format!(
        r#"
[recipe]
name = "host-file-probe"
description = "host file path resolution probe"
output_image_pattern = "host-file-probe"

[base]
kind = "{kind}"
image = "host-file-probe-base"
family = "linux-nixos-24.11"

[[stage]]
name = "bootstrap"
script = "stage.sh"
user = "agent"

[[stage.host_file]]
source = "{source}"
dest = "/tmp/host-file-probe-ah"
mode = "0755"
optional = {optional}

[output]
tags = ["latest"]
"#
    )
}

fn host_file_probe_cache_key(
    recipe: &Recipe,
    recipe_toml: &str,
    root: &Path,
    backend: &str,
) -> anyhow::Result<String> {
    let context = ExprContext {
        platform: "linux".to_string(),
        family: "linux-nixos-24.11".to_string(),
        arch: "x86_64".to_string(),
        backend: backend.to_string(),
    };
    compute_cache_key(&CacheInputs {
        recipe,
        recipe_toml_bytes: recipe_toml.as_bytes(),
        base_image_digest: "sha256:test-base",
        recipe_root: root,
        ah_self_digest: "sha256:test-ah",
        arch: "x86_64",
        backend,
        expr_context: &context,
    })
}

#[test]
fn dependency_warmup_recipes_cover_nix_cargo_yarn_and_platform_inputs() {
    run_logged_dependency_recipe_test("dependency-warmup-recipe-input-coverage", |log| {
        let repo = repo_root();
        let recipe_paths = [
            ".ah/devcontainer-recipe.toml",
            ".ah/devcontainer-recipe-ubuntu.toml",
            ".ah/vm-recipe-linux.toml",
        ];
        let mut recipes = Vec::new();
        for relative in recipe_paths {
            let path = repo.join(relative);
            let recipe_text = fs::read_to_string(&path)?;
            let recipe = Recipe::from_str(&recipe_text)?;
            let warmup = recipe
                .layer3_stages()
                .first()
                .ok_or_else(|| anyhow::anyhow!("{relative} has no dependency warmup stage"))?;
            anyhow::ensure!(
                warmup.name == "agent-harbor-dependency-warmup",
                "{relative} must start with the dependency-only warmup"
            );
            anyhow::ensure!(
                warmup.host_files.is_empty(),
                "{relative} must keep host-file carriers out of the warmup boundary"
            );
            anyhow::ensure!(
                recipe.layer3_stages().len() == 1,
                "{relative} must publish a dependency-only Layer-3 artifact"
            );
            anyhow::ensure!(
                recipe
                    .layer4_stages()
                    .first()
                    .is_some_and(|stage| { stage.name == "agent-harbor-starting-point" }),
                "{relative} must materialize the bounded checkout first in Layer 4"
            );
            anyhow::ensure!(
                recipe.layer4_stages().iter().any(|stage| {
                    stage
                        .host_files
                        .iter()
                        .any(|file| file.source == "${CARGO_TARGET_DIR:-target}/debug/ah")
                }),
                "{relative} must keep target/debug/ah post-warmup"
            );
            writeln!(
                log,
                "recipe={relative} warmup_inputs={:?}",
                warmup.cache_key_inputs
            )?;
            recipes.push((relative, recipe));
        }

        let reference_inputs = &recipes[0].1.layer3_stages()[0].cache_key_inputs;
        for (relative, recipe) in &recipes[1..] {
            anyhow::ensure!(
                &recipe.layer3_stages()[0].cache_key_inputs == reference_inputs,
                "{relative} must declare the same dependency realization surface as {}",
                recipes[0].0
            );
        }

        // Limit completeness checks to version-controlled inputs. Production
        // materialization applies the same glob semantics to the checkout;
        // the dedicated regression below exercises that implementation.
        // Rewalking untracked build trees here makes this index-level check
        // depend on local target/cache sizes and exceed the suite timeout.
        let tracked = tracked_paths(&repo, "", log)?;
        let expanded_inputs = expand_dependency_input_globs(reference_inputs, &tracked, log)?;
        let is_covered = |path: &Path| expanded_inputs.contains(path);

        for path in [
            Path::new("flake.nix"),
            Path::new("flake.lock"),
            Path::new("nix/devshell.nix"),
            Path::new("Cargo.toml"),
            Path::new("Cargo.lock"),
            Path::new("platform/Cargo.toml"),
            Path::new("platform/Cargo.lock"),
            Path::new("package.json"),
            Path::new("yarn.lock"),
            Path::new(".yarnrc.yml"),
        ] {
            anyhow::ensure!(
                is_covered(path),
                "dependency warmup must declare {}",
                path.display()
            );
        }

        // nix/**/* owns in-tree Nix modules. Anything that a tracked Nix
        // expression reaches outside nix/ must have a separately declared
        // input, otherwise the compact context cannot evaluate the CI shell.
        for nix_file in tracked.iter().filter(|path| {
            path.starts_with("nix")
                && path.extension().and_then(|value| value.to_str()) == Some("nix")
        }) {
            let text = fs::read_to_string(repo.join(nix_file))?;
            for external in nix_external_nix_paths(&repo, nix_file, &text) {
                writeln!(
                    log,
                    "nix_external={} referenced_by={}",
                    external.display(),
                    nix_file.display()
                )?;
                anyhow::ensure!(
                    is_covered(&external),
                    "Nix path {} referenced by {} escapes nix/ but is absent from the dependency warmup declarations",
                    external.display(),
                    nix_file.display()
                );
            }
        }

        for manifest in tracked
            .iter()
            .filter(|path| path.file_name().and_then(|name| name.to_str()) == Some("Cargo.toml"))
        {
            anyhow::ensure!(
                is_covered(manifest),
                "Cargo dependency fetch requires tracked manifest {} in the bounded context",
                manifest.display()
            );
        }

        let root_package: serde_json::Value =
            serde_json::from_slice(&fs::read(repo.join("package.json"))?)?;
        for workspace in root_package["workspaces"]["packages"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("root package.json has no workspaces.packages array"))?
        {
            let workspace = workspace
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("Yarn workspace path is not a string"))?;
            let manifest = PathBuf::from(workspace).join("package.json");
            anyhow::ensure!(
                repo.join(&manifest).is_file(),
                "declared Yarn workspace {workspace} must have package.json"
            );
            anyhow::ensure!(
                is_covered(&manifest),
                "Yarn workspace manifest {} is absent from dependency warmup declarations",
                manifest.display()
            );
        }
        Ok(())
    });
}

/// Every declared dependency-input glob must match at least one tracked file
/// in the REAL repository.
///
/// `capture_layer3_source_plan` fails closed when a glob matches nothing, so a
/// stale entry left behind by a file deletion breaks `ah vm starting-point`
/// outright: the Layer-3 project image cache key cannot be computed, and no
/// VM or devcontainer starting point can be materialized at all.
///
/// The neighbouring dependency-warmup regressions deliberately run against a
/// synthetic repository that fabricates one tracked match per declared input,
/// which keeps them hermetic but makes them structurally incapable of noticing
/// a glob that matches nothing here. This one therefore runs against
/// `repo_root()` itself, which is the only place the rot is observable.
/// Every yarn workspace member's `package.json` must be a declared Layer-3
/// dependency input.
///
/// `yarn.lock` records one entry per workspace member. If a member's manifest
/// is missing from the dependency context, yarn inside the image does not see
/// that workspace, wants to drop its lock entry, and the immutable install
/// fails with YN0028 — which is how a new member added to `package.json`
/// without touching the recipes broke every starting-point build.
///
/// The sibling glob test cannot catch this: every declared glob still matches
/// a tracked file: the problem is a file nothing declares at all.
#[test]
fn production_recipe_declares_every_yarn_workspace_manifest() {
    run_logged_dependency_recipe_test("production-recipe-yarn-workspace-manifests", |log| {
        let repo = repo_root();
        let root_manifest: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(repo.join("package.json"))?)?;
        let members: Vec<String> = root_manifest["workspaces"]["packages"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("package.json has no workspaces.packages array"))?
            .iter()
            .filter_map(|member| member.as_str())
            // `platform` is the submodule; the recipes overlay its manifest
            // from the locked flake input rather than this checkout.
            .filter(|member| *member != "platform")
            .map(str::to_string)
            .collect();
        anyhow::ensure!(
            !members.is_empty(),
            "no yarn workspace members were discovered"
        );

        let mut recipe_paths = fs::read_dir(repo.join(".ah"))?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()?;
        recipe_paths.sort();

        let mut checked = BTreeSet::new();
        for recipe_path in recipe_paths {
            if recipe_path.extension().and_then(|extension| extension.to_str()) != Some("toml") {
                continue;
            }
            let recipe_text = fs::read_to_string(&recipe_path)?;
            let recipe = Recipe::from_str(&recipe_text)?;
            if recipe.layer3_source.is_none() {
                continue;
            }
            // Only recipes whose warmup actually installs yarn dependencies
            // need the workspace manifests.
            if !recipe.layer3_stages().iter().any(|stage| {
                stage.script == "scripts/dev-vm/stages/agent-harbor-dependency-warmup.sh"
            }) {
                continue;
            }
            let relative_recipe = recipe_path.strip_prefix(&repo)?.to_path_buf();

            let declared: BTreeSet<&str> = recipe
                .layer3_stages()
                .iter()
                .flat_map(|stage| stage.cache_key_inputs.iter())
                .map(String::as_str)
                .collect();
            let missing: Vec<&String> = members
                .iter()
                .filter(|member| !declared.contains(format!("{member}/package.json").as_str()))
                .collect();
            anyhow::ensure!(
                missing.is_empty(),
                "{} does not declare the package.json of yarn workspace member(s) {missing:?}; \
                 the Layer-3 dependency context would hold a yarn.lock entry for a workspace it \
                 cannot see, and the immutable install fails with YN0028 inside the image",
                relative_recipe.display()
            );

            writeln!(
                log,
                "recipe={} workspace_members={}",
                relative_recipe.display(),
                members.len()
            )?;
            checked.insert(relative_recipe);
        }

        anyhow::ensure!(
            !checked.is_empty(),
            "no yarn-warmup recipe was checked; the workspace manifest surface would be unguarded"
        );
        Ok(())
    });
}

/// Every declared dependency-input glob must match at least one tracked file.
#[test]
fn production_recipe_dependency_inputs_match_tracked_files() {
    run_logged_dependency_recipe_test("production-recipe-dependency-inputs-tracked", |log| {
        let repo = repo_root();
        let mut recipe_paths = fs::read_dir(repo.join(".ah"))?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()?;
        recipe_paths.sort();

        let mut checked = BTreeSet::new();
        for recipe_path in recipe_paths {
            if recipe_path.extension().and_then(|extension| extension.to_str()) != Some("toml") {
                continue;
            }
            let recipe_text = fs::read_to_string(&recipe_path)?;
            let recipe = Recipe::from_str(&recipe_text)?;
            // Only dependency-first recipes declare a Layer-3 input surface.
            if recipe.layer3_source.is_none() {
                continue;
            }
            let relative_recipe = recipe_path.strip_prefix(&repo)?.to_path_buf();

            // Materializing runs the same capture the production cache-key
            // path runs, so a glob matching no tracked file fails here exactly
            // as it does in `ah vm starting-point`.
            let destination = tempfile::tempdir()?;
            materialize_layer3_dependency_context(&recipe, &repo, destination.path()).map_err(
                |error| {
                    anyhow::anyhow!(
                        "{} declares a dependency input that matches no tracked file \
                         in the real repository: {error:#}",
                        relative_recipe.display()
                    )
                },
            )?;

            let declared_globs: usize =
                recipe.layer3_stages().iter().map(|stage| stage.cache_key_inputs.len()).sum();
            writeln!(
                log,
                "recipe={} declared_cache_key_input_globs={}",
                relative_recipe.display(),
                declared_globs
            )?;
            checked.insert(relative_recipe);
        }

        anyhow::ensure!(
            !checked.is_empty(),
            "no dependency-first recipe was checked; the production Layer-3 input \
             surface would be unguarded"
        );
        Ok(())
    });
}

/// The materialized Layer-3 dependency context must carry the vendored yarn
/// release that `.yarnrc.yml` points at.
///
/// `.yarnrc.yml` is itself a declared dependency input, but declaring it is
/// not enough: it only names `yarnPath`, and the bytes it references are a
/// separate tracked file. When the release is missing from the context, the
/// dependency-warmup stage dies inside the image with
/// `ENOENT ... .yarn/releases/yarn-<version>.cjs` and no starting point can be
/// built, even though every declared glob matched a tracked file.
///
/// Deriving the expectation from `.yarnrc.yml` rather than hard-coding a
/// version keeps this correct across yarn upgrades.
#[test]
fn dependency_context_carries_the_vendored_yarn_release() {
    run_logged_dependency_recipe_test("dependency-context-vendored-yarn-release", |log| {
        let repo = repo_root();
        let yarnrc = fs::read_to_string(repo.join(".yarnrc.yml"))?;
        let yarn_path = yarnrc
            .lines()
            .find_map(|line| line.trim().strip_prefix("yarnPath:"))
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| anyhow::anyhow!("`.yarnrc.yml` declares no yarnPath"))?;
        anyhow::ensure!(
            repo.join(yarn_path).is_file(),
            "`.yarnrc.yml` yarnPath '{yarn_path}' is not a file in the repository"
        );

        let mut recipe_paths = fs::read_dir(repo.join(".ah"))?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()?;
        recipe_paths.sort();

        let mut checked = BTreeSet::new();
        for recipe_path in recipe_paths {
            if recipe_path.extension().and_then(|extension| extension.to_str()) != Some("toml") {
                continue;
            }
            let recipe_text = fs::read_to_string(&recipe_path)?;
            let recipe = Recipe::from_str(&recipe_text)?;
            if recipe.layer3_source.is_none() {
                continue;
            }
            // Only recipes whose warmup actually runs yarn need the release.
            if !recipe.layer3_stages().iter().any(|stage| {
                stage.script == "scripts/dev-vm/stages/agent-harbor-dependency-warmup.sh"
            }) {
                continue;
            }
            let relative_recipe = recipe_path.strip_prefix(&repo)?.to_path_buf();

            let destination = tempfile::tempdir()?;
            materialize_layer3_dependency_context(&recipe, &repo, destination.path())?;

            let materialized = destination.path().join(yarn_path);
            anyhow::ensure!(
                materialized.is_file(),
                "{} does not materialize the vendored yarn release '{yarn_path}'; \
                 the dependency-warmup stage cannot start yarn inside the image",
                relative_recipe.display()
            );
            let bytes = fs::metadata(&materialized)?.len();
            anyhow::ensure!(
                bytes > 0,
                "materialized yarn release '{yarn_path}' is empty"
            );

            writeln!(
                log,
                "recipe={} yarn_path={yarn_path} bytes={bytes}",
                relative_recipe.display()
            )?;
            checked.insert(relative_recipe);
        }

        anyhow::ensure!(
            !checked.is_empty(),
            "no yarn-warmup recipe was checked; the vendored yarn release would be unguarded"
        );
        Ok(())
    });
}

#[test]
fn dependency_warmup_recipes_materialize_executable_workspace_compiler_wrapper() {
    run_logged_dependency_recipe_test(
        "dependency-warmup-executable-workspace-compiler-wrapper",
        |log| {
            let repo = repo_root();
            let warmup_script = "scripts/dev-vm/stages/agent-harbor-dependency-warmup.sh";
            let wrapper_relative = Path::new("scripts/rustc-workspace-wrapper.sh");
            let wrapper_source = repo.join(wrapper_relative);
            let expected_contents = fs::read(&wrapper_source)?;
            let source_metadata = fs::symlink_metadata(&wrapper_source)?;
            anyhow::ensure!(
                source_metadata.file_type().is_file()
                    && source_metadata.permissions().mode() & 0o111 != 0,
                "tracked workspace compiler wrapper must be a regular executable"
            );

            let expected_recipes = BTreeSet::from([
                PathBuf::from(".ah/devcontainer-recipe.toml"),
                PathBuf::from(".ah/devcontainer-recipe-ubuntu.toml"),
                PathBuf::from(".ah/vm-recipe-linux.toml"),
            ]);
            let mut affected_recipes = BTreeSet::new();
            let mut recipes = Vec::new();
            let contexts = tempfile::tempdir()?;

            let mut recipe_paths = fs::read_dir(repo.join(".ah"))?
                .map(|entry| entry.map(|entry| entry.path()))
                .collect::<Result<Vec<_>, _>>()?;
            recipe_paths.sort();
            for recipe_path in recipe_paths {
                if recipe_path.extension().and_then(|extension| extension.to_str()) != Some("toml")
                {
                    continue;
                }
                let recipe_text = fs::read_to_string(&recipe_path)?;
                let recipe = Recipe::from_str(&recipe_text)?;
                if !recipe.layer3_stages().iter().any(|stage| stage.script == warmup_script) {
                    continue;
                }

                let relative_recipe = recipe_path.strip_prefix(&repo)?.to_path_buf();
                affected_recipes.insert(relative_recipe.clone());
                recipes.push((relative_recipe, recipe_text, recipe));
            }

            anyhow::ensure!(
                affected_recipes == expected_recipes,
                "Agent Harbor dependency-warmup recipe set changed: expected {expected_recipes:?}, found {affected_recipes:?}"
            );

            // The live Nix test below materializes the complete production
            // workspace and evaluates the CI shell. This regression instead
            // feeds every production recipe through the same Git capture and
            // materialization implementation using a bounded repository with
            // one tracked match for each declared input. That preserves the
            // production contract while avoiding three redundant captures of
            // the multi-gigabyte checkout in the default workspace suite.
            let fixture = tempfile::tempdir()?;
            materialization_fixture_from_recipes(
                fixture.path(),
                &recipes,
                wrapper_relative,
                &expected_contents,
                log,
            )?;

            for (relative_recipe, recipe_text, recipe) in recipes {
                let context_name = relative_recipe
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .ok_or_else(|| anyhow::anyhow!("recipe path has no UTF-8 stem"))?;
                let context = contexts.path().join(context_name);
                materialize_layer3_dependency_context(&recipe, fixture.path(), &context)?;

                let materialized_wrapper = context.join(wrapper_relative);
                let materialized_metadata = fs::symlink_metadata(&materialized_wrapper)?;
                anyhow::ensure!(
                    materialized_metadata.file_type().is_file(),
                    "{} materialized the workspace compiler wrapper as a non-file",
                    relative_recipe.display()
                );
                anyhow::ensure!(
                    materialized_metadata.permissions().mode() & 0o111 != 0,
                    "{} omitted executable mode from the materialized workspace compiler wrapper",
                    relative_recipe.display()
                );
                anyhow::ensure!(
                    fs::read(&materialized_wrapper)? == expected_contents,
                    "{} did not materialize the tracked workspace compiler wrapper contents",
                    relative_recipe.display()
                );

                let manifest: serde_json::Value = serde_json::from_slice(&fs::read(
                    context.join(".ah-layer3-dependency-context.json"),
                )?)?;
                let wrapper_entry = manifest["entries"]
                    .as_array()
                    .and_then(|entries| {
                        entries.iter().find(|entry| {
                            entry["path"].as_str() == Some("scripts/rustc-workspace-wrapper.sh")
                        })
                    })
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "{} dependency manifest omitted the workspace compiler wrapper",
                            relative_recipe.display()
                        )
                    })?;
                anyhow::ensure!(
                    wrapper_entry["kind"].as_str() == Some("file")
                        && wrapper_entry["git_mode"].as_str() == Some("100755"),
                    "{} dependency manifest did not preserve the wrapper's executable file contract: {wrapper_entry}",
                    relative_recipe.display()
                );

                let backend = match recipe.base.kind {
                    BaseKind::Devcontainer => "docker",
                    BaseKind::Vm => "qemu",
                };
                let expr_context = ExprContext {
                    platform: "linux".to_string(),
                    family: recipe.base.family.clone(),
                    arch: "x86_64".to_string(),
                    backend: backend.to_string(),
                };
                let cache_inputs = CacheInputs {
                    recipe: &recipe,
                    recipe_toml_bytes: recipe_text.as_bytes(),
                    base_image_digest: "sha256:test-base",
                    recipe_root: &context,
                    ah_self_digest: "sha256:test-ah",
                    arch: "x86_64",
                    backend,
                    expr_context: &expr_context,
                };
                let original_project_key = compute_layer3_project_input_key(&cache_inputs)?;
                let mut changed_contents = expected_contents.clone();
                changed_contents.extend_from_slice(b"\n# cache-key-regression-probe\n");
                fs::write(&materialized_wrapper, changed_contents)?;
                let changed_project_key = compute_layer3_project_input_key(&cache_inputs)?;
                anyhow::ensure!(
                    changed_project_key != original_project_key,
                    "{} Layer-3 project key ignored workspace compiler wrapper contents",
                    relative_recipe.display()
                );
                writeln!(
                    log,
                    "recipe={} wrapper_bytes={} wrapper_mode={:o} original_key={} changed_key={}",
                    relative_recipe.display(),
                    expected_contents.len(),
                    materialized_metadata.permissions().mode() & 0o777,
                    original_project_key,
                    changed_project_key
                )?;
            }

            Ok(())
        },
    );
}

fn materialization_fixture_from_recipes(
    root: &Path,
    recipes: &[(PathBuf, String, Recipe)],
    wrapper_relative: &Path,
    wrapper_contents: &[u8],
    log: &mut Vec<u8>,
) -> anyhow::Result<()> {
    let mut files = BTreeMap::<PathBuf, Vec<u8>>::new();
    let mut executables = BTreeSet::new();
    for (_, _, recipe) in recipes {
        for stage in recipe.execution_stages() {
            for pattern in &stage.cache_key_inputs {
                let path = dependency_fixture_path(pattern)?;
                files.entry(path).or_insert_with(|| b"fixture\n".to_vec());
            }
            for script in [
                Some(stage.script.as_str()),
                stage.idempotence.check.as_ref().map(|action| action.script.as_str()),
                stage.idempotence.repair.as_ref().map(|action| action.script.as_str()),
                stage.idempotence.verify.as_ref().map(|action| action.script.as_str()),
            ]
            .into_iter()
            .flatten()
            {
                let path = PathBuf::from(script);
                files.entry(path.clone()).or_insert_with(|| b"#!/bin/sh\nexit 0\n".to_vec());
                executables.insert(path);
            }
        }
    }
    files.insert(wrapper_relative.to_path_buf(), wrapper_contents.to_vec());
    executables.insert(wrapper_relative.to_path_buf());

    for (relative, contents) in &files {
        let path = root.join(relative);
        let parent = path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("dependency fixture file has no parent"))?;
        fs::create_dir_all(parent)?;
        fs::write(&path, contents)?;
        if executables.contains(relative) {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        }
    }
    run_dependency_fixture_git(root, &["init"], log)?;
    run_dependency_fixture_git(root, &["add", "--all"], log)?;
    run_dependency_fixture_git(
        root,
        &[
            "-c",
            "user.name=Agent Harbor Tests",
            "-c",
            "user.email=tests@agent-harbor.local",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "dependency materialization fixture",
        ],
        log,
    )?;
    writeln!(log, "fixture_tracked_files={}", files.len())?;
    Ok(())
}

fn dependency_fixture_path(pattern: &str) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(
        !pattern.contains(['?', '[', ']']),
        "dependency fixture does not support pattern {pattern:?}"
    );
    let path = PathBuf::from(pattern.replace("**", "fixture").replace('*', "fixture"));
    let glob = glob::Pattern::new(pattern)?;
    anyhow::ensure!(
        glob.matches_path(&path),
        "generated dependency fixture path {} does not match {pattern:?}",
        path.display()
    );
    Ok(path)
}

fn run_dependency_fixture_git(
    root: &Path,
    arguments: &[&str],
    log: &mut Vec<u8>,
) -> anyhow::Result<()> {
    let output = Command::new("git").arg("-C").arg(root).args(arguments).reliable_output()?;
    writeln!(
        log,
        "git {:?} status={} stdout={} stderr={}",
        arguments,
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )?;
    anyhow::ensure!(output.status.success(), "git {arguments:?} failed");
    Ok(())
}

#[cfg(target_os = "linux")]
fn dependency_fixture_git_bytes(
    root: &Path,
    arguments: &[&str],
    log: &mut Vec<u8>,
) -> anyhow::Result<Vec<u8>> {
    let output = Command::new("git").arg("-C").arg(root).args(arguments).reliable_output()?;
    writeln!(
        log,
        "git {:?} status={} stdout_bytes={} stderr={}",
        arguments,
        output.status,
        output.stdout.len(),
        String::from_utf8_lossy(&output.stderr)
    )?;
    anyhow::ensure!(output.status.success(), "git {arguments:?} failed");
    Ok(output.stdout)
}

#[cfg(target_os = "linux")]
fn executable_on_path(name: &str) -> anyhow::Result<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|directory| directory.join(name))
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| anyhow::anyhow!("required executable {name:?} is not available on PATH"))
}

/// Resolve `mount` to a binary the guest-root fixtures can execute INSIDE the
/// sandbox. A bare PATH lookup finds the NixOS setuid wrapper
/// (/run/wrappers/..., often a per-shell temp dir) which is neither bound
/// into the sandbox nor readable there — so prefer the sandbox-visible
/// locations (/run/current-system/sw, /bin, /usr, /nix) first.
#[cfg(target_os = "linux")]
fn sandbox_visible_mount() -> anyhow::Result<PathBuf> {
    [
        "/run/current-system/sw/bin/mount",
        "/bin/mount",
        "/usr/bin/mount",
    ]
    .into_iter()
    .map(PathBuf::from)
    .find(|candidate| candidate.is_file())
    .map(|candidate| candidate.canonicalize())
    .transpose()?
    .or_else(|| {
        executable_on_path("mount").ok()?.canonicalize().ok().filter(|resolved| {
            resolved.starts_with("/nix")
                || resolved.starts_with("/bin")
                || resolved.starts_with("/usr")
        })
    })
    .ok_or_else(|| {
        anyhow::anyhow!(
            "no sandbox-visible mount binary (need /run/current-system/sw, /bin, /usr, or /nix)"
        )
    })
}

/// A private root filesystem for running a production guest stage, built in
/// fresh user, mount, PID, network, IPC, UTS and cgroup namespaces.
///
/// The VM bootstrap fixtures below need what a guest sees and a host test
/// directory cannot give: a root that is not the host's (a checkout on the
/// namespace's own root filesystem, a bind mount whose source and target share
/// a device), host paths placed at guest paths (`/provider/bootstrap.sh`,
/// `/results`, `/etc`), and for some of them UID 0 with `CAP_SYS_ADMIN` to
/// make mounts of their own. sandbox-core's session sandboxes deliberately
/// offer none of that (they keep the host tree read-only at its own paths and
/// run without capabilities), so this harness drives util-linux instead. It
/// mirrors the `bwrap` invocations these fixtures used before the bubblewrap
/// dependency was retired (Bwrap-Retirement M4), operation by operation:
///
/// | `bwrap`                              | [`GuestRoot`]                          |
/// |--------------------------------------|----------------------------------------|
/// | `--unshare-all --die-with-parent`    | always                                 |
/// | `--tmpfs /`                          | always (the new root is a tmpfs)       |
/// | `--tmpfs`, `--dir`, `--proc`, `--dev`| [`tmpfs`], [`dir`], [`proc`], [`dev`]  |
/// | `--ro-bind`, `--bind`                | [`ro_bind`], [`bind`]                  |
/// | (default identity)                   | [`GuestIdentity::Caller`]              |
/// | `--uid 0 --gid 0 [--cap-add CAP_X]`  | [`GuestIdentity::Root`]                |
///
/// [`tmpfs`]: GuestRoot::tmpfs
/// [`dir`]: GuestRoot::dir
/// [`proc`]: GuestRoot::proc
/// [`dev`]: GuestRoot::dev
/// [`ro_bind`]: GuestRoot::ro_bind
/// [`bind`]: GuestRoot::bind
///
/// How: `unshare(1)` creates the namespaces with UID/GID 0 mapped to the
/// caller, and a fixed setup script ([`GUEST_ROOT_SETUP_SCRIPT`]) mounts a
/// tmpfs on an empty staging directory, applies the operations in order below
/// it, `pivot_root`s into it and detaches the old root, so the guest's mount
/// table holds only its own mounts. The command then runs under `setpriv(1)`
/// with `NO_NEW_PRIVS`: as root with only the requested capabilities, or, for
/// the caller identity, through a nested user namespace that maps the
/// caller's UID/GID back to themselves (one level deeper than `bwrap`'s single
/// identity-mapped namespace; the IDs the guest and the host see are the
/// same), where it holds none. The setup shell is the namespace's PID 1 and
/// waits for the command, as `bwrap` stayed PID 1 above its child.
///
/// Remaining differences from `bwrap`: the loopback interface of the private
/// network namespace stays down (`bwrap` raised it; none of these fixtures
/// uses the network), and `/dev` has no `console` or `core` entries.
///
/// References: `unshare(1)` <https://man7.org/linux/man-pages/man1/unshare.1.html>,
/// `setpriv(1)` <https://man7.org/linux/man-pages/man1/setpriv.1.html>,
/// `pivot_root(2)` <https://man7.org/linux/man-pages/man2/pivot_root.2.html>
/// (the `pivot_root(".", ".")` idiom), `user_namespaces(7)` (single-line ID
/// maps an unprivileged process may write)
/// <https://man7.org/linux/man-pages/man7/user_namespaces.7.html>, and the
/// `bwrap` options being mirrored
/// <https://github.com/containers/bubblewrap/blob/v0.11.0/bwrap.xml>.
#[cfg(target_os = "linux")]
mod guest_root {
    use ah_process_output::ReliableOutput;
    use std::os::unix::{fs::PermissionsExt, process::CommandExt};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::OnceLock;

    /// The directory holding the util-linux tools the harness drives. The dev
    /// shell exports it (`nix/devshell.nix`), pinned and outside `PATH`;
    /// without it, the directory of the `unshare` found on `PATH` is used.
    const UTIL_LINUX_BIN_ENV: &str = "AH_TEST_UTIL_LINUX_BIN";

    /// The setup script, run by `bash -p` as UID 0 of the new namespaces.
    ///
    /// Positional parameters: the `mount`, `umount`, `pivot_root`, `mkdir`,
    /// `touch` and `ln` executables, the staging directory, then the
    /// operations (`tmpfs DST`, `dir DST`, `bind SRC DST`, `ro-bind SRC DST`,
    /// `proc DST`, `dev DST`), `--`, and the command. Paths are passed as
    /// arguments and never interpolated into the script, so no quoting is
    /// involved. `-p` (privileged mode) matters: the fixtures export hostile
    /// `BASH_FUNC_*` definitions of `cd`, `printf`, `command`, ... meant for
    /// the production stage, and a privileged-mode shell imports none of them
    /// (and reads no `BASH_ENV`), so they reach the command untouched but
    /// cannot redirect the setup.
    pub(super) const GUEST_ROOT_SETUP_SCRIPT: &str = r#"set -euo pipefail
mount_bin=$1 umount_bin=$2 pivot_root_bin=$3 mkdir_bin=$4 touch_bin=$5 ln_bin=$6 stage=$7
shift 7
fail() { printf 'guest-root setup: %s\n' "$*" >&2; exit 1; }
"$mount_bin" -t tmpfs -o mode=0755 tmpfs "$stage"
while :; do
  test "$#" -gt 0 || fail "the operation list does not end in --"
  op=$1
  shift
  case $op in
    --) break ;;
    tmpfs)
      "$mkdir_bin" -p "$stage$1"
      "$mount_bin" -t tmpfs -o mode=0755 tmpfs "$stage$1"
      shift ;;
    dir)
      "$mkdir_bin" -p "$stage$1"
      shift ;;
    bind | ro-bind)
      if test -d "$1"; then
        "$mkdir_bin" -p "$stage$2"
      else
        "$mkdir_bin" -p "$stage${2%/*}"
        "$touch_bin" "$stage$2"
      fi
      if test "$op" = ro-bind; then
        "$mount_bin" --rbind -o ro=recursive "$1" "$stage$2"
      else
        "$mount_bin" --rbind "$1" "$stage$2"
      fi
      shift 2 ;;
    proc)
      "$mkdir_bin" -p "$stage$1"
      "$mount_bin" -t proc -o nosuid,nodev,noexec proc "$stage$1"
      shift ;;
    dev)
      dev=$stage$1
      "$mkdir_bin" -p "$dev"
      "$mount_bin" -t tmpfs -o mode=0755,nosuid tmpfs "$dev"
      for node in null zero full random urandom tty; do
        "$touch_bin" "$dev/$node"
        "$mount_bin" --bind "/dev/$node" "$dev/$node"
      done
      "$mkdir_bin" "$dev/shm" "$dev/pts"
      "$mount_bin" -t devpts -o newinstance,ptmxmode=0666,mode=620 devpts "$dev/pts"
      "$ln_bin" -s pts/ptmx "$dev/ptmx"
      "$ln_bin" -s /proc/self/fd "$dev/fd"
      "$ln_bin" -s /proc/self/fd/0 "$dev/stdin"
      "$ln_bin" -s /proc/self/fd/1 "$dev/stdout"
      "$ln_bin" -s /proc/self/fd/2 "$dev/stderr"
      shift ;;
    *) fail "unknown operation: $op" ;;
  esac
done
cd "$stage"
"$pivot_root_bin" . .
"$umount_bin" -l .
cd /
# Not the last command, so bash runs it as a child instead of exec'ing it:
# this shell stays PID 1 above the command (reaping orphans, and keeping the
# command out of PID 1's signal semantics), as bwrap's init did.
status=0
"$@" || status=$?
exit "$status"
"#;

    /// Who the command runs as inside the guest.
    #[derive(Clone, Copy, Debug)]
    pub(super) enum GuestIdentity {
        /// The caller's own UID and GID, without capabilities (`bwrap`'s
        /// default).
        Caller,
        /// UID and GID 0, holding exactly `capabilities` (`setpriv` names
        /// such as `sys_admin`; none is `bwrap --uid 0 --gid 0`, `sys_admin`
        /// adds `--cap-add CAP_SYS_ADMIN`).
        Root {
            capabilities: &'static [&'static str],
        },
    }

    /// One step of building the guest root, applied in order.
    #[derive(Clone, Debug)]
    enum Operation {
        Tmpfs(PathBuf),
        Dir(PathBuf),
        Bind {
            source: PathBuf,
            target: PathBuf,
            writable: bool,
        },
        Proc(PathBuf),
        Dev(PathBuf),
    }

    /// The host executables the harness runs, resolved once.
    struct Tools {
        unshare: PathBuf,
        setpriv: PathBuf,
        mount: PathBuf,
        umount: PathBuf,
        pivot_root: PathBuf,
        mkdir: PathBuf,
        touch: PathBuf,
        ln: PathBuf,
        bash: PathBuf,
    }

    fn tools() -> anyhow::Result<&'static Tools> {
        static TOOLS: OnceLock<Result<Tools, String>> = OnceLock::new();
        TOOLS
            .get_or_init(|| resolve_tools().map_err(|error| format!("{error:#}")))
            .as_ref()
            .map_err(|error| anyhow::anyhow!("guest-root harness unavailable: {error}"))
    }

    fn resolve_tools() -> anyhow::Result<Tools> {
        let util_linux = match std::env::var_os(UTIL_LINUX_BIN_ENV) {
            Some(directory) => PathBuf::from(directory),
            None => super::executable_on_path("unshare")?
                .canonicalize()?
                .parent()
                .map(Path::to_path_buf)
                .ok_or_else(|| anyhow::anyhow!("unshare resolved to a path without a parent"))?,
        };
        let util_linux_tool = |name: &str| -> anyhow::Result<PathBuf> {
            let path = util_linux.join(name);
            let metadata = std::fs::metadata(&path).map_err(|error| {
                anyhow::anyhow!(
                    "{} is missing from {} ({error}); set {UTIL_LINUX_BIN_ENV} to a util-linux bin directory",
                    name,
                    util_linux.display()
                )
            })?;
            anyhow::ensure!(
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0,
                "{} is not executable",
                path.display()
            );
            // A set-user-ID mount (a distribution's or the NixOS wrapper)
            // runs in its restricted, fstab-only mode for a non-root real
            // UID; the harness needs the plain tool.
            anyhow::ensure!(
                metadata.permissions().mode() & 0o6000 == 0,
                "{} is set-user-ID or set-group-ID; point {UTIL_LINUX_BIN_ENV} at an unprivileged util-linux",
                path.display()
            );
            Ok(path)
        };
        let unshare = util_linux_tool("unshare")?;
        // `--map-user`/`--map-group` (util-linux 2.38) and `ro=recursive`
        // (2.38, mount_setattr(2)) are required.
        let help = Command::new(&unshare).arg("--help").reliable_output()?;
        anyhow::ensure!(
            String::from_utf8_lossy(&help.stdout).contains("--map-user"),
            "{} predates util-linux 2.38 (no --map-user)",
            unshare.display()
        );
        // Not canonicalized: coreutils is often one multi-call binary that
        // dispatches on the name it was started as. These run only before the
        // pivot, so the host path is all they need.
        let coreutil = super::executable_on_path;
        Ok(Tools {
            setpriv: util_linux_tool("setpriv")?,
            mount: util_linux_tool("mount")?,
            umount: util_linux_tool("umount")?,
            pivot_root: util_linux_tool("pivot_root")?,
            unshare,
            mkdir: coreutil("mkdir")?,
            touch: coreutil("touch")?,
            ln: coreutil("ln")?,
            bash: super::executable_on_path("bash")?.canonicalize()?,
        })
    }

    /// A guest root under construction (see the module documentation).
    pub(super) struct GuestRoot {
        identity: GuestIdentity,
        operations: Vec<Operation>,
    }

    /// A configured command whose staging directory lives as long as it does.
    ///
    /// Dereferences to the [`Command`], so arguments and environment are added
    /// and the command is run as usual.
    pub(super) struct GuestCommand {
        command: Command,
        _stage: tempfile::TempDir,
    }

    impl std::ops::Deref for GuestCommand {
        type Target = Command;

        fn deref(&self) -> &Command {
            &self.command
        }
    }

    impl std::ops::DerefMut for GuestCommand {
        fn deref_mut(&mut self) -> &mut Command {
            &mut self.command
        }
    }

    impl GuestRoot {
        /// An empty tmpfs root for a command running as `identity`.
        pub(super) fn new(identity: GuestIdentity) -> Self {
            Self {
                identity,
                operations: Vec::new(),
            }
        }

        /// Mount a fresh tmpfs at `target` (`bwrap --tmpfs`).
        pub(super) fn tmpfs(&mut self, target: impl Into<PathBuf>) -> &mut Self {
            self.operations.push(Operation::Tmpfs(target.into()));
            self
        }

        /// Create the directory `target` and its parents (`bwrap --dir`).
        pub(super) fn dir(&mut self, target: impl Into<PathBuf>) -> &mut Self {
            self.operations.push(Operation::Dir(target.into()));
            self
        }

        /// Bind `source` (a directory, recursively, or a file) at `target`,
        /// read-only all the way down (`bwrap --ro-bind`).
        pub(super) fn ro_bind(
            &mut self,
            source: impl Into<PathBuf>,
            target: impl Into<PathBuf>,
        ) -> &mut Self {
            self.operations.push(Operation::Bind {
                source: source.into(),
                target: target.into(),
                writable: false,
            });
            self
        }

        /// Bind `source` at `target`, writable (`bwrap --bind`).
        pub(super) fn bind(
            &mut self,
            source: impl Into<PathBuf>,
            target: impl Into<PathBuf>,
        ) -> &mut Self {
            self.operations.push(Operation::Bind {
                source: source.into(),
                target: target.into(),
                writable: true,
            });
            self
        }

        /// Mount the namespace's own `proc` at `target` (`bwrap --proc`).
        pub(super) fn proc(&mut self, target: impl Into<PathBuf>) -> &mut Self {
            self.operations.push(Operation::Proc(target.into()));
            self
        }

        /// A minimal device tree at `target` (`bwrap --dev`): `null`, `zero`,
        /// `full`, `random`, `urandom` and `tty` from the host, a private
        /// `devpts` instance with `ptmx`, `shm`, and the `/proc/self/fd` links.
        pub(super) fn dev(&mut self, target: impl Into<PathBuf>) -> &mut Self {
            self.operations.push(Operation::Dev(target.into()));
            self
        }

        /// The command that runs `program` inside the guest. Add its
        /// arguments and environment to the result, then run it.
        ///
        /// Fails when a tool the guest still runs after the pivot (`umount`,
        /// `setpriv`, and `unshare` for [`GuestIdentity::Caller`]) is not
        /// visible in the guest at its host path, or when a guest path is not
        /// absolute.
        pub(super) fn command(&self, program: &Path) -> anyhow::Result<GuestCommand> {
            let tools = tools()?;
            let mut operations: Vec<std::ffi::OsString> = Vec::new();
            for operation in &self.operations {
                match operation {
                    Operation::Tmpfs(target) => {
                        operations.extend(["tmpfs".into(), guest_path(target)?.into()])
                    }
                    Operation::Dir(target) => {
                        operations.extend(["dir".into(), guest_path(target)?.into()])
                    }
                    Operation::Bind {
                        source,
                        target,
                        writable,
                    } => operations.extend([
                        if *writable { "bind" } else { "ro-bind" }.into(),
                        source.clone().into_os_string(),
                        guest_path(target)?.into(),
                    ]),
                    Operation::Proc(target) => {
                        operations.extend(["proc".into(), guest_path(target)?.into()])
                    }
                    Operation::Dev(target) => {
                        operations.extend(["dev".into(), guest_path(target)?.into()])
                    }
                }
            }

            let mut late_tools = vec![&tools.umount, &tools.setpriv];
            if matches!(self.identity, GuestIdentity::Caller) {
                late_tools.push(&tools.unshare);
            }
            for tool in late_tools {
                anyhow::ensure!(
                    self.shows_at_host_path(tool),
                    "{} would not be visible inside the guest; bind its directory at the same path (e.g. /nix) or set {UTIL_LINUX_BIN_ENV}",
                    tool.display()
                );
            }

            let stage = tempfile::Builder::new().prefix("ah-guest-root-").tempdir()?;
            let mut command = Command::new(&tools.unshare);
            command.args([
                "--user",
                "--map-root-user",
                "--mount",
                "--pid",
                "--fork",
                "--kill-child",
                "--net",
                "--ipc",
                "--uts",
                "--cgroup",
                "--",
            ]);
            command
                .arg(&tools.bash)
                .args(["--noprofile", "--norc", "-p", "-c", GUEST_ROOT_SETUP_SCRIPT])
                .arg("guest-root-setup")
                .args([
                    &tools.mount,
                    &tools.umount,
                    &tools.pivot_root,
                    &tools.mkdir,
                    &tools.touch,
                    &tools.ln,
                ])
                .arg(stage.path())
                .args(operations)
                .arg("--")
                .arg(&tools.setpriv)
                .arg("--no-new-privs");
            match self.identity {
                GuestIdentity::Root { capabilities } => {
                    // UID 0 keeps exactly its bounding set across the exec.
                    let mut bounding = String::from("-all");
                    for capability in capabilities {
                        bounding.push_str(",+");
                        bounding.push_str(capability);
                    }
                    command
                        .arg("--inh-caps=-all")
                        .arg(format!("--bounding-set={bounding}"))
                        .arg("--");
                }
                GuestIdentity::Caller => {
                    // SAFETY: getuid(2) and getgid(2) cannot fail and have no
                    // preconditions.
                    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
                    command.arg("--").arg(&tools.unshare).args([
                        "--user",
                        &format!("--map-user={uid}"),
                        &format!("--map-group={gid}"),
                        "--",
                    ]);
                }
            }
            command.arg(program);
            // `bwrap --die-with-parent`: `unshare --kill-child` takes the
            // namespace down with `unshare`, and `unshare` dies with the test.
            // SAFETY: prctl(2) is async-signal-safe, the closure allocates
            // nothing, and it runs in the forked child before exec.
            unsafe {
                command.pre_exec(|| {
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) == 0 {
                        Ok(())
                    } else {
                        Err(std::io::Error::last_os_error())
                    }
                });
            }
            Ok(GuestCommand {
                command,
                _stage: stage,
            })
        }

        /// Whether `path` is inside a bind whose guest path equals its host
        /// path, so the guest reaches it under the same name.
        fn shows_at_host_path(&self, path: &Path) -> bool {
            self.operations.iter().any(|operation| match operation {
                Operation::Bind { source, target, .. } => {
                    source == target && path.starts_with(source)
                }
                _ => false,
            })
        }
    }

    /// A guest path, which must be absolute: the script appends it to the
    /// staging directory.
    fn guest_path(target: &Path) -> anyhow::Result<&Path> {
        anyhow::ensure!(
            target.is_absolute(),
            "guest path {} is not absolute",
            target.display()
        );
        Ok(target)
    }
}

#[cfg(target_os = "linux")]
use guest_root::{GuestIdentity, GuestRoot};

/// The probe [`guest_root_harness_keeps_the_bwrap_boundary`] runs in a guest.
/// Bash builtins only (the guest has no `PATH`); one `key=value` line per fact.
/// `$1` is a host path the guest must not see.
#[cfg(target_os = "linux")]
const GUEST_ROOT_BOUNDARY_PROBE: &str = r#"out() { printf '%s=%s\n' "$1" "$2"; }
if { printf x > /ro/file; } 2>/dev/null; then out ro_write ok; else out ro_write denied; fi
if { printf x > /rw/written; } 2>/dev/null; then out rw_write ok; else out rw_write denied; fi
out uid "$EUID"
out pid "$$"
read -r comm < /proc/1/comm
out pid1 "$comm"
while read -r key value _; do
  case $key in CapEff: | CapBnd: | NoNewPrivs:) out "${key%:}" "$value" ;; esac
done < /proc/self/status
if test -e "$1"; then out host_path visible; else out host_path hidden; fi
if test -c /dev/null && { printf x > /dev/null; } 2>/dev/null; then out dev_null ok; else out dev_null broken; fi
if test -e /dev/kvm; then out dev_kvm visible; else out dev_kvm hidden; fi
interfaces=
{
  read -r _
  read -r _
  while read -r name _; do interfaces="$interfaces${name%:} "; done
} < /proc/net/dev
out interfaces "$interfaces"
"#;

/// The guest-root harness keeps the boundary of the `bwrap` invocations it
/// replaced (Bwrap-Retirement M4), for each identity the fixtures use: an
/// `ro_bind` is read-only and a `bind` writable, files written there belong to
/// the caller on the host, the host root is gone after the pivot, `/dev` is the
/// minimal tree, only loopback exists, `NO_NEW_PRIVS` is set, the capability
/// sets are exactly the requested ones, and the setup shell (not the command)
/// is PID 1. Killing the harness's `unshare` (what `--die-with-parent` reduces
/// to once the test dies) takes every guest process down. The fixtures that
/// use the harness only exercise some of these properties, so this pins the
/// rest.
#[cfg(target_os = "linux")]
#[test]
fn guest_root_harness_keeps_the_bwrap_boundary() {
    run_logged_dependency_recipe_test("guest-root-harness-boundary", |log| {
        use std::os::unix::fs::MetadataExt;

        let temp = tempfile::tempdir()?;
        let read_only = temp.path().join("ro");
        let writable = temp.path().join("rw");
        let hidden = temp.path().join("host-only");
        fs::create_dir(&read_only)?;
        fs::create_dir(&writable)?;
        fs::write(read_only.join("file"), "host\n")?;
        fs::write(&hidden, "host\n")?;
        let bash = executable_on_path("bash")?.canonicalize()?;
        // SAFETY: getuid(2) cannot fail and has no preconditions.
        let host_uid = unsafe { libc::getuid() };
        let guest_root = |identity: GuestIdentity| {
            let mut guest = GuestRoot::new(identity);
            guest.ro_bind("/nix", "/nix").proc("/proc").dev("/dev");
            for system_root in ["/bin", "/usr", "/run/current-system/sw"] {
                if Path::new(system_root).exists() {
                    guest.ro_bind(system_root, system_root);
                }
            }
            guest.ro_bind(&read_only, "/ro").bind(&writable, "/rw");
            guest
        };

        let cases: [(&str, GuestIdentity, &str, &str); 3] = [
            (
                "caller",
                GuestIdentity::Caller,
                &host_uid.to_string(),
                "0000000000000000",
            ),
            (
                "root",
                GuestIdentity::Root { capabilities: &[] },
                "0",
                "0000000000000000",
            ),
            (
                "root+sys_admin",
                GuestIdentity::Root {
                    capabilities: &["sys_admin"],
                },
                "0",
                // CAP_SYS_ADMIN is bit 21.
                "0000000000200000",
            ),
        ];
        for (label, identity, uid, capabilities) in cases {
            let _ = fs::remove_file(writable.join("written"));
            let mut command = guest_root(identity).command(&bash)?;
            command
                .args(["-c", GUEST_ROOT_BOUNDARY_PROBE, "probe"])
                .arg(&hidden)
                .env_clear();
            let output = append_command_output(log, label, &mut command)?;
            let facts: BTreeMap<String, String> = String::from_utf8(output.stdout)?
                .lines()
                .filter_map(|line| line.split_once('='))
                .map(|(key, value)| (key.to_string(), value.trim().to_string()))
                .collect();
            let mut expected = BTreeMap::from([
                ("ro_write", "denied"),
                ("rw_write", "ok"),
                ("uid", uid),
                ("pid1", "bash"),
                ("CapEff", capabilities),
                ("NoNewPrivs", "1"),
                ("host_path", "hidden"),
                ("dev_null", "ok"),
                ("dev_kvm", "hidden"),
                ("interfaces", "lo"),
            ]);
            if !matches!(identity, GuestIdentity::Caller) {
                // Root keeps exactly its requested bounding set; the caller
                // identity holds no capabilities in its nested namespace.
                expected.insert("CapBnd", capabilities);
            }
            for (key, value) in expected {
                anyhow::ensure!(
                    facts.get(key).map(String::as_str) == Some(value),
                    "{label}: expected {key}={value}, the guest reported {:?}",
                    facts.get(key)
                );
            }
            anyhow::ensure!(
                facts.get("pid").map(String::as_str) != Some("1"),
                "{label}: the command must not be the namespace's PID 1"
            );
            let owner = fs::metadata(writable.join("written"))?.uid();
            anyhow::ensure!(
                owner == host_uid,
                "{label}: a file the guest wrote is owned by {owner} on the host, not the caller"
            );
            anyhow::ensure!(
                fs::read_to_string(read_only.join("file"))? == "host\n",
                "{label}: the read-only bind changed on the host"
            );
        }

        // Teardown: killing `unshare` leaves no guest process behind. Every
        // process of the run carries a unique variable in its environment,
        // which is how the host finds them (as the caller's own processes,
        // their environment is readable).
        let marker = format!(
            "AH_GUEST_ROOT_TEARDOWN={}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        );
        let (marker_name, marker_value) = marker
            .split_once('=')
            .ok_or_else(|| anyhow::anyhow!("teardown marker without '='"))?;
        // The guest announces itself, then blocks reading the stdin pipe the
        // test never writes to (builtins only).
        let ready = writable.join("ready");
        let _ = fs::remove_file(&ready);
        let mut command = guest_root(GuestIdentity::Caller).command(&bash)?;
        command
            .args(["-c", ": > /rw/ready; read -r -t 300 _", "probe"])
            .env_clear()
            .env(marker_name, marker_value)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(File::create(temp.path().join("teardown.stderr"))?);
        writeln!(log, "\ncommand[teardown]={:?}", *command)?;
        let mut child = command.spawn()?;
        // Held open until the end: `Child::wait` closes a stdin it still owns,
        // and the guest's `read` would then return on EOF instead of being
        // killed.
        let _guest_stdin = child.stdin.take();
        // (pid, comm) of every process carrying the marker.
        let marked_processes = || -> Vec<(String, String)> {
            fs::read_dir("/proc")
                .into_iter()
                .flatten()
                .flatten()
                .filter(|entry| {
                    fs::read(entry.path().join("environ")).is_ok_and(|environ| {
                        environ
                            .split(|byte| *byte == 0)
                            .any(|variable| variable == marker.as_bytes())
                    })
                })
                .map(|entry| {
                    let comm = fs::read_to_string(entry.path().join("comm")).unwrap_or_default();
                    (
                        entry.file_name().to_string_lossy().into_owned(),
                        comm.trim().to_string(),
                    )
                })
                .collect()
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !ready.exists() {
            if std::time::Instant::now() > deadline || child.try_wait()?.is_some() {
                let _ = child.kill();
                let status = child.wait()?;
                anyhow::bail!(
                    "the guest's long-running process never started ({status}): {}",
                    fs::read_to_string(temp.path().join("teardown.stderr"))?
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let before = marked_processes();
        writeln!(log, "marked-processes-before-kill={before:?}")?;
        // `unshare`, the setup shell (PID 1), the nested `unshare` and the
        // command, which `setpriv` and the nested `unshare` exec into: at
        // least the harness's `unshare` and two guest processes.
        anyhow::ensure!(
            before.len() >= 3,
            "the host does not see the guest's processes by their marker: {before:?}"
        );
        child.kill()?;
        child.wait()?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let left = marked_processes();
            if left.is_empty() {
                break;
            }
            anyhow::ensure!(
                std::time::Instant::now() < deadline,
                "guest processes survived the harness: {left:?}"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        writeln!(log, "marked-processes-after-kill=[]")?;
        Ok(())
    });
}

#[cfg(target_os = "linux")]
fn configure_spoofed_boundary_functions(command: &mut Command) {
    for name in [
        "ah",
        "cat",
        "cd",
        "chmod",
        "cmp",
        "command",
        "findmnt",
        "git",
        "id",
        "install",
        "mktemp",
        "mv",
        "printf",
        "pwd",
        "read",
        "return",
        "rm",
        "sha256sum",
        "stat",
    ] {
        command.env(
            format!("BASH_FUNC_{name}%%"),
            format!("() {{ echo {name} >>\"${{AH_TEST_SPOOF_LOG:?}}\"; }}"),
        );
    }
}

#[cfg(target_os = "linux")]
fn verify_spoofed_boundary_functions_are_imported(log: &mut Vec<u8>) -> anyhow::Result<()> {
    const SPOOFED: [&str; 19] = [
        "ah",
        "cat",
        "cd",
        "chmod",
        "cmp",
        "command",
        "findmnt",
        "git",
        "id",
        "install",
        "mktemp",
        "mv",
        "printf",
        "pwd",
        "read",
        "return",
        "rm",
        "sha256sum",
        "stat",
    ];
    let mut probe = Command::new("bash");
    probe.args([
        "--noprofile",
        "--norc",
        "-c",
        "declare -F ah cat cd chmod cmp command findmnt git id install mktemp mv printf pwd read return rm sha256sum stat",
    ]);
    configure_spoofed_boundary_functions(&mut probe);
    probe.env("AH_TEST_SPOOF_LOG", "/dev/null");
    let output = probe.reliable_output()?;
    writeln!(
        log,
        "spoof-probe status={} stdout={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )?;
    anyhow::ensure!(output.status.success(), "exported-function probe failed");
    let stdout = String::from_utf8(output.stdout)?;
    for name in SPOOFED {
        anyhow::ensure!(
            stdout.lines().any(|line| line == name),
            "Bash did not import the hostile {name} fixture function: {stdout:?}"
        );
    }
    Ok(())
}

#[test]
fn provider_boundary_function_sanitizers_stay_synchronized() {
    run_logged_dependency_recipe_test("provider-boundary-function-sanitizers", |log| {
        let stage_root = repo_root().join("scripts/dev-vm/stages");
        let mut reference: Option<String> = None;
        for script_name in [
            "agent-harbor-stage-state.sh",
            "agent-harbor-linux-vm-bootstrap.sh",
            "agent-harbor-devcontainer-bootstrap.sh",
        ] {
            let script = fs::read_to_string(stage_root.join(script_name))?;
            anyhow::ensure!(
                script.starts_with("#!/usr/bin/env -S bash -p\n"),
                "{script_name} must enter privileged Bash through its production shebang"
            );
            let start = script
                .find("# Keep this bootstrap byte-for-byte synchronized")
                .ok_or_else(|| anyhow::anyhow!("{script_name} lost the sanitizer rationale"))?;
            let terminator = "ah_provider_sanitize_exported_functions \"$@\" || exit 1\n";
            let end = script[start..]
                .find(terminator)
                .map(|offset| start + offset + terminator.len())
                .ok_or_else(|| anyhow::anyhow!("{script_name} lost the sanitizer invocation"))?;
            let sanitizer = &script[start..end];
            writeln!(
                log,
                "script={script_name} sanitizer_bytes={}",
                sanitizer.len()
            )?;
            if let Some(reference) = &reference {
                anyhow::ensure!(
                    sanitizer == reference.as_str(),
                    "{script_name} provider-boundary sanitizer diverged from its peers"
                );
            } else {
                reference = Some(sanitizer.to_string());
            }
        }
        Ok(())
    });
}

/// Run a production Linux guest stage in a private mount namespace whose
/// checkout lives on the namespace's root filesystem. Host test temporary
/// directories are normally mounts themselves, so running there would not
/// exercise the accepted guest-root case.
#[cfg(target_os = "linux")]
fn run_bootstrap_in_guest_root(
    bootstrap: &Path,
    guest_home_fixture: &Path,
    results: &Path,
    source_root: &str,
    project_root: &str,
) -> anyhow::Result<std::process::Output> {
    run_bootstrap_in_guest_root_with_overrides(
        bootstrap,
        guest_home_fixture,
        results,
        source_root,
        project_root,
        &[],
    )
}

#[cfg(target_os = "linux")]
fn run_bootstrap_in_guest_root_with_overrides(
    bootstrap: &Path,
    guest_home_fixture: &Path,
    results: &Path,
    source_root: &str,
    project_root: &str,
    boundary_overrides: &[(&str, &Path)],
) -> anyhow::Result<std::process::Output> {
    let bash = executable_on_path("bash")?.canonicalize()?;
    let mut guest = GuestRoot::new(GuestIdentity::Caller);
    guest
        .ro_bind("/nix", "/nix")
        .proc("/proc")
        .dev("/dev")
        .dir("/tmp")
        .dir("/home")
        .dir("/home/agent")
        .dir("/provider")
        .dir("/results")
        .dir("/usr")
        .dir("/usr/local")
        .dir("/usr/local/bin");
    for system_root in ["/bin", "/usr", "/etc", "/run/current-system/sw"] {
        if system_root == "/usr" && !boundary_overrides.is_empty() {
            continue;
        }
        if Path::new(system_root).exists() {
            guest.ro_bind(system_root, system_root);
        }
    }
    for (name, executable) in boundary_overrides {
        guest.ro_bind(executable, format!("/usr/local/bin/{name}"));
    }
    guest
        .ro_bind(guest_home_fixture, "/fixture")
        .ro_bind(bootstrap, "/provider/bootstrap.sh")
        .bind(results, "/results");
    let mut command = guest.command(&bash)?;
    configure_spoofed_boundary_functions(&mut command);
    command
        .args([
            "-c",
            "cp -R /fixture/. /home/agent/; \"$1\" -p /provider/bootstrap.sh; status=$?; if test -x /home/agent/capture-state.sh; then \"$1\" -p /home/agent/capture-state.sh; fi; exit \"$status\"",
            "--",
        ])
        .arg(&bash)
        .env("HOME", "/home/agent")
        .env("AH_PROJECT_SOURCE_ROOT", source_root)
        .env("AH_PROJECT_BUILD_ROOT", project_root)
        .env("AH_PROJECT_DEPENDENCIES_PRIMED", "1")
        .env("AH_PROJECT_FROZEN_CHECKOUT_MATERIALIZED", "1")
        .env("AH_PROJECT_SOURCE_IS_EMBEDDED_CONTEXT", "0")
        .env("AH_BASE_FLAVOR", "ubuntu")
        .env("AH_TEST_CALL_LOG", "/results/calls.log")
        .env("AH_TEST_SPOOF_LOG", "/results/spoof.log")
        .env("BASH_ENV", "/home/agent/hostile-bash-env")
        .env("AH_HOST_AH_BINARY", "/home/agent/missing-host-ah")
        .env("CARGO_TARGET_DIR", "/home/agent/empty-target")
        .reliable_output()
        .map_err(Into::into)
}

#[cfg(target_os = "linux")]
fn run_bootstrap_beneath_non_root_mount(
    bootstrap: &Path,
    guest_home_fixture: &Path,
    results: &Path,
    mount_kind: &str,
) -> anyhow::Result<std::process::Output> {
    let bash = executable_on_path("bash")?.canonicalize()?;
    let mut guest = GuestRoot::new(GuestIdentity::Caller);
    guest
        .ro_bind("/nix", "/nix")
        .proc("/proc")
        .dev("/dev")
        .dir("/tmp")
        .dir("/mnt")
        .dir("/provider")
        .dir("/results");
    for system_root in ["/bin", "/usr", "/etc", "/run/current-system/sw"] {
        if Path::new(system_root).exists() {
            guest.ro_bind(system_root, system_root);
        }
    }
    let setup = match mount_kind {
        "bind" => {
            guest.bind(guest_home_fixture, "/mnt/host-share");
            "exec \"$1\" -p /provider/bootstrap.sh"
        }
        "tmpfs" => {
            guest.tmpfs("/mnt/guest-volume").ro_bind(guest_home_fixture, "/fixture");
            "cp -R /fixture/. /mnt/guest-volume/ && exec \"$1\" -p /provider/bootstrap.sh"
        }
        _ => anyhow::bail!("unknown mount fixture kind {mount_kind:?}"),
    };
    let project_root = match mount_kind {
        "bind" => "/mnt/host-share/project",
        "tmpfs" => "/mnt/guest-volume/project",
        _ => unreachable!(),
    };
    guest.ro_bind(bootstrap, "/provider/bootstrap.sh").bind(results, "/results");
    let mut command = guest.command(&bash)?;
    configure_spoofed_boundary_functions(&mut command);
    command
        .args(["-c", setup, "--"])
        .arg(&bash)
        .env("HOME", "/tmp/home")
        .env("AH_PROJECT_SOURCE_ROOT", project_root)
        .env("AH_PROJECT_BUILD_ROOT", project_root)
        .env("AH_PROJECT_DEPENDENCIES_PRIMED", "1")
        .env("AH_PROJECT_FROZEN_CHECKOUT_MATERIALIZED", "1")
        .env("AH_BASE_FLAVOR", "ubuntu")
        .env("AH_TEST_CALL_LOG", "/results/calls.log")
        .env("AH_TEST_SPOOF_LOG", "/results/spoof.log")
        .reliable_output()
        .map_err(Into::into)
}

/// Exercise a bind mount whose source and target share a device ID. GNU
/// `stat -c %m` reports only the containing filesystem in this layout, so this
/// fixture proves the finalizer consults the kernel mount table instead.
#[cfg(target_os = "linux")]
fn run_bootstrap_beneath_same_device_bind(
    bootstrap: &Path,
    guest_home_fixture: &Path,
    results: &Path,
) -> anyhow::Result<std::process::Output> {
    let bash = executable_on_path("bash")?.canonicalize()?;
    let mount = sandbox_visible_mount()?;
    let stat = executable_on_path("stat")?.canonicalize()?;
    let mut guest = GuestRoot::new(GuestIdentity::Root {
        capabilities: &["sys_admin"],
    });
    guest
        .ro_bind("/nix", "/nix")
        .proc("/proc")
        .dev("/dev")
        .dir("/tmp")
        .dir("/home")
        .tmpfs("/home")
        .dir("/provider")
        .dir("/results");
    for system_root in ["/bin", "/usr", "/etc", "/run/current-system/sw"] {
        if Path::new(system_root).exists() {
            guest.ro_bind(system_root, system_root);
        }
    }
    guest
        .ro_bind(guest_home_fixture, "/fixture")
        .ro_bind(bootstrap, "/provider/bootstrap.sh")
        .ro_bind(&stat, "/provider/stat")
        .bind(results, "/results");
    let mut command = guest.command(&bash)?;
    configure_spoofed_boundary_functions(&mut command);
    command
        .args([
            "-c",
            "mkdir -p /mnt/volume/source /mnt/volume/share; cp -R /fixture/. /mnt/volume/source/; \"$2\" --bind /mnt/volume/source /mnt/volume/share; /provider/stat -c '%d' /mnt/volume/source /mnt/volume/share > /results/device-ids; exec \"$1\" -p /provider/bootstrap.sh",
            "--",
        ])
        .arg(&bash)
        .arg(&mount)
        .env("HOME", "/tmp/home")
        .env("AH_PROJECT_SOURCE_ROOT", "/mnt/volume/share/project")
        .env("AH_PROJECT_BUILD_ROOT", "/mnt/volume/share/project")
        .env("AH_PROJECT_DEPENDENCIES_PRIMED", "1")
        .env("AH_PROJECT_FROZEN_CHECKOUT_MATERIALIZED", "1")
        .env("AH_BASE_FLAVOR", "ubuntu")
        .env("AH_TEST_CALL_LOG", "/results/calls.log")
        .env("AH_TEST_SPOOF_LOG", "/results/spoof.log")
        .reliable_output()
        .map_err(Into::into)
}

#[cfg(target_os = "linux")]
fn run_bootstrap_without_boundary_stat(
    bootstrap: &Path,
    project_fixture: &Path,
    results: &Path,
) -> anyhow::Result<std::process::Output> {
    let bash = executable_on_path("bash")?.canonicalize()?;
    let env = executable_on_path("env")?.canonicalize()?;
    let mut guest = GuestRoot::new(GuestIdentity::Caller);
    guest
        .ro_bind("/nix", "/nix")
        .tmpfs("/nix/var/nix/profiles")
        .proc("/proc")
        .dev("/dev");
    for directory in [
        "/tmp",
        "/home",
        "/home/agent",
        "/usr",
        "/usr/local",
        "/usr/local/sbin",
        "/usr/local/bin",
        "/usr/sbin",
        "/usr/bin",
        "/sbin",
        "/bin",
        "/run",
        "/run/current-system",
        "/run/current-system/sw",
        "/run/current-system/sw/bin",
        "/provider",
        "/results",
    ] {
        guest.dir(directory);
    }
    guest
        .ro_bind(project_fixture, "/home/agent/project")
        .ro_bind(bootstrap, "/provider/bootstrap.sh")
        .ro_bind(env, "/usr/bin/env")
        .bind(results, "/results");
    guest
        .command(&bash)?
        .arg("-p")
        .arg("/provider/bootstrap.sh")
        .env("HOME", "/home/agent")
        .env("AH_PROJECT_SOURCE_ROOT", "/home/agent/project")
        .env("AH_PROJECT_BUILD_ROOT", "/home/agent/project")
        .env("AH_PROJECT_DEPENDENCIES_PRIMED", "1")
        .env("AH_PROJECT_FROZEN_CHECKOUT_MATERIALIZED", "1")
        .env("AH_BASE_FLAVOR", "ubuntu")
        .env("AH_TEST_CALL_LOG", "/results/calls.log")
        .reliable_output()
        .map_err(Into::into)
}

#[cfg(target_os = "linux")]
fn run_stage_state_in_mount_namespace(
    guest_home_fixture: &Path,
    results: &Path,
    action: &str,
    mount_guest_home: bool,
) -> anyhow::Result<std::process::Output> {
    let bash = executable_on_path("bash")?.canonicalize()?;
    let original_path = std::env::var("PATH").unwrap_or_default();
    let mut guest = GuestRoot::new(GuestIdentity::Caller);
    guest
        .ro_bind("/nix", "/nix")
        .proc("/proc")
        .dev("/dev")
        .dir("/tmp")
        .dir("/home")
        .dir("/home/agent")
        .dir("/results");
    for system_root in ["/bin", "/usr", "/etc", "/run/current-system/sw"] {
        if Path::new(system_root).exists() {
            guest.ro_bind(system_root, system_root);
        }
    }
    let setup = if mount_guest_home {
        guest.bind(guest_home_fixture, "/home/agent");
        "exec \"$1\" -p /home/agent/actions/check.sh \"$2\""
    } else {
        guest.ro_bind(guest_home_fixture, "/fixture");
        "cp -R /fixture/. /home/agent/ && exec \"$1\" -p /home/agent/actions/check.sh \"$2\""
    };
    guest.bind(results, "/results");
    let mut command = guest.command(&bash)?;
    configure_spoofed_boundary_functions(&mut command);
    command
        .args(["-c", setup, "--"])
        .arg(&bash)
        .arg(action)
        .env("HOME", "/home/agent")
        .env("PATH", format!("/home/agent/.local/bin:{original_path}"))
        .env("AH_PROJECT_SOURCE_ROOT", "/home/agent/project")
        .env("AH_PROJECT_BUILD_ROOT", "/home/agent/project")
        .env("AH_RECIPE_STAGE_MARKER_ROOT", "/results/stage-markers")
        .env(
            "AH_RECIPE_STAGE_NAME",
            "agent-harbor-devcontainer-bootstrap",
        )
        .env("AH_RECIPE_STAGE_DEFINITION_SHA256", "f".repeat(64))
        .env("AH_PROJECT_DEPENDENCIES_PRIMED", "1")
        .env("AH_PROJECT_FROZEN_CHECKOUT_MATERIALIZED", "1")
        .env("AH_TEST_SPOOF_LOG", "/results/spoof.log")
        .reliable_output()
        .map_err(Into::into)
}

#[cfg(target_os = "linux")]
fn run_stage_state_beneath_same_device_bind(
    guest_home_fixture: &Path,
    results: &Path,
    action: &str,
) -> anyhow::Result<std::process::Output> {
    let bash = executable_on_path("bash")?.canonicalize()?;
    let mount = sandbox_visible_mount()?;
    let stat = executable_on_path("stat")?.canonicalize()?;
    let mut guest = GuestRoot::new(GuestIdentity::Root {
        capabilities: &["sys_admin"],
    });
    guest
        .ro_bind("/nix", "/nix")
        .proc("/proc")
        .dev("/dev")
        .dir("/tmp")
        .dir("/mnt")
        .tmpfs("/mnt/volume")
        .dir("/provider")
        .dir("/results");
    for system_root in ["/bin", "/usr", "/etc", "/run/current-system/sw"] {
        if Path::new(system_root).exists() {
            guest.ro_bind(system_root, system_root);
        }
    }
    guest
        .ro_bind(guest_home_fixture, "/fixture")
        .bind(results, "/results")
        .ro_bind(&stat, "/provider/stat");
    let mut command = guest.command(&bash)?;
    configure_spoofed_boundary_functions(&mut command);
    command
        .args([
            "-c",
            "mkdir -p /home/source /home/agent; cp -R /fixture/. /home/source/; \"$2\" --bind /home/source /home/agent; /provider/stat -c '%d' /home/source /home/agent > /results/stage-device-ids; exec \"$1\" -p /home/agent/actions/check.sh \"$3\"",
            "--",
        ])
        .arg(&bash)
        .arg(&mount)
        .arg(action)
        .env("HOME", "/home/agent")
        .env(
            "PATH",
            "/home/agent/.local/bin:/run/current-system/sw/bin:/usr/bin:/bin",
        )
        .env("AH_PROJECT_SOURCE_ROOT", "/home/agent/project")
        .env("AH_PROJECT_BUILD_ROOT", "/home/agent/project")
        .env("AH_RECIPE_STAGE_MARKER_ROOT", "/results/stage-markers")
        .env(
            "AH_RECIPE_STAGE_NAME",
            "agent-harbor-devcontainer-bootstrap",
        )
        .env("AH_RECIPE_STAGE_DEFINITION_SHA256", "f".repeat(64))
        .env("AH_PROJECT_DEPENDENCIES_PRIMED", "1")
        .env("AH_PROJECT_FROZEN_CHECKOUT_MATERIALIZED", "1")
        .env("AH_TEST_SPOOF_LOG", "/results/spoof.log")
        .reliable_output()
        .map_err(Into::into)
}

#[test]
fn dependency_first_linux_vm_bootstrap_uses_the_materialized_checkout() {
    run_logged_dependency_recipe_test("dependency-first-vm-materialized-checkout", |log| {
        let temp = tempfile::tempdir()?;
        let bounded_source = temp.path().join("bounded-source");
        let project = temp.path().join("project");
        let home = temp.path().join("home");
        let calls = temp.path().join("calls.log");
        fs::create_dir_all(bounded_source.join("scripts/dev-vm/stages"))?;
        fs::create_dir_all(project.join(".git"))?;
        fs::create_dir_all(project.join("platform/.git"))?;
        fs::create_dir_all(home.join(".local/bin"))?;
        fs::write(
            bounded_source.join("scripts/dev-vm/stages/agent-harbor-project-common.sh"),
            br#"ah_project_verify_source_root() {
  printf 'verify:%s\n' "$1" >>"$AH_TEST_CALL_LOG"
  test "$1" = "$AH_PROJECT_BUILD_ROOT"
  test -d "$1/.git"
}
ah_project_checkout_from_source() {
  printf 'checkout:%s:%s\n' "$1" "$2" >>"$AH_TEST_CALL_LOG"
  return 97
}
ah_project_install_agentharborfs_interpose_shim() { :; }
"#,
        )?;
        fs::write(
            project.join(".ah-layer3-dependencies-primed"),
            b"ah-layer3-dependencies/v1\n",
        )?;
        let fake_ah = home.join(".local/bin/ah");
        fs::write(&fake_ah, b"#!/bin/sh\nprintf 'ah 0.0-test\\n'\n")?;
        let mut permissions = fs::metadata(&fake_ah)?.permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&fake_ah, permissions)?;

        let bootstrap =
            repo_root().join("scripts/dev-vm/stages/agent-harbor-linux-vm-bootstrap.sh");
        let original_path = std::env::var("PATH").unwrap_or_default();
        let output = Command::new("bash")
            .arg("-p")
            .arg(&bootstrap)
            .env("HOME", &home)
            .env("PATH", original_path)
            .env("AH_PROJECT_SOURCE_ROOT", &bounded_source)
            .env("AH_PROJECT_BUILD_ROOT", &project)
            .env("AH_PROJECT_DEPENDENCIES_PRIMED", "1")
            .env("AH_BASE_FLAVOR", "ubuntu")
            .env("AH_TEST_CALL_LOG", &calls)
            .env("AH_HOST_AH_BINARY", temp.path().join("missing-host-ah"))
            .env("CARGO_TARGET_DIR", temp.path().join("empty-target"))
            .reliable_output()?;
        writeln!(
            log,
            "status={}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )?;
        anyhow::ensure!(
            output.status.success(),
            "dependency-first Linux VM bootstrap failed after carrier materialization"
        );
        let calls = fs::read_to_string(&calls)?;
        writeln!(log, "calls:\n{calls}")?;
        anyhow::ensure!(
            calls == format!("verify:{}\n", project.display()),
            "bootstrap reread the bounded source mount instead of using the frozen checkout: {calls:?}"
        );
        Ok(())
    });
}

#[cfg(target_os = "linux")]
#[test]
fn dependency_first_finalizers_accept_only_the_materialized_frozen_checkout_in_place() {
    run_logged_dependency_recipe_test("dependency-first-finalizer-frozen-checkout", |log| {
        verify_spoofed_boundary_functions_are_imported(log)?;
        let bash = executable_on_path("bash")?.canonicalize()?;
        for canonical_alias in [false, true] {
            for (label, script_name) in [
                ("linux-vm", "agent-harbor-linux-vm-bootstrap.sh"),
                ("devcontainer", "agent-harbor-devcontainer-bootstrap.sh"),
            ] {
                let temp = tempfile::tempdir()?;
                let guest_home = temp.path().join("guest-home");
                let project = guest_home.join("project");
                let results = temp.path().join("results");
                fs::create_dir_all(project.join("scripts/dev-vm/stages"))?;
                fs::create_dir_all(project.join(".git"))?;
                fs::create_dir_all(project.join("platform/.git"))?;
                fs::create_dir_all(guest_home.join(".local/bin"))?;
                fs::create_dir_all(&results)?;
                fs::write(
                    project.join("scripts/dev-vm/stages/agent-harbor-project-common.sh"),
                    br#"ah_project_verify_source_root() {
  printf 'verify:%s\n' "$1" >>"$AH_TEST_CALL_LOG"
  test "$1" = "$AH_PROJECT_BUILD_ROOT"
  test -d "$1/.git"
}
ah_project_checkout_from_source() {
  printf 'checkout:%s:%s\n' "$1" "$2" >>"$AH_TEST_CALL_LOG"
  return 97
}
ah_project_install_agentharborfs_interpose_shim() { :; }
ah_project_can_sudo() { return 1; }
"#,
                )?;
                fs::write(
                    project.join(".ah-layer3-dependencies-primed"),
                    b"ah-layer3-dependencies/v1\n",
                )?;
                let materialized_marker = project.join(".ah-layer3-checkout-materialized");
                fs::write(
                    &materialized_marker,
                    format!("ah-layer3-checkout-materialized/v1\n{}\n", "a".repeat(64)),
                )?;
                fs::set_permissions(&materialized_marker, fs::Permissions::from_mode(0o600))?;
                fs::write(
                    guest_home.join("hostile-bash-env"),
                    b"echo bash-env >>\"${AH_TEST_SPOOF_LOG:?}\"\n",
                )?;
                if canonical_alias {
                    std::os::unix::fs::symlink("/home/agent/project", guest_home.join("source"))?;
                }

                let fake_ah = guest_home.join(".local/bin/ah");
                fs::write(
                    &fake_ah,
                    format!("#!{}\nprintf 'ah 0.0-test\\n'\n", bash.display()),
                )?;
                fs::set_permissions(&fake_ah, fs::Permissions::from_mode(0o755))?;

                let bootstrap = repo_root().join("scripts/dev-vm/stages").join(script_name);
                let source_root = if canonical_alias {
                    "/home/agent/source"
                } else {
                    "/home/agent/project"
                };
                let output = run_bootstrap_in_guest_root(
                    &bootstrap,
                    &guest_home,
                    &results,
                    source_root,
                    "/home/agent/project",
                )?;
                writeln!(
                    log,
                    "case={label} canonical_alias={canonical_alias} status={}\nstdout:\n{}\nstderr:\n{}",
                    output.status,
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                )?;
                anyhow::ensure!(
                    output.status.success(),
                    "{label} finalizer rejected a provider-materialized guest-root checkout (alias={canonical_alias})"
                );
                anyhow::ensure!(
                    !results.join("spoof.log").exists(),
                    "{label} finalizer invoked an inherited hostile Bash function"
                );
                let calls = fs::read_to_string(results.join("calls.log"))?;
                anyhow::ensure!(
                    calls == "verify:/home/agent/project\n",
                    "{label} finalizer refreshed its source in place instead of verifying the frozen checkout: {calls:?}"
                );
            }
        }
        Ok(())
    });
}

#[cfg(target_os = "linux")]
#[test]
fn dependency_first_finalizers_preserve_exact_carrier_git_state_and_platform_submodule() {
    run_logged_dependency_recipe_test("dependency-first-finalizer-exact-git-state", |log| {
        let temp = tempfile::tempdir()?;
        let guest_home = temp.path().join("guest-home");
        let project = guest_home.join("project");
        let platform_source = temp.path().join("platform-source");
        fs::create_dir_all(&platform_source)?;
        fs::create_dir_all(project.join("scripts/dev-vm/stages"))?;
        fs::create_dir_all(guest_home.join(".local/bin"))?;

        run_dependency_fixture_git(&platform_source, &["init"], log)?;
        fs::write(platform_source.join("platform.txt"), b"platform base\n")?;
        run_dependency_fixture_git(&platform_source, &["add", "--all"], log)?;
        run_dependency_fixture_git(
            &platform_source,
            &[
                "-c",
                "user.name=Agent Harbor Tests",
                "-c",
                "user.email=tests@agent-harbor.local",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-m",
                "platform base",
            ],
            log,
        )?;

        run_dependency_fixture_git(&project, &["init"], log)?;
        fs::write(project.join("tracked.txt"), b"root base\n")?;
        fs::write(
            project.join("scripts/dev-vm/stages/agent-harbor-project-common.sh"),
            br#"ah_project_verify_source_root() {
  printf 'verify:%s\n' "$1" >>"$AH_TEST_CALL_LOG"
  git -C "$1" rev-parse --is-inside-work-tree >/dev/null
}
ah_project_checkout_from_source() {
  printf 'checkout:%s:%s\n' "$1" "$2" >>"$AH_TEST_CALL_LOG"
  return 97
}
ah_project_install_agentharborfs_interpose_shim() { :; }
ah_project_can_sudo() { return 1; }
"#,
        )?;
        run_dependency_fixture_git(
            &project,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                platform_source
                    .to_str()
                    .ok_or_else(|| anyhow::anyhow!("platform fixture path is not UTF-8"))?,
                "platform",
            ],
            log,
        )?;
        run_dependency_fixture_git(&project, &["add", "--all"], log)?;
        run_dependency_fixture_git(
            &project,
            &[
                "-c",
                "user.name=Agent Harbor Tests",
                "-c",
                "user.email=tests@agent-harbor.local",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-m",
                "root base",
            ],
            log,
        )?;

        fs::write(project.join("tracked.txt"), b"root staged\n")?;
        run_dependency_fixture_git(&project, &["add", "tracked.txt"], log)?;
        fs::write(project.join("tracked.txt"), b"root unstaged\n")?;
        fs::write(project.join("platform/platform.txt"), b"platform staged\n")?;
        run_dependency_fixture_git(&project.join("platform"), &["add", "platform.txt"], log)?;
        fs::write(
            project.join("platform/platform.txt"),
            b"platform unstaged\n",
        )?;

        fs::write(
            project.join(".ah-layer3-dependencies-primed"),
            b"ah-layer3-dependencies/v1\n",
        )?;
        let marker = project.join(".ah-layer3-checkout-materialized");
        let marker_contents = format!("ah-layer3-checkout-materialized/v1\n{}\n", "e".repeat(64));
        fs::write(&marker, &marker_contents)?;
        fs::set_permissions(&marker, fs::Permissions::from_mode(0o600))?;
        let fake_ah = guest_home.join(".local/bin/ah");
        fs::write(&fake_ah, b"#!/bin/sh\nprintf 'ah 0.0-test\\n'\n")?;
        fs::set_permissions(&fake_ah, fs::Permissions::from_mode(0o755))?;
        let capture = guest_home.join("capture-state.sh");
        fs::write(
            &capture,
            br#"#!/usr/bin/env bash
set -euo pipefail
git -C /home/agent/project diff --cached --binary --no-ext-diff > /results/root.cached
git -C /home/agent/project diff --binary --no-ext-diff > /results/root.unstaged
git -C /home/agent/project status --porcelain=v2 -z --untracked-files=no > /results/root.status
git -C /home/agent/project/platform diff --cached --binary --no-ext-diff > /results/platform.cached
git -C /home/agent/project/platform diff --binary --no-ext-diff > /results/platform.unstaged
git -C /home/agent/project/platform status --porcelain=v2 -z --untracked-files=no > /results/platform.status
git -C /home/agent/project rev-parse HEAD:platform > /results/platform.gitlink
git -C /home/agent/project/platform rev-parse HEAD > /results/platform.head
test -e /home/agent/project/platform/.git
"#,
        )?;
        fs::set_permissions(&capture, fs::Permissions::from_mode(0o755))?;

        let expected = [
            (
                "root.cached",
                dependency_fixture_git_bytes(
                    &project,
                    &["diff", "--cached", "--binary", "--no-ext-diff"],
                    log,
                )?,
            ),
            (
                "root.unstaged",
                dependency_fixture_git_bytes(
                    &project,
                    &["diff", "--binary", "--no-ext-diff"],
                    log,
                )?,
            ),
            (
                "root.status",
                dependency_fixture_git_bytes(
                    &project,
                    &["status", "--porcelain=v2", "-z", "--untracked-files=no"],
                    log,
                )?,
            ),
            (
                "platform.cached",
                dependency_fixture_git_bytes(
                    &project.join("platform"),
                    &["diff", "--cached", "--binary", "--no-ext-diff"],
                    log,
                )?,
            ),
            (
                "platform.unstaged",
                dependency_fixture_git_bytes(
                    &project.join("platform"),
                    &["diff", "--binary", "--no-ext-diff"],
                    log,
                )?,
            ),
            (
                "platform.status",
                dependency_fixture_git_bytes(
                    &project.join("platform"),
                    &["status", "--porcelain=v2", "-z", "--untracked-files=no"],
                    log,
                )?,
            ),
            (
                "platform.gitlink",
                dependency_fixture_git_bytes(&project, &["rev-parse", "HEAD:platform"], log)?,
            ),
            (
                "platform.head",
                dependency_fixture_git_bytes(
                    &project.join("platform"),
                    &["rev-parse", "HEAD"],
                    log,
                )?,
            ),
        ];

        for (label, script_name) in [
            ("linux-vm", "agent-harbor-linux-vm-bootstrap.sh"),
            ("devcontainer", "agent-harbor-devcontainer-bootstrap.sh"),
        ] {
            let results = temp.path().join(format!("results-{label}"));
            fs::create_dir(&results)?;
            let bootstrap = repo_root().join("scripts/dev-vm/stages").join(script_name);
            let output = run_bootstrap_in_guest_root(
                &bootstrap,
                &guest_home,
                &results,
                "/home/agent/project",
                "/home/agent/project",
            )?;
            writeln!(
                log,
                "finalizer={label} status={}\nstdout:\n{}\nstderr:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )?;
            anyhow::ensure!(output.status.success(), "{label} finalizer failed");
            anyhow::ensure!(
                fs::read_to_string(results.join("calls.log"))? == "verify:/home/agent/project\n",
                "{label} finalizer attempted an in-place checkout refresh"
            );
            for (name, expected_bytes) in &expected {
                let actual = fs::read(results.join(name))?;
                anyhow::ensure!(
                    &actual == expected_bytes,
                    "{label} changed exact carrier Git state {name}: expected {} bytes, got {}",
                    expected_bytes.len(),
                    actual.len()
                );
            }
        }
        Ok(())
    });
}

fn run_equal_root_rejection_cases(log: &mut Vec<u8>, cases: &[&str]) -> anyhow::Result<()> {
    for (label, script_name) in [
        ("linux-vm", "agent-harbor-linux-vm-bootstrap.sh"),
        ("devcontainer", "agent-harbor-devcontainer-bootstrap.sh"),
    ] {
        for &case in cases {
            let temp = tempfile::tempdir()?;
            let project = temp.path().join("project");
            let source_alias = temp.path().join("source-alias");
            let home = temp.path().join("home");
            let sourced = temp.path().join("common-sourced");
            fs::create_dir_all(project.join("scripts/dev-vm/stages"))?;
            fs::create_dir_all(project.join(".git"))?;
            fs::create_dir_all(project.join("platform/.git"))?;
            fs::create_dir_all(home.join(".local/bin"))?;
            fs::write(
                project.join("scripts/dev-vm/stages/agent-harbor-project-common.sh"),
                format!("touch '{}'\n", sourced.display()),
            )?;
            if case == "canonical-alias" {
                std::os::unix::fs::symlink(&project, &source_alias)?;
            }

            let mut command = Command::new("bash");
            command
                .arg("-p")
                .arg(repo_root().join("scripts/dev-vm/stages").join(script_name))
                .env("HOME", &home)
                .env(
                    "AH_PROJECT_SOURCE_ROOT",
                    if case == "canonical-alias" {
                        &source_alias
                    } else {
                        &project
                    },
                )
                .env("AH_PROJECT_BUILD_ROOT", &project)
                .env("AH_BASE_FLAVOR", "ubuntu");
            #[cfg(target_os = "linux")]
            if !matches!(case, "ordinary" | "canonical-alias") {
                configure_spoofed_boundary_functions(&mut command);
                command.env("AH_TEST_SPOOF_LOG", temp.path().join("spoof.log"));
            }
            if !matches!(case, "ordinary" | "canonical-alias") {
                fs::write(
                    project.join(".ah-layer3-dependencies-primed"),
                    b"ah-layer3-dependencies/v1\n",
                )?;
                command
                    .env("AH_PROJECT_DEPENDENCIES_PRIMED", "1")
                    .env("AH_PROJECT_FROZEN_CHECKOUT_MATERIALIZED", "1");
            }
            if case.starts_with("marker-") {
                let marker = project.join(".ah-layer3-checkout-materialized");
                let valid = format!("ah-layer3-checkout-materialized/v1\n{}\n", "b".repeat(64));
                match case {
                    "marker-symlink" => {
                        let target = temp.path().join("outside-marker");
                        fs::write(&target, &valid)?;
                        std::os::unix::fs::symlink(target, &marker)?;
                    }
                    "marker-directory" => fs::create_dir(&marker)?,
                    "marker-mode" => {
                        fs::write(&marker, &valid)?;
                        fs::set_permissions(&marker, fs::Permissions::from_mode(0o644))?;
                    }
                    "marker-missing-newline" => {
                        fs::write(&marker, valid.trim_end_matches('\n'))?;
                        fs::set_permissions(&marker, fs::Permissions::from_mode(0o600))?;
                    }
                    "marker-extra-line" => {
                        fs::write(&marker, format!("{valid}extra\n"))?;
                        fs::set_permissions(&marker, fs::Permissions::from_mode(0o600))?;
                    }
                    "marker-uppercase" => {
                        fs::write(
                            &marker,
                            format!("ah-layer3-checkout-materialized/v1\n{}\n", "B".repeat(64)),
                        )?;
                        fs::set_permissions(&marker, fs::Permissions::from_mode(0o600))?;
                    }
                    "marker-hardlink" => {
                        fs::write(&marker, &valid)?;
                        fs::set_permissions(&marker, fs::Permissions::from_mode(0o600))?;
                        fs::hard_link(&marker, temp.path().join("marker-alias"))?;
                    }
                    _ => unreachable!(),
                }
            }

            let output = command.reliable_output()?;
            let stderr = String::from_utf8_lossy(&output.stderr);
            writeln!(
                log,
                "finalizer={label} case={case} status={}\nstdout:\n{}\nstderr:\n{stderr}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
            )?;
            anyhow::ensure!(
                output.status.code() == Some(2),
                "{label} {case} equality returned {} instead of status 2",
                output.status
            );
            anyhow::ensure!(
                stderr.contains("project build root may equal the source root only"),
                "{label} {case} equality did not emit the isolation diagnostic: {stderr}"
            );
            let expected_reason = match case {
                "ordinary" | "canonical-alias" => {
                    "dependency-first Layer-4 checkout flags are absent"
                }
                "unmaterialized" => "frozen-checkout materialization marker is missing or unsafe",
                "marker-symlink" | "marker-directory" => {
                    "frozen-checkout materialization marker is missing or unsafe"
                }
                "marker-mode"
                | "marker-missing-newline"
                | "marker-extra-line"
                | "marker-hardlink" => {
                    "frozen-checkout materialization marker owner, mode, size, or link count is unsafe"
                }
                "marker-uppercase" => "frozen-checkout materialization marker is invalid",
                _ => unreachable!(),
            };
            anyhow::ensure!(
                stderr.contains(expected_reason),
                "{label} {case} equality reported the wrong reason: {stderr}"
            );
            anyhow::ensure!(
                !sourced.exists(),
                "{label} {case} equality sourced project-controlled bootstrap code before rejecting the root"
            );
            #[cfg(target_os = "linux")]
            anyhow::ensure!(
                !temp.path().join("spoof.log").exists(),
                "{label} {case} equality invoked an inherited hostile Bash function"
            );
        }
    }
    Ok(())
}

#[test]
fn dependency_first_finalizers_reject_default_equal_source_and_build_roots() {
    run_logged_dependency_recipe_test("dependency-first-finalizer-default-isolation", |log| {
        run_equal_root_rejection_cases(log, &["ordinary", "canonical-alias"])
    });
}

#[test]
fn devcontainer_finalizer_accepts_explicit_in_place_without_provider_materialization() {
    run_logged_dependency_recipe_test("devcontainer-finalizer-explicit-in-place", |log| {
        let temp = tempfile::tempdir()?;
        let project = temp.path().join("project");
        let home = temp.path().join("home");
        fs::create_dir_all(project.join("scripts/dev-vm/stages"))?;
        fs::create_dir_all(project.join(".git"))?;
        fs::create_dir_all(project.join("platform/.git"))?;
        fs::create_dir_all(home.join(".local/bin"))?;
        fs::write(
            project.join("scripts/dev-vm/stages/agent-harbor-project-common.sh"),
            br#"ah_project_checkout_from_source() {
  printf 'checkout:%s:%s:%s\n' "$1" "$2" "$3" >>"$AH_TEST_CALL_LOG"
}
ah_project_install_agentharborfs_interpose_shim() { :; }
ah_project_can_sudo() { return 1; }
"#,
        )?;
        let fake_ah = home.join(".local/bin/ah");
        fs::write(&fake_ah, b"#!/bin/sh\nprintf 'ah 0.0-test\\n'\n")?;
        fs::set_permissions(&fake_ah, fs::Permissions::from_mode(0o755))?;

        let bootstrap =
            repo_root().join("scripts/dev-vm/stages/agent-harbor-devcontainer-bootstrap.sh");
        for dependencies_primed in [false, true] {
            let case = if dependencies_primed {
                "primed"
            } else {
                "unprimed"
            };
            let calls = temp.path().join(format!("calls-{case}.log"));
            if dependencies_primed {
                fs::write(
                    project.join(".ah-layer3-dependencies-primed"),
                    b"ah-layer3-dependencies/v1\n",
                )?;
            }
            let mut command = Command::new("bash");
            command
                .arg("-p")
                .arg(&bootstrap)
                .env("HOME", &home)
                .env("AH_PROJECT_SOURCE_ROOT", &project)
                .env("AH_PROJECT_BUILD_ROOT", &project)
                .env("AH_WORKSPACE_ISOLATION_MODE", "in-place")
                .env("AH_BASE_FLAVOR", "ubuntu")
                .env("AH_TEST_CALL_LOG", &calls)
                .env("AH_HOST_AH_BINARY", temp.path().join("missing-host-ah"))
                .env("CARGO_TARGET_DIR", temp.path().join("empty-target"));
            if dependencies_primed {
                command.env("AH_PROJECT_DEPENDENCIES_PRIMED", "1");
            }
            let output = command.reliable_output()?;
            writeln!(
                log,
                "case={case} status={}\nstdout:\n{}\nstderr:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )?;
            anyhow::ensure!(
                output.status.success(),
                "explicit devcontainer in-place mode was rejected for the {case} case"
            );
            anyhow::ensure!(
                fs::read_to_string(&calls)? == format!("checkout:{0}:{0}:1\n", project.display()),
                "explicit {case} in-place mode did not use the normal checkout path"
            );
        }
        anyhow::ensure!(
            !project.join(".ah-layer3-checkout-materialized").exists(),
            "explicit in-place mode created or required a provider marker"
        );
        Ok(())
    });
}

#[cfg(target_os = "linux")]
#[test]
fn dependency_first_finalizers_reject_tampered_materialization_markers() {
    run_logged_dependency_recipe_test("dependency-first-finalizer-marker-tampering", |log| {
        verify_spoofed_boundary_functions_are_imported(log)?;
        run_equal_root_rejection_cases(
            log,
            &[
                "unmaterialized",
                "marker-symlink",
                "marker-directory",
                "marker-mode",
                "marker-missing-newline",
                "marker-extra-line",
                "marker-uppercase",
                "marker-hardlink",
            ],
        )
    });
}

#[cfg(target_os = "linux")]
#[test]
fn dependency_first_finalizers_reject_nested_mounts_and_unavailable_inspection() {
    run_logged_dependency_recipe_test("dependency-first-finalizer-mount-boundary", |log| {
        for (label, script_name) in [
            ("linux-vm", "agent-harbor-linux-vm-bootstrap.sh"),
            ("devcontainer", "agent-harbor-devcontainer-bootstrap.sh"),
        ] {
            let temp = tempfile::tempdir()?;
            let guest_home = temp.path().join("guest-home");
            let project = guest_home.join("project");
            let results = temp.path().join("results");
            fs::create_dir_all(project.join("scripts/dev-vm/stages"))?;
            fs::create_dir_all(project.join(".git"))?;
            fs::create_dir_all(project.join("platform/.git"))?;
            fs::create_dir_all(&results)?;
            fs::write(
                project.join("scripts/dev-vm/stages/agent-harbor-project-common.sh"),
                b"touch \"$AH_TEST_CALL_LOG\"\n",
            )?;
            fs::write(
                project.join(".ah-layer3-dependencies-primed"),
                b"ah-layer3-dependencies/v1\n",
            )?;
            let marker = project.join(".ah-layer3-checkout-materialized");
            fs::write(
                &marker,
                format!("ah-layer3-checkout-materialized/v1\n{}\n", "d".repeat(64)),
            )?;
            fs::set_permissions(&marker, fs::Permissions::from_mode(0o600))?;
            let bootstrap = repo_root().join("scripts/dev-vm/stages").join(script_name);

            for mount_kind in ["bind", "tmpfs"] {
                let calls = results.join("calls.log");
                if calls.exists() {
                    fs::remove_file(&calls)?;
                }
                let output = run_bootstrap_beneath_non_root_mount(
                    &bootstrap,
                    &guest_home,
                    &results,
                    mount_kind,
                )?;
                let stderr = String::from_utf8_lossy(&output.stderr);
                writeln!(
                    log,
                    "finalizer={label} mount={mount_kind} status={}\nstdout:\n{}\nstderr:\n{stderr}",
                    output.status,
                    String::from_utf8_lossy(&output.stdout),
                )?;
                anyhow::ensure!(
                    output.status.code() == Some(2)
                        && stderr.contains("is on a non-root mounted filesystem at"),
                    "{label} accepted a checkout nested below a {mount_kind} mount: {stderr}"
                );
                anyhow::ensure!(
                    !calls.exists(),
                    "{label} sourced project code before rejecting the {mount_kind} boundary"
                );
            }

            let calls = results.join("calls.log");
            if calls.exists() {
                fs::remove_file(&calls)?;
            }
            let output = run_bootstrap_beneath_same_device_bind(&bootstrap, &guest_home, &results)?;
            let stderr = String::from_utf8_lossy(&output.stderr);
            writeln!(
                log,
                "finalizer={label} mount=same-device-bind status={}\nstdout:\n{}\nstderr:\n{stderr}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
            )?;
            let device_ids = fs::read_to_string(results.join("device-ids"))?;
            let device_ids = device_ids.lines().collect::<Vec<_>>();
            anyhow::ensure!(
                device_ids.len() == 2 && device_ids[0] == device_ids[1],
                "same-device bind fixture unexpectedly crossed filesystems"
            );
            anyhow::ensure!(
                output.status.code() == Some(2)
                    && stderr.contains("is on a non-root mounted filesystem at"),
                "{label} accepted a checkout nested below a same-device bind: {stderr}"
            );
            anyhow::ensure!(
                !calls.exists(),
                "{label} sourced project code before rejecting the same-device bind boundary"
            );

            let unavailable_results = temp.path().join("unavailable-results");
            fs::create_dir(&unavailable_results)?;
            let output =
                run_bootstrap_without_boundary_stat(&bootstrap, &project, &unavailable_results)?;
            let stderr = String::from_utf8_lossy(&output.stderr);
            writeln!(
                log,
                "finalizer={label} mount=uninspectable status={}\nstdout:\n{}\nstderr:\n{stderr}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
            )?;
            anyhow::ensure!(
                output.status.code() == Some(2)
                    && stderr.contains("trusted mount-boundary inspection tooling is unavailable"),
                "{label} did not fail closed without trusted stat: {stderr}"
            );
            anyhow::ensure!(
                !unavailable_results.join("calls.log").exists(),
                "{label} sourced project code before rejecting unavailable inspection"
            );
        }
        Ok(())
    });
}

#[cfg(target_os = "linux")]
#[test]
fn dependency_first_finalizers_reject_foreign_owned_checkout_marker() {
    run_logged_dependency_recipe_test("dependency-first-finalizer-marker-owner", |log| {
        let unshare = executable_on_path("unshare")?;
        let bash = executable_on_path("bash")?.canonicalize()?;
        for (label, script_name) in [
            ("linux-vm", "agent-harbor-linux-vm-bootstrap.sh"),
            ("devcontainer", "agent-harbor-devcontainer-bootstrap.sh"),
        ] {
            let temp = tempfile::tempdir()?;
            let project = temp.path().join("project");
            let home = temp.path().join("home");
            let sourced = temp.path().join("common-sourced");
            fs::create_dir_all(project.join("scripts/dev-vm/stages"))?;
            fs::create_dir_all(project.join(".git"))?;
            fs::create_dir_all(project.join("platform/.git"))?;
            fs::create_dir_all(&home)?;
            fs::write(
                project.join("scripts/dev-vm/stages/agent-harbor-project-common.sh"),
                format!("touch '{}'\n", sourced.display()),
            )?;
            fs::write(
                project.join(".ah-layer3-dependencies-primed"),
                b"ah-layer3-dependencies/v1\n",
            )?;
            let marker = project.join(".ah-layer3-checkout-materialized");
            fs::write(
                &marker,
                format!("ah-layer3-checkout-materialized/v1\n{}\n", "f".repeat(64)),
            )?;
            fs::set_permissions(&marker, fs::Permissions::from_mode(0o600))?;

            let bootstrap = repo_root().join("scripts/dev-vm/stages").join(script_name);
            let output = Command::new(&unshare)
                .args(["--user", "--map-auto", "--map-root-user"])
                .arg(&bash)
                .args(["-c", "chown 1 \"$1\" && exec \"$2\" -p \"$3\"", "--"])
                .arg(&marker)
                .arg(&bash)
                .arg(&bootstrap)
                .env("HOME", &home)
                .env("AH_PROJECT_SOURCE_ROOT", &project)
                .env("AH_PROJECT_BUILD_ROOT", &project)
                .env("AH_PROJECT_DEPENDENCIES_PRIMED", "1")
                .env("AH_PROJECT_FROZEN_CHECKOUT_MATERIALIZED", "1")
                .env("AH_BASE_FLAVOR", "ubuntu")
                .reliable_output()?;
            let stderr = String::from_utf8_lossy(&output.stderr);
            writeln!(
                log,
                "finalizer={label} status={}\nstdout:\n{}\nstderr:\n{stderr}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
            )?;
            anyhow::ensure!(
                output.status.code() == Some(2)
                    && stderr.contains(
                        "frozen-checkout materialization marker owner, mode, size, or link count is unsafe"
                    ),
                "{label} did not reject a foreign-owned provider marker: {stderr}"
            );
            anyhow::ensure!(
                !sourced.exists(),
                "{label} sourced project code before rejecting marker ownership"
            );
        }
        Ok(())
    });
}

#[cfg(target_os = "linux")]
#[test]
fn dependency_first_finalizers_reject_malformed_fixed_tool_output() {
    run_logged_dependency_recipe_test("dependency-first-finalizer-malformed-tool-output", |log| {
        let bash = executable_on_path("bash")?.canonicalize()?;
        for (label, script_name) in [
            ("linux-vm", "agent-harbor-linux-vm-bootstrap.sh"),
            ("devcontainer", "agent-harbor-devcontainer-bootstrap.sh"),
        ] {
            let temp = tempfile::tempdir()?;
            let guest_home = temp.path().join("guest-home");
            let project = guest_home.join("project");
            let results = temp.path().join("results");
            let malformed_id = temp.path().join("id");
            fs::create_dir_all(project.join("scripts/dev-vm/stages"))?;
            fs::create_dir_all(project.join(".git"))?;
            fs::create_dir_all(project.join("platform/.git"))?;
            fs::create_dir_all(&results)?;
            fs::write(
                project.join("scripts/dev-vm/stages/agent-harbor-project-common.sh"),
                b"touch /results/common-sourced\n",
            )?;
            fs::write(
                project.join(".ah-layer3-dependencies-primed"),
                b"ah-layer3-dependencies/v1\n",
            )?;
            let materialized_marker = project.join(".ah-layer3-checkout-materialized");
            fs::write(
                &materialized_marker,
                format!("ah-layer3-checkout-materialized/v1\n{}\n", "a".repeat(64)),
            )?;
            fs::set_permissions(&materialized_marker, fs::Permissions::from_mode(0o600))?;
            fs::write(
                &malformed_id,
                format!("#!{}\nprintf 'invalid user name\\n'\n", bash.display()),
            )?;
            fs::set_permissions(&malformed_id, fs::Permissions::from_mode(0o755))?;

            let bootstrap = repo_root().join("scripts/dev-vm/stages").join(script_name);
            let output = run_bootstrap_in_guest_root_with_overrides(
                &bootstrap,
                &guest_home,
                &results,
                "/home/agent/project",
                "/home/agent/project",
                &[("id", malformed_id.as_path())],
            )?;
            let stderr = String::from_utf8_lossy(&output.stderr);
            writeln!(
                log,
                "finalizer={label} status={}\nstdout:\n{}\nstderr:\n{stderr}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
            )?;
            anyhow::ensure!(
                output.status.code() == Some(2)
                    && stderr.contains("current guest user identity is malformed"),
                "{label} did not fail closed on malformed fixed id output: {stderr}"
            );
            anyhow::ensure!(
                !results.join("common-sourced").exists(),
                "{label} sourced project code after malformed boundary-tool output"
            );
            anyhow::ensure!(
                !results.join("spoof.log").exists(),
                "{label} invoked an inherited hostile Bash function while rejecting malformed output"
            );
        }
        Ok(())
    });
}

#[test]
fn dependency_first_starting_point_preserves_checkout_identity_across_clean_and_dirty_refreshes() {
    run_logged_dependency_recipe_test("dependency-first-starting-point-marker", |log| {
        let temp = tempfile::tempdir()?;
        let project = temp.path().join("project");
        let home = temp.path().join("home");
        let common_relative = Path::new("scripts/dev-vm/stages/agent-harbor-project-common.sh");
        let common_destination = project.join(common_relative);
        fs::create_dir_all(
            common_destination
                .parent()
                .ok_or_else(|| anyhow::anyhow!("common script has no parent"))?,
        )?;
        fs::create_dir_all(&home)?;
        fs::copy(repo_root().join(common_relative), &common_destination)?;
        fs::write(project.join("tracked.txt"), b"tracked\n")?;
        run_dependency_fixture_git(&project, &["init"], log)?;
        run_dependency_fixture_git(&project, &["add", "--all"], log)?;
        run_dependency_fixture_git(
            &project,
            &[
                "-c",
                "user.name=Agent Harbor Tests",
                "-c",
                "user.email=tests@agent-harbor.local",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-m",
                "starting-point marker fixture",
            ],
            log,
        )?;

        fs::write(
            project.join(".ah-layer3-dependencies-primed"),
            b"ah-layer3-dependencies/v1\n",
        )?;
        let marker = project.join(".ah-layer3-checkout-materialized");
        let marker_contents = format!("ah-layer3-checkout-materialized/v1\n{}\n", "c".repeat(64));
        fs::write(&marker, &marker_contents)?;
        fs::set_permissions(&marker, fs::Permissions::from_mode(0o600))?;
        let delta = temp.path().join("dirty.json");
        fs::write(&delta, b"{}\n")?;
        let fake_ah = temp.path().join("delta-ah");
        fs::write(&fake_ah, b"#!/bin/sh\nexit 0\n")?;
        fs::set_permissions(&fake_ah, fs::Permissions::from_mode(0o755))?;

        for mode in ["clean", "dirty"] {
            let output = Command::new("bash")
                .arg(repo_root().join("scripts/dev-vm/stages/agent-harbor-starting-point.sh"))
                .env("HOME", &home)
                .env("AH_PROJECT_BUILD_ROOT", &project)
                .env("AH_STARTING_POINT_MODE", mode)
                .env("AH_STARTING_POINT_REF", "HEAD")
                .env("AH_STARTING_POINT_BUILD_COMMAND", "")
                .env("AH_STARTING_POINT_VERIFY_COMMAND", "")
                .env("AH_WORKSPACE_DELTA_AH", &fake_ah)
                .env("AH_WORKSPACE_DELTA_FILE", &delta)
                .reliable_output()?;
            writeln!(
                log,
                "mode={mode} status={}\nstdout:\n{}\nstderr:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )?;
            anyhow::ensure!(
                output.status.success(),
                "{mode} starting-point refresh failed before the finalizer could consume its checkout"
            );
            anyhow::ensure!(
                fs::read_to_string(&marker)? == marker_contents,
                "{mode} starting-point cleanup deleted or rewrote the provider checkout identity"
            );
            anyhow::ensure!(
                fs::read_to_string(project.join(".ah-layer3-dependencies-primed"))?
                    == "ah-layer3-dependencies/v1\n",
                "{mode} starting-point cleanup deleted the dependency warmup marker"
            );
        }
        Ok(())
    });
}

#[cfg(target_os = "linux")]
const STARTING_POINT_MARKER_VERSION: &str = "ah-layer3-checkout-materialized/v1";

#[cfg(target_os = "linux")]
fn starting_point_marker_bytes(identity: &str) -> Vec<u8> {
    format!("{STARTING_POINT_MARKER_VERSION}\n{identity}\n").into_bytes()
}

#[cfg(target_os = "linux")]
fn init_starting_point_marker_repo(
    project: &Path,
    common_contents: &[u8],
    log: &mut Vec<u8>,
) -> anyhow::Result<()> {
    let common = project.join("scripts/dev-vm/stages/agent-harbor-project-common.sh");
    fs::create_dir_all(
        common
            .parent()
            .ok_or_else(|| anyhow::anyhow!("starting-point common fixture has no parent"))?,
    )?;
    fs::write(&common, common_contents)?;
    fs::write(project.join("tracked.txt"), b"tracked\n")?;
    run_dependency_fixture_git(project, &["init"], log)?;
    run_dependency_fixture_git(project, &["add", "--all"], log)?;
    run_dependency_fixture_git(
        project,
        &[
            "-c",
            "user.name=Agent Harbor Tests",
            "-c",
            "user.email=tests@agent-harbor.local",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "starting-point carrier fixture",
        ],
        log,
    )?;
    let status = append_command_output(
        log,
        "starting-point fixture git status",
        Command::new("git").arg("-C").arg(project).args([
            "status",
            "--porcelain=v1",
            "--untracked-files=all",
        ]),
    )?;
    anyhow::ensure!(
        status.stdout.is_empty(),
        "starting-point fixture repository was not clean"
    );
    Ok(())
}

#[cfg(target_os = "linux")]
fn run_starting_point_marker_stage(
    project: &Path,
    home: &Path,
    carrier: &Path,
    side_effect: Option<&Path>,
    log: &mut Vec<u8>,
) -> anyhow::Result<std::process::Output> {
    let stage = repo_root().join("scripts/dev-vm/stages/agent-harbor-starting-point.sh");
    let spoof_log = home.join("spoofed-provider-functions.log");
    let mut command = Command::new(stage);
    command
        .env_clear()
        .env("HOME", home)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("AH_PROJECT_BUILD_ROOT", project)
        .env("AH_STARTING_POINT_MODE", "clean")
        .env("AH_STARTING_POINT_REF", "HEAD")
        .env("AH_STARTING_POINT_BUILD_COMMAND", "")
        .env("AH_STARTING_POINT_VERIFY_COMMAND", "")
        .env("AH_TEST_SPOOF_LOG", &spoof_log)
        .env("AH_STARTING_POINT_CHECKOUT_MARKER_CARRIER", carrier);
    configure_spoofed_boundary_functions(&mut command);
    if let Some(path) = side_effect {
        command.env("AH_TEST_COMMON_SIDE_EFFECT", path);
    }
    writeln!(log, "\nstarting-point command={command:?}")?;
    let output = command.reliable_output()?;
    writeln!(
        log,
        "status={}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )?;
    if let Ok(spoofed) = fs::read_to_string(&spoof_log) {
        writeln!(log, "spoofed provider functions executed:\n{spoofed}")?;
    }
    anyhow::ensure!(
        !spoof_log.exists(),
        "starting-point stage executed an inherited provider-boundary function"
    );
    Ok(output)
}

#[cfg(target_os = "linux")]
#[test]
fn agent_harbor_starting_point_publishes_valid_private_checkout_marker_carrier() {
    run_logged_dependency_recipe_test("starting-point-private-marker-publication", |log| {
        use std::os::unix::fs::MetadataExt as _;

        verify_spoofed_boundary_functions_are_imported(log)?;
        let temp = tempfile::tempdir()?;
        let project = temp.path().join("project");
        let home = temp.path().join("home");
        let carrier = temp.path().join("checkout-marker-carrier");
        fs::create_dir_all(&home)?;
        init_starting_point_marker_repo(
            &project,
            &fs::read(repo_root().join("scripts/dev-vm/stages/agent-harbor-project-common.sh"))?,
            log,
        )?;

        let expected = starting_point_marker_bytes(&"0123456789abcdef".repeat(4));
        fs::write(&carrier, &expected)?;
        fs::set_permissions(&carrier, fs::Permissions::from_mode(0o600))?;

        let output = run_starting_point_marker_stage(&project, &home, &carrier, None, log)?;
        anyhow::ensure!(
            output.status.success(),
            "starting-point stage rejected a valid private marker carrier"
        );

        let marker = project.join(".ah-layer3-checkout-materialized");
        let metadata = fs::symlink_metadata(&marker)?;
        anyhow::ensure!(
            metadata.file_type().is_file(),
            "published marker was not a file"
        );
        anyhow::ensure!(
            metadata.permissions().mode() & 0o7777 == 0o600,
            "published marker mode was {:o}, expected 600",
            metadata.permissions().mode() & 0o7777
        );
        anyhow::ensure!(
            metadata.nlink() == 1,
            "published marker link count was {}, expected 1",
            metadata.nlink()
        );
        anyhow::ensure!(
            fs::read(&marker)? == expected,
            "published marker bytes differed from the validated carrier"
        );
        Ok(())
    });
}

#[cfg(target_os = "linux")]
#[test]
fn agent_harbor_starting_point_rejects_unsafe_checkout_marker_inputs_before_common() {
    run_logged_dependency_recipe_test("starting-point-unsafe-marker-rejection", |log| {
        #[derive(Clone, Copy)]
        enum UnsafeMarkerCase {
            Mode,
            Symlink,
            Hardlink,
            InvalidBytes,
            DestinationDirectory,
        }

        let cases = [
            (
                "unsafe-mode",
                UnsafeMarkerCase::Mode,
                "owner, mode, size, or link count is unsafe",
            ),
            (
                "carrier-symlink",
                UnsafeMarkerCase::Symlink,
                "carrier is missing or unsafe",
            ),
            (
                "carrier-hardlink",
                UnsafeMarkerCase::Hardlink,
                "owner, mode, size, or link count is unsafe",
            ),
            (
                "invalid-bytes",
                UnsafeMarkerCase::InvalidBytes,
                "provider checkout marker carrier is invalid",
            ),
            (
                "destination-directory",
                UnsafeMarkerCase::DestinationDirectory,
                "unsafe directory at reserved checkout marker path",
            ),
        ];

        for (label, case, expected_error) in cases {
            let temp = tempfile::tempdir()?;
            let project = temp.path().join("project");
            let home = temp.path().join("home");
            let carrier = temp.path().join("checkout-marker-carrier");
            let side_effect = temp.path().join("checkout-common-was-sourced");
            fs::create_dir_all(&home)?;
            init_starting_point_marker_repo(
                &project,
                b"#!/usr/bin/env bash\nprintf 'sourced\\n' >\"${AH_TEST_COMMON_SIDE_EFFECT:?}\"\nreturn 97\n",
                log,
            )?;

            let valid = starting_point_marker_bytes(&"abcdef0123456789".repeat(4));
            match case {
                UnsafeMarkerCase::Mode => {
                    fs::write(&carrier, &valid)?;
                    fs::set_permissions(&carrier, fs::Permissions::from_mode(0o4600))?;
                }
                UnsafeMarkerCase::Symlink => {
                    let target = temp.path().join("checkout-marker-target");
                    fs::write(&target, &valid)?;
                    fs::set_permissions(&target, fs::Permissions::from_mode(0o600))?;
                    std::os::unix::fs::symlink(&target, &carrier)?;
                }
                UnsafeMarkerCase::Hardlink => {
                    fs::write(&carrier, &valid)?;
                    fs::set_permissions(&carrier, fs::Permissions::from_mode(0o600))?;
                    fs::hard_link(&carrier, temp.path().join("checkout-marker-alias"))?;
                }
                UnsafeMarkerCase::InvalidBytes => {
                    fs::write(&carrier, starting_point_marker_bytes(&"g".repeat(64)))?;
                    fs::set_permissions(&carrier, fs::Permissions::from_mode(0o600))?;
                }
                UnsafeMarkerCase::DestinationDirectory => {
                    fs::write(&carrier, &valid)?;
                    fs::set_permissions(&carrier, fs::Permissions::from_mode(0o600))?;
                    fs::create_dir(project.join(".ah-layer3-checkout-materialized"))?;
                }
            }

            let output = run_starting_point_marker_stage(
                &project,
                &home,
                &carrier,
                Some(&side_effect),
                log,
            )?;
            let stderr = String::from_utf8_lossy(&output.stderr);
            anyhow::ensure!(
                !output.status.success(),
                "{label} unexpectedly passed starting-point carrier validation"
            );
            anyhow::ensure!(
                stderr.contains(expected_error),
                "{label} did not report {expected_error:?}; stderr={stderr:?}"
            );
            anyhow::ensure!(
                !side_effect.exists(),
                "{label} sourced checkout-controlled common code before rejecting the marker"
            );
            let marker = project.join(".ah-layer3-checkout-materialized");
            match case {
                UnsafeMarkerCase::DestinationDirectory => anyhow::ensure!(
                    marker.is_dir(),
                    "destination collision fixture was unexpectedly replaced"
                ),
                _ => anyhow::ensure!(
                    !marker.exists(),
                    "{label} published a marker despite rejecting its carrier"
                ),
            }
        }
        Ok(())
    });
}

#[cfg(target_os = "linux")]
#[test]
fn dependency_first_stage_state_invalidates_on_checkout_marker_change_and_rejects_tampering() {
    run_logged_dependency_recipe_test("dependency-first-stage-state-marker", |log| {
        verify_spoofed_boundary_functions_are_imported(log)?;
        let temp = tempfile::tempdir()?;
        let guest_home = temp.path().join("guest-home");
        let project = guest_home.join("project");
        let action_dir = guest_home.join("actions");
        let marker_root = temp.path().join("results/stage-markers");
        let results = temp.path().join("results");
        let bin = guest_home.join(".local/bin");
        fs::create_dir_all(&project)?;
        fs::create_dir_all(&action_dir)?;
        fs::create_dir_all(&results)?;
        fs::create_dir_all(&bin)?;

        let stage_state = repo_root().join("scripts/dev-vm/stages/agent-harbor-stage-state.sh");
        for action in ["check.sh", "verify.sh"] {
            fs::copy(&stage_state, action_dir.join(action))?;
            fs::set_permissions(action_dir.join(action), fs::Permissions::from_mode(0o755))?;
        }
        fs::write(action_dir.join("repair.sh"), b"#!/bin/sh\nexit 0\n")?;
        fs::set_permissions(
            action_dir.join("repair.sh"),
            fs::Permissions::from_mode(0o755),
        )?;
        let fake_ah = bin.join("ah");
        fs::write(&fake_ah, b"#!/bin/sh\nexit 0\n")?;
        fs::set_permissions(&fake_ah, fs::Permissions::from_mode(0o755))?;

        let marker = project.join(".ah-layer3-checkout-materialized");
        let write_marker = |identity: char| -> anyhow::Result<()> {
            fs::write(
                &marker,
                format!(
                    "ah-layer3-checkout-materialized/v1\n{}\n",
                    identity.to_string().repeat(64)
                ),
            )?;
            fs::set_permissions(&marker, fs::Permissions::from_mode(0o600))?;
            Ok(())
        };
        write_marker('a')?;

        let run_state = |action: &str| -> anyhow::Result<std::process::Output> {
            run_stage_state_in_mount_namespace(&guest_home, &results, action, false)
        };
        let log_output =
            |label: &str, output: &std::process::Output, log: &mut Vec<u8>| -> anyhow::Result<()> {
                writeln!(
                    log,
                    "case={label} status={}\nstdout:\n{}\nstderr:\n{}",
                    output.status,
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                )?;
                Ok(())
            };

        let initial_record = run_state("record")?;
        log_output("initial-record", &initial_record, log)?;
        anyhow::ensure!(
            initial_record.status.success(),
            "initial state record failed"
        );
        anyhow::ensure!(
            !results.join("spoof.log").exists(),
            "stage-state record invoked an inherited hostile Bash function"
        );
        let state_marker = marker_root.join("agent-harbor-devcontainer-bootstrap.sha256");
        let identity_a = fs::read_to_string(&state_marker)?;
        let initial_check = run_state("check")?;
        log_output("initial-check", &initial_check, log)?;
        anyhow::ensure!(
            initial_check.status.success(),
            "fresh stage state was not reusable"
        );

        write_marker('b')?;
        let changed_check = run_state("check")?;
        log_output("changed-identity-check", &changed_check, log)?;
        anyhow::ensure!(
            !changed_check.status.success(),
            "changed checkout identity reused stale finalizer state"
        );
        let changed_record = run_state("record")?;
        log_output("changed-identity-record", &changed_record, log)?;
        anyhow::ensure!(
            changed_record.status.success(),
            "changed identity could not be recorded"
        );
        let identity_b = fs::read_to_string(&state_marker)?;
        anyhow::ensure!(
            identity_a != identity_b,
            "checkout identity did not participate in the stage-state cache key"
        );
        let mounted_check =
            run_stage_state_in_mount_namespace(&guest_home, &results, "check", true)?;
        log_output("cached-state-on-mounted-checkout", &mounted_check, log)?;
        anyhow::ensure!(
            !mounted_check.status.success(),
            "cached finalizer state bypassed the non-root mount boundary"
        );
        let same_device_mounted_check =
            run_stage_state_beneath_same_device_bind(&guest_home, &results, "check")?;
        log_output(
            "cached-state-on-same-device-bind",
            &same_device_mounted_check,
            log,
        )?;
        let stage_device_ids = fs::read_to_string(results.join("stage-device-ids"))?;
        let stage_device_ids = stage_device_ids.lines().collect::<Vec<_>>();
        anyhow::ensure!(
            stage_device_ids.len() == 2 && stage_device_ids[0] == stage_device_ids[1],
            "stage-state same-device bind fixture unexpectedly crossed filesystems"
        );
        anyhow::ensure!(
            !same_device_mounted_check.status.success(),
            "cached finalizer state bypassed a same-device bind boundary"
        );

        fs::set_permissions(&marker, fs::Permissions::from_mode(0o644))?;
        let unsafe_mode = run_state("check")?;
        log_output("unsafe-mode", &unsafe_mode, log)?;
        anyhow::ensure!(
            !unsafe_mode.status.success(),
            "stage state accepted a non-private checkout marker"
        );

        fs::write(
            &marker,
            format!("ah-layer3-checkout-materialized/v1\n{}", "b".repeat(64)),
        )?;
        fs::set_permissions(&marker, fs::Permissions::from_mode(0o600))?;
        let malformed_record = run_state("record")?;
        log_output("unterminated-record", &malformed_record, log)?;
        anyhow::ensure!(
            !malformed_record.status.success(),
            "stage state recorded a non-canonical marker shape"
        );

        fs::remove_file(&marker)?;
        let missing_check = run_state("check")?;
        log_output("missing-marker", &missing_check, log)?;
        anyhow::ensure!(
            !missing_check.status.success(),
            "stage state reused a finalizer after marker removal"
        );
        Ok(())
    });
}

#[cfg(target_os = "linux")]
#[test]
fn devcontainer_stage_state_accepts_explicit_in_place_without_provider_marker() {
    run_logged_dependency_recipe_test("devcontainer-stage-state-explicit-in-place", |log| {
        verify_spoofed_boundary_functions_are_imported(log)?;
        let temp = tempfile::tempdir()?;
        let project = temp.path().join("project");
        let action_dir = temp.path().join("actions");
        let marker_root = temp.path().join("stage-markers");
        let bin = temp.path().join(".local/bin");
        fs::create_dir_all(&project)?;
        fs::create_dir_all(&action_dir)?;
        fs::create_dir_all(&bin)?;

        let stage_state = repo_root().join("scripts/dev-vm/stages/agent-harbor-stage-state.sh");
        for action in ["check.sh", "verify.sh"] {
            fs::copy(&stage_state, action_dir.join(action))?;
            fs::set_permissions(action_dir.join(action), fs::Permissions::from_mode(0o755))?;
        }
        fs::write(action_dir.join("repair.sh"), b"#!/bin/sh\nexit 0\n")?;
        fs::set_permissions(
            action_dir.join("repair.sh"),
            fs::Permissions::from_mode(0o755),
        )?;
        let fake_ah = bin.join("ah");
        fs::write(&fake_ah, b"#!/bin/sh\nexit 0\n")?;
        fs::set_permissions(&fake_ah, fs::Permissions::from_mode(0o755))?;
        let original_path = std::env::var("PATH").unwrap_or_default();

        for action in ["record", "check"] {
            let mut command = Command::new("bash");
            command
                .arg("-p")
                .arg(action_dir.join("check.sh"))
                .arg(action)
                .env("HOME", temp.path())
                .env("PATH", format!("{}:{original_path}", bin.display()))
                .env("AH_PROJECT_SOURCE_ROOT", &project)
                .env("AH_PROJECT_BUILD_ROOT", &project)
                .env("AH_WORKSPACE_ISOLATION_MODE", "in-place")
                .env("AH_RECIPE_STAGE_MARKER_ROOT", &marker_root)
                .env(
                    "AH_RECIPE_STAGE_NAME",
                    "agent-harbor-devcontainer-bootstrap",
                )
                .env("AH_RECIPE_STAGE_DEFINITION_SHA256", "9".repeat(64));
            configure_spoofed_boundary_functions(&mut command);
            command.env("AH_TEST_SPOOF_LOG", temp.path().join("spoof.log"));
            let output = command.reliable_output()?;
            writeln!(
                log,
                "action={action} status={}\nstdout:\n{}\nstderr:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )?;
            anyhow::ensure!(
                output.status.success(),
                "explicit in-place stage-state {action} failed"
            );
        }
        anyhow::ensure!(
            !project.join(".ah-layer3-checkout-materialized").exists(),
            "explicit in-place stage state required or synthesized provider materialization"
        );
        anyhow::ensure!(
            !temp.path().join("spoof.log").exists(),
            "explicit in-place stage state invoked an inherited hostile Bash function"
        );
        Ok(())
    });
}

fn expand_dependency_input_globs(
    patterns: &[String],
    tracked: &[PathBuf],
    log: &mut Vec<u8>,
) -> anyhow::Result<BTreeSet<PathBuf>> {
    let mut paths = BTreeSet::new();
    let options = glob::MatchOptions {
        case_sensitive: true,
        require_literal_separator: true,
        require_literal_leading_dot: false,
    };
    for pattern in patterns {
        let glob = glob::Pattern::new(pattern)?;
        let mut matched = false;
        for path in tracked.iter().filter(|path| glob.matches_path_with(path, options)) {
            writeln!(log, "glob={pattern:?} matched={}", path.display())?;
            paths.insert(path.clone());
            matched = true;
        }
        anyhow::ensure!(
            matched,
            "dependency input glob {pattern:?} matched no files"
        );
    }
    Ok(paths)
}

fn tracked_paths(repo: &Path, directory: &str, log: &mut Vec<u8>) -> anyhow::Result<Vec<PathBuf>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "ls-files",
            "--recurse-submodules",
            "-z",
        ])
        .reliable_output()?;
    writeln!(
        log,
        "git ls-files status={} stdout_bytes={} stderr:\n{}",
        output.status,
        output.stdout.len(),
        String::from_utf8_lossy(&output.stderr)
    )?;
    anyhow::ensure!(output.status.success(), "git ls-files failed");
    let prefix = if directory.is_empty() {
        None
    } else {
        Some(Path::new(directory))
    };
    Ok(output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| PathBuf::from(String::from_utf8_lossy(entry).to_string()))
        .filter(|path| prefix.is_none_or(|prefix| path.starts_with(prefix)))
        .collect())
}

fn nix_external_nix_paths(repo: &Path, nix_file: &Path, text: &str) -> Vec<PathBuf> {
    let source_dir = nix_file.parent().expect("Nix source has a parent");
    let mut paths = Vec::new();
    for line in text.lines() {
        let code = line.split('#').next().unwrap_or_default();
        for token in code.split_whitespace() {
            let token = token.trim_matches(|character: char| {
                matches!(
                    character,
                    '[' | ']' | '(' | ')' | '{' | '}' | ';' | ',' | '=' | '"'
                )
            });
            if !token.starts_with("../") || !token.ends_with(".nix") {
                continue;
            }
            let path = repo.join(source_dir).join(token).canonicalize().unwrap_or_else(|error| {
                panic!(
                    "Nix path {token:?} referenced by {} is unavailable: {error}",
                    nix_file.display()
                )
            });
            let relative = path
                .strip_prefix(repo)
                .unwrap_or_else(|_| panic!("Nix path {} escapes repository", path.display()))
                .to_path_buf();
            if !relative.starts_with("nix") {
                paths.push(relative);
            }
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

#[test]
fn agent_harbor_devcontainer_recipes_use_isolated_project_checkout() {
    let repo = repo_root();
    for recipe_name in [
        ".ah/devcontainer-recipe.toml",
        ".ah/devcontainer-recipe-ubuntu.toml",
    ] {
        let recipe_path = repo.join(recipe_name);
        let text = std::fs::read_to_string(&recipe_path)
            .unwrap_or_else(|error| panic!("failed to read {}: {error}", recipe_path.display()));
        let recipe = Recipe::from_str(&text)
            .unwrap_or_else(|error| panic!("failed to parse {}: {error}", recipe_path.display()));

        assert_eq!(
            recipe.base.kind,
            BaseKind::Devcontainer,
            "{recipe_name} must be a devcontainer recipe"
        );
        assert_eq!(
            recipe.stages.len(),
            0,
            "{recipe_name} must not retain legacy Layer-3 stages"
        );
        assert_eq!(recipe.layer3_stages().len(), 1);
        assert_eq!(recipe.layer4_stages().len(), 2);
        let warmup = &recipe.layer3_stages()[0];
        let starting_point = &recipe.layer4_stages()[0];
        let stage = &recipe.layer4_stages()[1];
        assert_eq!(
            warmup.script,
            "scripts/dev-vm/stages/agent-harbor-dependency-warmup.sh"
        );
        assert_eq!(
            stage.script,
            "scripts/dev-vm/stages/agent-harbor-devcontainer-bootstrap.sh"
        );
        assert_eq!(starting_point.name, "agent-harbor-starting-point");
        assert_eq!(
            starting_point.script,
            "scripts/dev-vm/stages/agent-harbor-starting-point.sh"
        );
        let project_common = starting_point
            .host_files
            .iter()
            .find(|host_file| {
                host_file.source == "scripts/dev-vm/stages/agent-harbor-project-common.sh"
            })
            .unwrap_or_else(|| {
                panic!("{recipe_name} Layer 4 must carry its project-specific helper explicitly")
            });
        assert_eq!(
            project_common.dest,
            "/tmp/ah-vm-build/scripts/dev-vm/stages/agent-harbor-project-common.sh"
        );
        assert_eq!(project_common.mode, "0755");
        assert!(!project_common.optional);
        assert_eq!(
            warmup.timeout_secs, 0,
            "{recipe_name} bootstrap warms project dependencies and must opt out of the static stage execution timeout"
        );
        assert!(
            warmup
                .cache_key_inputs
                .iter()
                .any(|g| g == "scripts/dev-vm/stages/agent-harbor-project-common.sh"),
            "{recipe_name} must include the shared project component in cache_key_inputs"
        );
        assert!(
            warmup.cache_key_inputs.iter().any(|g| g == "nix/**/*"),
            "{recipe_name} must include the complete Nix recipe surface in cache_key_inputs because the recipe warms the cached agent devshell"
        );
        for dependency in ["Cargo.lock", "Cargo.toml", "yarn.lock", "package.json"] {
            assert!(
                warmup.cache_key_inputs.iter().any(|input| input == dependency),
                "{recipe_name} must declare dependency input {dependency}"
            );
        }
        let source = recipe.layer3_source.as_ref().unwrap_or_else(|| {
            panic!("{recipe_name} must opt into dependency-first source provisioning")
        });
        assert_eq!(source.share, "workspaces");
        assert_eq!(source.destination, "/home/agent/agent-harbor");
        assert_eq!(source.warmup_through, "agent-harbor-dependency-warmup");

        let source_root = stage
            .env
            .0
            .get("AH_PROJECT_SOURCE_ROOT")
            .unwrap_or_else(|| panic!("{recipe_name} must declare AH_PROJECT_SOURCE_ROOT"));
        let build_root = stage
            .env
            .0
            .get("AH_PROJECT_BUILD_ROOT")
            .unwrap_or_else(|| panic!("{recipe_name} must declare AH_PROJECT_BUILD_ROOT"));
        let embedded_context =
            stage.env.0.get("AH_PROJECT_SOURCE_IS_EMBEDDED_CONTEXT").unwrap_or_else(|| {
                panic!("{recipe_name} must declare AH_PROJECT_SOURCE_IS_EMBEDDED_CONTEXT")
            });
        let build_command =
            starting_point.env.0.get("AH_STARTING_POINT_BUILD_COMMAND").unwrap_or_else(|| {
                panic!("{recipe_name} must declare AH_STARTING_POINT_BUILD_COMMAND")
            });
        let verify_command =
            starting_point.env.0.get("AH_STARTING_POINT_VERIFY_COMMAND").unwrap_or_else(|| {
                panic!("{recipe_name} must declare AH_STARTING_POINT_VERIFY_COMMAND")
            });
        let cargo_build_jobs = stage
            .env
            .0
            .get("CARGO_BUILD_JOBS")
            .unwrap_or_else(|| panic!("{recipe_name} must declare CARGO_BUILD_JOBS"));
        let cargo_profile_dev_debug = stage
            .env
            .0
            .get("CARGO_PROFILE_DEV_DEBUG")
            .unwrap_or_else(|| panic!("{recipe_name} must declare CARGO_PROFILE_DEV_DEBUG"));
        assert_eq!(
            source_root, build_root,
            "{recipe_name} bootstrap must consume the Layer-4 guest-local checkout"
        );
        assert_eq!(
            build_root, &source.destination,
            "{recipe_name} must build only in the bounded guest-local checkout"
        );
        assert_eq!(
            embedded_context, "0",
            "{recipe_name} finalizer must not treat its guest-local checkout as a movable embedded source context"
        );
        assert_eq!(
            stage.env.0.get("AH_PROJECT_DEPENDENCIES_PRIMED").map(String::as_str),
            Some("1"),
            "{recipe_name} finalizer must verify rather than repeat dependency realization"
        );
        assert_eq!(
            stage.env.0.get("AH_PROJECT_FROZEN_CHECKOUT_MATERIALIZED").map(String::as_str),
            Some("1"),
            "{recipe_name} finalizer must explicitly identify equal roots as the provider-materialized Layer-4 checkout"
        );
        assert!(
            recipe.layer4_stages().iter().all(|layer4_stage| layer4_stage.shares.is_empty()),
            "{recipe_name} Layer 4 must consume the bounded checkout carrier without a host share"
        );
        assert!(
            warmup.host_files.is_empty(),
            "{recipe_name} must not place the large host ah carrier before dependency warmup"
        );
        assert!(
            stage.host_files.iter().any(|host_file| {
                host_file.source == "${CARGO_TARGET_DIR:-target}/debug/ah"
                    && host_file.dest == "/tmp/ah-vm-build/host-ah"
                    && host_file.mode == "0755"
                    && host_file.strip
                    && host_file.optional
            }),
            "{recipe_name} must copy only a stripped target/debug/ah as an optional host_file instead of copying target/"
        );
        for package in ["ah-cli", "ah-rest-server", "ah-vm", "ah-vm-recipe"] {
            assert!(
                build_command.contains(&format!("-p {package}")),
                "{recipe_name} must prime the review package {package}; got {build_command}"
            );
        }
        assert!(
            build_command.contains("scripts/run-test-suite.sh cargo check"),
            "{recipe_name} must prime package targets through the resource-isolated cargo check wrapper; got {build_command}"
        );
        assert!(
            build_command.contains("CARGO_BUILD_JOBS=2"),
            "{recipe_name} must pass the cargo job cap through the generated starting-point command; got {build_command}"
        );
        assert!(
            build_command.contains("CARGO_PROFILE_DEV_DEBUG=0"),
            "{recipe_name} must suppress dev debuginfo in the generated starting-point command; got {build_command}"
        );
        assert!(
            build_command.contains("--lib") && build_command.contains("--bins"),
            "{recipe_name} must prime library and binary targets without linking every test binary during starting-point materialization; got {build_command}"
        );
        assert!(
            !build_command.contains("cargo test"),
            "{recipe_name} must not use raw cargo test because guarded devshells block it; got {build_command}"
        );
        assert!(
            !build_command.contains("--workspace")
                && !build_command.contains("cargo build --workspace --tests"),
            "{recipe_name} must use a bounded review starting-point build command, got {build_command}"
        );
        assert!(
            verify_command.contains("scripts/run-test-suite.sh cargo check")
                && verify_command.contains("--lib")
                && verify_command.contains("--bins")
                && verify_command.contains("--quiet")
                && verify_command.contains("CARGO_BUILD_JOBS=2")
                && verify_command.contains("CARGO_PROFILE_DEV_DEBUG=0")
                && !verify_command.contains("--workspace"),
            "{recipe_name} must use a bounded quiet verification command, got {verify_command}"
        );
        assert_eq!(
            cargo_build_jobs, "2",
            "{recipe_name} must cap cargo parallelism so starting-point warmups fit default VM/devcontainer memory"
        );
        assert_eq!(
            cargo_profile_dev_debug, "0",
            "{recipe_name} must disable dev debuginfo so starting-point warmups do not waste guest I/O and memory"
        );
        assert!(
            !verify_command.contains("cargo test"),
            "{recipe_name} verify command must not use raw cargo test because guarded devshells block it; got {verify_command}"
        );
        if recipe_name == ".ah/devcontainer-recipe.toml" {
            assert_eq!(
                stage.env.0.get("AH_NIX_DEVSHELL").map(String::as_str),
                Some("ci"),
                "Nix devcontainer recipe must use the test-capable CI devshell"
            );
            assert_eq!(
                stage.env.0.get("AH_PROJECT_NIX_MAX_JOBS").map(String::as_str),
                Some("1"),
                "Nix devcontainer recipe must cap concurrent Nix builds during cold Layer-3 materialization"
            );
            assert_eq!(
                stage.env.0.get("AH_PROJECT_NIX_CORES").map(String::as_str),
                Some("1"),
                "Nix devcontainer recipe must cap per-builder cores so heavyweight derivations do not OOM the default build sandbox"
            );
            assert_eq!(
                recipe.output.env.0.get("AH_AGENT_NIX_DEVELOP").map(String::as_str),
                Some("always"),
                "Nix devcontainer recipe must require runtime agent launches through the cached agent devshell"
            );
        }

        let bootstrap_script = fs::read_to_string(
            repo.join("scripts/dev-vm/stages/agent-harbor-devcontainer-bootstrap.sh"),
        )
        .expect("read devcontainer bootstrap script");
        assert!(
            bootstrap_script
                .contains("SOURCE_TARGET_ROOT=\"${CARGO_TARGET_DIR:-$SOURCE_ROOT/target}\"")
                && bootstrap_script
                    .contains("HOST_AH=\"${AH_HOST_AH_BINARY:-$SOURCE_TARGET_ROOT/debug/ah}\"")
                && bootstrap_script.contains("HOST_AH=/tmp/ah-vm-build/host-ah")
                && bootstrap_script.contains("install -d -m 0755 /usr/local/bin")
                && bootstrap_script.contains("install -m 0755 \"$HOST_AH\" /usr/local/bin/ah")
                && bootstrap_script.contains("hash -r 2>/dev/null || true"),
            "devcontainer bootstrap must honor Cargo's target directory, install the host-built ah binary when present, and clear stale shell command resolution"
        );
        assert!(
            bootstrap_script.contains("/etc/sudoers.d/ah-enroll-local-ah")
                && bootstrap_script.contains("/usr/local/bin/ah --log-file /dev/null server drop-privs-exec *")
                && bootstrap_script.contains("AH_AGENT_NIX_DEVSHELL AH_AGENT_NIX_DEVELOP")
                && bootstrap_script.contains("AGENTHARBORFS_INTERPOSE_EXE AGENTHARBORFS_INTERPOSE_RUNTIME_DIR AGENTHARBORFS_BRANCH_ID LD_PRELOAD DYLD_INSERT_LIBRARIES"),
            "devcontainer bootstrap must grant the narrow drop-privs bridge for the host-built ah binary"
        );
        assert!(
            bootstrap_script
                .contains("ah_devcontainer_ensure_group_member ah-enroll-admin ah-enroll")
                && bootstrap_script
                    .contains("ah_devcontainer_ensure_group_member ah-enroll-client ah-enroll"),
            "devcontainer bootstrap must repair stale Layer-2 bases where ah-enroll is missing from the socket ownership groups"
        );
        assert!(
            bootstrap_script.contains(
                "if [[ \"$DEPENDENCIES_PRIMED\" == \"1\" && \"$FROZEN_CHECKOUT_MATERIALIZED\" == \"1\" ]]"
            )
                && bootstrap_script.contains("ah_project_verify_source_root \"$PROJECT_ROOT\"")
                && bootstrap_script.contains(
                    "ah_project_checkout_from_source \"$SOURCE_ROOT\" \"$PROJECT_ROOT\" 1"
                ),
            "devcontainer bootstrap must verify a primed checkout in place and reserve checkout/refresh for non-primed sources"
        );
        assert!(
            bootstrap_script.contains("/run/wrappers/bin"),
            "NixOS-derived devcontainer bootstrap must put setuid wrappers on PATH before sudo"
        );
        assert!(
            !bootstrap_script.contains("awk"),
            "devcontainer bootstrap group repair must not depend on awk; minimal bases only guarantee shell/coreutils"
        );
    }
}

#[test]
fn agent_harbor_starting_point_stage_rejects_dirty_host_share_copy() {
    let repo = repo_root();
    let stage_path = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-starting-point.sh");
    let stage = std::fs::read_to_string(&stage_path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", stage_path.display()));
    let common_path = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let common = std::fs::read_to_string(&common_path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", common_path.display()));

    let path_line = stage
        .lines()
        .find(|line| line.starts_with("export PATH="))
        .expect("starting-point stage must define PATH");
    let usr_local_pos = path_line
        .find("/usr/local/bin")
        .expect("starting-point PATH must include /usr/local/bin");
    let system_profile_pos = path_line
        .find("/run/current-system/sw/bin")
        .expect("starting-point PATH must include the NixOS system profile");
    assert!(
        usr_local_pos < system_profile_pos,
        "starting-point stage must prefer the freshly installed /usr/local/bin/ah over older base-image ah binaries"
    );
    assert!(
        stage.contains("AH_WORKSPACE_DELTA_FILE")
            && stage.contains("AH_WORKSPACE_DELTA_AH")
            && stage.contains("ah_starting_point_materialize_vcs_baseline")
            && stage.contains("ah_starting_point_force_refresh_tracked_checkouts")
            && stage.contains("checkout-index --force -z --stdin")
            && !stage.contains("checkout-index --all --force")
            && stage.contains("-e .ah-layer3-checkout-materialized")
            && stage.contains("ah_starting_point_require_clean_tracked_source")
            && stage.contains("workspace delta apply --help")
            && stage.contains("\"$AH_DELTA_BIN\" workspace delta apply"),
        "dirty starting-point stage must materialize the requested VCS baseline, preserve the provider checkout marker, then apply the generated workspace delta with a verified guest ah binary"
    );
    let submodule_cleanliness_check =
        extract_shell_here_doc_assignment(&stage, "submodule_cleanliness_check");
    assert!(
        stage
            .contains("git submodule foreach --quiet --recursive \"$submodule_cleanliness_check\""),
        "recursive submodule cleanliness checks must hand the defined nested script directly to git submodule foreach"
    );
    assert!(
        submodule_cleanliness_check.contains("git config --global --add safe.directory \"$(pwd -P)\" >/dev/null 2>&1 || true")
            && submodule_cleanliness_check.contains(
                "if status=\"$(git status --short --untracked-files=no --ignore-submodules=none 2>&1)\"; then"
            )
            && submodule_cleanliness_check.contains("if [ \"$status_code\" != \"0\" ]; then")
            && submodule_cleanliness_check.contains("if [ -n \"$status\" ]; then")
            && submodule_cleanliness_check.contains("exit \"$status_code\"")
            && submodule_cleanliness_check.contains("exit 1"),
        "recursive submodule cleanliness checks must define the nested status audit, preserve diagnostics, and propagate exact non-1 failures"
    );
    assert!(
        !submodule_cleanliness_check.contains("[["),
        "nested recursive submodule cleanliness checks must stay POSIX-shell compatible because git submodule foreach does not guarantee bash"
    );
    let posix_check_dir = tempfile::tempdir().expect("create temp dir");
    let posix_check_script = posix_check_dir.path().join("submodule-cleanliness-check.sh");
    fs::write(
        &posix_check_script,
        format!("displaypath='platform tools'\n{submodule_cleanliness_check}\n"),
    )
    .expect("write extracted submodule cleanliness check");
    let posix_parse = Command::new("sh")
        .arg("-n")
        .arg(&posix_check_script)
        .reliable_output()
        .expect("parse extracted submodule cleanliness check with sh");
    if !posix_parse.status.success() {
        let log = write_test_log(
            "agent_harbor_starting_point_stage_submodule_cleanliness_check_is_posix_shell",
            &posix_parse,
        );
        panic!(
            "recursive submodule cleanliness check must parse under /bin/sh; full output written to {}",
            log.display()
        );
    }
    assert!(
        !stage.contains("submodule_paths=\"$(git submodule foreach"),
        "recursive submodule cleanliness checks must run inside git submodule foreach rather than reparsing emitted path lists"
    );
    let dirty_baseline_pos = stage
        .find(
            "dirty)\n  if [[ \"${AH_WORKSPACE_DELTA_APPLIED:-0}\" != \"1\" ]]; then\n    ah_starting_point_materialize_vcs_baseline",
        )
        .expect("dirty mode must reset to the requested VCS baseline before applying a delta");
    let dirty_apply_pos = stage
        .find("\"$AH_DELTA_BIN\" workspace delta apply")
        .expect("dirty mode must invoke the verified delta-capable ah binary");
    assert!(
        dirty_baseline_pos < dirty_apply_pos,
        "dirty starting-point stage must not apply a workspace delta over stale project-image source state"
    );
    assert!(
        stage.contains("refuses to copy a host share"),
        "dirty starting-point stage must keep rejecting host-share dirty-state copying"
    );
    assert!(
        common.contains("AH_NIX_DEVSHELL") && common.contains("--accept-flake-config"),
        "starting-point stage must honor the configured Nix devshell warmed by the Layer-3 recipe"
    );
    assert!(
        common.contains("ah_project_verify_devshell_agent_clis")
            && common.contains("ah_project_verify_cached_devshell_agent_clis")
            && common.contains("$AH_PROJECT_DEVSHELL_COMMAND_SURFACE cannot resolve $cmd")
            && common.contains("ah_project_install_cached_devshell_tool_shims")
            && common.contains("$HOME/.local/state/nix/profile/bin")
            && common.contains("cached agent devshell sanitized PATH cannot resolve $cmd")
            && common.contains("ah_project_cached_devshell_required_commands")
            && common.contains("cargo-sort")
            && common.contains("markdownlint-cli2")
            && common.contains("taplo"),
        "shared project helper must fail image materialization when the active development shell or Codex's sanitized tool PATH cannot resolve reviewer agent CLIs, test-runner tools, fast search tools, and review-time hook tools"
    );
    let devshell = std::fs::read_to_string(repo.join("nix").join("devshell.nix"))
        .expect("read nix/devshell.nix");
    assert!(
        devshell.contains(
            "allPackages = corePackages ++ terminalTestTools ++ videoToolsOverride ++ guiTestTools;",
        ) && devshell.contains("ciPackages = allPackages;")
            && devshell.contains("devShells.ci = ciShell;")
            && devshell.contains("devShells.vm-review = ciShell;")
            && !devshell.contains("vmReviewPackages = ["),
        "CI devshell must use the full test-capable package set, including terminal, video, and GUI test tools; vm-review should remain only as a compatibility alias"
    );
    assert!(
        common.contains("ah_project_run_devshell_command")
            && common.contains("ah-agent-devshell-exec"),
        "shared project helper must expose cached devshell command execution"
    );
    assert!(
        stage.contains("ah_project_run_devshell_command"),
        "starting-point stage must run build and verify commands through the cached devshell wrapper"
    );
    assert!(
        stage.contains("ah_project_run_devshell_command bash -c"),
        "starting-point build and verify commands must run in a non-login shell so the cached devshell PATH survives"
    );
    assert!(
        stage.contains("ah_project_verify_cached_devshell_agent_clis"),
        "starting-point stage must validate the cached agent devshell before handing it to runtime review agents"
    );
    assert!(
        !stage.contains("ah_project_run_devshell_command bash -lc"),
        "starting-point build and verify commands must not use a login shell that can reset the cached devshell PATH"
    );
    assert!(
        !stage.contains("ah_project_run_nix_develop bash -lc"),
        "starting-point build and verify commands must not run through sudo-capable nix develop"
    );
    assert!(
        common.contains("AH_PROJECT_NIX_USE_SUDO"),
        "project Nix helper must expose the sudo policy used for Nix store access"
    );
    assert!(
        common.contains("AH_PROJECT_NIX_MAX_JOBS")
            && common.contains("AH_PROJECT_NIX_CORES")
            && common.contains("max-jobs = $AH_PROJECT_NIX_MAX_JOBS")
            && common.contains("cores = $AH_PROJECT_NIX_CORES"),
        "project Nix helper must expose resource caps so cold devcontainer devshell builds do not OOM"
    );
    assert!(
        stage.contains("AH_STARTING_POINT_BUILD_COMMAND")
            && stage.contains("AH_STARTING_POINT_VERIFY_COMMAND"),
        "starting-point stage must honor the spec-defined configurable build and verification commands"
    );
    assert!(
        stage.contains("AH_STARTING_POINT_CARGO_INCREMENTAL:-1"),
        "starting-point warmup must keep Cargo incremental compilation enabled by default"
    );
    assert!(
        !stage.contains("cargo build --workspace --tests"),
        "devcontainer starting-point stage must not hard-code the full test build into every image"
    );
    assert!(
        !stage.contains("proceeding with snapshot")
            && !stage.contains("starting point will still be tagged"),
        "starting-point stage must fail closed when build or verification fails"
    );
    let cached_verify_pos = stage.find("ah_project_verify_cached_devshell_agent_clis").expect(
        "starting-point stage must verify the cached devshell before the final clean check",
    );
    let final_clean_check_pos =
        stage.rfind("ah_starting_point_require_clean_tracked_source").expect(
            "starting-point stage must perform a final tracked-source clean check in clean mode",
        );
    assert!(
        cached_verify_pos < final_clean_check_pos,
        "clean starting-point stage must fail closed only after build, verify, and cached-devshell activity completes"
    );
    assert!(
        !stage.contains("rsync"),
        "dirty starting-point stage must not copy the host share into the guest workspace"
    );
    assert!(
        stage.contains("/run/wrappers/bin"),
        "starting-point stage must preserve the NixOS sudo wrapper path"
    );
}

#[test]
fn agent_harbor_starting_point_logged_command_preserves_failure_status() {
    let repo = repo_root();
    let stage_path = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-starting-point.sh");

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
eval "$(sed -n '/^ah_starting_point_run_logged()/,/^}/p' "$1")"
ah_starting_point_run_logged "intentional failure" bash -lc 'exit 7'
printf 'unexpected success\n'
"#,
        )
        .arg("--")
        .arg(&stage_path)
        .reliable_output()
        .expect("run extracted starting-point logging helper");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(7),
        "helper must return the original failing status; stdout={stdout:?} stderr={stderr:?}"
    );
    assert!(
        stderr.contains("failed with exit code 7"),
        "helper must report the original failing status; stderr={stderr:?}"
    );
    assert!(
        !stdout.contains("unexpected success"),
        "set -e caller must still stop after the helper returns failure; stdout={stdout:?}"
    );
}

#[test]
fn agent_harbor_starting_point_clean_mode_requires_usable_git_checkout() {
    let repo = repo_root();
    let stage_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-starting-point.sh");
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let guest = temp.path().join("guest-agent-harbor");

    install_starting_point_stage_common_script(&guest, &common_script);

    let output = Command::new("bash")
        .arg(&stage_script)
        .env("AH_PROJECT_BUILD_ROOT", &guest)
        .env("AH_STARTING_POINT_MODE", "clean")
        .env("AH_STARTING_POINT_REF", "HEAD")
        .env("AH_STARTING_POINT_BUILD_COMMAND", "")
        .env("AH_STARTING_POINT_VERIFY_COMMAND", "")
        .reliable_output()
        .expect("run starting-point stage");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "clean starting-point stage must reject a non-git build root; stderr={stderr}"
    );
    assert!(
        stderr.contains("has no checkout and no bounded superproject bundle was provided"),
        "clean starting-point stage must fail closed when neither Layer-3 checkout nor bounded Layer-4 carrier is available; stderr={stderr}"
    );
}

#[test]
fn agent_harbor_starting_point_clean_mode_rejects_git_status_failures() {
    let repo = repo_root();
    let stage_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-starting-point.sh");
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let guest = temp.path().join("guest-agent-harbor");
    let home = temp.path().join("home");
    let home_local_bin_dir = home.join(".local").join("bin");

    init_starting_point_stage_repo(&guest, &common_script);
    fs::create_dir_all(&home_local_bin_dir).expect("create fake HOME bin dir");
    write_fake_git_wrapper(&home_local_bin_dir);
    fs::write(guest.join("tracked.txt"), "clean\n").expect("write tracked source");
    run_command_for_test(
        "git add git-status-failure fixture",
        Command::new("git").arg("-C").arg(&guest).args([
            "add",
            "tracked.txt",
            "scripts/dev-vm/stages/agent-harbor-project-common.sh",
        ]),
    );
    git_commit_all_for_test(&guest, "seed git status failure fixture");

    let output = Command::new("bash")
        .arg(&stage_script)
        .env("HOME", &home)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("AH_PROJECT_BUILD_ROOT", &guest)
        .env("AH_STARTING_POINT_MODE", "clean")
        .env("AH_STARTING_POINT_REF", "HEAD")
        .env("AH_STARTING_POINT_BUILD_COMMAND", "")
        .env("AH_STARTING_POINT_VERIFY_COMMAND", "")
        .env("AH_TEST_FAIL_GIT_STATUS", "1")
        .reliable_output()
        .expect("run starting-point stage");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "clean starting-point stage must fail closed when git status fails; stderr={stderr}"
    );
    assert_eq!(
        output.status.code(),
        Some(91),
        "non-1 git status failures must propagate their exit status instead of being flattened; stderr={stderr}"
    );
    assert!(
        stderr.contains("unable to determine tracked-source cleanliness in superproject")
            && stderr.contains("synthetic git status failure for testing"),
        "clean starting-point stage must surface git-status failures instead of treating them as clean; stderr={stderr}"
    );
}

#[test]
fn agent_harbor_starting_point_clean_mode_rejects_git_config_failures() {
    let repo = repo_root();
    let stage_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-starting-point.sh");
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let guest = temp.path().join("guest-agent-harbor");
    let home = temp.path().join("home");
    let home_local_bin_dir = home.join(".local").join("bin");

    init_starting_point_stage_repo(&guest, &common_script);
    fs::create_dir_all(&home_local_bin_dir).expect("create fake HOME bin dir");
    write_fake_git_wrapper(&home_local_bin_dir);
    fs::write(
        guest.join(".gitmodules"),
        "[submodule \"platform tools\"]\n\tpath = platform tools\n\turl = ../platform-source\n",
    )
    .expect("write synthetic gitmodules");
    run_command_for_test(
        "git add git-config-failure fixture",
        Command::new("git").arg("-C").arg(&guest).args([
            "add",
            ".gitmodules",
            "scripts/dev-vm/stages/agent-harbor-project-common.sh",
        ]),
    );
    git_commit_all_for_test(&guest, "seed git config failure fixture");

    let output = Command::new("bash")
        .arg(&stage_script)
        .env("HOME", &home)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("AH_PROJECT_BUILD_ROOT", &guest)
        .env("AH_STARTING_POINT_MODE", "clean")
        .env("AH_STARTING_POINT_REF", "HEAD")
        .env("AH_STARTING_POINT_BUILD_COMMAND", "")
        .env("AH_STARTING_POINT_VERIFY_COMMAND", "")
        .env("AH_TEST_FAIL_GIT_SUBMODULE_PATH_CONFIG", "1")
        .reliable_output()
        .expect("run starting-point stage");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "clean starting-point stage must fail closed when git config lookup fails; stderr={stderr}"
    );
    assert_eq!(
        output.status.code(),
        Some(92),
        "non-1 git config failures must propagate their exit status instead of being converted to success; stderr={stderr}"
    );
    assert!(
        stderr.contains("synthetic git config failure for testing"),
        "clean starting-point stage must preserve non-1 git config failures; stderr={stderr}"
    );
    assert!(
        !stderr.contains("ready at"),
        "git config failures must stop the starting-point stage before it reports success; stderr={stderr}"
    );
}

#[test]
fn agent_harbor_starting_point_clean_mode_resets_submodules_to_gitlinks() {
    let repo = repo_root();
    let stage_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-starting-point.sh");
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let submodule_source = temp.path().join("platform-source");
    let superproject = temp.path().join("agent-harbor");
    let submodule_path = "platform tools";

    fs::create_dir_all(&submodule_source).expect("create submodule source");
    run_command_for_test(
        "git init submodule source",
        Command::new("git").arg("-C").arg(&submodule_source).arg("init"),
    );
    fs::write(submodule_source.join("platform.txt"), "pinned\n").expect("write pinned file");
    run_command_for_test(
        "git add pinned submodule file",
        Command::new("git")
            .arg("-C")
            .arg(&submodule_source)
            .args(["add", "platform.txt"]),
    );
    git_commit_all_for_test(&submodule_source, "pinned platform commit");
    let pinned_platform_commit = command_stdout_for_test(
        "git rev-parse pinned platform commit",
        Command::new("git").arg("-C").arg(&submodule_source).args(["rev-parse", "HEAD"]),
    );

    run_command_for_test(
        "git checkout unrelated platform branch",
        Command::new("git").arg("-C").arg(&submodule_source).args([
            "checkout",
            "--orphan",
            "security-platform-review-fixes",
        ]),
    );
    run_command_for_test(
        "git remove pinned submodule file from orphan branch",
        Command::new("git")
            .arg("-C")
            .arg(&submodule_source)
            .args(["rm", "-f", "platform.txt"]),
    );
    fs::write(submodule_source.join("platform.txt"), "newer\n").expect("write newer file");
    run_command_for_test(
        "git add newer submodule file",
        Command::new("git")
            .arg("-C")
            .arg(&submodule_source)
            .args(["add", "platform.txt"]),
    );
    git_commit_all_for_test(&submodule_source, "newer platform commit");
    let newer_platform_commit = command_stdout_for_test(
        "git rev-parse newer platform commit",
        Command::new("git").arg("-C").arg(&submodule_source).args(["rev-parse", "HEAD"]),
    );

    fs::create_dir_all(&superproject).expect("create superproject");
    run_command_for_test(
        "git init superproject",
        Command::new("git").arg("-C").arg(&superproject).arg("init"),
    );
    let common_dest = superproject
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    fs::create_dir_all(common_dest.parent().expect("common parent"))
        .expect("create common script parent");
    fs::copy(&common_script, &common_dest).expect("copy common script fixture");
    run_command_for_test(
        "git add platform submodule",
        Command::new("git")
            .arg("-C")
            .arg(&superproject)
            .args(["-c", "protocol.file.allow=always", "submodule", "add"])
            .arg(&submodule_source)
            .arg(submodule_path),
    );
    run_command_for_test(
        "checkout pinned platform gitlink",
        Command::new("git")
            .arg("-C")
            .arg(superproject.join(submodule_path))
            .args(["checkout", pinned_platform_commit.trim()]),
    );
    run_command_for_test(
        "git add superproject fixture",
        Command::new("git").arg("-C").arg(&superproject).args([
            "add",
            ".gitmodules",
            submodule_path,
            "scripts/dev-vm/stages/agent-harbor-project-common.sh",
        ]),
    );
    git_commit_all_for_test(&superproject, "pin platform submodule");

    run_command_for_test(
        "dirty platform submodule checkout",
        Command::new("git")
            .arg("-C")
            .arg(superproject.join(submodule_path))
            .args(["checkout", newer_platform_commit.trim()]),
    );
    run_command_for_test(
        "point submodule config at credentialed remote",
        Command::new("git").arg("-C").arg(&superproject).args([
            "config",
            &format!("submodule.{submodule_path}.url"),
            "https://github.com/agent-harbor/platform.git",
        ]),
    );
    run_command_for_test(
        "point submodule origin at credentialed remote",
        Command::new("git").arg("-C").arg(superproject.join(submodule_path)).args([
            "config",
            "remote.origin.url",
            "https://github.com/agent-harbor/platform.git",
        ]),
    );
    let dirty_status = command_stdout_for_test(
        "git status before clean starting-point stage",
        Command::new("git").arg("-C").arg(&superproject).args(["status", "--short"]),
    );
    assert!(
        dirty_status.contains(submodule_path),
        "fixture must start with a dirty submodule gitlink; status={dirty_status:?}"
    );

    let output = Command::new("bash")
        .arg(&stage_script)
        .env("AH_PROJECT_BUILD_ROOT", &superproject)
        .env("AH_STARTING_POINT_MODE", "clean")
        .env("AH_STARTING_POINT_REF", "HEAD")
        .env("AH_STARTING_POINT_BUILD_COMMAND", "")
        .env("AH_STARTING_POINT_VERIFY_COMMAND", "")
        .reliable_output()
        .expect("run starting-point stage");
    if !output.status.success() {
        let log = write_test_log(
            "agent_harbor_starting_point_clean_mode_resets_submodules_to_gitlinks",
            &output,
        );
        panic!(
            "starting-point stage failed; full output written to {}",
            log.display()
        );
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!("{submodule_path} ->")) && stderr.contains("(local object)"),
        "clean starting point should reset dirty submodules from local objects before trying credentialed remotes; stderr={stderr}"
    );
    assert!(
        !stderr.contains("could not read Username"),
        "clean starting point must not require network credentials when the pinned submodule object is local; stderr={stderr}"
    );

    let clean_status = command_stdout_for_test(
        "git status after clean starting-point stage",
        Command::new("git").arg("-C").arg(&superproject).args(["status", "--short"]),
    );
    assert_eq!(
        clean_status.trim(),
        "",
        "clean starting point must leave the superproject and submodules clean"
    );
    let actual_platform_commit = command_stdout_for_test(
        "git rev-parse cleaned platform commit",
        Command::new("git")
            .arg("-C")
            .arg(superproject.join(submodule_path))
            .args(["rev-parse", "HEAD"]),
    );
    assert_eq!(
        actual_platform_commit.trim(),
        pinned_platform_commit.trim(),
        "clean starting point must reset platform to the superproject gitlink"
    );
}

#[test]
fn agent_harbor_starting_point_refreshes_attributes_without_touching_source_mtimes() {
    run_logged_dependency_recipe_test(
        "agent-harbor-starting-point-selective-checkout-refresh",
        |log| {
            writeln!(
                log,
                "executing real Git attribute and recursive-submodule fixture"
            )?;
            agent_harbor_starting_point_refreshes_attributes_without_touching_source_mtimes_impl(
                log,
            );
            Ok(())
        },
    );
}

fn agent_harbor_starting_point_refreshes_attributes_without_touching_source_mtimes_impl(
    log: &mut Vec<u8>,
) {
    let repo = repo_root();
    let stage_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-starting-point.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let guest = temp.path().join("guest-agent-harbor");
    let direct_source = temp.path().join("direct-source");
    let nested_source = temp.path().join("nested-source");
    let unusual_wrapper = ":(glob)odd*?\tname\nwrapper.cmd";
    // Sort before the binary fixture so the unfixed helper reaches the exact
    // i/none w/none regression before its independent binary misclassification.
    let no_newline_file = "a-no-newline.txt";
    let binary_file = "binary.dat";
    let executable_wrapper = "executable.cmd";
    let legacy_crlf_file = "legacy-crlf.txt";
    let legacy_mixed_crlf_file = "legacy-mixed-crlf.txt";
    let missing_wrapper = "missing.cmd";
    let source_link = "ordinary-link";
    let binary_contents = b"binary\0payload\r\nwith-lf\n";

    let seed = |path: &Path, label: &str| {
        fs::create_dir_all(path).expect("create checkout fixture");
        run_command_for_test(
            &format!("git init {label}"),
            Command::new("git").arg("-C").arg(path).arg("init"),
        );
        fs::write(
            path.join(".gitattributes"),
            "* text=auto eol=lf\n\
             *.cmd text eol=crlf\n\
             legacy-crlf.txt -text\n\
             legacy-mixed-crlf.txt -text\n",
        )
        .expect("write gitattributes");
        fs::write(path.join("wrapper.cmd"), b"@echo off\r\nexit /b 0\r\n")
            .expect("write CRLF wrapper");
        fs::write(
            path.join(unusual_wrapper),
            b"@echo unusual\r\nexit /b 0\r\n",
        )
        .expect("write unusual-path CRLF wrapper");
        fs::write(
            path.join(missing_wrapper),
            b"@echo missing\r\nexit /b 0\r\n",
        )
        .expect("write CRLF wrapper that will be removed from the worktree");
        fs::write(
            path.join(executable_wrapper),
            b"@echo executable\r\nexit /b 0\r\n",
        )
        .expect("write executable CRLF wrapper");
        fs::set_permissions(
            path.join(executable_wrapper),
            fs::Permissions::from_mode(0o755),
        )
        .expect("mark executable wrapper executable");
        fs::write(path.join(no_newline_file), b"Test task").expect("write regular no-newline file");
        fs::write(path.join(binary_file), binary_contents).expect("write binary file");
        fs::write(path.join(legacy_crlf_file), b"legacy\r\ncrlf\r\n")
            .expect("write legacy CRLF file");
        fs::write(path.join(legacy_mixed_crlf_file), b"legacy\nmixed-crlf\r\n")
            .expect("write legacy mixed-EOL file with requested CRLF checkout");
        fs::write(path.join("ordinary.rs"), b"pub fn unchanged() {}\n")
            .expect("write ordinary source");
        std::os::unix::fs::symlink("ordinary.rs", path.join(source_link))
            .expect("write tracked source symlink");
        run_command_for_test(
            &format!("git add {label}"),
            Command::new("git").arg("-C").arg(path).args(["add", "-A"]),
        );
        git_commit_all_for_test(path, &format!("seed {label}"));
        fs::write(
            path.join(".gitattributes"),
            "* text=auto eol=lf\n\
             *.cmd text eol=crlf\n\
             legacy-mixed-crlf.txt text=auto eol=crlf\n",
        )
        .expect("enable automatic EOL handling without renormalizing legacy index blobs");
        run_command_for_test(
            &format!("git add final attributes {label}"),
            Command::new("git").arg("-C").arg(path).args(["add", ".gitattributes"]),
        );
        git_commit_all_for_test(
            path,
            &format!("enable automatic EOL attributes for {label}"),
        );
    };

    seed(&nested_source, "nested attribute fixture");
    seed(&direct_source, "direct attribute fixture");
    run_command_for_test(
        "add nested attribute submodule",
        Command::new("git")
            .arg("-C")
            .arg(&direct_source)
            .args(["-c", "protocol.file.allow=always", "submodule", "add"])
            .arg(&nested_source)
            .arg("nested"),
    );
    git_commit_all_for_test(&direct_source, "add nested submodule");

    seed(&guest, "superproject attribute fixture");
    run_command_for_test(
        "add direct attribute submodule",
        Command::new("git")
            .arg("-C")
            .arg(&guest)
            .args(["-c", "protocol.file.allow=always", "submodule", "add"])
            .arg(&direct_source)
            .arg("direct"),
    );
    git_commit_all_for_test(&guest, "add direct submodule");
    run_command_for_test(
        "initialize recursive attribute submodules",
        Command::new("git").arg("-C").arg(&guest).args([
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "update",
            "--init",
            "--recursive",
        ]),
    );

    let checkouts = [
        guest.clone(),
        guest.join("direct"),
        guest.join("direct/nested"),
    ];
    let gitlink_report = command_stdout_for_test(
        "inspect direct submodule gitlink EOL state",
        Command::new("git")
            .arg("-C")
            .arg(&guest)
            .args(["ls-files", "--stage", "--eol", "--", "direct"]),
    );
    assert!(
        gitlink_report.starts_with("160000 ")
            && gitlink_report.contains(" 0\ti/      w/")
            && gitlink_report.ends_with("\tdirect\n"),
        "fixture must expose the recursive submodule root as a mode-160000 gitlink; report={gitlink_report:?}"
    );
    for checkout in &checkouts {
        fs::write(checkout.join("wrapper.cmd"), b"@echo off\nexit /b 0\n")
            .expect("write normalized-but-attribute-mismatched wrapper");
        fs::write(
            checkout.join(unusual_wrapper),
            b"@echo unusual\nexit /b 0\r\n",
        )
        .expect("write unusual-path mixed-EOL attribute-mismatched wrapper");
        fs::write(
            checkout.join(executable_wrapper),
            b"@echo executable\nexit /b 0\n",
        )
        .expect("write executable LF attribute-mismatched wrapper");
        fs::remove_file(checkout.join(missing_wrapper))
            .expect("remove tracked wrapper from worktree");
        for wrapper in ["wrapper.cmd", unusual_wrapper, executable_wrapper] {
            let normalized_diff = Command::new("git")
                .arg("-C")
                .arg(checkout)
                .arg("--literal-pathspecs")
                .args(["diff", "--quiet", "--"])
                .arg(wrapper)
                .reliable_output()
                .expect("run git diff --quiet for LF wrapper");
            assert!(
                normalized_diff.status.success(),
                "fixture must be Git-clean despite the wrong checkout EOL for {wrapper:?} at {}",
                checkout.display()
            );
        }
        let unusual_eol_report = command_stdout_for_test(
            "inspect literal unusual-path EOL state",
            Command::new("git")
                .arg("-C")
                .arg(checkout)
                .arg("--literal-pathspecs")
                .args(["ls-files", "--eol", "-z", "--"])
                .arg(unusual_wrapper),
        );
        assert!(
            unusual_eol_report.contains("i/lf")
                && unusual_eol_report.contains("w/mixed")
                && unusual_eol_report.contains("attr/text eol=crlf")
                && unusual_eol_report.ends_with(&format!("\t{unusual_wrapper}\0")),
            "fixture must require CRLF checkout conversion for a literal tab/newline path in {}; report={unusual_eol_report:?}",
            checkout.display()
        );

        let eol_report = command_stdout_for_test(
            "inspect checkout EOL state matrix",
            Command::new("git")
                .arg("-C")
                .arg(checkout)
                .args(["ls-files", "--eol", "--"])
                .args([
                    no_newline_file,
                    binary_file,
                    source_link,
                    missing_wrapper,
                    legacy_crlf_file,
                    legacy_mixed_crlf_file,
                ]),
        );
        let source_link_stage = command_stdout_for_test(
            "inspect symlink index mode",
            Command::new("git").arg("-C").arg(checkout).args([
                "ls-files",
                "--stage",
                "--",
                source_link,
            ]),
        );
        assert!(
            source_link_stage.starts_with("120000 "),
            "fixture must store the source link as mode 120000 in {}; stage={source_link_stage:?}",
            checkout.display()
        );
        let executable_stage = command_stdout_for_test(
            "inspect executable index mode",
            Command::new("git").arg("-C").arg(checkout).args([
                "ls-files",
                "--stage",
                "--",
                executable_wrapper,
            ]),
        );
        assert!(
            executable_stage.starts_with("100755 "),
            "fixture must store the executable wrapper as mode 100755 in {}; stage={executable_stage:?}",
            checkout.display()
        );
        assert!(
            eol_report.lines().any(|line| {
                line.contains("i/none")
                    && line.contains("w/none")
                    && line.contains("attr/text=auto eol=lf")
                    && line.ends_with(no_newline_file)
            }),
            "fixture must reproduce Git's regular no-newline state in {}; report={eol_report:?}",
            checkout.display()
        );
        let no_newline_stage = command_stdout_for_test(
            "inspect regular no-newline index mode",
            Command::new("git").arg("-C").arg(checkout).args([
                "ls-files",
                "--stage",
                "--",
                no_newline_file,
            ]),
        );
        assert!(
            no_newline_stage.starts_with("100644 ")
                && no_newline_stage.trim_end().ends_with(no_newline_file),
            "fixture must store the nine-byte no-newline file as a regular mode-100644 blob in {}; stage={no_newline_stage:?}",
            checkout.display()
        );
        assert!(
            eol_report.lines().any(|line| {
                line.contains("i/-text")
                    && line.contains("w/-text")
                    && line.contains("attr/text=auto eol=lf")
                    && line.ends_with(binary_file)
            }),
            "fixture must expose Git's binary state in {}; report={eol_report:?}",
            checkout.display()
        );
        assert!(
            eol_report.lines().any(|line| {
                line.contains("i/  ")
                    && line.contains("w/  ")
                    && line.contains("attr/text=auto eol=lf")
                    && line.ends_with(source_link)
            }),
            "fixture must expose Git's non-regular symlink state in {}; report={eol_report:?}",
            checkout.display()
        );
        assert!(
            eol_report.lines().any(|line| {
                line.contains("i/lf")
                    && line.split_whitespace().any(|field| field == "w/")
                    && line.contains("attr/text eol=crlf")
                    && line.ends_with(missing_wrapper)
            }),
            "fixture must expose an absent regular worktree file in {}; report={eol_report:?}",
            checkout.display()
        );
        for (legacy_file, index_and_worktree_eol, attribute) in [
            (legacy_crlf_file, "crlf", "attr/text=auto eol=lf"),
            (legacy_mixed_crlf_file, "mixed", "attr/text=auto eol=crlf"),
        ] {
            assert!(
                eol_report.lines().any(|line| {
                    line.contains(&format!("i/{index_and_worktree_eol}"))
                        && line.contains(&format!("w/{index_and_worktree_eol}"))
                        && line.contains(attribute)
                        && line.ends_with(legacy_file)
                }),
                "fixture must expose Git's preserved text=auto index semantics for {legacy_file} in {}; report={eol_report:?}",
                checkout.display()
            );
        }
    }
    let preserved_mtimes = checkouts
        .iter()
        .flat_map(|checkout| {
            [
                "ordinary.rs",
                no_newline_file,
                binary_file,
                legacy_crlf_file,
                legacy_mixed_crlf_file,
            ]
            .into_iter()
            .map(move |preserved_file| {
                let source_path = checkout.join(preserved_file);
                let historical_mtime = std::time::SystemTime::UNIX_EPOCH
                    + std::time::Duration::from_secs(1_000_000_000);
                fs::File::open(&source_path)
                    .and_then(|file| file.set_modified(historical_mtime))
                    .expect("set deterministic historical source mtime");
                let mtime = fs::metadata(&source_path)
                    .and_then(|metadata| metadata.modified())
                    .expect("read historical source mtime");
                (source_path, mtime)
            })
        })
        .collect::<Vec<_>>();

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
eval "$(awk '/^ah_starting_point_force_refresh_tracked_checkouts\(\)/ { emit = 1 } /^ah_starting_point_require_git_checkout\(\)/ { exit } emit' "$1")"
cd "$2"
ah_starting_point_force_refresh_tracked_checkouts
"#,
        )
        .arg("--")
        .arg(&stage_script)
        .arg(&guest)
        .reliable_output()
        .expect("run tracked checkout refresh helper");
    writeln!(log, "refresh_status={}", output.status).expect("write helper status to test log");
    writeln!(log, "refresh_stdout:").expect("write helper stdout header to test log");
    log.extend_from_slice(&output.stdout);
    writeln!(log, "refresh_stderr:").expect("write helper stderr header to test log");
    log.extend_from_slice(&output.stderr);
    if !output.status.success() {
        panic!("tracked checkout refresh helper failed");
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("refreshing mismatched attribute-dependent checkout files"),
        "refresh helper should log the selective checkout refresh; stderr={stderr}"
    );
    for checkout in &checkouts {
        let expected_files: [(&str, &[u8], &str); 8] = [
            ("wrapper.cmd", b"@echo off\r\nexit /b 0\r\n", "CRLF wrapper"),
            (
                unusual_wrapper,
                b"@echo unusual\r\nexit /b 0\r\n",
                "literal unusual-path wrapper",
            ),
            (
                executable_wrapper,
                b"@echo executable\r\nexit /b 0\r\n",
                "executable wrapper",
            ),
            (
                missing_wrapper,
                b"@echo missing\r\nexit /b 0\r\n",
                "missing regular file",
            ),
            (no_newline_file, b"Test task", "nine-byte no-newline blob"),
            (binary_file, binary_contents, "binary blob"),
            (legacy_crlf_file, b"legacy\r\ncrlf\r\n", "legacy CRLF blob"),
            (
                legacy_mixed_crlf_file,
                b"legacy\nmixed-crlf\r\n",
                "legacy mixed-EOL blob",
            ),
        ];
        for (path, expected, description) in expected_files {
            assert_eq!(
                fs::read(checkout.join(path)).expect("read selectively refreshed file"),
                expected,
                "selective refresh produced wrong bytes for {description} in {}",
                checkout.display()
            );
        }
        assert_ne!(
            fs::metadata(checkout.join(executable_wrapper))
                .expect("read executable wrapper metadata")
                .permissions()
                .mode()
                & 0o111,
            0,
            "selective refresh must preserve the executable mode in {}",
            checkout.display()
        );
        assert_eq!(
            fs::read_link(checkout.join(source_link)).expect("read tracked source symlink"),
            Path::new("ordinary.rs"),
            "non-regular symlinks must remain untouched in {}",
            checkout.display()
        );
        let clean_status = command_stdout_for_test(
            "inspect checkout status after selective refresh",
            Command::new("git").arg("-C").arg(checkout).args(["status", "--short"]),
        );
        assert_eq!(
            clean_status,
            "",
            "selective refresh must leave the checkout clean in {}",
            checkout.display()
        );
    }
    for (source_path, original_mtime) in preserved_mtimes {
        assert_eq!(
            fs::metadata(&source_path)
                .and_then(|metadata| metadata.modified())
                .expect("read preserved source mtime after refresh"),
            original_mtime,
            "unchanged tracked source mtime was rewritten for {}",
            source_path.display()
        );
    }
}

#[test]
fn agent_harbor_starting_point_refresh_fails_closed_on_invalid_git_plumbing() {
    run_logged_dependency_recipe_test(
        "agent-harbor-starting-point-refresh-fails-closed-on-invalid-git-plumbing",
        |log| {
            let repo = repo_root();
            let stage_script = repo
                .join("scripts")
                .join("dev-vm")
                .join("stages")
                .join("agent-harbor-starting-point.sh");
            let temp = tempfile::tempdir()?;
            let checkout = temp.path().join("checkout");
            let bin_dir = temp.path().join("bin");
            fs::create_dir_all(&checkout)?;
            fs::create_dir_all(&bin_dir)?;
            run_command_for_test(
                "git init malformed-EOL fixture",
                Command::new("git").arg("-C").arg(&checkout).arg("init"),
            );
            write_executable_script(
                &bin_dir.join("git"),
                r#"#!/usr/bin/env bash
set -euo pipefail
command=""
for arg in "$@"; do
  case "$arg" in
  ls-files | checkout-index) command="$arg" ;;
  esac
done
case "$command:${AH_FAKE_GIT_SCENARIO:?}" in
ls-files:unterminated)
  printf '100644\t0\tnone\tnone\ttext=auto eol=lf\ttruncated.txt'
  ;;
ls-files:malformed)
  printf '100644\t0\tmissing-fields\0'
  ;;
ls-files:unmerged)
  printf '100644\t2\tlf\tlf\ttext eol=lf\tconflict.txt\0'
  ;;
ls-files:ls-files-error)
  echo 'synthetic ls-files failure' >&2
  exit 73
  ;;
ls-files:checkout-error)
  printf '100644\t0\tlf\t\ttext eol=crlf\t:(glob)literal*.cmd\0'
  ;;
checkout-index:checkout-error)
  echo 'synthetic checkout-index failure' >&2
  exit 74
  ;;
ls-files:forced-binary-crlf)
  printf '100644\t0\t-text\t-text\ttext eol=crlf\tforced.bin\0'
  ;;
*)
  echo "unexpected fake git invocation for ${AH_FAKE_GIT_SCENARIO:-unset}: $*" >&2
  exit 97
  ;;
esac
"#,
            );

            for (scenario, expected_status, expected_diagnostic) in [
                ("unterminated", 2, "unterminated git ls-files record"),
                ("malformed", 2, "malformed git ls-files record"),
                (
                    "unmerged",
                    2,
                    "malformed or non-stage-zero regular index entry",
                ),
                ("ls-files-error", 73, "unable to inspect checkout EOL state"),
                ("checkout-error", 74, "synthetic checkout-index failure"),
                (
                    "forced-binary-crlf",
                    2,
                    "cannot verify forced-text CRLF conversion for binary index entry",
                ),
            ] {
                let output = Command::new("bash")
                    .arg("-c")
                    .arg(
                        r#"
set -euo pipefail
eval "$(awk '/^ah_starting_point_force_refresh_tracked_checkouts\(\)/ { emit = 1 } /^ah_starting_point_require_git_checkout\(\)/ { exit } emit' "$1")"
cd "$2"
ah_starting_point_force_refresh_tracked_checkouts
"#,
                    )
                    .arg("--")
                    .arg(&stage_script)
                    .arg(&checkout)
                    .env("AH_FAKE_GIT_SCENARIO", scenario)
                    .env(
                        "PATH",
                        format!(
                            "{}:{}",
                            bin_dir.display(),
                            std::env::var("PATH").unwrap_or_default()
                        ),
                    )
                    .reliable_output()?;
                writeln!(log, "scenario={scenario} status={}", output.status)?;
                writeln!(log, "stdout:")?;
                log.extend_from_slice(&output.stdout);
                writeln!(log, "stderr:")?;
                log.extend_from_slice(&output.stderr);

                anyhow::ensure!(
                    output.status.code() == Some(expected_status),
                    "{scenario} must fail closed with status {expected_status}, got {}",
                    output.status
                );
                anyhow::ensure!(
                    String::from_utf8_lossy(&output.stderr).contains(expected_diagnostic),
                    "{scenario} must report diagnostic {expected_diagnostic:?}"
                );
            }
            Ok(())
        },
    );
}

#[test]
fn agent_harbor_starting_point_clean_mode_rejects_tracked_source_mutated_by_build_command() {
    let repo = repo_root();
    let stage_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-starting-point.sh");
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let guest = temp.path().join("guest-agent-harbor");
    let home = temp.path().join("home");
    let home_local_bin_dir = home.join(".local").join("bin");
    let devshell_bin_dir = temp.path().join("devshell-bin");
    let sanitized_bin_dir =
        home.join(".local").join("state").join("nix").join("profile").join("bin");
    let devshell_dir = home.join(".cache").join("agent-devshells");

    init_starting_point_stage_repo(&guest, &common_script);
    fs::create_dir_all(&home).expect("create fake HOME");
    fs::create_dir_all(&home_local_bin_dir).expect("create fake HOME bin dir");
    fs::create_dir_all(&devshell_bin_dir).expect("create fake devshell bin dir");
    fs::create_dir_all(&sanitized_bin_dir).expect("create fake sanitized PATH dir");
    fs::create_dir_all(&devshell_dir).expect("create fake devshell cache dir");
    write_fake_nix_print_dev_env(&home_local_bin_dir);
    write_fake_required_review_devshell_tools_except(&devshell_bin_dir, None);

    fs::write(guest.join("flake.nix"), "{ }\n").expect("write flake marker");
    fs::write(guest.join("tracked.txt"), "clean\n").expect("write tracked source");
    run_command_for_test(
        "git add clean mutation fixture",
        Command::new("git").arg("-C").arg(&guest).args([
            "add",
            "flake.nix",
            "tracked.txt",
            "scripts/dev-vm/stages/agent-harbor-project-common.sh",
        ]),
    );
    git_commit_all_for_test(&guest, "seed clean mutation fixture");

    let output = Command::new("bash")
        .arg(&stage_script)
        .env("HOME", &home)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("AH_TEST_FAKE_DEVSHELL_PATH", &devshell_bin_dir)
        .env("AH_AGENT_DEVSHELL_DIR", &devshell_dir)
        .env("AH_AGENT_SANITIZED_TOOL_BIN_DIR", &sanitized_bin_dir)
        .env("AH_PROJECT_CODEX_SANITIZED_PATH", &sanitized_bin_dir)
        .env("AH_PROJECT_NIX_USE_SUDO", "0")
        .env("AH_PROJECT_NIX_RETRY_ATTEMPTS", "1")
        .env("AH_PROJECT_BUILD_ROOT", &guest)
        .env("AH_STARTING_POINT_MODE", "clean")
        .env("AH_STARTING_POINT_REF", "HEAD")
        .env(
            "AH_STARTING_POINT_BUILD_COMMAND",
            "printf 'build-ran\\n'; printf 'mutated\\n' > tracked.txt",
        )
        .env("AH_STARTING_POINT_VERIFY_COMMAND", "printf 'verify-ran\\n'")
        .reliable_output()
        .expect("run starting-point stage");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "clean starting-point stage must fail when the build command mutates tracked source; stderr={stderr}"
    );
    assert!(
        stderr.contains("build-ran")
            && stderr.contains("verify-ran")
            && stderr.contains("verification: PASS")
            && stderr.contains("caching nix develop environment path:.")
            && stderr.contains("verifying cached agent devshell command surface")
            && stderr.contains("verifying cached agent devshell shims on Codex sanitized PATH")
            && stderr.contains("tracked source cleanliness check"),
        "clean-mode failure must happen after build, verify, and cached-devshell activity; stderr={stderr}"
    );
    assert!(
        stderr.contains("tracked.txt"),
        "clean-mode failure must identify the tracked file that was mutated; stderr={stderr}"
    );
    assert_eq!(
        fs::read_to_string(guest.join("tracked.txt")).expect("read mutated tracked source"),
        "mutated\n",
        "failing clean mode should leave the mutated tracked source in place for diagnosis"
    );
}

#[test]
fn agent_harbor_starting_point_clean_mode_recursively_reports_dirty_submodule_paths() {
    let repo = repo_root();
    let stage_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-starting-point.sh");
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let submodule_source = temp.path().join("platform-source");
    let superproject = temp.path().join("agent-harbor");
    let home = temp.path().join("home");
    let home_local_bin_dir = home.join(".local").join("bin");
    let devshell_bin_dir = temp.path().join("devshell-bin");
    let sanitized_bin_dir =
        home.join(".local").join("state").join("nix").join("profile").join("bin");
    let devshell_dir = home.join(".cache").join("agent-devshells");
    let submodule_path = "platform tools";

    fs::create_dir_all(&submodule_source).expect("create submodule source");
    run_command_for_test(
        "git init recursive submodule source",
        Command::new("git").arg("-C").arg(&submodule_source).arg("init"),
    );
    fs::write(submodule_source.join("platform.txt"), "pinned\n").expect("write submodule file");
    run_command_for_test(
        "git add recursive submodule source file",
        Command::new("git")
            .arg("-C")
            .arg(&submodule_source)
            .args(["add", "platform.txt"]),
    );
    git_commit_all_for_test(&submodule_source, "seed recursive submodule source");

    fs::create_dir_all(&superproject).expect("create superproject");
    run_command_for_test(
        "git init recursive superproject",
        Command::new("git").arg("-C").arg(&superproject).arg("init"),
    );
    let common_dest = superproject
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    fs::create_dir_all(common_dest.parent().expect("common parent"))
        .expect("create common script parent");
    fs::copy(&common_script, &common_dest).expect("copy common script fixture");
    fs::write(superproject.join("flake.nix"), "{ }\n").expect("write flake marker");
    run_command_for_test(
        "git add recursive submodule",
        Command::new("git")
            .arg("-C")
            .arg(&superproject)
            .args(["-c", "protocol.file.allow=always", "submodule", "add"])
            .arg(&submodule_source)
            .arg(submodule_path),
    );
    run_command_for_test(
        "git add recursive superproject fixture",
        Command::new("git").arg("-C").arg(&superproject).args([
            "add",
            ".gitmodules",
            "flake.nix",
            submodule_path,
            "scripts/dev-vm/stages/agent-harbor-project-common.sh",
        ]),
    );
    git_commit_all_for_test(&superproject, "seed recursive submodule fixture");

    fs::create_dir_all(&home).expect("create fake HOME");
    fs::create_dir_all(&home_local_bin_dir).expect("create fake HOME bin dir");
    fs::create_dir_all(&devshell_bin_dir).expect("create fake devshell bin dir");
    fs::create_dir_all(&sanitized_bin_dir).expect("create fake sanitized PATH dir");
    fs::create_dir_all(&devshell_dir).expect("create fake devshell cache dir");
    write_fake_nix_print_dev_env(&home_local_bin_dir);
    write_fake_required_review_devshell_tools_except(&devshell_bin_dir, None);

    let output = Command::new("bash")
        .arg(&stage_script)
        .env("HOME", &home)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("AH_TEST_FAKE_DEVSHELL_PATH", &devshell_bin_dir)
        .env("AH_AGENT_DEVSHELL_DIR", &devshell_dir)
        .env("AH_AGENT_SANITIZED_TOOL_BIN_DIR", &sanitized_bin_dir)
        .env("AH_PROJECT_CODEX_SANITIZED_PATH", &sanitized_bin_dir)
        .env("AH_PROJECT_NIX_USE_SUDO", "0")
        .env("AH_PROJECT_NIX_RETRY_ATTEMPTS", "1")
        .env("AH_PROJECT_BUILD_ROOT", &superproject)
        .env("AH_STARTING_POINT_MODE", "clean")
        .env("AH_STARTING_POINT_REF", "HEAD")
        .env(
            "AH_STARTING_POINT_BUILD_COMMAND",
            "printf 'submodule-mutated\\n' > 'platform tools/platform.txt'",
        )
        .env("AH_STARTING_POINT_VERIFY_COMMAND", "")
        .reliable_output()
        .expect("run starting-point stage");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "clean starting-point stage must fail when a submodule tracked file is mutated; stderr={stderr}"
    );
    assert!(
        stderr.contains("tracked source cleanliness check")
            && stderr.contains("clean starting-point materialization left tracked source dirty in submodule 'platform tools'")
            && stderr.contains("platform.txt"),
        "recursive clean-mode failure must identify the dirty submodule path and tracked file; stderr={stderr}"
    );
    assert!(
        !stderr.contains("left tracked source dirty in superproject"),
        "submodule worktree dirtiness must be reported from the recursive submodule audit instead of being flattened into the superproject; stderr={stderr}"
    );
    assert_eq!(
        fs::read_to_string(superproject.join(submodule_path).join("platform.txt"))
            .expect("read mutated submodule file"),
        "submodule-mutated\n",
        "failing clean mode should leave the mutated submodule file in place for diagnosis"
    );
}

#[test]
fn agent_harbor_starting_point_dirty_mode_allows_preapplied_tracked_delta() {
    let repo = repo_root();
    let stage_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-starting-point.sh");
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let guest = temp.path().join("guest-agent-harbor");

    init_starting_point_stage_repo(&guest, &common_script);
    fs::write(guest.join("tracked.txt"), "baseline\n").expect("write baseline tracked source");
    run_command_for_test(
        "git add dirty fixture",
        Command::new("git").arg("-C").arg(&guest).args([
            "add",
            "tracked.txt",
            "scripts/dev-vm/stages/agent-harbor-project-common.sh",
        ]),
    );
    git_commit_all_for_test(&guest, "seed dirty fixture");

    fs::write(guest.join("tracked.txt"), "dirty delta\n").expect("write preapplied dirty delta");
    let output = Command::new("bash")
        .arg(&stage_script)
        .env("AH_PROJECT_BUILD_ROOT", &guest)
        .env("AH_STARTING_POINT_MODE", "dirty")
        .env("AH_STARTING_POINT_REF", "HEAD")
        .env("AH_WORKSPACE_DELTA_APPLIED", "1")
        .env("AH_STARTING_POINT_BUILD_COMMAND", "")
        .env("AH_STARTING_POINT_VERIFY_COMMAND", "")
        .reliable_output()
        .expect("run starting-point stage");
    if !output.status.success() {
        let log = write_test_log(
            "agent_harbor_starting_point_dirty_mode_allows_preapplied_tracked_delta",
            &output,
        );
        panic!(
            "dirty starting-point stage failed; full output written to {}",
            log.display()
        );
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("dirty mode: using pre-applied ah-workspace-delta state"),
        "dirty starting-point stage must accept an already-applied tracked delta; stderr={stderr}"
    );
    assert_eq!(
        fs::read_to_string(guest.join("tracked.txt")).expect("read dirty tracked source"),
        "dirty delta\n",
        "dirty mode must preserve its preapplied tracked delta"
    );
    let dirty_status = command_stdout_for_test(
        "git status after dirty starting-point stage",
        Command::new("git").arg("-C").arg(&guest).args([
            "status",
            "--short",
            "--untracked-files=no",
        ]),
    );
    assert!(
        dirty_status.contains("tracked.txt"),
        "dirty mode must remain allowed to contain the preapplied tracked delta; status={dirty_status:?}"
    );
}

#[test]
fn agent_harbor_project_common_prefers_cached_devshell_exec_for_commands() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let bin_dir = temp.path().join("bin");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    let log_path = temp.path().join("invocations.log");

    let devshell_script = bin_dir.join("ah-agent-devshell-exec");
    fs::write(
        &devshell_script,
        r#"#!/usr/bin/env bash
{
  printf 'devshell\n'
  printf 'shell=%s\n' "${AH_AGENT_NIX_DEVSHELL:-}"
  printf 'args=%s\n' "$*"
} >> "$AH_TEST_NIX_LOG"
"#,
    )
    .expect("write fake devshell wrapper");
    fs::set_permissions(&devshell_script, fs::Permissions::from_mode(0o755))
        .expect("chmod fake devshell wrapper");

    let nix_script = bin_dir.join("nix");
    fs::write(
        &nix_script,
        r#"#!/usr/bin/env bash
printf 'nix\n' >> "$AH_TEST_NIX_LOG"
exit 42
"#,
    )
    .expect("write fake nix");
    fs::set_permissions(&nix_script, fs::Permissions::from_mode(0o755)).expect("chmod fake nix");

    let sudo_script = bin_dir.join("sudo");
    fs::write(
        &sudo_script,
        r#"#!/usr/bin/env bash
printf 'sudo\n' >> "$AH_TEST_NIX_LOG"
exit 42
"#,
    )
    .expect("write fake sudo");
    fs::set_permissions(&sudo_script, fs::Permissions::from_mode(0o755)).expect("chmod fake sudo");

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
AH_NIX_DEVSHELL=lean ah_project_run_devshell_command bash -lc 'cargo check --workspace'
"#,
        )
        .arg("--")
        .arg(&common_script)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("AH_TEST_NIX_LOG", &log_path)
        .env_remove("AH_AGENT_NIX_DEVSHELL")
        .reliable_output()
        .expect("run helper with fake devshell wrapper");

    if !output.status.success() {
        let log = write_test_log(
            "agent_harbor_project_common_prefers_cached_devshell_exec_for_commands",
            &output,
        );
        panic!(
            "project common helper failed; full output written to {}",
            log.display()
        );
    }

    let log = fs::read_to_string(&log_path).expect("read invocation log");
    assert!(
        log.contains("devshell\n"),
        "helper should use the cached devshell wrapper; log={log:?}"
    );
    assert!(
        log.contains("shell=lean"),
        "helper should pass the configured devshell name to the wrapper; log={log:?}"
    );
    assert!(
        log.contains("args=bash -lc cargo check --workspace"),
        "helper should preserve command arguments for the cached wrapper; log={log:?}"
    );
    assert!(
        !log.contains("nix\n") && !log.contains("sudo\n"),
        "cached devshell execution must not call nix or sudo; log={log:?}"
    );
}

#[test]
fn agent_harbor_project_common_cached_devshell_exec_defaults_to_default_shell() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let bin_dir = temp.path().join("bin");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    let log_path = temp.path().join("invocations.log");

    let devshell_script = bin_dir.join("ah-agent-devshell-exec");
    fs::write(
        &devshell_script,
        r#"#!/usr/bin/env bash
{
  printf 'shell=%s\n' "${AH_AGENT_NIX_DEVSHELL:-}"
  printf 'args=%s\n' "$*"
} >> "$AH_TEST_NIX_LOG"
"#,
    )
    .expect("write fake devshell wrapper");
    fs::set_permissions(&devshell_script, fs::Permissions::from_mode(0o755))
        .expect("chmod fake devshell wrapper");

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
ah_project_run_devshell_command true
"#,
        )
        .arg("--")
        .arg(&common_script)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("AH_TEST_NIX_LOG", &log_path)
        .env_remove("AH_AGENT_NIX_DEVSHELL")
        .env_remove("AH_NIX_DEVSHELL")
        .reliable_output()
        .expect("run helper with fake devshell wrapper");

    if !output.status.success() {
        let log = write_test_log(
            "agent_harbor_project_common_cached_devshell_exec_defaults_to_default_shell",
            &output,
        );
        panic!(
            "project common helper failed; full output written to {}",
            log.display()
        );
    }

    let log = fs::read_to_string(&log_path).expect("read invocation log");
    assert!(
        log.contains("shell=default"),
        "helper should use the same default shell name for cached execution and cached installation; log={log:?}"
    );
    assert!(
        log.contains("args=true"),
        "helper should preserve command arguments for the cached wrapper; log={log:?}"
    );
}

#[test]
fn agent_harbor_bootstrap_final_verification_prefers_cached_devshell_with_direct_fallback() {
    let repo = repo_root();
    let stages = repo.join("scripts").join("dev-vm").join("stages");
    let common_script = stages.join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let project_dir = temp.path().join("project");
    let devshell_bin_dir = temp.path().join("devshell-bin");
    fs::create_dir_all(&project_dir).expect("create project fixture dir");
    fs::create_dir_all(&devshell_bin_dir).expect("create devshell fixture bin dir");
    write_fake_required_review_devshell_tools_except(&devshell_bin_dir, None);
    write_fake_executable(&devshell_bin_dir, "true");

    let host_path = std::env::var_os("PATH").unwrap_or_default();
    let host_path_without_cached_wrapper = std::env::split_paths(&host_path)
        .filter(|dir| !dir.join("ah-agent-devshell-exec").is_file())
        .collect::<Vec<_>>();
    let host_path_without_cached_wrapper =
        std::env::join_paths(host_path_without_cached_wrapper).expect("join fixture PATH");

    let cached_wrapper = r#"#!/usr/bin/env bash
set -euo pipefail
{
  printf 'cached|shell=%s|args=' "${AH_AGENT_NIX_DEVSHELL:-}"
  printf '%q ' "$@"
  printf '\n'
  printf 'cached|required=%s\n' "${AH_PROJECT_CACHED_DEVSHELL_REQUIRED_COMMANDS:-}"
} >>"${AH_TEST_BOOTSTRAP_INVOCATION_LOG:?}"

bash_path="${BASH:-}"
if [[ "$bash_path" != /* ]]; then
  bash_path="$(command -v bash)"
fi
if [[ "${1:-}" == "bash" ]]; then
  shift
  PATH="${AH_TEST_FAKE_DEVSHELL_PATH:?}" exec "$bash_path" "$@"
fi
PATH="${AH_TEST_FAKE_DEVSHELL_PATH:?}" exec "$@"
"#;
    let fake_nix = r#"#!/usr/bin/env bash
set -euo pipefail
{
  printf 'nix|args='
  printf '%q ' "$@"
  printf '\n'
  printf 'nix|required=%s\n' "${AH_PROJECT_CACHED_DEVSHELL_REQUIRED_COMMANDS:-}"
} >>"${AH_TEST_BOOTSTRAP_INVOCATION_LOG:?}"

if [[ "${AH_TEST_EXPECT_NO_NIX:-0}" == "1" ]]; then
  echo "FAIL: final verification called nix despite a cached devshell wrapper" >&2
  exit 86
fi

if [[ "$#" -ne 3 || "${1:-}" != "print-dev-env" || "${2:-}" != "path:.#ci" || "${3:-}" != "--accept-flake-config" ]]; then
  echo "FAIL: fake nix expected a bounded print-dev-env realization" >&2
  exit 64
fi

cat <<'ENV'
[[ "${AH_DEVSHELL_SKIP_WORKSPACE_SETUP:-}" == "$BASHPID" ]] || return 87
export PATH="$AH_TEST_FAKE_DEVSHELL_PATH:$PATH"
export AH_TEST_BOOTSTRAP_UNRELATED_HOOK=preserved
ENV
"#;

    let bootstrap_cases = [
        (
            "linux_vm",
            stages.join("agent-harbor-linux-vm-bootstrap.sh"),
            "echo \">>> [Linux VM bootstrap] verification\" >&2",
        ),
        (
            "devcontainer",
            stages.join("agent-harbor-devcontainer-bootstrap.sh"),
            "echo \">>> [SC28 bootstrap] verification\" >&2",
        ),
    ];
    let mut results = Vec::new();
    let mut evidence = String::new();

    for (substrate, script_path, verification_marker) in bootstrap_cases {
        let script = fs::read_to_string(&script_path)
            .unwrap_or_else(|error| panic!("read {}: {error}", script_path.display()));
        let marker_offset = script.find(verification_marker).unwrap_or_else(|| {
            panic!(
                "{} must contain final verification marker {verification_marker:?}",
                script_path.display()
            )
        });
        let verification_block = &script[marker_offset..];
        let block_path = temp.path().join(format!("{substrate}-final-verification.sh"));
        fs::write(&block_path, verification_block)
            .unwrap_or_else(|error| panic!("write {}: {error}", block_path.display()));
        evidence.push_str(&format!(
            "=== {substrate} inspected final verification block ===\n{verification_block}\n"
        ));

        for cached in [true, false] {
            let mode = if cached { "cached" } else { "direct-fallback" };
            let bin_dir = temp.path().join(format!("{substrate}-{mode}-bin"));
            fs::create_dir_all(&bin_dir).expect("create bootstrap fixture bin dir");
            write_executable_script(&bin_dir.join("nix"), fake_nix);
            if cached {
                write_executable_script(&bin_dir.join("ah-agent-devshell-exec"), cached_wrapper);
            }

            let invocation_log = temp.path().join(format!("{substrate}-{mode}-invocations.log"));
            let path = std::env::join_paths(
                std::iter::once(bin_dir.clone())
                    .chain(std::env::split_paths(&host_path_without_cached_wrapper)),
            )
            .expect("construct bootstrap fixture PATH");
            let output = Command::new("bash")
                .arg("-c")
                .arg(
                    r#"
set -euo pipefail
source "$1"
BASE_FLAVOR=nixos
NIX_REQUIRED=1
source "$2"
"#,
                )
                .arg("--")
                .arg(&common_script)
                .arg(&block_path)
                .current_dir(&project_dir)
                .env("PATH", path)
                .env("AH_NIX_DEVSHELL", "ci")
                .env("AH_PROJECT_NIX_USE_SUDO", "0")
                .env("AH_PROJECT_NIX_RETRY_ATTEMPTS", "1")
                .env("AH_PROJECT_CODEX_SANITIZED_PATH", &devshell_bin_dir)
                .env("AH_TEST_FAKE_DEVSHELL_PATH", &devshell_bin_dir)
                .env("AH_TEST_BOOTSTRAP_INVOCATION_LOG", &invocation_log)
                .env("AH_TEST_EXPECT_NO_NIX", if cached { "1" } else { "0" })
                .reliable_output()
                .unwrap_or_else(|error| {
                    panic!("run {substrate} final verification in {mode} mode: {error}")
                });
            let invocations = fs::read_to_string(&invocation_log).unwrap_or_default();
            evidence.push_str(&format!(
                "=== {substrate} {mode} execution ===\nstatus: {}\nstdout:\n{}\nstderr:\n{}\ninvocations:\n{}\n",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
                invocations
            ));
            results.push((substrate, mode, cached, output, invocations));
        }
    }

    let evidence_log = write_test_evidence_log(
        "agent_harbor_bootstrap_final_verification_prefers_cached_devshell_with_direct_fallback",
        evidence.as_bytes(),
    );
    let expected_commands = REQUIRED_REVIEW_DEVSHELL_TOOLS.to_vec();

    for (substrate, mode, cached, output, invocations) in results {
        assert!(
            output.status.success(),
            "{substrate} final verification failed in {mode} mode; full evidence written to {}",
            evidence_log.display()
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("development environment: usable"),
            "{substrate} {mode} verification did not complete the true probe; full evidence written to {}",
            evidence_log.display()
        );

        let invocation_kind = if cached { "cached" } else { "nix" };
        let command_invocations = invocations
            .lines()
            .filter(|line| {
                if cached {
                    line.starts_with("cached|shell=") && line.contains("|args=")
                } else {
                    line.starts_with("nix|args=")
                }
            })
            .count();
        assert_eq!(
            command_invocations,
            2,
            "{substrate} {mode} must run true and required-tool verification through {invocation_kind}; full evidence written to {}",
            evidence_log.display()
        );
        let verified_command_sets = invocations
            .lines()
            .filter_map(|line| line.strip_prefix(&format!("{invocation_kind}|required=")))
            .map(|commands| commands.split_whitespace().collect::<Vec<_>>())
            .collect::<Vec<_>>();
        assert!(
            verified_command_sets.iter().any(|commands| commands == &expected_commands),
            "{substrate} {mode} did not inspect the complete required tool set; full evidence written to {}",
            evidence_log.display()
        );

        if cached {
            assert!(
                !invocations.lines().any(|line| line.starts_with("nix|")),
                "{substrate} final verification must not call nix when the cached wrapper exists; full evidence written to {}",
                evidence_log.display()
            );
            assert!(
                stderr.contains("verifying cached agent devshell shims on Codex sanitized PATH"),
                "{substrate} cached verification must retain sanitized-path shim checks; full evidence written to {}",
                evidence_log.display()
            );
        } else {
            assert!(
                stderr.contains("verifying development shell command surface"),
                "{substrate} fallback must explicitly verify the direct development shell; full evidence written to {}",
                evidence_log.display()
            );
        }
    }
}

#[test]
fn agent_harbor_cached_devshell_wrapper_marks_shell_active() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let project = temp.path().join("project");
    let bin_dir = temp.path().join("bin");
    let home = temp.path().join("home");
    let devshell_dir = temp.path().join("devshells");
    fs::create_dir_all(&project).expect("create fake project");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    fs::create_dir_all(&home).expect("create fake home");
    fs::write(project.join("flake.nix"), "{}").expect("write fake flake");
    let log_path = temp.path().join("nix.log");
    let side_effect_log = temp.path().join("workspace-side-effects.log");
    fs::write(&side_effect_log, "").expect("create workspace side-effect log");

    let nix_script = bin_dir.join("nix");
    fs::write(
        &nix_script,
        r#"#!/usr/bin/env bash
printf 'nix %s\n' "$*" >> "$AH_TEST_NIX_LOG"
if [[ "${1:-}" == "print-dev-env" ]]; then
  cat <<'ENV'
export PATH="/cached/bin:${PATH:-}"
export PKG_CONFIG_PATH="/cached/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
if [[ "${AH_DEVSHELL_SKIP_WORKSPACE_SETUP:-}" != "$BASHPID" ]]; then
  printf 'serialized-shell-hook-ran-workspace-setup\n' >> "$AH_TEST_WORKSPACE_SIDE_EFFECT_LOG"
  return 73
fi
ENV
  exit 0
fi
exit 42
"#,
    )
    .expect("write fake nix");
    fs::set_permissions(&nix_script, fs::Permissions::from_mode(0o755)).expect("chmod fake nix");

    let sudo_script = bin_dir.join("sudo");
    fs::write(
        &sudo_script,
        r#"#!/usr/bin/env bash
exit 1
"#,
    )
    .expect("write fake sudo");
    fs::set_permissions(&sudo_script, fs::Permissions::from_mode(0o755)).expect("chmod fake sudo");

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
ah_project_install_cached_devshell "$2"
AH_DEVSHELL_SKIP_WORKSPACE_SETUP=caller-value \
  "$HOME/.local/bin/ah-agent-devshell-exec" bash -c \
    'printf "shell=%s\nmode=%s\npkg=%s\nskip=%s\n" "${IN_NIX_SHELL:-}" "${AH_DEV_MODE:-}" "${PKG_CONFIG_PATH:-}" "${AH_DEVSHELL_SKIP_WORKSPACE_SETUP-<unset>}"'
"#,
        )
        .arg("--")
        .arg(&common_script)
        .arg(&project)
        // The test runner selects the test snapshots daemon for this test
        // process; the wrapper's own environment is what is under test.
        .env_remove("AH_DEV_MODE")
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("HOME", &home)
        .env("AH_AGENT_DEVSHELL_DIR", &devshell_dir)
        .env("AH_AGENT_NIX_DEVSHELL", "lean")
        .env("AH_PROJECT_NIX_USE_SUDO", "0")
        .env("AH_TEST_NIX_LOG", &log_path)
        .env("AH_TEST_WORKSPACE_SIDE_EFFECT_LOG", &side_effect_log)
        .reliable_output()
        .expect("install and run cached devshell wrapper");

    let (evidence_log, evidence_size) = write_test_log_with_artifacts(
        "agent_harbor_cached_devshell_wrapper_marks_shell_active",
        &output,
        &[
            ("nix-invocations", log_path.as_path()),
            ("workspace-side-effects", side_effect_log.as_path()),
        ],
    );
    let evidence = format!(
        "full evidence: {} ({} bytes)",
        evidence_log.display(),
        evidence_size
    );
    assert!(
        output.status.success(),
        "cached devshell wrapper test failed; {evidence}"
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout
            .lines()
            .any(|line| line.strip_prefix("shell=").is_some_and(|value| !value.is_empty())),
        "cached wrapper must expose a non-empty IN_NIX_SHELL for scripts/nix-env.sh; stdout={stdout:?}; {evidence}"
    );
    assert!(
        stdout.lines().any(|line| line == "mode="),
        "cached wrapper must not select the test snapshots daemon (AH_DEV_MODE): agents it \
         runs reach the production daemon (specs/FS-Snapshots/FS-Snapshots-Overview.md \
         § \"Development Mode\"); stdout={stdout:?}; {evidence}"
    );
    assert!(
        stdout.contains("pkg=/cached/pkgconfig"),
        "cached wrapper must source the cached nix print-dev-env payload; stdout={stdout:?}; {evidence}"
    );
    assert!(
        stdout.contains("skip=caller-value"),
        "cached wrapper must restore the caller's marker before executing its command; stdout={stdout:?}; {evidence}"
    );

    let log = fs::read_to_string(&log_path).expect("read fake nix log");
    assert_eq!(
        log.lines().filter(|line| line.starts_with("nix ")).count(),
        1,
        "running through the cached wrapper must not call nix again; log={log:?}; {evidence}"
    );
    assert_eq!(
        fs::read_to_string(&side_effect_log).expect("read workspace side-effect log"),
        "",
        "cached commands must source the serialized environment without rerunning workspace setup; {evidence}"
    );
}

#[test]
fn agent_harbor_cached_devshell_install_stays_in_faked_home_when_system_install_is_disabled() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let project = temp.path().join("project");
    let bin_dir = temp.path().join("bin");
    let home = temp.path().join("home");
    let devshell_dir = temp.path().join("devshells");
    fs::create_dir_all(&project).expect("create fake project");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    fs::create_dir_all(&home).expect("create fake home");
    fs::write(project.join("flake.nix"), "{}").expect("write fake flake");

    let nix_script = bin_dir.join("nix");
    fs::write(
        &nix_script,
        r#"#!/usr/bin/env bash
if [[ "${1:-}" == "print-dev-env" ]]; then
  cat <<'ENV'
export PATH="/cached/bin:${PATH:-}"
ENV
  exit 0
fi
exit 42
"#,
    )
    .expect("write fake nix");
    fs::set_permissions(&nix_script, fs::Permissions::from_mode(0o755)).expect("chmod fake nix");

    // sudo that "works": without the AH_TEST_NO_SYSTEM_DEVSHELL_INSTALL
    // gate the installer takes the sudo branch and runs `sudo -n install`
    // through this no-op, so the wrapper never lands in the faked home and
    // the assertions below fail. With the gate the installer must take the
    // user branch even though sudo succeeds.
    let sudo_script = bin_dir.join("sudo");
    fs::write(&sudo_script, "#!/usr/bin/env bash\nexit 0\n").expect("write fake sudo");
    fs::set_permissions(&sudo_script, fs::Permissions::from_mode(0o755)).expect("chmod fake sudo");

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
ah_project_install_cached_devshell "$2"
"#,
        )
        .arg("--")
        .arg(&common_script)
        .arg(&project)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("HOME", &home)
        .env("AH_AGENT_DEVSHELL_DIR", &devshell_dir)
        .env("AH_PROJECT_NIX_USE_SUDO", "0")
        .env("AH_TEST_NO_SYSTEM_DEVSHELL_INSTALL", "1")
        .reliable_output()
        .expect("install cached devshell wrapper");
    if !output.status.success() {
        let log = write_test_log(
            "agent_harbor_cached_devshell_install_stays_in_faked_home_when_system_install_is_disabled",
            &output,
        );
        panic!(
            "cached devshell install failed; full output written to {}",
            log.display()
        );
    }

    let wrapper = home.join(".local/bin/ah-agent-devshell-exec");
    assert!(
        wrapper.is_file(),
        "installer must place the wrapper in the faked home when the system install is disabled"
    );
    let run = Command::new(&wrapper)
        .arg("true")
        .env("AH_AGENT_DEVSHELL_DIR", &devshell_dir)
        .reliable_output()
        .expect("run installed wrapper");
    assert!(
        run.status.success(),
        "installed wrapper must source the cached env and exec; stderr={:?}",
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
fn agent_harbor_project_common_rejects_cached_devshell_without_codex() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let bin_dir = temp.path().join("bin");
    let devshell_bin_dir = temp.path().join("devshell-bin");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    fs::create_dir_all(&devshell_bin_dir).expect("create fake devshell bin dir");

    write_fake_cached_devshell_exec(&bin_dir);
    write_fake_required_review_devshell_tools_except(&devshell_bin_dir, Some("codex"));

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
ah_project_verify_cached_devshell_agent_clis
printf 'unexpected success\n'
"#,
        )
        .arg("--")
        .arg(&common_script)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("AH_TEST_FAKE_DEVSHELL_PATH", &devshell_bin_dir)
        .reliable_output()
        .expect("run helper with fake devshell wrapper");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "cached devshell verification must fail when codex is missing; stdout={stdout:?} stderr={stderr:?}"
    );
    assert!(
        stderr.contains("cached agent devshell cannot resolve codex"),
        "failure should name the missing agent CLI; stderr={stderr:?}"
    );
    assert!(
        !stderr.contains("cached agent devshell cannot resolve cargo-nextest")
            && !stderr.contains("cached agent devshell cannot resolve prek")
            && !stderr.contains("cached agent devshell cannot resolve rg")
            && !stderr.contains("cached agent devshell cannot resolve prettier")
            && !stderr.contains("cached agent devshell cannot resolve addlicense"),
        "fake test/search tools should prove this failure is specifically for codex; stderr={stderr:?}"
    );
    assert!(
        !stdout.contains("unexpected success"),
        "caller must stop after the verifier failure; stdout={stdout:?}"
    );
}

#[test]
fn agent_harbor_project_common_rejects_cached_devshell_without_cargo() {
    assert_cached_devshell_missing_tool_is_reported("cargo");
}

#[test]
fn agent_harbor_project_common_rejects_cached_devshell_without_cargo_sort() {
    assert_cached_devshell_missing_tool_is_reported("cargo-sort");
}

#[test]
fn agent_harbor_project_common_rejects_cached_devshell_without_cargo_nextest() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let bin_dir = temp.path().join("bin");
    let devshell_bin_dir = temp.path().join("devshell-bin");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    fs::create_dir_all(&devshell_bin_dir).expect("create fake devshell bin dir");

    write_fake_cached_devshell_exec(&bin_dir);
    write_fake_required_review_devshell_tools_except(&devshell_bin_dir, Some("cargo-nextest"));

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
ah_project_verify_cached_devshell_agent_clis
printf 'unexpected success\n'
"#,
        )
        .arg("--")
        .arg(&common_script)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("AH_TEST_FAKE_DEVSHELL_PATH", &devshell_bin_dir)
        .reliable_output()
        .expect("run helper with fake devshell wrapper");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "cached devshell verification must fail when cargo-nextest is missing; stdout={stdout:?} stderr={stderr:?}"
    );
    assert!(
        stderr.contains("cached agent devshell cannot resolve cargo-nextest"),
        "failure should name the missing cargo-nextest test runner; stderr={stderr:?}"
    );
    assert!(
        !stderr.contains("cached agent devshell cannot resolve codex"),
        "fake codex should prove this failure is specifically for cargo-nextest; stderr={stderr:?}"
    );
    assert!(
        !stderr.contains("cached agent devshell cannot resolve just"),
        "fake just should prove this failure is specifically for cargo-nextest; stderr={stderr:?}"
    );
    assert!(
        !stderr.contains("cached agent devshell cannot resolve prek"),
        "fake prek should prove this failure is specifically for cargo-nextest; stderr={stderr:?}"
    );
    assert!(
        !stderr.contains("cached agent devshell cannot resolve rg"),
        "fake rg should prove this failure is specifically for cargo-nextest; stderr={stderr:?}"
    );
    assert!(
        !stderr.contains("cached agent devshell cannot resolve prettier"),
        "fake prettier should prove this failure is specifically for cargo-nextest; stderr={stderr:?}"
    );
    assert!(
        !stderr.contains("cached agent devshell cannot resolve addlicense"),
        "fake addlicense should prove this failure is specifically for cargo-nextest; stderr={stderr:?}"
    );
    assert!(
        !stdout.contains("unexpected success"),
        "caller must stop after the verifier failure; stdout={stdout:?}"
    );
}

#[test]
fn agent_harbor_project_common_rejects_cached_devshell_without_just() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let bin_dir = temp.path().join("bin");
    let devshell_bin_dir = temp.path().join("devshell-bin");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    fs::create_dir_all(&devshell_bin_dir).expect("create fake devshell bin dir");

    write_fake_cached_devshell_exec(&bin_dir);
    write_fake_required_review_devshell_tools_except(&devshell_bin_dir, Some("just"));

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
ah_project_verify_cached_devshell_agent_clis
printf 'unexpected success\n'
"#,
        )
        .arg("--")
        .arg(&common_script)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("AH_TEST_FAKE_DEVSHELL_PATH", &devshell_bin_dir)
        .reliable_output()
        .expect("run helper with fake devshell wrapper");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "cached devshell verification must fail when just is missing; stdout={stdout:?} stderr={stderr:?}"
    );
    assert!(
        stderr.contains("cached agent devshell cannot resolve just"),
        "failure should name the missing just wrapper; stderr={stderr:?}"
    );
    assert!(
        !stderr.contains("cached agent devshell cannot resolve codex")
            && !stderr.contains("cached agent devshell cannot resolve cargo-nextest")
            && !stderr.contains("cached agent devshell cannot resolve prek")
            && !stderr.contains("cached agent devshell cannot resolve rg")
            && !stderr.contains("cached agent devshell cannot resolve prettier")
            && !stderr.contains("cached agent devshell cannot resolve addlicense"),
        "fake agent/test/search tools should prove this failure is specifically for just; stderr={stderr:?}"
    );
    assert!(
        !stdout.contains("unexpected success"),
        "caller must stop after the verifier failure; stdout={stdout:?}"
    );
}

#[test]
fn agent_harbor_project_common_rejects_cached_devshell_without_rg() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let bin_dir = temp.path().join("bin");
    let devshell_bin_dir = temp.path().join("devshell-bin");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    fs::create_dir_all(&devshell_bin_dir).expect("create fake devshell bin dir");

    write_fake_cached_devshell_exec(&bin_dir);
    write_fake_required_review_devshell_tools_except(&devshell_bin_dir, Some("rg"));

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
ah_project_verify_cached_devshell_agent_clis
printf 'unexpected success\n'
"#,
        )
        .arg("--")
        .arg(&common_script)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("AH_TEST_FAKE_DEVSHELL_PATH", &devshell_bin_dir)
        .reliable_output()
        .expect("run helper with fake devshell wrapper");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "cached devshell verification must fail when rg is missing; stdout={stdout:?} stderr={stderr:?}"
    );
    assert!(
        stderr.contains("cached agent devshell cannot resolve rg"),
        "failure should name the missing ripgrep binary; stderr={stderr:?}"
    );
    assert!(
        !stderr.contains("cached agent devshell cannot resolve codex")
            && !stderr.contains("cached agent devshell cannot resolve cargo-nextest")
            && !stderr.contains("cached agent devshell cannot resolve just")
            && !stderr.contains("cached agent devshell cannot resolve prek")
            && !stderr.contains("cached agent devshell cannot resolve prettier")
            && !stderr.contains("cached agent devshell cannot resolve addlicense"),
        "fake agent/test tools should prove this failure is specifically for rg; stderr={stderr:?}"
    );
    assert!(
        !stdout.contains("unexpected success"),
        "caller must stop after the verifier failure; stdout={stdout:?}"
    );
}

#[test]
fn agent_harbor_project_common_rejects_cached_devshell_without_prek() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let bin_dir = temp.path().join("bin");
    let devshell_bin_dir = temp.path().join("devshell-bin");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    fs::create_dir_all(&devshell_bin_dir).expect("create fake devshell bin dir");

    write_fake_cached_devshell_exec(&bin_dir);
    write_fake_required_review_devshell_tools_except(&devshell_bin_dir, Some("prek"));

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
ah_project_verify_cached_devshell_agent_clis
printf 'unexpected success\n'
"#,
        )
        .arg("--")
        .arg(&common_script)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("AH_TEST_FAKE_DEVSHELL_PATH", &devshell_bin_dir)
        .reliable_output()
        .expect("run helper with fake devshell wrapper");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "cached devshell verification must fail when prek is missing; stdout={stdout:?} stderr={stderr:?}"
    );
    assert!(
        stderr.contains("cached agent devshell cannot resolve prek"),
        "failure should name the missing pre-commit runner; stderr={stderr:?}"
    );
    assert!(
        !stderr.contains("cached agent devshell cannot resolve codex")
            && !stderr.contains("cached agent devshell cannot resolve cargo-nextest")
            && !stderr.contains("cached agent devshell cannot resolve just")
            && !stderr.contains("cached agent devshell cannot resolve rg")
            && !stderr.contains("cached agent devshell cannot resolve prettier")
            && !stderr.contains("cached agent devshell cannot resolve addlicense"),
        "fake agent/test/search tools should prove this failure is specifically for prek; stderr={stderr:?}"
    );
    assert!(
        !stdout.contains("unexpected success"),
        "caller must stop after the verifier failure; stdout={stdout:?}"
    );
}

#[test]
fn agent_harbor_project_common_rejects_cached_devshell_without_prettier() {
    assert_cached_devshell_missing_tool_is_reported("prettier");
}

#[test]
fn agent_harbor_project_common_rejects_cached_devshell_without_addlicense() {
    assert_cached_devshell_missing_tool_is_reported("addlicense");
}

#[test]
fn agent_harbor_cached_devshell_tool_shims_work_from_codex_sanitized_path() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let project = temp.path().join("project");
    let bin_dir = temp.path().join("bin");
    let home = temp.path().join("home");
    let devshell_dir = temp.path().join("devshells");
    let devshell_bin_dir = temp.path().join("devshell-bin");
    fs::create_dir_all(&project).expect("create fake project");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    fs::create_dir_all(&home).expect("create fake home");
    fs::create_dir_all(&devshell_bin_dir).expect("create fake devshell bin dir");
    fs::write(project.join("flake.nix"), "{}").expect("write fake flake");

    write_fake_required_review_devshell_tools_except(&devshell_bin_dir, None);

    let nix_script = bin_dir.join("nix");
    fs::write(
        &nix_script,
        r#"#!/usr/bin/env bash
if [[ "${1:-}" == "print-dev-env" ]]; then
  printf 'export PATH="%s:${PATH:-}"\n' "$AH_TEST_FAKE_DEVSHELL_PATH"
  exit 0
fi
exit 42
"#,
    )
    .expect("write fake nix");
    fs::set_permissions(&nix_script, fs::Permissions::from_mode(0o755)).expect("chmod fake nix");

    let sudo_script = bin_dir.join("sudo");
    fs::write(
        &sudo_script,
        r#"#!/usr/bin/env bash
exit 1
"#,
    )
    .expect("write fake sudo");
    fs::set_permissions(&sudo_script, fs::Permissions::from_mode(0o755)).expect("chmod fake sudo");

    let sanitized_path = format!(
        "{}:{}:{}:/bin:/usr/bin",
        home.join(".nix-profile/bin").display(),
        temp.path().join("missing-nix-profile/bin").display(),
        home.join(".local/state/nix/profile/bin").display()
    );

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
ah_project_install_cached_devshell "$2"
export PATH="$HOME/.local/bin:$PATH"
export AH_PROJECT_CODEX_SANITIZED_PATH="$3"
ah_project_verify_cached_devshell_agent_clis
for cmd in $AH_TEST_REQUIRED_REVIEW_DEVSHELL_TOOLS; do
  PATH="$3" command -v "$cmd"
  PATH="$3" "$cmd"
done
"#,
        )
        .arg("--")
        .arg(&common_script)
        .arg(&project)
        .arg(&sanitized_path)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("HOME", &home)
        .env("AH_AGENT_DEVSHELL_DIR", &devshell_dir)
        .env("AH_AGENT_NIX_DEVSHELL", "lean")
        .env("AH_PROJECT_NIX_USE_SUDO", "0")
        .env("AH_TEST_FAKE_DEVSHELL_PATH", &devshell_bin_dir)
        .env(
            "AH_TEST_REQUIRED_REVIEW_DEVSHELL_TOOLS",
            REQUIRED_REVIEW_DEVSHELL_TOOLS.join(" "),
        )
        .reliable_output()
        .expect("install and execute cached devshell tool shims");

    if !output.status.success() {
        let log = write_test_log(
            "agent_harbor_cached_devshell_tool_shims_work_from_codex_sanitized_path",
            &output,
        );
        panic!(
            "cached devshell shim test failed; full output written to {}",
            log.display()
        );
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let shim_bin_dir = home.join(".local/state/nix/profile/bin");
    for cmd in REQUIRED_REVIEW_DEVSHELL_TOOLS {
        assert!(
            stdout.contains(&shim_bin_dir.join(cmd).display().to_string()),
            "sanitized PATH should resolve {cmd} through the installed shim; stdout={stdout:?}"
        );
    }
}

#[test]
fn agent_harbor_project_common_rejects_missing_codex_sanitized_path_shims() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let bin_dir = temp.path().join("bin");
    let devshell_bin_dir = temp.path().join("devshell-bin");
    let sanitized_bin_dir = temp.path().join("sanitized-bin");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    fs::create_dir_all(&devshell_bin_dir).expect("create fake devshell bin dir");
    fs::create_dir_all(&sanitized_bin_dir).expect("create fake sanitized bin dir");

    write_fake_cached_devshell_exec(&bin_dir);
    write_fake_required_review_devshell_tools_except(&devshell_bin_dir, None);

    let sanitized_path = format!("{}:/bin:/usr/bin", sanitized_bin_dir.display());
    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
export AH_PROJECT_CODEX_SANITIZED_PATH="$2"
ah_project_verify_cached_devshell_agent_clis
printf 'unexpected success\n'
"#,
        )
        .arg("--")
        .arg(&common_script)
        .arg(&sanitized_path)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("AH_TEST_FAKE_DEVSHELL_PATH", &devshell_bin_dir)
        .reliable_output()
        .expect("run helper with fake devshell wrapper and missing sanitized shims");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr_lines: Vec<&str> = stderr.lines().collect();
    assert!(
        !output.status.success(),
        "cached devshell verification must fail when Codex sanitized PATH shims are missing; stdout={stdout:?} stderr={stderr:?}"
    );
    for cmd in REQUIRED_REVIEW_DEVSHELL_TOOLS {
        let missing_sanitized_line =
            format!("FAIL: cached agent devshell sanitized PATH cannot resolve {cmd}");
        let unexpected_devshell_line = format!("FAIL: cached agent devshell cannot resolve {cmd}");
        assert!(
            stderr_lines.contains(&missing_sanitized_line.as_str()),
            "failure should name {cmd} when it is present in the devshell but absent from Codex's sanitized PATH; stderr={stderr:?}"
        );
        assert!(
            !stderr_lines.contains(&unexpected_devshell_line.as_str()),
            "the first-stage devshell check should pass for {cmd} before the sanitized PATH check fails; stderr={stderr:?}"
        );
    }
    assert!(
        !stdout.contains("unexpected success"),
        "caller must stop after the sanitized PATH verifier failure; stdout={stdout:?}"
    );
}

#[test]
fn agent_harbor_project_common_warms_configured_nix_devshell() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let bin_dir = temp.path().join("bin");
    let build_root = temp.path().join("agent-harbor");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    fs::create_dir_all(&build_root).expect("create fake build root");
    fs::write(build_root.join("flake.nix"), "{ outputs = _: {}; }\n").expect("write fake flake");
    let log_path = temp.path().join("invocations.log");

    let nix_script = bin_dir.join("nix");
    fs::write(
        &nix_script,
        r#"#!/usr/bin/env bash
printf 'args=%s\n' "$*" >> "$AH_TEST_NIX_LOG"
if [[ "${1:-}" == "print-dev-env" ]]; then
  cat <<'ENV'
[[ "${AH_DEVSHELL_SKIP_WORKSPACE_SETUP:-}" == "$BASHPID" ]] || return 91
export AH_TEST_WARM_DEVSHELL=1
ENV
fi
"#,
    )
    .expect("write fake nix");
    fs::set_permissions(&nix_script, fs::Permissions::from_mode(0o755)).expect("chmod fake nix");

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
AH_NIX_DEVSHELL=ci ah_project_warm_nix_develop "$2"
"#,
        )
        .arg("--")
        .arg(&common_script)
        .arg(&build_root)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("AH_TEST_NIX_LOG", &log_path)
        .env("AH_PROJECT_NIX_USE_SUDO", "0")
        .reliable_output()
        .expect("run helper with fake nix");

    if !output.status.success() {
        let log = write_test_log(
            "agent_harbor_project_common_warms_configured_nix_devshell",
            &output,
        );
        panic!(
            "project common helper failed; full output written to {}",
            log.display()
        );
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("warming nix develop path:.#ci"),
        "helper should report the configured devshell ref; stderr={stderr:?}"
    );
    let log = fs::read_to_string(&log_path).expect("read invocation log");
    assert!(
        log.contains("args=print-dev-env path:.#ci --accept-flake-config")
            && !log.contains("args=develop"),
        "helper should realize and source the configured devshell without rerunning interactive setup; log={log:?}"
    );
}

#[test]
fn agent_harbor_project_common_runs_nix_as_current_user_with_global_nix_state() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::Builder::new()
        .prefix("ah-vm-recipe-nix-")
        .tempdir_in("/tmp")
        .expect("create socket-safe temp dir");
    let bin_dir = temp.path().join("bin");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    let log_path = temp.path().join("invocations.log");
    let nix_state_dir = temp.path().join("nix-var-nix");
    let daemon_dir = nix_state_dir.join("daemon-socket");
    let daemon_socket = daemon_dir.join("socket");
    let store_dir = temp.path().join("nix-store");
    fs::create_dir_all(&nix_state_dir).expect("create fake /nix/var/nix");
    fs::create_dir_all(&daemon_dir).expect("create fake daemon socket dir");
    fs::create_dir_all(&store_dir).expect("create fake /nix/store");
    let _daemon_listener = UnixListener::bind(&daemon_socket).expect("bind fake Nix daemon socket");

    let nix_script = bin_dir.join("nix");
    fs::write(
        &nix_script,
        r#"#!/usr/bin/env bash
{
  printf 'nix\n'
  printf 'uid=%s\n' "$(id -u)"
  printf 'home=%s\n' "${HOME:-}"
  printf 'args=%s\n' "$*"
} >> "$AH_TEST_NIX_LOG"
if [[ "${1:-}" == "print-dev-env" ]]; then
  cat <<'ENV'
[[ "${AH_DEVSHELL_SKIP_WORKSPACE_SETUP:-}" == "$BASHPID" ]] || return 91
export AH_TEST_UNRELATED_SHELL_HOOK_VALUE=preserved
ENV
fi
"#,
    )
    .expect("write fake nix");
    fs::set_permissions(&nix_script, fs::Permissions::from_mode(0o755)).expect("chmod fake nix");

    let sudo_script = bin_dir.join("sudo");
    fs::write(
        &sudo_script,
        r#"#!/usr/bin/env bash
printf 'sudo\n' >> "$AH_TEST_NIX_LOG"
exit 42
"#,
    )
    .expect("write fake sudo");
    fs::set_permissions(&sudo_script, fs::Permissions::from_mode(0o755)).expect("chmod fake sudo");

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
AH_DEVSHELL_SKIP_WORKSPACE_SETUP=caller-value \
  ah_project_run_nix_develop bash -c \
    'printf "command_marker=%s unrelated=%s\n" "${AH_DEVSHELL_SKIP_WORKSPACE_SETUP-<unset>}" "${AH_TEST_UNRELATED_SHELL_HOOK_VALUE-<unset>}" >> "$AH_TEST_NIX_LOG"'
"#,
        )
        .arg("--")
        .arg(&common_script)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("AH_TEST_NIX_LOG", &log_path)
        .env("AH_PROJECT_EFFECTIVE_UID_FOR_TEST", "605")
        .env("AH_PROJECT_NIX_GLOBAL_STATE_DIR", &nix_state_dir)
        .env("AH_PROJECT_NIX_DAEMON_SOCKET", &daemon_socket)
        .env("AH_PROJECT_NIX_STORE_DIR", &store_dir)
        .env_remove("AH_PROJECT_NIX_USE_SUDO")
        .reliable_output()
        .expect("run helper with fake nix");

    if !output.status.success() {
        let log = write_test_log(
            "agent_harbor_project_common_runs_nix_as_current_user_with_global_nix_state",
            &output,
        );
        panic!(
            "project common helper failed; full output written to {}",
            log.display()
        );
    }

    let log = fs::read_to_string(&log_path).expect("read fake nix log");
    assert!(
        log.contains("nix\n"),
        "helper should invoke nix directly; log={log:?}"
    );
    assert!(
        !log.contains("sudo\n"),
        "helper must not switch to sudo when multi-user Nix state is present; log={log:?}"
    );
    assert!(
        log.contains("args=print-dev-env path:. --accept-flake-config")
            && !log.contains("args=develop"),
        "helper should realize the environment directly as the current user; log={log:?}"
    );
    assert!(
        log.contains("command_marker=caller-value unrelated=preserved"),
        "helper should restore the caller marker while retaining unrelated shellHook behavior; log={log:?}"
    );
}

#[test]
fn agent_harbor_project_common_retries_transient_github_archive_fetch_errors() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let bin_dir = temp.path().join("bin");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    let log_path = temp.path().join("invocations.log");
    let count_path = temp.path().join("attempt-count");

    let nix_script = bin_dir.join("nix");
    fs::write(
        &nix_script,
        r#"#!/usr/bin/env bash
count=0
if [[ -r "$AH_TEST_NIX_ATTEMPT_FILE" ]]; then
  count="$(cat "$AH_TEST_NIX_ATTEMPT_FILE")"
fi
count=$((count + 1))
printf '%s\n' "$count" > "$AH_TEST_NIX_ATTEMPT_FILE"
printf 'attempt=%s args=%s\n' "$count" "$*" >> "$AH_TEST_NIX_LOG"
if [[ "$count" -eq 1 ]]; then
  cat >&2 <<'ERR'
error: unable to download 'https://github.com/oxalica/rust-overlay/archive/55660228072f38c64c4d2fd227944334dc3f4326.tar.gz': HTTP error 400

       response body:

       400: Invalid request
ERR
  exit 1
fi
printf 'nix-success\n'
"#,
    )
    .expect("write fake nix");
    fs::set_permissions(&nix_script, fs::Permissions::from_mode(0o755)).expect("chmod fake nix");

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
ah_project_run_nix develop path:.#ci --accept-flake-config --command true
"#,
        )
        .arg("--")
        .arg(&common_script)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("AH_TEST_NIX_LOG", &log_path)
        .env("AH_TEST_NIX_ATTEMPT_FILE", &count_path)
        .env("AH_PROJECT_NIX_USE_SUDO", "0")
        .env("AH_PROJECT_NIX_RETRY_ATTEMPTS", "2")
        .env("AH_PROJECT_NIX_RETRY_DELAY_SECONDS", "0")
        .reliable_output()
        .expect("run helper with transient fake nix failure");

    if !output.status.success() {
        let log = write_test_log(
            "agent_harbor_project_common_retries_transient_github_archive_fetch_errors",
            &output,
        );
        panic!(
            "project common helper failed; full output written to {}",
            log.display()
        );
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains("nix-success"),
        "helper must replay stdout from the successful retry; stdout={stdout:?} stderr={stderr:?}"
    );
    assert!(
        stderr.contains("transient fetch error"),
        "helper should explain why it retried; stderr={stderr:?}"
    );

    let log = fs::read_to_string(&log_path).expect("read fake nix log");
    assert_eq!(
        log.lines().filter(|line| line.starts_with("attempt=")).count(),
        2,
        "helper should retry the GitHub archive HTTP 400 once and then return success; log={log:?}"
    );
}

#[test]
fn agent_harbor_project_common_returns_nonretryable_nix_failure_status() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let bin_dir = temp.path().join("bin");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    let log_path = temp.path().join("invocations.log");

    let nix_script = bin_dir.join("nix");
    fs::write(
        &nix_script,
        r#"#!/usr/bin/env bash
printf 'args=%s\n' "$*" >> "$AH_TEST_NIX_LOG"
cat >&2 <<'ERR'
error: builder for '/nix/store/rustdesk-1.4.6.drv' failed due to signal 9
ERR
exit 77
"#,
    )
    .expect("write fake nix");
    fs::set_permissions(&nix_script, fs::Permissions::from_mode(0o755)).expect("chmod fake nix");

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
set +e
ah_project_run_nix develop path:.#ci --accept-flake-config --command true
status=$?
set -e
printf 'status=%s\n' "$status"
exit "$status"
"#,
        )
        .arg("--")
        .arg(&common_script)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("AH_TEST_NIX_LOG", &log_path)
        .env("AH_PROJECT_NIX_USE_SUDO", "0")
        .env("AH_PROJECT_NIX_RETRY_ATTEMPTS", "3")
        .env("AH_PROJECT_NIX_RETRY_DELAY_SECONDS", "0")
        .reliable_output()
        .expect("run helper with nonretryable fake nix failure");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(77),
        "helper must return the original nonretryable nix status; stdout={stdout:?} stderr={stderr:?}"
    );
    assert!(
        stdout.contains("status=77"),
        "helper caller should observe the nonzero nix status; stdout={stdout:?} stderr={stderr:?}"
    );
    assert!(
        stderr.contains("signal 9"),
        "helper must replay the original nix failure output; stdout={stdout:?} stderr={stderr:?}"
    );

    let log = fs::read_to_string(&log_path).expect("read fake nix log");
    assert_eq!(
        log.lines().filter(|line| line.starts_with("args=")).count(),
        1,
        "helper must not retry nonretryable builder failures; log={log:?}"
    );
}

#[test]
fn agent_harbor_project_common_uses_sudo_for_root_owned_nix_state_without_daemon() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let bin_dir = temp.path().join("bin");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    let log_path = temp.path().join("invocations.log");
    let nix_state_dir = temp.path().join("nix-var-nix");
    let nix_db_dir = nix_state_dir.join("db");
    let store_dir = temp.path().join("nix-store");
    fs::create_dir_all(&nix_db_dir).expect("create fake Nix DB");
    fs::create_dir_all(&store_dir).expect("create fake Nix store");
    fs::set_permissions(&nix_db_dir, fs::Permissions::from_mode(0o555))
        .expect("make fake Nix DB read-only");
    fs::set_permissions(&store_dir, fs::Permissions::from_mode(0o555))
        .expect("make fake Nix store read-only");

    let nix_script = bin_dir.join("nix");
    fs::write(
        &nix_script,
        r#"#!/usr/bin/env bash
{
  printf 'nix\n'
  printf 'home=%s\n' "${HOME:-}"
  printf 'args=%s\n' "$*"
} >> "$AH_TEST_NIX_LOG"
"#,
    )
    .expect("write fake nix");
    fs::set_permissions(&nix_script, fs::Permissions::from_mode(0o755)).expect("chmod fake nix");

    let sudo_script = bin_dir.join("sudo");
    fs::write(
        &sudo_script,
        r#"#!/usr/bin/env bash
printf 'sudo args=%s\n' "$*" >> "$AH_TEST_NIX_LOG"
if [[ "$1" == "-n" && "$2" == "/usr/bin/env" && "$3" == "-i" ]]; then
  shift 3
  exec /usr/bin/env -i "AH_TEST_NIX_LOG=$AH_TEST_NIX_LOG" "$@"
fi
exit 42
"#,
    )
    .expect("write fake sudo");
    fs::set_permissions(&sudo_script, fs::Permissions::from_mode(0o755)).expect("chmod fake sudo");

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
ah_project_privileged_nix_executable() {
  printf '%s\n' "$AH_TEST_NIX_BIN"
}
ah_project_run_nix print-dev-env path:.#lean --accept-flake-config
"#,
        )
        .arg("--")
        .arg(&common_script)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("AH_TEST_NIX_LOG", &log_path)
        .env("AH_TEST_NIX_BIN", &nix_script)
        .env("AH_PROJECT_EFFECTIVE_UID_FOR_TEST", "605")
        .env("AH_PROJECT_NIX_GLOBAL_STATE_DIR", &nix_state_dir)
        .env(
            "AH_PROJECT_NIX_DAEMON_SOCKET",
            temp.path().join("missing-daemon-socket"),
        )
        .env("AH_PROJECT_NIX_STORE_DIR", &store_dir)
        .env_remove("AH_PROJECT_NIX_USE_SUDO")
        .reliable_output()
        .expect("run helper with fake nix");

    fs::set_permissions(&nix_db_dir, fs::Permissions::from_mode(0o755))
        .expect("restore fake Nix DB permissions");
    fs::set_permissions(&store_dir, fs::Permissions::from_mode(0o755))
        .expect("restore fake Nix store permissions");

    if !output.status.success() {
        let log = write_test_log(
            "agent_harbor_project_common_uses_sudo_for_root_owned_nix_state_without_daemon",
            &output,
        );
        panic!(
            "project common helper failed; full output written to {}",
            log.display()
        );
    }

    let log = fs::read_to_string(&log_path).expect("read fake nix log");
    assert!(
        log.contains("sudo args=-n /usr/bin/env -i") && !log.contains("sudo args=-n true"),
        "helper should use sudo when Nix state is root-owned and no daemon socket exists; log={log:?}"
    );
    assert!(
        log.contains("home=/root"),
        "privileged Nix store access must keep root caches out of the agent home; log={log:?}"
    );
    assert!(
        log.contains("args=print-dev-env path:.#lean --accept-flake-config"),
        "helper should preserve print-dev-env arguments through sudo env; log={log:?}"
    );
}

#[test]
fn agent_harbor_project_common_forwards_only_a_trusted_canonical_ca_bundle() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let bin_dir = temp.path().join("bin");
    let trusted_dir = temp.path().join("trusted");
    let untrusted_dir = temp.path().join("untrusted");
    for dir in [&bin_dir, &trusted_dir, &untrusted_dir] {
        fs::create_dir_all(dir)
            .unwrap_or_else(|error| panic!("create fixture directory {}: {error}", dir.display()));
    }

    let trusted_ca = trusted_dir.join("ca-bundle.crt");
    let trusted_ca_link = trusted_dir.join("ca-bundle-link.crt");
    let untrusted_ca = untrusted_dir.join("fallback-ca-bundle.crt");
    fs::write(&trusted_ca, "trusted test certificate bundle\n").expect("write trusted CA bundle");
    std::os::unix::fs::symlink(&trusted_ca, &trusted_ca_link).expect("create trusted CA symlink");
    fs::write(&untrusted_ca, "untrusted fallback certificate bundle\n")
        .expect("write untrusted fallback CA bundle");
    fs::set_permissions(&trusted_ca, fs::Permissions::from_mode(0o444))
        .expect("make trusted CA bundle read-only");
    fs::set_permissions(&trusted_dir, fs::Permissions::from_mode(0o555))
        .expect("make trusted CA directory read-only");

    let invocation_log = temp.path().join("invocations.log");
    fs::write(&invocation_log, "").expect("create invocation log");
    let nix_script = bin_dir.join("nix");
    fs::write(
        &nix_script,
        r#"#!/usr/bin/env bash
{
  printf 'nix|nix_ssl=%s|ssl=%s|untrusted=%s|user_conf=%s|nix_config=%s|args=%s\n' \
    "${NIX_SSL_CERT_FILE-<unset>}" "${SSL_CERT_FILE-<unset>}" \
    "${AH_TEST_UNTRUSTED_ORIGINAL-<unset>}" "${NIX_USER_CONF_FILES-<unset>}" \
    "${NIX_CONFIG-<unset>}" "$*"
  printf 'environment-begin\n'
  /usr/bin/env
  printf 'environment-end\n'
} >> "$AH_TEST_NIX_LOG"
"#,
    )
    .expect("write fake nix");
    fs::set_permissions(&nix_script, fs::Permissions::from_mode(0o755)).expect("chmod fake nix");

    let sudo_script = bin_dir.join("sudo");
    fs::write(
        &sudo_script,
        r#"#!/usr/bin/env bash
printf 'sudo|args=%s\n' "$*" >> "$AH_TEST_NIX_LOG"
if [[ "${1:-}" == "-n" && "${2:-}" == "/usr/bin/env" && "${3:-}" == "-i" ]]; then
  shift 3
  exec /usr/bin/env -i "AH_TEST_NIX_LOG=$AH_TEST_NIX_LOG" "$@"
fi
exit 92
"#,
    )
    .expect("write fake sudo");
    fs::set_permissions(&sudo_script, fs::Permissions::from_mode(0o755)).expect("chmod fake sudo");

    fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o555))
        .expect("make fixture root read-only");
    let configured_ca = trusted_dir.join("..").join("trusted").join("ca-bundle-link.crt");
    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
eval "$(declare -f ah_project_path_is_root_controlled | sed '1s/ah_project_path_is_root_controlled/ah_project_original_path_is_root_controlled/')"
ah_project_path_is_root_controlled() {
  case "$1" in
    "$AH_TEST_TRUSTED_CA") return 0 ;;
    "$AH_TEST_UNTRUSTED_CA") return 1 ;;
    *) ah_project_original_path_is_root_controlled "$1" ;;
  esac
}
ah_project_privileged_nix_executable() {
  printf '%s\n' "$AH_TEST_NIX_BIN"
}
ah_project_run_nix print-dev-env path:.#ca-regression --accept-flake-config
unset NIX_SSL_CERT_FILE SSL_CERT_FILE
ah_project_run_nix print-dev-env path:.#ca-unconfigured --accept-flake-config
"#,
        )
        .arg("--")
        .arg(&common_script)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("AH_TEST_TRUSTED_CA", &trusted_ca)
        .env("AH_TEST_UNTRUSTED_CA", &untrusted_ca)
        .env("AH_TEST_NIX_BIN", &nix_script)
        .env("AH_TEST_NIX_LOG", &invocation_log)
        .env("AH_TEST_UNTRUSTED_ORIGINAL", "must-not-survive-env-i")
        .env("AH_PROJECT_EFFECTIVE_UID_FOR_TEST", "605")
        .env("AH_PROJECT_NIX_USE_SUDO", "1")
        .env("AH_PROJECT_NIX_RETRY_ATTEMPTS", "1")
        .env("NIX_SSL_CERT_FILE", &configured_ca)
        .env("SSL_CERT_FILE", &untrusted_ca)
        .env("NIX_USER_CONF_FILES", "/tmp/untrusted-nix.conf")
        .env("NIX_PATH", "must-not-survive-nix-path")
        .env("NIX_REMOTE", "must-not-survive-nix-remote")
        .env("CURL_CA_BUNDLE", "/tmp/must-not-survive-curl-ca.pem")
        .env("GIT_CONFIG_GLOBAL", "/tmp/must-not-survive-git-config")
        .env("GIT_SSL_CAINFO", "/tmp/must-not-survive-git-ca.pem")
        .env("SSH_AUTH_SOCK", "/tmp/must-not-survive-ssh-agent")
        .env(
            "NIX_CONFIG",
            "plugin-files = /tmp/untrusted-plugin.so\nexperimental-features = nix-command flakes",
        )
        .reliable_output()
        .expect("run trusted CA forwarding fixture");
    fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o755))
        .expect("restore fixture root permissions");

    let (evidence_log, evidence_size) = write_test_log_with_artifacts(
        "agent_harbor_project_common_forwards_only_a_trusted_canonical_ca_bundle",
        &output,
        &[("invocations", invocation_log.as_path())],
    );
    let evidence = format!(
        "full evidence: {} ({} bytes)",
        evidence_log.display(),
        evidence_size
    );
    assert!(
        output.status.success(),
        "trusted CA fixture failed; {evidence}"
    );

    let invocations = fs::read_to_string(&invocation_log)
        .unwrap_or_else(|error| panic!("read invocation log: {error}; {evidence}"));
    let canonical_ca = trusted_ca.display().to_string();
    assert_eq!(
        invocations.lines().filter(|line| line.starts_with("sudo|")).count(),
        2,
        "configured and portable unconfigured realizations must each cross sudo exactly once; invocations={invocations:?}; {evidence}"
    );
    assert_eq!(
        invocations.lines().filter(|line| line.starts_with("nix|")).count(),
        2,
        "configured and portable unconfigured realizations must each execute Nix exactly once; invocations={invocations:?}; {evidence}"
    );
    assert!(
        invocations.contains("sudo|args=-n /usr/bin/env -i"),
        "trusted CA must use the sanitized privileged invocation; invocations={invocations:?}; {evidence}"
    );
    assert!(
        invocations.contains(&format!("nix_ssl={canonical_ca}|ssl={canonical_ca}")),
        "both privileged certificate variables must receive the canonical trusted path; invocations={invocations:?}; {evidence}"
    );
    assert!(
        invocations.contains(
            "nix|nix_ssl=<unset>|ssl=<unset>|untrusted=<unset>|user_conf=<unset>|nix_config=experimental-features = nix-command flakes|args=print-dev-env path:.#ca-unconfigured --accept-flake-config"
        ),
        "privileged realization must remain portable when neither certificate variable is configured; invocations={invocations:?}; {evidence}"
    );
    assert!(
        !invocations.contains(&configured_ca.display().to_string())
            && !invocations.contains(&untrusted_ca.display().to_string()),
        "neither the noncanonical spelling nor the lower-priority untrusted fallback may be forwarded; invocations={invocations:?}; {evidence}"
    );
    let privileged_environments: Vec<_> = invocations
        .split("environment-begin\n")
        .skip(1)
        .map(|tail| {
            tail.split_once("environment-end\n")
                .unwrap_or_else(|| panic!("unterminated environment evidence; {evidence}"))
                .0
        })
        .collect();
    assert_eq!(
        privileged_environments.len(),
        2,
        "each privileged Nix execution must record its complete environment; invocations={invocations:?}; {evidence}"
    );
    for privileged_environment in &privileged_environments {
        assert!(
            privileged_environment.lines().any(|line| line == "HOME=/root")
                && privileged_environment
                    .lines()
                    .any(|line| line == "NIX_CONFIG=experimental-features = nix-command flakes"),
            "the privileged environment must retain only the reconstructed HOME and Nix config; environment={privileged_environment:?}; {evidence}"
        );
        for unsafe_name in [
            "AH_TEST_UNTRUSTED_ORIGINAL",
            "NIX_USER_CONF_FILES",
            "NIX_PATH",
            "NIX_REMOTE",
            "CURL_CA_BUNDLE",
            "GIT_CONFIG_GLOBAL",
            "GIT_SSL_CAINFO",
            "SSH_AUTH_SOCK",
        ] {
            assert!(
                !privileged_environment
                    .lines()
                    .any(|line| line.starts_with(&format!("{unsafe_name}="))),
                "env -i must exclude unsafe {unsafe_name}; environment={privileged_environment:?}; {evidence}"
            );
        }
    }
    assert!(
        !invocations.contains("must-not-survive-env-i")
            && !invocations.contains("untrusted-plugin")
            && !invocations.contains("untrusted-nix.conf")
            && !invocations.contains("must-not-survive-nix-path")
            && !invocations.contains("must-not-survive-nix-remote")
            && !invocations.contains("must-not-survive-curl-ca")
            && !invocations.contains("must-not-survive-git")
            && !invocations.contains("must-not-survive-ssh-agent"),
        "no unsafe stage environment or config value may reach privileged Nix; invocations={invocations:?}; {evidence}"
    );
    assert!(
        invocations.contains("args=print-dev-env path:.#ca-regression --accept-flake-config")
            && invocations
                .contains("args=print-dev-env path:.#ca-unconfigured --accept-flake-config"),
        "certificate forwarding must not broaden the privileged Nix command; invocations={invocations:?}; {evidence}"
    );
}

#[test]
fn agent_harbor_project_common_rejects_unsafe_ca_paths_without_fallback_or_execution() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let bin_dir = temp.path().join("bin");
    let trusted_dir = temp.path().join("trusted");
    let untrusted_dir = temp.path().join("stage-user-controlled");
    for dir in [&bin_dir, &trusted_dir, &untrusted_dir] {
        fs::create_dir_all(dir)
            .unwrap_or_else(|error| panic!("create fixture directory {}: {error}", dir.display()));
    }

    let trusted_ca = trusted_dir.join("ca-bundle.crt");
    let unsafe_ca = untrusted_dir.join("ca-bundle.crt");
    let unsafe_ca_link = trusted_dir.join("unsafe-ca-link.crt");
    fs::write(&trusted_ca, "trusted test certificate bundle\n").expect("write trusted CA bundle");
    fs::write(&unsafe_ca, "stage-user-controlled certificate bundle\n")
        .expect("write unsafe CA bundle");
    std::os::unix::fs::symlink(&unsafe_ca, &unsafe_ca_link)
        .expect("create unsafe CA target symlink");
    fs::set_permissions(&trusted_ca, fs::Permissions::from_mode(0o444))
        .expect("make trusted CA bundle read-only");
    fs::set_permissions(&trusted_dir, fs::Permissions::from_mode(0o555))
        .expect("make trusted CA directory read-only");

    let invocation_log = temp.path().join("invocations.log");
    fs::write(&invocation_log, "").expect("create invocation log");
    let nix_script = bin_dir.join("nix");
    write_executable_script(
        &nix_script,
        "#!/usr/bin/env bash\nprintf 'nix-executed\\n' >> \"$AH_TEST_NIX_LOG\"\n",
    );
    let sudo_script = bin_dir.join("sudo");
    write_executable_script(
        &sudo_script,
        "#!/usr/bin/env bash\nprintf 'sudo-executed\\n' >> \"$AH_TEST_NIX_LOG\"\nexit 93\n",
    );

    fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o555))
        .expect("make fixture root read-only");
    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
eval "$(declare -f ah_project_path_is_root_controlled | sed '1s/ah_project_path_is_root_controlled/ah_project_original_path_is_root_controlled/')"
ah_project_path_is_root_controlled() {
  case "$1" in
    "$AH_TEST_TRUSTED_CA") return 0 ;;
    "$AH_TEST_UNSAFE_CA") return 1 ;;
    *) ah_project_original_path_is_root_controlled "$1" ;;
  esac
}
ah_project_privileged_nix_executable() {
  printf 'nix-resolved\n' >> "$AH_TEST_NIX_LOG"
  printf '%s\n' "$AH_TEST_NIX_BIN"
}

export NIX_SSL_CERT_FILE="$AH_TEST_UNSAFE_CA"
export SSL_CERT_FILE="$AH_TEST_TRUSTED_CA"
set +e
ah_project_run_nix_once 'experimental-features = nix-command flakes' print-dev-env path:.#unsafe-preferred --accept-flake-config
unsafe_preferred_status=$?
set -e

unset NIX_SSL_CERT_FILE
export SSL_CERT_FILE="$AH_TEST_UNSAFE_CA_LINK"
set +e
ah_project_run_nix_once 'experimental-features = nix-command flakes' print-dev-env path:.#unsafe-symlink --accept-flake-config
unsafe_symlink_status=$?
set -e

export NIX_SSL_CERT_FILE=""
export SSL_CERT_FILE="$AH_TEST_TRUSTED_CA"
set +e
ah_project_run_nix_once 'experimental-features = nix-command flakes' print-dev-env path:.#empty-preferred --accept-flake-config
empty_preferred_status=$?
set -e

printf 'unsafe_preferred_status=%s unsafe_symlink_status=%s empty_preferred_status=%s\n' \
  "$unsafe_preferred_status" "$unsafe_symlink_status" "$empty_preferred_status"
[[ "$unsafe_preferred_status" == "126" ]]
[[ "$unsafe_symlink_status" == "126" ]]
[[ "$empty_preferred_status" == "126" ]]
"#,
        )
        .arg("--")
        .arg(&common_script)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("AH_TEST_NIX_BIN", &nix_script)
        .env("AH_TEST_NIX_LOG", &invocation_log)
        .env("AH_TEST_TRUSTED_CA", &trusted_ca)
        .env("AH_TEST_UNSAFE_CA", &unsafe_ca)
        .env("AH_TEST_UNSAFE_CA_LINK", &unsafe_ca_link)
        .env("AH_PROJECT_EFFECTIVE_UID_FOR_TEST", "605")
        .env("AH_PROJECT_NIX_USE_SUDO", "1")
        .env_remove("NIX_SSL_CERT_FILE")
        .env_remove("SSL_CERT_FILE")
        .reliable_output()
        .expect("run unsafe CA rejection fixture");
    fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o755))
        .expect("restore fixture root permissions");

    let (evidence_log, evidence_size) = write_test_log_with_artifacts(
        "agent_harbor_project_common_rejects_unsafe_ca_paths_without_fallback_or_execution",
        &output,
        &[("invocations", invocation_log.as_path())],
    );
    let evidence = format!(
        "full evidence: {} ({} bytes)",
        evidence_log.display(),
        evidence_size
    );
    assert!(
        output.status.success(),
        "unsafe CA fixture failed; {evidence}"
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let invocations = fs::read_to_string(&invocation_log)
        .unwrap_or_else(|error| panic!("read invocation log: {error}; {evidence}"));
    assert!(
        stdout.contains(
            "unsafe_preferred_status=126 unsafe_symlink_status=126 empty_preferred_status=126"
        ),
        "every unsafe configuration must fail with status 126; stdout={stdout:?}; {evidence}"
    );
    assert!(
        stderr.contains(&format!(
            "refusing unsafe configured NIX_SSL_CERT_FILE='{}'",
            unsafe_ca.display()
        )) && stderr.contains(&format!(
            "refusing unsafe configured SSL_CERT_FILE='{}'",
            unsafe_ca_link.display()
        )) && stderr.contains(&unsafe_ca.display().to_string())
            && stderr.contains(
                "refusing unsafe configured NIX_SSL_CERT_FILE: expected an absolute certificate-bundle path, got '<empty>'"
            ),
        "failures must identify the unsafe preferred path, resolved symlink target, and empty value; stderr={stderr:?}; {evidence}"
    );
    assert!(
        invocations.is_empty(),
        "unsafe CA configuration must fail before Nix resolution, sudo, or Nix execution with no trusted-variable fallback; invocations={invocations:?}; {evidence}"
    );
}

#[test]
fn agent_harbor_project_common_limits_privilege_to_devshell_realization() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let bin_dir = temp.path().join("bin");
    let cached_bin_dir = temp.path().join("cached-bin");
    let home = temp.path().join("home");
    let project = temp.path().join("project");
    let git_dir = project.join(".git");
    let private_tmp = temp.path().join("private-tmp");
    let nix_state_dir = temp.path().join("nix-var-nix");
    let nix_db_dir = nix_state_dir.join("db");
    let store_dir = temp.path().join("nix-store");
    for dir in [
        &bin_dir,
        &cached_bin_dir,
        &home,
        &git_dir,
        &private_tmp,
        &nix_db_dir,
        &store_dir,
    ] {
        fs::create_dir_all(dir)
            .unwrap_or_else(|error| panic!("create fixture directory {}: {error}", dir.display()));
    }
    fs::write(project.join("flake.nix"), "{ outputs = _: {}; }\n").expect("write fake flake");
    fs::write(project.join("package.json"), "{}\n").expect("write fake package.json");
    fs::write(project.join("yarn.lock"), "# fake\n").expect("write fake yarn.lock");
    fs::write(git_dir.join("config"), "[core]\n\tbare = false\n").expect("write fake git config");
    fs::set_permissions(&nix_db_dir, fs::Permissions::from_mode(0o555))
        .expect("make fake Nix DB read-only");
    fs::set_permissions(&store_dir, fs::Permissions::from_mode(0o555))
        .expect("make fake Nix store read-only");

    let invocation_log = temp.path().join("invocations.log");
    let realization_status_file = temp.path().join("realization-status");
    fs::write(&invocation_log, "").expect("create invocation log");
    fs::write(&realization_status_file, "").expect("create realization status control");

    let nix_script = bin_dir.join("nix");
    fs::write(
        &nix_script,
r#"#!/usr/bin/env bash
{
  printf 'nix|privileged=%s|home=%s|subcommand=%s|args=' "${AH_TEST_PRIVILEGED_CONTEXT:-0}" "${HOME:-}" "${1:-}"
  for arg in "$@"; do
    printf '<%q>' "$arg"
  done
  printf '\n'
  printf 'privileged-env|user_conf=%q|remote=%q|nix_path=%q|conf_dir=%q|config_home=%q|xdg_config=%q|state_dir=%q|store_dir=%q|ld_preload=%q|ld_library=%q|dyld_insert=%q|tmpdir=%q|privileged_path=%q|nix_config=%q\n' \
    "${NIX_USER_CONF_FILES-<unset>}" "${NIX_REMOTE-<unset>}" "${NIX_PATH-<unset>}" \
    "${NIX_CONF_DIR-<unset>}" "${NIX_CONFIG_HOME-<unset>}" "${XDG_CONFIG_HOME-<unset>}" \
    "${NIX_STATE_DIR-<unset>}" "${NIX_STORE_DIR-<unset>}" "${LD_PRELOAD-<unset>}" "${LD_LIBRARY_PATH-<unset>}" \
    "${DYLD_INSERT_LIBRARIES-<unset>}" "${TMPDIR-<unset>}" "${PATH-<unset>}" "${NIX_CONFIG-<unset>}"
} >> "$AH_TEST_NIX_LOG"

if [[ -s "$AH_TEST_REALIZATION_STATUS_FILE" ]]; then
  exit "$(cat "$AH_TEST_REALIZATION_STATUS_FILE")"
fi
if [[ "${1:-}" != "print-dev-env" ]]; then
  echo "fake privileged nix rejected ${1:-<missing>}" >&2
  exit 90
fi

cat <<'ENV'
env_files=("$TMPDIR"/ah-project-nix-dev-env.*)
if [[ "${#env_files[@]}" -ne 1 || ! -f "${env_files[0]}" || -L "${env_files[0]}" ]]; then
  printf 'hook|unsafe-env-file-count=%s\n' "${#env_files[@]}" >> "$AH_TEST_NIX_LOG"
  return 91
fi
env_file="${env_files[0]}"
env_owner="$(stat -c '%u' -- "$env_file" 2>/dev/null || stat -f '%u' "$env_file")"
env_mode="$(stat -c '%a' -- "$env_file" 2>/dev/null || stat -f '%Lp' "$env_file")"
printf 'hook|privileged=%s|uid=%s|home=%s|env_owner=%s|env_mode=%s|marker=%s|bashpid=%s\n' \
  "${AH_TEST_PRIVILEGED_CONTEXT:-0}" "$(id -u)" "${HOME:-}" "$env_owner" "$env_mode" \
  "${AH_DEVSHELL_SKIP_WORKSPACE_SETUP-<unset>}" "$BASHPID" >> "$AH_TEST_NIX_LOG"
if [[ "${AH_TEST_PRIVILEGED_CONTEXT:-0}" != "0" || "$HOME" != "$AH_TEST_STAGE_HOME" || "$env_owner" != "$(id -u)" || "$env_mode" != "600" || "${AH_DEVSHELL_SKIP_WORKSPACE_SETUP:-}" != "$BASHPID" ]]; then
  return 92
fi
printf '[diff "ah-spell-driver"]\n\tcommand = cspell\n' > "$AH_TEST_PROJECT/.git/config"
if [[ "${AH_TEST_HOOK_STATUS:-0}" != "0" ]]; then
  return "$AH_TEST_HOOK_STATUS"
fi
export PATH="$AH_TEST_DEVSHELL_BIN:$PATH"
export IN_NIX_SHELL=ah-test-unprivileged
ENV
"#,
    )
    .expect("write fake nix");
    fs::set_permissions(&nix_script, fs::Permissions::from_mode(0o755)).expect("chmod fake nix");

    let sudo_script = bin_dir.join("sudo");
    fs::write(
        &sudo_script,
r#"#!/usr/bin/env bash
if [[ "${1:-}" == "-n" && "${2:-}" == "/usr/bin/env" && "${3:-}" == "-i" ]]; then
  shift 3
  executable=""
  subcommand=""
  for arg in "$@"; do
    if [[ -z "$executable" && "$arg" != *=* ]]; then
      executable="$arg"
    elif [[ -n "$executable" ]]; then
      subcommand="$arg"
      break
    fi
  done
  printf 'sudo|mode=env-i|executable=%s|subcommand=%s\n' "$executable" "$subcommand" >> "$AH_TEST_NIX_LOG"
  exec /usr/bin/env -i \
    "AH_TEST_NIX_LOG=$AH_TEST_NIX_LOG" \
    "AH_TEST_REALIZATION_STATUS_FILE=$AH_TEST_REALIZATION_STATUS_FILE" \
    AH_TEST_PRIVILEGED_CONTEXT=1 \
    "$@"
fi
printf 'sudo|mode=unexpected\n' >> "$AH_TEST_NIX_LOG"
exit 93
"#,
    )
    .expect("write fake sudo");
    fs::set_permissions(&sudo_script, fs::Permissions::from_mode(0o755)).expect("chmod fake sudo");

    let yarn_script = bin_dir.join("yarn");
    fs::write(
        &yarn_script,
        r#"#!/usr/bin/env bash
printf 'yarn|privileged=%s|uid=%s|args=%s\n' "${AH_TEST_PRIVILEGED_CONTEXT:-0}" "$(id -u)" "$*" >> "$AH_TEST_NIX_LOG"
if [[ "${AH_TEST_PRIVILEGED_CONTEXT:-0}" != "0" || "$*" != "install --immutable" ]]; then
  exit 94
fi
lock="$AH_TEST_PROJECT/.git/config.ah-spell-driver.lock"
for cycle in 1 2; do
  if ! (set -o noclobber; printf '[cycle "%s"]\n' "$cycle" > "$lock") 2>/dev/null; then
    exit 95
  fi
  mv "$lock" "$AH_TEST_PROJECT/.git/config"
  printf 'git-lock-cycle=%s\n' "$cycle" >> "$AH_TEST_NIX_LOG"
done
mkdir -p "$AH_TEST_PROJECT/node_modules"
printf 'ready\n' > "$AH_TEST_PROJECT/node_modules/.yarn-state.yml"
"#,
    )
    .expect("write fake yarn");
    fs::set_permissions(&yarn_script, fs::Permissions::from_mode(0o755)).expect("chmod fake yarn");

    let cached_devshell_script = cached_bin_dir.join("ah-agent-devshell-exec");
    fs::write(
        &cached_devshell_script,
        r#"#!/usr/bin/env bash
printf 'cached|privileged=%s|uid=%s|args=%s\n' "${AH_TEST_PRIVILEGED_CONTEXT:-0}" "$(id -u)" "$*" >> "$AH_TEST_NIX_LOG"
if [[ "${AH_TEST_PRIVILEGED_CONTEXT:-0}" != "0" ]]; then
  exit 97
fi
exec "$@"
"#,
    )
    .expect("write fake cached devshell wrapper");
    fs::set_permissions(&cached_devshell_script, fs::Permissions::from_mode(0o755))
        .expect("chmod fake cached devshell wrapper");

    let command_script = bin_dir.join("ah-test-command");
    fs::write(
        &command_script,
r#"#!/usr/bin/env bash
printf 'command|privileged=%s|uid=%s|marker=%s\n' "${AH_TEST_PRIVILEGED_CONTEXT:-0}" "$(id -u)" "${AH_DEVSHELL_SKIP_WORKSPACE_SETUP-<unset>}" >> "$AH_TEST_NIX_LOG"
for arg in "$@"; do
  printf 'command-arg=%s\n' "$arg" >> "$AH_TEST_NIX_LOG"
done
exit "${AH_TEST_COMMAND_STATUS:-0}"
"#,
    )
    .expect("write fake project command");
    fs::set_permissions(&command_script, fs::Permissions::from_mode(0o755))
        .expect("chmod fake project command");

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
project="$2"

set +e
(cd "$project" && ah_project_run_nix print-dev-env path:.#ci --accept-flake-config)
untrusted_nix_status=$?
set -e

ah_project_privileged_nix_executable() {
  printf '%s\n' "$AH_TEST_NIX_BIN"
}

set +e
ah_project_run_nix develop path:.#ci --accept-flake-config --command ah-test-command
unsafe_status=$?
set -e

ah_project_warm_nix_develop "$project"
ah_project_yarn_install "$project" 1
PATH="$AH_TEST_CACHED_BIN:$PATH" ah_project_yarn_install "$project" 1

export AH_TEST_COMMAND_STATUS=37
set +e
(cd "$project" && ah_project_run_nix_develop ah-test-command 'argument with spaces' 'literal $(touch should-not-exist)')
command_status=$?
set -e
unset AH_TEST_COMMAND_STATUS

export AH_TEST_HOOK_STATUS=43
set +e
(cd "$project" && ah_project_run_nix_develop ah-test-command hook-must-block-command)
hook_status=$?
set -e
unset AH_TEST_HOOK_STATUS

printf '41\n' > "$AH_TEST_REALIZATION_STATUS_FILE"
set +e
(cd "$project" && ah_project_run_nix_develop ah-test-command realization-must-block-command)
realization_status=$?
set -e

printf 'untrusted_nix_status=%s unsafe_status=%s command_status=%s hook_status=%s realization_status=%s\n' \
  "$untrusted_nix_status" "$unsafe_status" "$command_status" "$hook_status" "$realization_status"
[[ "$untrusted_nix_status" == "126" ]]
[[ "$unsafe_status" == "126" ]]
[[ "$command_status" == "37" ]]
[[ "$hook_status" == "43" ]]
[[ "$realization_status" == "41" ]]
[[ ! -e "$project/.git/config.ah-spell-driver.lock" ]]
[[ ! -e "$project/should-not-exist" ]]
shopt -s nullglob
leaked_env_files=("$TMPDIR"/ah-project-nix-dev-env.*)
if [[ "${#leaked_env_files[@]}" -ne 0 ]]; then
  echo "private devshell environment file leaked" >&2
  exit 96
fi
"#,
        )
        .arg("--")
        .arg(&common_script)
        .arg(&project)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("HOME", &home)
        .env("TMPDIR", &private_tmp)
        .env("AH_NIX_DEVSHELL", "ci")
        .env("AH_TEST_DEVSHELL_BIN", &bin_dir)
        .env("AH_TEST_CACHED_BIN", &cached_bin_dir)
        .env("AH_TEST_NIX_BIN", &nix_script)
        .env("AH_TEST_NIX_LOG", &invocation_log)
        .env("AH_TEST_PROJECT", &project)
        .env("AH_TEST_REALIZATION_STATUS_FILE", &realization_status_file)
        .env("AH_TEST_STAGE_HOME", &home)
        .env("AH_DEVSHELL_SKIP_WORKSPACE_SETUP", "caller-value")
        .env("AH_PROJECT_EFFECTIVE_UID_FOR_TEST", "605")
        .env("AH_PROJECT_NIX_GLOBAL_STATE_DIR", &nix_state_dir)
        .env(
            "AH_PROJECT_NIX_DAEMON_SOCKET",
            temp.path().join("missing-daemon-socket"),
        )
        .env("AH_PROJECT_NIX_STORE_DIR", &store_dir)
        .env("AH_PROJECT_NIX_RETRY_ATTEMPTS", "1")
        .env(
            "NIX_CONFIG",
            "plugin-files = /tmp/project-plugin.so\nexperimental-features = nix-command flakes",
        )
        .env("NIX_USER_CONF_FILES", "/tmp/project-nix.conf")
        .env("NIX_REMOTE", "unix:///tmp/project-nix-daemon.sock")
        .env("NIX_PATH", "project=/tmp/project-nix-path")
        .env("NIX_CONF_DIR", "/tmp/project-nix-conf")
        .env("NIX_CONFIG_HOME", "/tmp/project-config-home")
        .env("XDG_CONFIG_HOME", "/tmp/project-xdg-config")
        .env("NIX_STATE_DIR", "/tmp/project-state")
        .env("NIX_STORE_DIR", "/tmp/project-store")
        .env("LD_PRELOAD", "/tmp/project-preload.so")
        .env("LD_LIBRARY_PATH", "/tmp/project-library-path")
        .env("DYLD_INSERT_LIBRARIES", "/tmp/project-insert.dylib")
        .env_remove("AH_PROJECT_NIX_USE_SUDO")
        .env_remove("AH_TEST_COMMAND_STATUS")
        .env_remove("AH_TEST_HOOK_STATUS")
        .env_remove("AH_TEST_PRIVILEGED_CONTEXT")
        .reliable_output()
        .expect("run privileged Nix boundary regression fixture");

    fs::set_permissions(&nix_db_dir, fs::Permissions::from_mode(0o755))
        .expect("restore fake Nix DB permissions");
    fs::set_permissions(&store_dir, fs::Permissions::from_mode(0o755))
        .expect("restore fake Nix store permissions");

    let (evidence_log, evidence_size) = write_test_log_with_artifacts(
        "agent_harbor_project_common_limits_privilege_to_devshell_realization",
        &output,
        &[
            ("invocations", invocation_log.as_path()),
            ("git-config", git_dir.join("config").as_path()),
            ("realization-status", realization_status_file.as_path()),
        ],
    );
    let evidence = format!(
        "full evidence: {} ({} bytes)",
        evidence_log.display(),
        evidence_size
    );
    assert!(
        output.status.success(),
        "privilege-boundary fixture failed; {evidence}"
    );

    let invocations = fs::read_to_string(&invocation_log)
        .unwrap_or_else(|error| panic!("read invocation log: {error}; {evidence}"));
    let privileged_nix: Vec<_> =
        invocations.lines().filter(|line| line.starts_with("nix|")).collect();
    assert_eq!(
        privileged_nix.len(),
        5,
        "each safe develop attempt should realize one environment; {evidence}"
    );
    assert!(
        privileged_nix.iter().all(|line| {
            line.contains("privileged=1")
                && line.contains("home=/root")
                && line.contains("subcommand=print-dev-env")
                && line.contains("<path:.#ci><--accept-flake-config>")
        }),
        "sudo must receive only print-dev-env realizations; invocations={invocations:?}; {evidence}"
    );
    assert!(
        !invocations.contains("subcommand=develop"),
        "nix develop must never cross the sudo boundary; invocations={invocations:?}; {evidence}"
    );
    let sudo_realizations: Vec<_> = invocations
        .lines()
        .filter(|line| line.starts_with("sudo|mode=env-i|"))
        .collect();
    assert_eq!(
        sudo_realizations.len(),
        5,
        "each environment realization should cross sudo exactly once; {evidence}"
    );
    assert!(
        sudo_realizations.iter().all(|line| {
            line.contains("|executable=/") && line.ends_with("|subcommand=print-dev-env")
        }),
        "sudo must receive an absolute Nix executable and only print-dev-env; sudo={sudo_realizations:?}; {evidence}"
    );
    assert!(
        !invocations.contains("sudo|mode=probe") && !invocations.contains("sudo|mode=unexpected"),
        "sudo must execute only the isolated print-dev-env realization; invocations={invocations:?}; {evidence}"
    );
    let privileged_environments: Vec<_> =
        invocations.lines().filter(|line| line.starts_with("privileged-env|")).collect();
    assert_eq!(
        privileged_environments.len(),
        5,
        "each privileged realization should record one isolated environment; {evidence}"
    );
    let fixture_root = temp.path().display().to_string();
    assert!(
        privileged_environments.iter().all(|line| {
            line.contains("user_conf=\\<unset\\>")
                && line.contains("remote=\\<unset\\>")
                && line.contains("nix_path=\\<unset\\>")
                && line.contains("conf_dir=\\<unset\\>")
                && line.contains("config_home=\\<unset\\>")
                && line.contains("xdg_config=\\<unset\\>")
                && line.contains("state_dir=\\<unset\\>")
                && line.contains("store_dir=\\<unset\\>")
                && line.contains("ld_preload=\\<unset\\>")
                && line.contains("ld_library=\\<unset\\>")
                && line.contains("dyld_insert=\\<unset\\>")
                && line.contains("tmpdir=\\<unset\\>")
                && line.contains("privileged_path=/")
                && !line.contains("privileged_path=:")
                && !line.contains("::")
                && !line.contains(&fixture_root)
                && line.contains("experimental-features\\ =\\ nix-command\\ flakes")
                && !line.contains("plugin-files")
        }),
        "privileged Nix must receive only the explicit minimal environment; environments={privileged_environments:?}; {evidence}"
    );

    let hooks: Vec<_> = invocations
        .lines()
        .filter(|line| line.starts_with("hook|privileged="))
        .collect();
    assert_eq!(
        hooks.len(),
        4,
        "only successfully realized environments should run their hook; {evidence}"
    );
    assert!(
        hooks.iter().all(|line| {
            line.contains("privileged=0")
                && line.contains(&format!("home={}", home.display()))
                && line.contains("env_mode=600")
        }),
        "hooks must run as the stage user from a private environment file; hooks={hooks:?}; {evidence}"
    );
    assert!(
        invocations.contains("yarn|privileged=0")
            && invocations.contains("args=install --immutable"),
        "Yarn must run through the unprivileged devshell helper; invocations={invocations:?}; {evidence}"
    );
    assert_eq!(
        invocations.lines().filter(|line| line.starts_with("yarn|")).count(),
        2,
        "direct and cached devshell paths must each run Yarn once; {evidence}"
    );
    assert!(
        invocations.contains("cached|privileged=0")
            && invocations.contains("args=yarn install --immutable"),
        "Yarn must prefer the cached unprivileged devshell when installed; invocations={invocations:?}; {evidence}"
    );
    assert_eq!(
        invocations.lines().filter(|line| line.starts_with("git-lock-cycle=")).count(),
        4,
        "the stage user must create and reopen the Git config lock twice through each Yarn path; {evidence}"
    );
    assert_eq!(
        invocations.lines().filter(|line| line.starts_with("command|")).count(),
        1,
        "hook and realization failures must prevent their requested commands; {evidence}"
    );
    assert!(
        invocations.contains("command|privileged=0")
            && invocations.contains("marker=caller-value")
            && invocations.contains("command-arg=argument with spaces")
            && invocations.contains("command-arg=literal $(touch should-not-exist)"),
        "requested argv must reach the unprivileged command without re-parsing; invocations={invocations:?}; {evidence}"
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains(
            "untrusted_nix_status=126 unsafe_status=126 command_status=37 hook_status=43 realization_status=41"
        ),
        "realization, hook, command, and unsafe-sudo failures must propagate exactly; stdout={stdout:?}; {evidence}"
    );
    assert!(
        stderr.contains("only 'nix print-dev-env' may run through sudo"),
        "unsafe generic Nix calls should fail with the privilege rule; stderr={stderr:?}; {evidence}"
    );
    assert!(
        !git_dir.join("config.ah-spell-driver.lock").exists()
            && !project.join("should-not-exist").exists(),
        "Git locking must finish cleanly and quoted command data must stay inert; {evidence}"
    );
    let leaked_temp_files = fs::read_dir(&private_tmp)
        .unwrap_or_else(|error| panic!("read private temp directory: {error}; {evidence}"))
        .count();
    assert_eq!(
        leaked_temp_files, 0,
        "private devshell environment files must be removed on every exit path; {evidence}"
    );
}

#[test]
fn agent_harbor_project_common_applies_nix_resource_caps_through_sudo() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let bin_dir = temp.path().join("bin");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    let log_path = temp.path().join("invocations.log");
    let nix_state_dir = temp.path().join("nix-var-nix");
    let nix_db_dir = nix_state_dir.join("db");
    let store_dir = temp.path().join("nix-store");
    fs::create_dir_all(&nix_db_dir).expect("create fake Nix DB");
    fs::create_dir_all(&store_dir).expect("create fake Nix store");
    fs::set_permissions(&nix_db_dir, fs::Permissions::from_mode(0o555))
        .expect("make fake Nix DB read-only");
    fs::set_permissions(&store_dir, fs::Permissions::from_mode(0o555))
        .expect("make fake Nix store read-only");

    let nix_script = bin_dir.join("nix");
    fs::write(
        &nix_script,
        r#"#!/usr/bin/env bash
{
  printf 'nix\n'
  printf 'home=%s\n' "${HOME:-}"
  printf 'nix_config<<EOF\n%s\nEOF\n' "${NIX_CONFIG:-}"
  printf 'args=%s\n' "$*"
} >> "$AH_TEST_NIX_LOG"
if [[ "${1:-}" == "print-dev-env" ]]; then
  printf 'export IN_NIX_SHELL=ah-test-privileged-realization\n'
fi
"#,
    )
    .expect("write fake nix");
    fs::set_permissions(&nix_script, fs::Permissions::from_mode(0o755)).expect("chmod fake nix");

    let sudo_script = bin_dir.join("sudo");
    fs::write(
        &sudo_script,
        r#"#!/usr/bin/env bash
printf 'sudo args=%s\n' "$*" >> "$AH_TEST_NIX_LOG"
if [[ "$1" == "-n" && "$2" == "/usr/bin/env" && "$3" == "-i" ]]; then
  shift 3
  exec /usr/bin/env -i "AH_TEST_NIX_LOG=$AH_TEST_NIX_LOG" "$@"
fi
exit 42
"#,
    )
    .expect("write fake sudo");
    fs::set_permissions(&sudo_script, fs::Permissions::from_mode(0o755)).expect("chmod fake sudo");

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
ah_project_privileged_nix_executable() {
  printf '%s\n' "$AH_TEST_NIX_BIN"
}
AH_NIX_DEVSHELL=ci ah_project_run_nix_develop true
"#,
        )
        .arg("--")
        .arg(&common_script)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("AH_TEST_NIX_LOG", &log_path)
        .env("AH_TEST_NIX_BIN", &nix_script)
        .env("AH_PROJECT_EFFECTIVE_UID_FOR_TEST", "605")
        .env("AH_PROJECT_NIX_GLOBAL_STATE_DIR", &nix_state_dir)
        .env(
            "AH_PROJECT_NIX_DAEMON_SOCKET",
            temp.path().join("missing-daemon-socket"),
        )
        .env("AH_PROJECT_NIX_STORE_DIR", &store_dir)
        .env("AH_PROJECT_NIX_MAX_JOBS", "1")
        .env("AH_PROJECT_NIX_CORES", "2")
        .env("NIX_CONFIG", "experimental-features = nix-command flakes")
        .env_remove("AH_PROJECT_NIX_USE_SUDO")
        .reliable_output()
        .expect("run helper with fake nix");

    fs::set_permissions(&nix_db_dir, fs::Permissions::from_mode(0o755))
        .expect("restore fake Nix DB permissions");
    fs::set_permissions(&store_dir, fs::Permissions::from_mode(0o755))
        .expect("restore fake Nix store permissions");

    if !output.status.success() {
        let log = write_test_log(
            "agent_harbor_project_common_applies_nix_resource_caps_through_sudo",
            &output,
        );
        panic!(
            "project common helper failed; full output written to {}",
            log.display()
        );
    }

    let log = fs::read_to_string(&log_path).expect("read fake nix log");
    assert!(
        log.contains("sudo args=-n /usr/bin/env -i") && !log.contains("sudo args=-n true"),
        "helper should still use sudo when resource caps are set; log={log:?}"
    );
    assert!(
        log.contains("experimental-features = nix-command flakes")
            && log.contains("max-jobs = 1")
            && log.contains("cores = 2"),
        "helper must append Nix resource caps to NIX_CONFIG before invoking nix; log={log:?}"
    );
    assert!(
        log.contains("args=print-dev-env path:.#ci --accept-flake-config")
            && !log.contains("args=develop"),
        "resource-capped privileged execution must realize only the devshell environment; log={log:?}"
    );
}

#[test]
fn agent_harbor_project_common_uses_sudo_for_docker_chroot_nix_fallback() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let bin_dir = temp.path().join("bin");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    let log_path = temp.path().join("invocations.log");
    let missing_nix_state_dir = temp.path().join("missing-nix-var-nix");

    let nix_script = bin_dir.join("nix");
    fs::write(
        &nix_script,
        r#"#!/usr/bin/env bash
{
  printf 'nix\n'
  printf 'home=%s\n' "${HOME:-}"
  printf 'args=%s\n' "$*"
} >> "$AH_TEST_NIX_LOG"
if [[ "${1:-}" == "print-dev-env" ]]; then
  printf 'export IN_NIX_SHELL=ah-test-docker-fallback\n'
fi
"#,
    )
    .expect("write fake nix");
    fs::set_permissions(&nix_script, fs::Permissions::from_mode(0o755)).expect("chmod fake nix");

    let sudo_script = bin_dir.join("sudo");
    fs::write(
        &sudo_script,
        r#"#!/usr/bin/env bash
printf 'sudo args=%s\n' "$*" >> "$AH_TEST_NIX_LOG"
if [[ "$1" == "-n" && "$2" == "/usr/bin/env" && "$3" == "-i" ]]; then
  shift 3
  exec /usr/bin/env -i "AH_TEST_NIX_LOG=$AH_TEST_NIX_LOG" "$@"
fi
exit 42
"#,
    )
    .expect("write fake sudo");
    fs::set_permissions(&sudo_script, fs::Permissions::from_mode(0o755)).expect("chmod fake sudo");

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
ah_project_privileged_nix_executable() {
  printf '%s\n' "$AH_TEST_NIX_BIN"
}
ah_project_run_nix_develop true
"#,
        )
        .arg("--")
        .arg(&common_script)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("AH_TEST_NIX_LOG", &log_path)
        .env("AH_TEST_NIX_BIN", &nix_script)
        .env("AH_PROJECT_EFFECTIVE_UID_FOR_TEST", "605")
        .env("AH_PROJECT_NIX_GLOBAL_STATE_DIR", &missing_nix_state_dir)
        .env_remove("AH_PROJECT_NIX_USE_SUDO")
        .reliable_output()
        .expect("run helper with fake nix");

    if !output.status.success() {
        let log = write_test_log(
            "agent_harbor_project_common_uses_sudo_for_docker_chroot_nix_fallback",
            &output,
        );
        panic!(
            "project common helper failed; full output written to {}",
            log.display()
        );
    }

    let log = fs::read_to_string(&log_path).expect("read fake nix log");
    assert!(
        log.contains("sudo args=-n /usr/bin/env -i") && !log.contains("sudo args=-n true"),
        "helper should use sudo in Docker-style images without /nix/var/nix; log={log:?}"
    );
    assert!(
        log.contains("home=/root"),
        "privileged Nix store access must keep root caches out of the agent home; log={log:?}"
    );
    assert!(
        log.contains("args=print-dev-env path:. --accept-flake-config")
            && !log.contains("args=develop"),
        "Docker fallback must privilege only devshell environment realization; log={log:?}"
    );
}

#[test]
fn agent_harbor_project_common_moves_embedded_source_context_without_cloning() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let source_root = temp.path().join("mnt").join("workspaces");
    let build_root = temp.path().join("home").join("agent").join("agent-harbor");
    fs::create_dir_all(source_root.join(".git")).expect("create source git dir");
    fs::create_dir_all(source_root.join("platform").join(".git")).expect("create platform git dir");
    fs::write(source_root.join("tracked.txt"), "source\n").expect("write source file");

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
AH_PROJECT_SOURCE_IS_EMBEDDED_CONTEXT=1 ah_project_checkout_from_source "$2" "$3" 1
"#,
        )
        .arg("--")
        .arg(&common_script)
        .arg(&source_root)
        .arg(&build_root)
        .reliable_output()
        .expect("run embedded context checkout helper");

    if !output.status.success() {
        let log = write_test_log(
            "agent_harbor_project_common_moves_embedded_source_context_without_cloning",
            &output,
        );
        panic!(
            "project common helper failed; full output written to {}",
            log.display()
        );
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("cd: ") && !stderr.contains("No such file or directory"),
        "missing build root probing must not leak a shell cd diagnostic; stderr={stderr:?}"
    );
    assert!(
        build_root.join("tracked.txt").is_file(),
        "embedded source must be moved into the writable build root"
    );
    assert!(
        build_root.join("platform").join(".git").exists(),
        "platform submodule metadata must remain available after the move"
    );
    assert!(
        fs::symlink_metadata(&source_root)
            .expect("source root symlink metadata")
            .file_type()
            .is_symlink(),
        "source root should remain as a symlink for scripts that inspect it later"
    );
}

#[test]
fn agent_harbor_project_common_copies_embedded_mount_context_without_cloning() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let bin_dir = temp.path().join("bin");
    let source_root = temp.path().join("mnt").join("workspaces");
    let build_root = temp.path().join("home").join("agent").join("agent-harbor");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    fs::create_dir_all(&source_root).expect("create source root");

    command_stdout_for_test(
        "git init embedded source fixture",
        Command::new("git").arg("-C").arg(&source_root).arg("init"),
    );
    command_stdout_for_test(
        "git config embedded source fixture user.email",
        Command::new("git").arg("-C").arg(&source_root).args([
            "config",
            "user.email",
            "test@example.invalid",
        ]),
    );
    command_stdout_for_test(
        "git config embedded source fixture user.name",
        Command::new("git")
            .arg("-C")
            .arg(&source_root)
            .args(["config", "user.name", "Test User"]),
    );
    fs::write(source_root.join("tracked.txt"), "clean tracked content\n")
        .expect("write clean source file");
    command_stdout_for_test(
        "git add embedded source fixture",
        Command::new("git").arg("-C").arg(&source_root).args(["add", "tracked.txt"]),
    );
    command_stdout_for_test(
        "git commit embedded source fixture",
        Command::new("git")
            .arg("-C")
            .arg(&source_root)
            .args(["commit", "-m", "fixture"]),
    );
    fs::write(source_root.join("tracked.txt"), "dirty tracked content\n")
        .expect("write dirty source file");
    fs::write(source_root.join("untracked.txt"), "must not copy\n")
        .expect("write untracked source file");
    let dirty_patch = Command::new("git")
        .arg("-C")
        .arg(&source_root)
        .args(["diff", "--binary", "--ignore-submodules=all", "HEAD", "--"])
        .reliable_output()
        .expect("compute dirty source patch");
    assert!(
        dirty_patch.status.success(),
        "git diff failed: {}",
        String::from_utf8_lossy(&dirty_patch.stderr)
    );
    fs::write(source_root.join(".ah-vm-dirty.patch"), dirty_patch.stdout)
        .expect("write precomputed dirty patch");

    let mountpoint_script = bin_dir.join("mountpoint");
    fs::write(
        &mountpoint_script,
        r#"#!/usr/bin/env bash
if [[ "${1:-}" == "-q" ]]; then
  exit 0
fi
exit 64
"#,
    )
    .expect("write fake mountpoint");
    fs::set_permissions(&mountpoint_script, fs::Permissions::from_mode(0o755))
        .expect("chmod fake mountpoint");

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
AH_PROJECT_SOURCE_IS_EMBEDDED_CONTEXT=1 ah_project_checkout_from_source "$2" "$3" 0
"#,
        )
        .arg("--")
        .arg(&common_script)
        .arg(&source_root)
        .arg(&build_root)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .reliable_output()
        .expect("run embedded mount context checkout helper");

    if !output.status.success() {
        let log = write_test_log(
            "agent_harbor_project_common_copies_embedded_mount_context_without_cloning",
            &output,
        );
        panic!(
            "project common helper failed; full output written to {}",
            log.display()
        );
    }

    assert_eq!(
        fs::read_to_string(build_root.join("tracked.txt")).expect("read copied tracked file"),
        "dirty tracked content\n",
        "embedded mount source must be copied into the writable build root"
    );
    assert!(
        build_root.join(".git").exists(),
        "embedded mount materialization must produce a writable git checkout"
    );
    assert!(
        !build_root.join("untracked.txt").exists(),
        "embedded mount materialization must not copy untracked host files"
    );
    assert!(
        source_root.join("tracked.txt").is_file(),
        "mounted source root should remain available when it cannot be renamed"
    );
    assert!(
        !fs::symlink_metadata(&source_root)
            .expect("source root metadata")
            .file_type()
            .is_symlink(),
        "mounted source root must not be replaced by a symlink"
    );
}

#[cfg(unix)]
#[test]
fn agent_harbor_project_common_accepts_symlinked_git_metadata_without_git_on_path() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let source_root = temp.path().join("mnt").join("workspaces");
    fs::create_dir_all(&source_root).expect("create source root");
    std::os::unix::fs::symlink(
        "../.repo/projects/agent-harbor.git",
        source_root.join(".git"),
    )
    .expect("create symlinked .git metadata");

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
PATH=/no-git-on-path
source "$1"
ah_project_verify_source_root "$2"
"#,
        )
        .arg("--")
        .arg(&common_script)
        .arg(&source_root)
        .reliable_output()
        .expect("run source-root verification helper");

    if !output.status.success() {
        let log = write_test_log(
            "agent_harbor_project_common_accepts_symlinked_git_metadata_without_git_on_path",
            &output,
        );
        panic!(
            "source-root verification rejected symlinked .git metadata; full output written to {}",
            log.display()
        );
    }
}

#[test]
fn agent_harbor_project_common_marks_mounted_git_source_safe_before_clone() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let source_root = temp.path().join("mnt").join("workspaces");
    let build_root = temp.path().join("home").join("agent").join("agent-harbor");
    let bin_dir = temp.path().join("bin");
    let git_log = temp.path().join("fake-git.log");
    fs::create_dir_all(source_root.join(".git")).expect("create source git dir");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");

    let fake_git = bin_dir.join("git");
    fs::write(
        &fake_git,
        r#"#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "$AH_FAKE_GIT_LOG"

if [[ "${1:-}" == "-C" && "${3:-}" == "rev-parse" ]]; then
  if [[ -e "$2/.git" || -L "$2/.git" ]]; then
    printf 'true\n'
    exit 0
  fi
  exit 1
fi

if [[ "${1:-}" == "config" && "${2:-}" == "--global" && "${3:-}" == "--add" && "${4:-}" == "safe.directory" ]]; then
  exit 0
fi

if [[ "${1:-}" == "clone" ]]; then
  mkdir -p "$3/.git"
  exit 0
fi

exit 0
"#,
    )
    .expect("write fake git");
    fs::set_permissions(&fake_git, fs::Permissions::from_mode(0o755)).expect("chmod fake git");

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
ah_project_checkout_from_source "$2" "$3" 0
"#,
        )
        .arg("--")
        .arg(&common_script)
        .arg(&source_root)
        .arg(&build_root)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("AH_FAKE_GIT_LOG", &git_log)
        .env("HOME", temp.path().join("home").join("agent"))
        .reliable_output()
        .expect("run checkout helper with fake git");

    if !output.status.success() {
        let log = write_test_log(
            "agent_harbor_project_common_marks_mounted_git_source_safe_before_clone",
            &output,
        );
        panic!(
            "project common helper failed; full output written to {}",
            log.display()
        );
    }

    let log = fs::read_to_string(&git_log).expect("read fake git log");
    let lines: Vec<_> = log.lines().collect();
    let source_safe = format!(
        "config --global --add safe.directory {}",
        source_root.display()
    );
    let git_dir_safe = format!(
        "config --global --add safe.directory {}",
        source_root.join(".git").display()
    );
    let clone_call = format!("clone {} {}", source_root.display(), build_root.display());
    let source_safe_idx = lines
        .iter()
        .position(|line| *line == source_safe)
        .unwrap_or_else(|| panic!("missing source safe.directory call in log: {log}"));
    let git_dir_safe_idx = lines
        .iter()
        .position(|line| *line == git_dir_safe)
        .unwrap_or_else(|| panic!("missing .git safe.directory call in log: {log}"));
    let clone_idx = lines
        .iter()
        .position(|line| *line == clone_call)
        .unwrap_or_else(|| panic!("missing clone call in log: {log}"));
    assert!(
        source_safe_idx < clone_idx && git_dir_safe_idx < clone_idx,
        "mounted source paths must be trusted before clone; log={log}"
    );
}

#[test]
fn agent_harbor_project_common_marks_submodule_gitdir_targets_safe() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let source_root = temp.path().join("mnt").join("workspaces");
    let submodule = source_root.join("platform");
    let module_gitdir = source_root.join(".git").join("modules").join("platform");
    let bin_dir = temp.path().join("bin");
    let git_log = temp.path().join("fake-git.log");
    fs::create_dir_all(&submodule).expect("create submodule worktree");
    fs::create_dir_all(&module_gitdir).expect("create submodule gitdir");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    fs::write(submodule.join(".git"), "gitdir: ../.git/modules/platform\n")
        .expect("write submodule gitdir file");

    let fake_git = bin_dir.join("git");
    fs::write(
        &fake_git,
        r#"#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "$AH_FAKE_GIT_LOG"
if [[ "${1:-}" == "config" && "${2:-}" == "--global" && "${3:-}" == "--add" && "${4:-}" == "safe.directory" ]]; then
  exit 0
fi
exit 0
"#,
    )
    .expect("write fake git");
    fs::set_permissions(&fake_git, fs::Permissions::from_mode(0o755)).expect("chmod fake git");

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
ah_project_mark_git_source_safe "$2"
"#,
        )
        .arg("--")
        .arg(&common_script)
        .arg(&submodule)
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin_dir.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("AH_FAKE_GIT_LOG", &git_log)
        .env("HOME", temp.path().join("home").join("agent"))
        .reliable_output()
        .expect("run safe-directory helper with fake git");

    if !output.status.success() {
        let log = write_test_log(
            "agent_harbor_project_common_marks_submodule_gitdir_targets_safe",
            &output,
        );
        panic!(
            "project common helper failed; full output written to {}",
            log.display()
        );
    }

    let log = fs::read_to_string(&git_log).expect("read fake git log");
    let expected = format!(
        "config --global --add safe.directory {}",
        module_gitdir.display()
    );
    assert!(
        log.lines().any(|line| line == expected.as_str()),
        "resolved submodule gitdir must be trusted for local submodule clone; log={log}"
    );
}

#[test]
fn agent_harbor_project_common_rejects_build_root_that_contains_source_root() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let broad_workspace = temp.path().join("workspace-root");
    let source_root = broad_workspace.join("mnt").join("workspaces");
    let marker = broad_workspace.join("do-not-delete.txt");
    fs::create_dir_all(source_root.join(".git")).expect("create source git dir");
    fs::create_dir_all(source_root.join("platform").join(".git")).expect("create platform git dir");
    fs::write(&marker, "must survive\n").expect("write marker");

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
AH_PROJECT_SOURCE_IS_EMBEDDED_CONTEXT=1 ah_project_checkout_from_source "$2" "$3" 1
"#,
        )
        .arg("--")
        .arg(&common_script)
        .arg(&source_root)
        .arg(&broad_workspace)
        .reliable_output()
        .expect("run embedded context checkout helper");

    assert!(
        !output.status.success(),
        "checkout helper must reject a build root that contains the source root"
    );
    assert!(
        marker.is_file(),
        "rejected build root must not be deleted before validation"
    );
    assert!(
        String::from_utf8(output.stderr)
            .expect("stderr utf-8")
            .contains("contains source root"),
        "helper should explain the unsafe build root rejection"
    );
}

#[test]
fn agent_harbor_project_common_rejects_user_home_as_build_root() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let source_root = temp.path().join("mnt").join("workspaces");
    fs::create_dir_all(source_root.join(".git")).expect("create source git dir");
    fs::create_dir_all(source_root.join("platform").join(".git")).expect("create platform git dir");

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
AH_PROJECT_SOURCE_IS_EMBEDDED_CONTEXT=1 ah_project_checkout_from_source "$2" /home/agent 1
"#,
        )
        .arg("--")
        .arg(&common_script)
        .arg(&source_root)
        .reliable_output()
        .expect("run embedded context checkout helper");

    assert!(
        !output.status.success(),
        "checkout helper must reject a user home directory as the disposable build root"
    );
    assert!(
        String::from_utf8(output.stderr)
            .expect("stderr utf-8")
            .contains("unsafe project build root"),
        "helper should explain the unsafe build root rejection"
    );
}

#[test]
fn agent_harbor_project_common_accepts_embedded_source_symlink_to_build_root() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let source_root = temp.path().join("mnt").join("workspaces");
    let build_root = temp.path().join("home").join("agent").join("agent-harbor");
    fs::create_dir_all(build_root.join(".git")).expect("create build git dir");
    fs::create_dir_all(build_root.join("platform").join(".git")).expect("create platform git dir");
    fs::write(build_root.join("tracked.txt"), "source\n").expect("write source file");
    fs::create_dir_all(source_root.parent().expect("source parent")).expect("create /mnt parent");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&build_root, &source_root).expect("symlink source to build root");
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(&build_root, &source_root)
        .expect("symlink source to build root");

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
AH_PROJECT_SOURCE_IS_EMBEDDED_CONTEXT=1 ah_project_checkout_from_source "$2" "$3" 1
"#,
        )
        .arg("--")
        .arg(&common_script)
        .arg(&source_root)
        .arg(&build_root)
        .reliable_output()
        .expect("run embedded context checkout helper");

    if !output.status.success() {
        let log = write_test_log(
            "agent_harbor_project_common_accepts_embedded_source_symlink_to_build_root",
            &output,
        );
        panic!(
            "project common helper failed; full output written to {}",
            log.display()
        );
    }

    assert!(
        build_root.join("tracked.txt").is_file(),
        "symlinked embedded source must be accepted without moving the build root"
    );
    assert!(
        fs::symlink_metadata(&source_root)
            .expect("source root symlink metadata")
            .file_type()
            .is_symlink(),
        "source root symlink should remain intact"
    );
    assert!(
        String::from_utf8(output.stderr)
            .expect("stderr utf-8")
            .contains("already materialized"),
        "helper should report that the symlinked source/build roots are already materialized"
    );
}

#[test]
fn enrollment_daemon_packaging_grants_daemon_supplementary_groups() {
    let repo = repo_root();

    let nix_module = fs::read_to_string(repo.join("nix/nixos-modules/ah-enrollment-daemon.nix"))
        .expect("read ah-enrollment-daemon module");
    assert!(
        nix_module.contains("extraGroups = [")
            && nix_module.contains("cfg.adminGroup")
            && nix_module.contains("cfg.clientGroup"),
        "NixOS module must put the ah-enroll user in the admin/client groups so unprivileged socket chgrp works"
    );
    assert!(
        nix_module.contains("SupplementaryGroups = [")
            && nix_module.contains("cfg.adminGroup")
            && nix_module.contains("cfg.clientGroup"),
        "NixOS service must start with admin/client supplementary groups"
    );
    assert!(
        nix_module.contains("security.sudo.extraConfig")
            && nix_module.contains("drop-privs-exec *")
            && nix_module.contains("/usr/local/bin/ah --log-file /dev/null server drop-privs-exec *")
            && nix_module.contains("NoNewPrivileges = false")
            && nix_module.contains("AH_AGENT_NIX_DEVSHELL AH_AGENT_NIX_DEVELOP")
            && nix_module.contains("AGENTHARBORFS_INTERPOSE_EXE AGENTHARBORFS_INTERPOSE_RUNTIME_DIR AGENTHARBORFS_BRANCH_ID LD_PRELOAD DYLD_INSERT_LIBRARIES"),
        "NixOS enrollment daemon must permit ah-enroll to run the internal drop-privs helper via sudo"
    );
    assert!(
        nix_module.contains("path = lib.mkBefore [")
            && nix_module.contains("\"/usr/local\"")
            && nix_module.contains("\"/home/agent/.nix-profile\"")
            && nix_module.contains("\"/home/agent/.local\"")
            && nix_module.contains("\"/nix/var/nix/profiles/default\"")
            && nix_module.contains("\"/run/wrappers\"")
            && nix_module.contains("\"/run/current-system/sw\""),
        "NixOS enrollment daemon must prepend runtime PATH roots through the service path \
         option so /usr/bin/env can resolve bash before the cached devshell wrapper runs"
    );
    assert!(
        nix_module.contains("ProtectHome = \"tmpfs\"")
            && nix_module.contains("ReadWritePaths = [")
            && nix_module.contains("\"/home/agent\"")
            && nix_module.contains("BindPaths = [ \"/home/agent\" ]"),
        "NixOS enrollment daemon must keep unrelated homes hidden while exposing /home/agent \
         for ExecuteAgent credential staging and agent-local state"
    );
    assert!(
        nix_module.contains("lib.removePrefix \"/var/lib/\" path")
            && nix_module.contains("StateDirectory = stateDirectory;")
            && !nix_module.contains("StateDirectory = \"agent-harbor/enrollment-daemon\";"),
        "NixOS enrollment daemon must derive StateDirectory from cfg.stateDir so the VM override owns exactly /var/lib/ah/enrollment-daemon"
    );
    assert!(
        !nix_module.contains("\"~@privileged\""),
        "NixOS enrollment daemon must not deny the chown/chgrp syscall family; \
         it needs unprivileged group ownership changes for its M11 control/router sockets"
    );
    assert!(
        nix_module.contains("\"@system-service\"")
            && nix_module.contains("\"@chown\"")
            && nix_module.contains("\"~@resources\""),
        "NixOS enrollment daemon must keep a syscall allowlist that includes only the \
         service baseline plus the chown family required for M11 socket ownership"
    );
    assert!(
        nix_module.contains("\"CAP_CHOWN\"")
            && nix_module.contains("\"CAP_DAC_OVERRIDE\"")
            && nix_module.contains("\"CAP_SETUID\"")
            && nix_module.contains("\"CAP_SETGID\"")
            && nix_module.contains("AmbientCapabilities = [ \"CAP_CHOWN\" ]")
            && !nix_module.contains("AmbientCapabilities = [ \"CAP_CHOWN\" \"CAP_SETUID\""),
        "NixOS enrollment daemon must retain CAP_CHOWN for socket ownership and keep \
         CAP_DAC_OVERRIDE/CAP_SETUID/CAP_SETGID in the bounding set, but not ambient, \
         for the sudo drop-privs bridge"
    );

    let nix_base =
        fs::read_to_string(repo.join("nix/ah-linux-nixos-base.nix")).expect("read NixOS base");
    assert!(
        !nix_base.contains("ConditionPathExists = \"!/var/lib/ah/bootstrap.json\""),
        "NixOS VM bootstrap oneshot must run after cloud-init write_files creates bootstrap.json \
         so it can seed enrollments.toml"
    );
    assert!(
        nix_base
            .contains("\"AH_BOOTSTRAP_JSON_PATH=/var/lib/ah/enrollment-daemon/bootstrap.json\"")
            && nix_base.contains("ReadWritePaths = [")
            && nix_base.contains("\"/var/lib/ah\"")
            && nix_module.contains("StateDirectory = stateDirectory;")
            && nix_module.contains("cfg.stateDir"),
        "NixOS VM bootstrap oneshot must be able to unlink the transient handoff while the long-lived daemon derives its narrower writable state directory"
    );
    assert!(
        nix_base.contains("\"cloud-config.service\""),
        "NixOS VM bootstrap oneshot must wait for cloud-config.service so cloud-init write_files \
         has delivered /var/lib/ah/bootstrap.json before the registry is seeded"
    );
    assert!(
        nix_base.contains("\"ah-enroll-admin\"") && nix_base.contains("\"ah-enroll-client\""),
        "NixOS VM base must give ah-enroll the admin/client supplementary groups"
    );
    assert!(
        nix_base.contains("pkgs.git"),
        "NixOS VM base must include git because project recipes clone from the mounted source share before devshell warmup"
    );
    assert!(
        nix_base.contains("trusted-users = [")
            && nix_base.contains("\"root\"")
            && nix_base.contains("\"agent\"")
            && nix_base.contains("https://cache.nixos.org")
            && nix_base.contains("cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=")
            && !nix_base.contains("agent-harbor.cachix.org")
            && nix_base.contains("accept-flake-config = true"),
        "NixOS VM base must trust the agent user and the live public caches so recipe \
         devshell warmup substitutes cached dependencies instead of building them from source"
    );
    assert!(
        nix_base.contains("package = pkgs.agentharborfs-daemon;")
            && !nix_base.contains("package = pkgs.agentharborfs-daemon or ahPackage;"),
        "NixOS VM base must use the split agentharborfs-daemon package and must not fall back \
         to the CLI package, which does not provide bin/agentharborfs-daemon"
    );
    assert!(
        nix_base.contains("pkgs.agentharborfs-interpose-shim"),
        "NixOS VM base must install the AgentHarborFS interpose shim package so in-VM \
         AgentHarborFS sessions can preload file-I/O interception without source-tree repair"
    );
    assert!(
        nix_base.contains("--idle-shutdown never"),
        "NixOS VM base must disable enrollment-daemon idle shutdown because the VM launcher \
         owns session cleanup and long-running reviews must not lose their control stream"
    );
    assert!(
        nix_base.contains(
            "systemd.services.ah-enrollment-daemon.environment.AGENTHARBORFS_INTERPOSE_SOCKET"
        ) && nix_base.contains("config.services.agentharborfs-daemon.socketPath"),
        "NixOS VM base must pass the AgentHarborFS daemon socket into ah-enrollment-daemon so VM sessions can prepare AgentHarborFS branches"
    );
    let packages_nix =
        fs::read_to_string(repo.join("nix/packages.nix")).expect("read packages.nix");
    assert!(
        packages_nix.contains("agentharborfs-interpose-shim-portable")
            && packages_nix.contains("agentharborfs-daemon-portable")
            && packages_nix.contains("agentharborfs-interpose-shim-binary")
            && packages_nix.contains("agentharborfs-daemon-binary"),
        "Nix package outputs must expose both Nix-native and portable AgentHarborFS daemon/shim \
         artifacts for VM images, devcontainers, nFPM packages, and portable tarballs"
    );
    let sc27_base_images =
        fs::read_to_string(repo.join("nix/sc27-base-images.nix")).expect("read SC27 image wiring");
    assert!(
        sc27_base_images.contains("agentharborfs-daemon = self'.packages.agentharborfs-daemon;")
            && sc27_base_images.contains(
                "agentharborfs-interpose-shim = self'.packages.agentharborfs-interpose-shim;"
            ),
        "SC27 NixOS image overlay must provide split AgentHarborFS daemon and shim packages so \
         in-VM AgentHarborFS services have executable/control-plane and preload payloads"
    );
    let agentharborfs_module =
        fs::read_to_string(repo.join("nix/nixos-modules/agentharborfs-daemon.nix"))
            .expect("read AgentHarborFS daemon module");
    assert!(
        agentharborfs_module.contains("requires a package providing bin/agentharborfs-daemon")
            && !agentharborfs_module.contains("pkgs.agent-harbor or pkgs.ah"),
        "AgentHarborFS daemon NixOS module must fail loudly when the daemon package is missing \
         instead of silently selecting an AH CLI package"
    );
    assert!(
        agentharborfs_module.contains(
            "unitConfig.ConditionPathIsExecutable = \"${cfg.package}/bin/agentharborfs-daemon\";"
        ),
        "AgentHarborFS daemon NixOS service must skip cleanly when a cached base image carries \
         a stale daemon store path instead of restart-looping before project bootstrap can repair it"
    );
    assert!(
        agentharborfs_module.contains("socketGroup = lib.mkOption")
            && agentharborfs_module.contains("default = \"ah-enroll-client\"")
            && agentharborfs_module.contains(
                "\"d /var/lib/agentharborfs-daemon                 2750 root ${cfg.socketGroup} -\""
            )
            && agentharborfs_module.contains("ExecStartPre = [")
            && agentharborfs_module.contains("-${pkgs.coreutils}/bin/rm -f ${cfg.socketPath}")
            && agentharborfs_module.contains("UMask = \"0007\""),
        "AgentHarborFS daemon NixOS service must create and repair a group-reachable socket \
         directory with a cooperative umask so in-VM enrollment clients can connect \
         without falling back to raw workspace execution"
    );
    for env in [
        "\"HOME=/var/lib/ah/enrollment-daemon/bootstrap-runtime\"",
        "\"XDG_DATA_HOME=/var/lib/ah/enrollment-daemon/bootstrap-runtime/.local/share\"",
        "\"XDG_STATE_HOME=/var/lib/ah/enrollment-daemon/bootstrap-runtime/.local/state\"",
        "\"XDG_CACHE_HOME=/var/lib/ah/enrollment-daemon/bootstrap-runtime/.cache\"",
    ] {
        assert!(
            nix_base.contains(env),
            "NixOS VM bootstrap oneshot must pin writable bootstrap-local state so ah logging \
             stays inside the service state tree; missing {env}"
        );
    }
    assert!(
        nix_base.contains("ProtectHome = false;"),
        "NixOS VM bootstrap oneshot must retain access to the payload-selected creator home; the long-lived enrollment daemon owns the home-directory sandbox"
    );

    let sc28 = fs::read_to_string(repo.join("nix/sc28-devcontainer-images.nix"))
        .expect("read SC28 devcontainer image");
    assert!(
        sc28.contains("ah-enroll-admin:x:603:ah-enroll")
            && sc28.contains("ah-enroll-client:x:604:ah-enroll,agent"),
        "NixOS devcontainer passwd/group layer must include ah-enroll in the admin/client groups"
    );
    assert!(
        sc28.contains("ah-enroll ALL=(root) NOPASSWD: SETENV: /bin/ah --log-file /dev/null server drop-privs-exec *"),
        "NixOS devcontainer sudoers must permit ah-enroll to run only the internal drop-privs helper"
    );
    assert!(
        sc28.contains("AH_AGENT_NIX_DEVSHELL AH_AGENT_NIX_DEVELOP"),
        "NixOS devcontainer sudoers must preserve the agent devshell runtime env through the drop-privs bridge"
    );
    assert!(
        sc28.contains("AGENTHARBORFS_INTERPOSE_EXE AGENTHARBORFS_INTERPOSE_RUNTIME_DIR AGENTHARBORFS_BRANCH_ID LD_PRELOAD DYLD_INSERT_LIBRARIES"),
        "NixOS devcontainer sudoers must preserve AgentHarborFS interpose branch and preload env through the drop-privs bridge"
    );
    assert!(
        sc28.contains("agentharborfsInterposeShimPackage")
            && sc28.contains("agentharborfs-interpose-shim-binary"),
        "NixOS devcontainer images must include the AgentHarborFS interpose shim package so \
         containerized sessions can preload AgentHarborFS branches without host filesystem access"
    );
    assert!(
        sc28.contains("includeNixDB = true;"),
        "NixOS devcontainer base images must register copied /nix/store paths in \
         /nix/var/nix/db so in-container nix develop does not refetch or corrupt \
         the Nix binary closure during Layer-3 project image builds"
    );
    assert!(
        sc28.contains(
            "computerUseRuntimePackages = config.legacyPackages.computerUseRuntimes or [ ];"
        ) && sc28.contains("++ computerUseRuntimePackages"),
        "NixOS devcontainer base images must bake the shared computer-use runtime \
         package set so Layer-3 project images do not compile desktop automation \
         dependencies such as AT-SPI WebDriver inside Docker"
    );
    assert!(
        sc28.contains("ciDevshellPackage = config.devShells.ci or null;")
            && sc28.contains("ciDevshellClosure = pkgs.closureInfo")
            && sc28.contains("/etc/ah-ci-devshell-store-paths")
            && sc28.contains("/etc/ah-ci-devshell-store-baked")
            && sc28.contains("++ lib.optionals (ciDevshellMarker != null)")
            && sc28.contains("ciDevshellPackage")
            && sc28.contains("ciDevshellMarker")
            && !sc28.contains("ciDevshellPackage\n              ciDevshellMarker"),
        "NixOS devcontainer base images must mirror the primed VM image contract \
         by baking and registering the CI devshell closure before Layer-3 project \
         images run nix develop, without copying the mkShell file output into /"
    );
    assert!(
        sc28.contains("contents = lib.unique ("),
        "NixOS devcontainer base contents must be deduplicated before dockerTools \
         generates includeNixDB gcroots, because nixpkgs aliases can otherwise \
         produce duplicate root paths"
    );
    // Family A installs the shared entrypoint (WA3f), whose enrollment-agent
    // dispatch is checked with the Family B copies below.
    assert!(
        sc28.contains("../packaging/devcontainers/shared/ah-container-entrypoint.sh"),
        "NixOS devcontainer image must install the shared devcontainer entrypoint"
    );
    assert!(
        sc28.contains(
            "ah-enroll ALL=(root) NOPASSWD: SETENV: /usr/local/bin/ah --log-file /dev/null server drop-privs-exec *"
        ) && sc28.contains("\"PATH=/usr/local/bin:/bin:/usr/bin\""),
        "NixOS devcontainer base must prefer and permit the /usr/local/bin ah override"
    );
    let nixos_base_build_script =
        fs::read_to_string(repo.join("packaging/devcontainers/nixos-base/scripts/build.sh"))
            .expect("read NixOS devcontainer base build script");
    assert!(
        nixos_base_build_script.contains("load_output=\"$(docker load <\"${result}\" 2>&1)\"")
            && nixos_base_build_script.contains("sed -n 's/^Loaded image: //p'")
            && nixos_base_build_script.contains("sed -n 's/^Loaded image ID: //p'")
            && !nixos_base_build_script
                .contains("docker images --format '{{.Repository}}:{{.Tag}}' | head -1"),
        "NixOS devcontainer base build script must tag the image reported by docker load, \
         not whichever image happens to appear first in docker images output"
    );
    let packages_nix =
        fs::read_to_string(repo.join("nix/packages.nix")).expect("read packages.nix");
    assert!(
        packages_nix
            .contains("computerUseHardDeps = config.legacyPackages.computerUseRuntimes or [ ];")
            && !packages_nix.contains("computerUseHardDeps = pkgs.lib.optionals isLinux ["),
        "the unified Nix package must consume the same shared computer-use runtime \
         package set as devshells/devcontainers so production `ah desktop` installs \
         do not omit Appium, AT-SPI WebDriver, or remote-view helpers"
    );
    let computer_use_nix = fs::read_to_string(repo.join("nix/package-sets/computer-use.nix"))
        .expect("read computer-use package set");
    assert!(
        computer_use_nix.contains("computerUseRuntimes = pkgs.lib.unique (")
            && computer_use_nix.contains("pkgs.at-spi2-atk")
            && computer_use_nix.contains("pkgs.dbus # dbus-send for managed AT-SPI bus discovery"),
        "computer-use runtimes must deduplicate explicit roots because nixpkgs \
         can alias at-spi2-atk to at-spi2-core, and must expose dbus-send to \
         every shared production runtime that ships ah desktop"
    );

    for dockerfile in [
        "packaging/devcontainers/ubuntu-base/Dockerfile",
        "packaging/sc27-base-images/ubuntu/Dockerfile",
    ] {
        let text = fs::read_to_string(repo.join(dockerfile))
            .unwrap_or_else(|error| panic!("read {dockerfile}: {error}"));
        assert!(
            text.contains("usermod -a -G ah-enroll-admin,ah-enroll-client ah-enroll"),
            "{dockerfile} must add ah-enroll to the admin/client groups"
        );
        assert!(
            text.contains(
                "ah-enroll ALL=(root) NOPASSWD: SETENV: /usr/bin/ah --log-file /dev/null server drop-privs-exec *"
            ) && text.contains(
                "ah-enroll ALL=(root) NOPASSWD: SETENV: /usr/local/bin/ah --log-file /dev/null server drop-privs-exec *"
            ) && text.contains("AH_AGENT_NIX_DEVSHELL AH_AGENT_NIX_DEVELOP")
                && text.contains("AGENTHARBORFS_INTERPOSE_EXE AGENTHARBORFS_INTERPOSE_RUNTIME_DIR AGENTHARBORFS_BRANCH_ID LD_PRELOAD DYLD_INSERT_LIBRARIES"),
            "{dockerfile} must grant only the internal drop-privs helper to ah-enroll"
        );
    }

    for dockerfile in [
        "packaging/devcontainers/ubuntu-base/Dockerfile",
        "packaging/devcontainers/nix-on-ubuntu-base/Dockerfile",
    ] {
        let text = fs::read_to_string(repo.join(dockerfile))
            .unwrap_or_else(|error| panic!("read {dockerfile}: {error}"));
        assert!(
            text.contains("AH_AGENTHARBORFS_INTERPOSE_SHIM_PATH")
                && text.contains("install-agentharborfs-interpose-shim.sh"),
            "{dockerfile} must accept and install a build-time AgentHarborFS interpose shim \
             instead of requiring write access to the host source tree"
        );
    }
    let project_common =
        fs::read_to_string(repo.join("scripts/dev-vm/stages/agent-harbor-project-common.sh"))
            .expect("read shared project bootstrap helper");
    assert!(
        project_common.contains("ah_project_install_agentharborfs_interpose_shim")
            && project_common.contains("AH_HOST_AGENTHARBORFS_INTERPOSE_SHIM_PATH")
            && project_common.contains("/usr/local/lib/libagentharborfs_interpose_shim.so"),
        "shared VM/devcontainer project bootstrap must install a provided AgentHarborFS interpose \
         shim at the runtime path used by in-guest ah launches"
    );
    for bootstrap in [
        "scripts/dev-vm/stages/agent-harbor-linux-vm-bootstrap.sh",
        "scripts/dev-vm/stages/agent-harbor-devcontainer-bootstrap.sh",
    ] {
        let text = fs::read_to_string(repo.join(bootstrap))
            .unwrap_or_else(|error| panic!("read {bootstrap}: {error}"));
        assert!(
            text.contains("ah_project_install_agentharborfs_interpose_shim \"$SOURCE_ROOT\""),
            "{bootstrap} must install the AgentHarborFS interpose shim before sessions prepare \
             AgentHarborFS branches"
        );
    }
    let linux_vm_bootstrap =
        fs::read_to_string(repo.join("scripts/dev-vm/stages/agent-harbor-linux-vm-bootstrap.sh"))
            .expect("read Linux VM bootstrap");
    assert!(
        linux_vm_bootstrap.contains("ah_linux_vm_ensure_nix_cache_trust")
            && linux_vm_bootstrap.contains("extra-substituters = $AH_NIX_CACHE_URL")
            && linux_vm_bootstrap.contains("extra-trusted-public-keys = $AH_NIX_CACHE_KEY")
            && linux_vm_bootstrap.contains("extra-trusted-users = agent")
            && linux_vm_bootstrap.contains("systemctl restart nix-daemon.service"),
        "Linux VM bootstrap must repair stale imported NixOS base images before nix develop warmup"
    );

    let postinstall =
        fs::read_to_string(repo.join("packaging/linux/postinstall.sh")).expect("read postinstall");
    assert!(
        postinstall.contains("ensure_user_in_group \"$USER_AH_ENROLL\" \"$GROUP_AH_ENROLL_ADMIN\"")
            && postinstall
                .contains("ensure_user_in_group \"$USER_AH_ENROLL\" \"$GROUP_AH_ENROLL_CLIENT\""),
        "Linux postinstall must make ah-enroll a member of the groups it assigns to daemon sockets"
    );
    assert!(
        postinstall.contains("$USER_AH_ENROLL ALL=(root) NOPASSWD: SETENV: /usr/bin/ah --log-file /dev/null server drop-privs-exec *")
            && postinstall.contains("$USER_AH_ENROLL ALL=(root) NOPASSWD: SETENV: /usr/local/bin/ah --log-file /dev/null server drop-privs-exec *")
            && postinstall.contains("AH_AGENT_NIX_DEVSHELL AH_AGENT_NIX_DEVELOP")
            && postinstall.contains("AGENTHARBORFS_INTERPOSE_EXE AGENTHARBORFS_INTERPOSE_RUNTIME_DIR AGENTHARBORFS_BRANCH_ID LD_PRELOAD DYLD_INSERT_LIBRARIES"),
        "Linux postinstall must install the same narrow drop-privs sudoers bridge"
    );

    let unit = fs::read_to_string(
        repo.join("packaging/sc27-base-images/ubuntu/ah-server-enrollment-agent.service"),
    )
    .expect("read Ubuntu enrollment-agent unit");
    assert!(
        unit.contains(
            "ExecStart=/usr/bin/ah server enrollment-agent --state-dir /var/lib/ah/enrollment-daemon --idle-shutdown never"
        ),
        "Ubuntu session base image must disable enrollment-daemon idle shutdown; \
         the VM/container launcher owns cleanup for these short-lived executors"
    );
    assert!(
        unit.contains("SupplementaryGroups=ah-enroll-admin ah-enroll-client"),
        "Ubuntu enrollment-agent unit must start with admin/client supplementary groups"
    );
    assert!(
        unit.contains("Environment=PATH=/usr/local/bin:/home/agent/.local/bin:/usr/bin:/bin"),
        "Ubuntu enrollment-agent unit must pin a runtime PATH for env-based wrapper shebangs"
    );
    assert!(
        unit.contains("NoNewPrivileges=false"),
        "Ubuntu enrollment-agent unit must not disable the sudo setuid transition needed by the narrow drop-privs bridge"
    );
    assert!(
        unit.contains("ProtectHome=tmpfs")
            && unit.contains("StateDirectory=ah/enrollment-daemon")
            && unit.contains("ReadWritePaths=/var/lib/ah/enrollment-daemon /home/agent")
            && unit.contains("BindPaths=/home/agent"),
        "Ubuntu enrollment-agent unit must keep unrelated homes hidden while exposing /home/agent \
         for ExecuteAgent credential staging and agent-local state"
    );
    assert!(
        !unit.contains("~@privileged"),
        "Ubuntu enrollment-agent unit must not deny the chown/chgrp syscall family; \
         it needs unprivileged group ownership changes for its M11 control/router sockets"
    );
    assert!(
        unit.contains("CapabilityBoundingSet=CAP_CHOWN CAP_DAC_OVERRIDE CAP_SETUID CAP_SETGID")
            && unit.contains("AmbientCapabilities=CAP_CHOWN"),
        "Ubuntu enrollment-agent unit must retain CAP_CHOWN ambient for socket ownership \
         and keep CAP_DAC_OVERRIDE/CAP_SETUID/CAP_SETGID bounded for the sudo drop-privs bridge"
    );
    assert!(
        unit.contains("SystemCallFilter=@system-service @chown\n")
            && unit.contains("SystemCallFilter=~@resources\n")
            && !unit.contains("SystemCallFilter=@system-service ~@resources")
            && !unit.contains("SystemCallFilter=@system-service @chown ~@resources"),
        "Ubuntu enrollment-agent unit must keep allow/deny syscall filters on separate directives"
    );

    let devcontainer_stage =
        fs::read_to_string(repo.join("scripts/dev-vm/stages/devcontainer-install-ah-daemon.sh"))
            .expect("read devcontainer daemon install stage");
    assert!(
        devcontainer_stage.contains(
            "ExecStart=/usr/local/bin/ah server enrollment-agent --state-dir /var/lib/ah/enrollment-daemon --idle-shutdown never"
        ) && devcontainer_stage.contains("User=ah-enroll")
            && devcontainer_stage.contains("Group=ah-enroll")
            && devcontainer_stage
                .contains("SupplementaryGroups=ah-enroll-admin ah-enroll-client"),
        "devcontainer systemd fallback must run the enrollment daemon with the same \
         dedicated account and group memberships as packaged VM units"
    );
    for entrypoint in [
        "packaging/devcontainers/ubuntu-base/scripts/ah-container-entrypoint.sh",
        "packaging/devcontainers/nix-on-ubuntu-base/scripts/ah-container-entrypoint.sh",
    ] {
        let text = fs::read_to_string(repo.join(entrypoint))
            .unwrap_or_else(|error| panic!("read {entrypoint}: {error}"));
        assert!(
            text.contains("dispatch_command=(ah server enrollment-agent --idle-shutdown never)"),
            "{entrypoint} must disable enrollment-daemon idle shutdown for long-running \
             devcontainer sessions"
        );
        // One entrypoint for every family (WA3f): the Family B and hybrid
        // copies are the shared script, byte for byte.
        let shared = fs::read_to_string(
            repo.join("packaging/devcontainers/shared/ah-container-entrypoint.sh"),
        )
        .expect("read the shared devcontainer entrypoint");
        assert_eq!(
            text, shared,
            "{entrypoint} must be a copy of the shared entrypoint"
        );
    }
    assert!(
        devcontainer_stage.contains("NoNewPrivileges=false")
            && devcontainer_stage.contains("RUNTIME_NIX_DEVELOP=\"${AH_AGENT_NIX_DEVELOP:-auto}\"")
            && devcontainer_stage.contains("Environment=PATH=/usr/local/bin:/home/agent/.nix-profile/bin:/home/agent/.local/bin:/nix/var/nix/profiles/default/bin:/run/current-system/sw/bin:/bin:/usr/bin")
            && devcontainer_stage.contains("Environment=AH_AGENT_NIX_DEVELOP=$RUNTIME_NIX_DEVELOP")
            && devcontainer_stage.contains("Environment=AH_AGENT_NIX_DEVSHELL=%s")
            && devcontainer_stage.contains("ProtectHome=tmpfs")
            && devcontainer_stage
                .contains("ReadWritePaths=/var/lib/ah/enrollment-daemon /home/agent")
            && devcontainer_stage.contains("BindPaths=/home/agent"),
        "devcontainer systemd fallback must keep the sudo drop-privs bridge usable and \
         expose only the dedicated agent home for ExecuteAgent credential staging"
    );
    assert!(
        devcontainer_stage.contains(
            "Environment=AH_BOOTSTRAP_JSON_PATH=/var/lib/ah/enrollment-daemon/bootstrap.json"
        ) && devcontainer_stage.contains("StateDirectory=ah/enrollment-daemon")
            && devcontainer_stage.contains("AH_BOOTSTRAP_SKIP_DAEMON_TRIGGER=1")
            && devcontainer_stage.contains("exec sudo -n -u ah-enroll -- env")
            && !devcontainer_stage.contains("exec /usr/local/bin/ah server enrollment-agent")
            && devcontainer_stage.contains("ProtectHome=no")
            && devcontainer_stage.contains("ReadWritePaths=/var/lib/ah\n")
            && devcontainer_stage
                .contains("ReadWritePaths=/var/lib/ah/enrollment-daemon /home/agent")
            && devcontainer_stage.contains("--state-dir /var/lib/ah/enrollment-daemon"),
        "devcontainer bootstrap must scrub the transient parent without spawning a duplicate daemon, then drop root before every enrollment-agent entry path uses the service-owned state directory"
    );
    assert!(
        devcontainer_stage.contains("SystemCallFilter=@system-service @chown")
            && devcontainer_stage.contains("SystemCallFilter=~@resources")
            && devcontainer_stage
                .contains("CapabilityBoundingSet=CAP_CHOWN CAP_DAC_OVERRIDE CAP_SETUID CAP_SETGID")
            && devcontainer_stage.contains("AmbientCapabilities=CAP_CHOWN"),
        "devcontainer systemd fallback must keep the chown/capability contract needed \
         by enrollment sockets and the narrow sudo drop-privs bridge"
    );

    let ubuntu_bootstrap = fs::read_to_string(
        repo.join("packaging/sc27-base-images/ubuntu/ah-bootstrap-from-carrier.service"),
    )
    .expect("read Ubuntu bootstrap unit");
    assert!(
        !ubuntu_bootstrap.contains("ConditionPathExists=!/var/lib/ah/bootstrap.json"),
        "Ubuntu bootstrap oneshot must run after cloud-init write_files creates bootstrap.json \
         so it can seed enrollments.toml"
    );
    assert!(
        ubuntu_bootstrap.contains("After=cloud-config.service")
            && ubuntu_bootstrap.contains("Wants=cloud-config.service"),
        "Ubuntu bootstrap oneshot must wait for cloud-config.service so cloud-init write_files \
         has delivered /var/lib/ah/bootstrap.json before the registry is seeded"
    );
    let generic_bootstrap = fs::read_to_string(repo.join("packaging/systemd/ah-bootstrap.service"))
        .expect("read generic bootstrap unit");
    for (label, unit) in [
        ("Ubuntu bootstrap unit", ubuntu_bootstrap.as_str()),
        ("generic bootstrap unit", generic_bootstrap.as_str()),
    ] {
        for env in [
            "Environment=AH_BOOTSTRAP_JSON_PATH=/var/lib/ah/enrollment-daemon/bootstrap.json",
            "Environment=HOME=/var/lib/ah/enrollment-daemon/bootstrap-runtime",
            "Environment=XDG_DATA_HOME=/var/lib/ah/enrollment-daemon/bootstrap-runtime/.local/share",
            "Environment=XDG_STATE_HOME=/var/lib/ah/enrollment-daemon/bootstrap-runtime/.local/state",
            "Environment=XDG_CACHE_HOME=/var/lib/ah/enrollment-daemon/bootstrap-runtime/.cache",
        ] {
            assert!(
                unit.contains(env),
                "{label} must pin writable bootstrap-local state so ah logging works under \
                 the hardened service sandbox; missing {env}"
            );
        }
        assert!(
            unit.contains("After=cloud-config.service")
                && unit.contains("Wants=cloud-config.service"),
            "{label} must wait for cloud-config.service so cloud-init write_files has delivered \
             /var/lib/ah/bootstrap.json before the registry is seeded"
        );
        assert!(
            unit.contains("ReadWritePaths=/var/lib/ah")
                && !unit.contains("ReadWritePaths=/var/lib/ah/enrollment-daemon"),
            "{label} is a short-lived oneshot and must make the parent writable because unlinking the transient handoff modifies /var/lib/ah"
        );
        assert!(
            unit.contains("ProtectHome=no"),
            "{label} must allow the short-lived root oneshot to write the payload-selected creator's authorized_keys; the long-lived daemon owns the home-directory sandbox"
        );
        assert!(
            !unit.contains("ConditionPathExists="),
            "{label} must execute after a partial stage so it can repair the registry and scrub the transient handoff"
        );
    }
}

#[test]
fn qemu_stale_image_dropins_stage_bootstrap_inside_daemon_state() {
    let script_path = repo_root().join("scripts/dev-vm/stages/agent-harbor-linux-vm-bootstrap.sh");
    let script = fs::read_to_string(&script_path).expect("read Linux VM bootstrap repair stage");
    let log = write_test_evidence_log("qemu-stale-image-enrollment-dropins", script.as_bytes());

    let bootstrap_dropin = script
        .split_once("tee \"$override_root/ah-bootstrap-from-carrier.service.d/10-local-ah.conf\"")
        .and_then(|(_, rest)| rest.split_once("\nUNIT\n"))
        .map(|(dropin, _)| dropin)
        .unwrap_or_else(|| {
            panic!(
                "bootstrap stale-image drop-in missing; full script: {}",
                log.display()
            )
        });
    assert!(
        bootstrap_dropin.contains(
            "Environment=AH_BOOTSTRAP_JSON_PATH=/var/lib/ah/enrollment-daemon/bootstrap.json"
        ) && bootstrap_dropin.contains("ReadWritePaths=")
            && bootstrap_dropin.contains("ReadWritePaths=/var/lib/ah /var/lib/cloud")
            && bootstrap_dropin.contains("ProtectHome=false")
            && bootstrap_dropin
                .contains("ExecStart=/usr/local/bin/ah server bootstrap-from-carrier")
            && !bootstrap_dropin.contains("--allow-missing-carrier"),
        "QEMU stale-image bootstrap repair must stage and scrub the transient handoff, retain creator-key home access, and remain strict after image capture; full script: {}",
        log.display()
    );

    let enrollment_dropin = script
        .split_once("tee \"$override_root/ah-enrollment-daemon.service.d/10-local-ah.conf\"")
        .and_then(|(_, rest)| rest.split_once("\nUNIT\n"))
        .map(|(dropin, _)| dropin)
        .unwrap_or_else(|| {
            panic!(
                "enrollment stale-image drop-in missing; full script: {}",
                log.display()
            )
        });
    assert!(
        enrollment_dropin.contains("StateDirectory=ah/enrollment-daemon")
            && enrollment_dropin.contains("ReadWritePaths=")
            && enrollment_dropin
                .contains("ReadWritePaths=/var/lib/ah/enrollment-daemon /home/agent")
            && !enrollment_dropin.contains("ReadWritePaths=/var/lib/ah "),
        "QEMU stale-image enrollment repair must grant exactly the service state tree, not /var/lib/ah; full script: {}",
        log.display()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn linux_vm_bootstrap_installs_a_missing_agentharborfs_service_idempotently() {
    run_logged_dependency_recipe_test("linux-vm-missing-agentharborfs-service", |log| {
        let script_path =
            repo_root().join("scripts/dev-vm/stages/agent-harbor-linux-vm-bootstrap.sh");
        let script = fs::read_to_string(&script_path)?;
        let systemd_helpers_start = script
            .find("ah_linux_vm_systemd_override_root() {")
            .ok_or_else(|| anyhow::anyhow!("systemd override-root helper is missing"))?;
        let systemd_helpers_end = script[systemd_helpers_start..]
            .find("ah_linux_vm_nix_conf_has_cache_trust() {")
            .map(|offset| systemd_helpers_start + offset)
            .ok_or_else(|| anyhow::anyhow!("systemd helper boundary is missing"))?;
        let installer_start = script
            .find("ah_linux_vm_install_agentharborfs_daemon_systemd_override() {")
            .ok_or_else(|| anyhow::anyhow!("AgentHarborFS service installer is missing"))?;
        let installer_end_marker = "\n}\n\nif ah_linux_vm_project_roots_are_equal; then";
        let installer_end = script[installer_start..]
            .find(installer_end_marker)
            .map(|offset| installer_start + offset + 3)
            .ok_or_else(|| {
                anyhow::anyhow!("AgentHarborFS service installer boundary is missing")
            })?;

        let temp = tempfile::tempdir()?;
        let etc = temp.path().join("etc");
        let systemd_control = etc.join("systemd/system.control");
        let obsolete_dropin = systemd_control
            .join("agentharborfs-daemon.service.d/10-local-agentharborfs-daemon.conf");
        let runtime_systemd = temp.path().join("run/systemd/system");
        let usr_local = temp.path().join("usr-local");
        let var_lib = temp.path().join("var-lib");
        let input = temp.path().join("input");
        let test_bin = temp.path().join("test-bin");
        let results = temp.path().join("results");
        for directory in [
            obsolete_dropin.parent().expect("drop-in parent"),
            runtime_systemd.as_path(),
            usr_local.as_path(),
            var_lib.as_path(),
            input.as_path(),
            test_bin.as_path(),
            results.as_path(),
        ] {
            fs::create_dir_all(directory)?;
        }
        fs::write(
            etc.join("passwd"),
            b"root:x:0:0:root:/root:/bin/sh\nah-enroll:x:0:0:AH enrollment:/nonexistent:/bin/false\n",
        )?;
        fs::write(
            etc.join("group"),
            // The guest root maps only the invoking user to namespace UID/GID 0.
            // Give the named fixture group that mapped GID so GNU install can
            // exercise the production group-selection path inside the namespace.
            b"root:x:0:\nah-enroll-client:x:0:ah-enroll\n",
        )?;
        fs::write(
            &obsolete_dropin,
            b"[Service]\nExecStart=\nExecStart=/missing/stale-daemon\n",
        )?;

        let daemon = input.join("agentharborfs-daemon");
        let bash = executable_on_path("bash")?.canonicalize()?;
        let python = executable_on_path("python3")?.canonicalize()?;
        fs::write(
            &daemon,
            format!(
                "#!{}\n{}",
                python.display(),
                r#"import os
import signal
import socket
import sys

expected = [
    "/var/lib/agentharborfs-daemon/agentharborfs.sock",
    "--backstore-mode",
    "HostFs",
    "--backstore-root",
    "/var/lib/agentharborfs-daemon/backstore",
]
if sys.argv[1:] != expected:
    raise SystemExit(f"unexpected daemon argv: {sys.argv[1:]!r}")

path = expected[0]
try:
    os.unlink(path)
except FileNotFoundError:
    pass
listener = socket.socket(socket.AF_UNIX)
listener.bind(path)
listener.listen(4)
with open(os.environ["AH_TEST_DAEMON_LOG"], "a", encoding="utf-8") as log:
    log.write("start argv=" + " ".join(sys.argv[1:]) + "\n")

def stop(_signum, _frame):
    listener.close()
    raise SystemExit(0)

signal.signal(signal.SIGTERM, stop)
while True:
    connection, _ = listener.accept()
    with connection:
        request = connection.recv(128)
        with open(os.environ["AH_TEST_DAEMON_LOG"], "a", encoding="utf-8") as log:
            log.write("request=" + request.decode("ascii") + "\n")
        if request != b"agentharborfs-ping":
            raise SystemExit(f"unexpected socket request: {request!r}")
        connection.sendall(b"agentharborfs-pong")
"#,
            ),
        )?;
        fs::set_permissions(&daemon, fs::Permissions::from_mode(0o755))?;

        for executable in [
            "cat", "chmod", "install", "ln", "mkdir", "mktemp", "readlink", "rm", "sleep", "stat",
            "timeout",
        ] {
            std::os::unix::fs::symlink(
                executable_on_path(executable)?.canonicalize()?,
                test_bin.join(executable),
            )?;
        }

        let shebang = format!("#!{}\n", bash.display());
        fs::write(
            test_bin.join("sudo"),
            format!(
                "{shebang}{}",
                r#"set -euo pipefail
test "${1:-}" = -n
shift
run_as=root
if test "${1:-}" = -u; then
  run_as="${2:?missing sudo user}"
  shift 2
fi
printf 'user=%s command=' "$run_as" >>"${AH_TEST_SUDO_LOG:?}"
printf ' %q' "$@" >>"$AH_TEST_SUDO_LOG"
printf '\n' >>"$AH_TEST_SUDO_LOG"
if test "$run_as" = ah-enroll; then
  socket=/var/lib/agentharborfs-daemon/agentharborfs.sock
  group_entry="$(getent group ah-enroll-client)"
  group_gid="${group_entry#*:*:}"
  group_gid="${group_gid%%:*}"
  members="${group_entry##*:}"
  test "$group_gid" = "$(stat -c %g "$socket")"
  case ",$members," in
    *,ah-enroll,*) ;;
    *) exit 81 ;;
  esac
  socket_mode="$(stat -c %a "$socket")"
  directory_mode="$(stat -c %a "${socket%/*}")"
  (( (8#$socket_mode & 0020) != 0 ))
  (( (8#$directory_mode & 0010) != 0 ))
fi
"$@"
"#,
            ),
        )?;
        fs::write(
            test_bin.join("getent"),
            format!(
                "{shebang}{}",
                "test \"$#\" -eq 2\ntest \"$1\" = group\ntest \"$2\" = ah-enroll-client\nprintf '%s\\n' 'ah-enroll-client:x:0:ah-enroll'\n",
            ),
        )?;
        fs::write(
            test_bin.join("id"),
            format!("{shebang}{}", "test \"${1:-}\" = ah-enroll\n",),
        )?;
        fs::write(
            test_bin.join("systemctl"),
            format!(
                "{shebang}{}",
                r#"set -euo pipefail
unit=/etc/systemd/system.control/agentharborfs-daemon.service
target_dropin=/etc/systemd/system.control/multi-user.target.d/50-agentharborfs-daemon.conf
socket=/var/lib/agentharborfs-daemon/agentharborfs.sock
pid_file=/run/agentharborfs-daemon-test.pid
printf '%s\n' "$*" >>"${AH_TEST_SYSTEMCTL_LOG:?}"
case "$*" in
  daemon-reload)
    test -f "$unit"
    test ! -e /etc/systemd/system.control/agentharborfs-daemon.service.d/10-local-agentharborfs-daemon.conf
    test "$(stat -c '%u:%g:%a' "$unit")" = 0:0:644
    test "$(stat -c '%u:%g:%a' "$target_dropin")" = 0:0:644
    test "$(cat "$target_dropin")" = $'[Unit]\nWants=agentharborfs-daemon.service'
    test "$(stat -c '%u:%g:%a' /usr/local/bin)" = 0:0:755
    test "$(stat -c '%u:%g:%a' /usr/local/bin/agentharborfs-daemon)" = 0:0:755
    test "$(stat -c '%u:%g:%a' /var/lib/agentharborfs-daemon)" = 0:0:2750
    test "$(stat -c '%u:%g:%a' /var/lib/agentharborfs-daemon/backstore)" = 0:0:750
    printf 'bin_dir=%s daemon=%s state=%s backstore=%s unit=%s target=%s\n' \
      "$(stat -c '%u:%g:%a' /usr/local/bin)" \
      "$(stat -c '%u:%g:%a' /usr/local/bin/agentharborfs-daemon)" \
      "$(stat -c '%u:%g:%a' /var/lib/agentharborfs-daemon)" \
      "$(stat -c '%u:%g:%a' /var/lib/agentharborfs-daemon/backstore)" \
      "$(stat -c '%u:%g:%a' "$unit")" \
      "$(stat -c '%u:%g:%a' "$target_dropin")" \
      >>"${AH_TEST_SYSTEMD_VALIDATION_LOG:?}"
    ;;
  'show --property=FragmentPath --value agentharborfs-daemon.service')
    test -f "$unit"
    printf '%s\n' "$unit"
    ;;
  'reset-failed agentharborfs-daemon.service')
    test -f "$unit"
    ;;
  'enable --runtime agentharborfs-daemon.service')
    mkdir -p /run/systemd/system/multi-user.target.wants
    ln -sfn "$unit" /run/systemd/system/multi-user.target.wants/agentharborfs-daemon.service
    ;;
  'restart agentharborfs-daemon.service')
    enabled=/run/systemd/system/multi-user.target.wants/agentharborfs-daemon.service
    test -L "$enabled"
    test "$(readlink "$enabled")" = "$unit"
    if test -s "$pid_file"; then
      previous_pid="$(cat "$pid_file")"
      kill "$previous_pid" 2>/dev/null || true
      for _attempt in {1..50}; do
        if ! kill -0 "$previous_pid" 2>/dev/null; then
          break
        fi
        sleep 0.02
      done
    fi
    rm -f "$socket"
    (
      umask 0007
      exec /usr/local/bin/agentharborfs-daemon \
        "$socket" \
        --backstore-mode HostFs \
        --backstore-root /var/lib/agentharborfs-daemon/backstore
    ) </dev/null >>"${AH_TEST_DAEMON_STDERR_LOG:?}" 2>&1 &
    daemon_pid=$!
    printf '%s\n' "$daemon_pid" >"$pid_file"
    for _attempt in {1..100}; do
      if test -S "$socket" && kill -0 "$daemon_pid" 2>/dev/null; then
        exit 0
      fi
      sleep 0.02
    done
    exit 82
    ;;
  'is-enabled --quiet agentharborfs-daemon.service')
    enabled=/run/systemd/system/multi-user.target.wants/agentharborfs-daemon.service
    test -L "$enabled"
    test "$(readlink "$enabled")" = "$unit"
    ;;
  'is-active --quiet agentharborfs-daemon.service')
    test -S "$socket"
    test -s "$pid_file"
    kill -0 "$(cat "$pid_file")"
    ;;
  *)
    printf 'unexpected systemctl invocation: %s\n' "$*" >&2
    exit 90
    ;;
esac
"#,
            ),
        )?;
        for fixture in ["sudo", "getent", "id", "systemctl"] {
            fs::set_permissions(test_bin.join(fixture), fs::Permissions::from_mode(0o755))?;
        }

        let harness = temp.path().join("harness.sh");
        let mut harness_body = String::from("set -euo pipefail\n");
        harness_body.push_str(&script[systemd_helpers_start..systemd_helpers_end]);
        harness_body.push_str(&script[installer_start..installer_end]);
        harness_body.push_str(
            r#"
BASE_FLAVOR=nixos
SOURCE_TARGET_ROOT=/missing-source-target
TARGET_ROOT=/missing-target
id_bin=/test-bin/id
AH_HOST_AGENTHARBORFS_DAEMON_BINARY=/input/agentharborfs-daemon
ah_project_can_sudo() { return 0; }
ah_project_run_devshell_command() { return 99; }
cleanup_daemon() {
  if test -s /run/agentharborfs-daemon-test.pid; then
    kill "$(cat /run/agentharborfs-daemon-test.pid)" 2>/dev/null || true
  fi
}
probe_daemon_as_enrollment_user() {
  local response
  response="$(sudo -n -u ah-enroll "${AH_TEST_PYTHON:?}" -c 'import socket; client = socket.socket(socket.AF_UNIX); client.connect("/var/lib/agentharborfs-daemon/agentharborfs.sock"); client.sendall(b"agentharborfs-ping"); print(client.recv(128).decode("ascii"))')"
  test "$response" = agentharborfs-pong
  printf '%s\n' "$response" >>/results/socket-probes.log
}
trap cleanup_daemon EXIT
test ! -e /etc/systemd/system.control/agentharborfs-daemon.service
ah_linux_vm_install_agentharborfs_daemon_systemd_override
probe_daemon_as_enrollment_user
ah_linux_vm_install_agentharborfs_daemon_systemd_override
probe_daemon_as_enrollment_user
"#,
        );
        fs::write(&harness, harness_body)?;

        let mut guest = GuestRoot::new(GuestIdentity::Root { capabilities: &[] });
        guest
            .ro_bind("/nix", "/nix")
            .proc("/proc")
            .dev("/dev")
            .dir("/tmp")
            .dir("/usr")
            .dir("/var")
            .dir("/provider")
            .dir("/input")
            .dir("/results")
            .bind(&etc, "/etc")
            .bind(temp.path().join("run"), "/run")
            .bind(&usr_local, "/usr/local")
            .bind(&var_lib, "/var/lib")
            .ro_bind(&input, "/input")
            .ro_bind(&test_bin, "/test-bin")
            .bind(&results, "/results")
            .ro_bind(&harness, "/provider/harness.sh");
        let output = guest
            .command(&bash)?
            .arg("-p")
            .arg("/provider/harness.sh")
            .env("PATH", "/test-bin")
            .env("TMPDIR", "/tmp")
            .env("AH_TEST_PYTHON", &python)
            .env("AH_TEST_DAEMON_LOG", "/results/daemon.log")
            .env("AH_TEST_DAEMON_STDERR_LOG", "/results/daemon-stderr.log")
            .env("AH_TEST_SUDO_LOG", "/results/sudo.log")
            .env("AH_TEST_SYSTEMCTL_LOG", "/results/systemctl.log")
            .env(
                "AH_TEST_SYSTEMD_VALIDATION_LOG",
                "/results/systemd-validation.log",
            )
            .reliable_output()?;

        writeln!(
            log,
            "status={}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )?;
        for artifact in [
            "daemon.log",
            "daemon-stderr.log",
            "socket-probes.log",
            "sudo.log",
            "systemctl.log",
            "systemd-validation.log",
        ] {
            let contents = fs::read_to_string(results.join(artifact))
                .unwrap_or_else(|error| format!("<unavailable: {error}>"));
            writeln!(log, "{artifact}:\n{contents}")?;
        }
        anyhow::ensure!(
            output.status.success(),
            "missing-unit AgentHarborFS bootstrap fixture failed"
        );

        let unit_path = systemd_control.join("agentharborfs-daemon.service");
        let unit = fs::read_to_string(&unit_path)?;
        writeln!(log, "installed unit:\n{unit}")?;
        let expected_unit = r#"[Unit]
Description=AgentHarborFS control-plane daemon (in-VM compatibility unit)
Documentation=https://github.com/agent-harbor/agent-harbor
After=local-fs.target
ConditionPathIsExecutable=/usr/local/bin/agentharborfs-daemon

[Service]
Type=simple
ExecStartPre=/run/current-system/sw/bin/sh -c 'agentharborfs_group=root; if /run/current-system/sw/bin/getent group ah-enroll-client >/dev/null 2>&1; then agentharborfs_group=ah-enroll-client; fi; /run/current-system/sw/bin/install -d -o root -g "$agentharborfs_group" -m 2750 /var/lib/agentharborfs-daemon; /run/current-system/sw/bin/install -d -o root -g root -m 0750 /var/lib/agentharborfs-daemon/backstore; /run/current-system/sw/bin/chmod g-s /var/lib/agentharborfs-daemon/backstore; /run/current-system/sw/bin/rm -f /var/lib/agentharborfs-daemon/agentharborfs.sock'
ExecStart=/usr/local/bin/agentharborfs-daemon /var/lib/agentharborfs-daemon/agentharborfs.sock --backstore-mode HostFs --backstore-root /var/lib/agentharborfs-daemon/backstore
User=root
Group=root
Restart=on-failure
RestartSec=5
UMask=0007
ProtectSystem=strict
ProtectHome=false
PrivateTmp=false
ReadWritePaths=/var/lib/agentharborfs-daemon /run
StandardOutput=journal
StandardError=journal
SyslogIdentifier=agentharborfs-daemon
Environment=RUST_LOG=info

[Install]
WantedBy=multi-user.target
"#;
        anyhow::ensure!(
            unit == expected_unit,
            "installed compatibility unit did not match the complete audited unit"
        );
        anyhow::ensure!(
            fs::metadata(&unit_path)?.permissions().mode() & 0o7777 == 0o644,
            "compatibility unit is not mode 0644"
        );
        anyhow::ensure!(
            fs::read_to_string(
                systemd_control.join("multi-user.target.d/50-agentharborfs-daemon.conf")
            )? == "[Unit]\nWants=agentharborfs-daemon.service\n",
            "persistent target dependency is incomplete"
        );
        let runtime_enable =
            runtime_systemd.join("multi-user.target.wants/agentharborfs-daemon.service");
        anyhow::ensure!(
            fs::read_link(&runtime_enable)?
                == Path::new("/etc/systemd/system.control/agentharborfs-daemon.service"),
            "runtime enablement did not target the installed compatibility unit"
        );
        anyhow::ensure!(
            !obsolete_dropin.exists(),
            "obsolete daemon drop-in survived complete-unit installation"
        );

        let installed_daemon = usr_local.join("bin/agentharborfs-daemon");
        anyhow::ensure!(
            fs::read(&installed_daemon)? == fs::read(&daemon)?,
            "host-built daemon was not installed byte-for-byte"
        );
        anyhow::ensure!(
            fs::metadata(&installed_daemon)?.permissions().mode() & 0o7777 == 0o755,
            "installed daemon is not mode 0755"
        );
        let socket = var_lib.join("agentharborfs-daemon/agentharborfs.sock");
        let socket_metadata = fs::metadata(&socket)?;
        anyhow::ensure!(
            socket_metadata.file_type().is_socket(),
            "service restart did not create an AgentHarborFS Unix socket"
        );
        anyhow::ensure!(
            socket_metadata.permissions().mode() & 0o7777 == 0o770,
            "AgentHarborFS socket does not preserve cooperative group access"
        );
        anyhow::ensure!(
            fs::read_to_string(results.join("socket-probes.log"))?
                == "agentharborfs-pong\nagentharborfs-pong\n",
            "the enrollment-user probes did not use the live daemon socket on both runs"
        );
        let expected_daemon_log = concat!(
            "start argv=/var/lib/agentharborfs-daemon/agentharborfs.sock ",
            "--backstore-mode HostFs --backstore-root ",
            "/var/lib/agentharborfs-daemon/backstore\n",
            "request=agentharborfs-ping\n",
            "start argv=/var/lib/agentharborfs-daemon/agentharborfs.sock ",
            "--backstore-mode HostFs --backstore-root ",
            "/var/lib/agentharborfs-daemon/backstore\n",
            "request=agentharborfs-ping\n",
        );
        anyhow::ensure!(
            fs::read_to_string(results.join("daemon.log"))? == expected_daemon_log,
            "the installed daemon fixture did not start with the production argv and serve both probes"
        );

        let expected_systemctl = [
            "daemon-reload",
            "show --property=FragmentPath --value agentharborfs-daemon.service",
            "reset-failed agentharborfs-daemon.service",
            "enable --runtime agentharborfs-daemon.service",
            "restart agentharborfs-daemon.service",
            "is-enabled --quiet agentharborfs-daemon.service",
            "is-active --quiet agentharborfs-daemon.service",
        ]
        .repeat(2)
        .join("\n")
            + "\n";
        anyhow::ensure!(
            fs::read_to_string(results.join("systemctl.log"))? == expected_systemctl,
            "bootstrap did not execute the exact reload/load/enable/restart/verify sequence twice"
        );
        let validation_log = fs::read_to_string(results.join("systemd-validation.log"))?;
        let validation_line = concat!(
            "bin_dir=0:0:755 daemon=0:0:755 state=0:0:2750 ",
            "backstore=0:0:750 unit=0:0:644 target=0:0:644\n",
        );
        anyhow::ensure!(
            validation_log == validation_line.repeat(2),
            "systemd observed non-root ownership or unsafe installed modes: {validation_log:?}"
        );
        let sudo_log = fs::read_to_string(results.join("sudo.log"))?;
        anyhow::ensure!(
            sudo_log
                .matches(
                "user=ah-enroll command= test -w /var/lib/agentharborfs-daemon/agentharborfs.sock"
                )
                .count()
                == 2,
            "bootstrap did not validate enrollment-client write access on both runs"
        );
        anyhow::ensure!(
            sudo_log.matches("user=ah-enroll command=").count() == 4,
            "both bootstrap checks and both live socket probes must cross the enrollment-user boundary"
        );
        Ok(())
    });
}

#[test]
fn devcontainer_tini_entrypoint_drops_root_before_enrollment_agent() {
    let source_path = repo_root().join("scripts/dev-vm/stages/devcontainer-install-ah-daemon.sh");
    let source = fs::read_to_string(&source_path).expect("read devcontainer daemon stage");
    let shim = source
        .split_once("<<'SHIM'\n")
        .and_then(|(_, rest)| rest.split_once("\nSHIM\n"))
        .map(|(body, _)| body)
        .expect("extract tini entrypoint shim");

    let temp = tempfile::tempdir().expect("create entrypoint test directory");
    let shim_path = temp.path().join("entrypoint.sh");
    fs::write(&shim_path, shim).expect("write extracted entrypoint");
    let fake_bin = temp.path().join("bin");
    fs::create_dir(&fake_bin).expect("create fake binary directory");
    let fake_sudo = fake_bin.join("sudo");
    fs::write(
        &fake_sudo,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" >\"$AH_TEST_SUDO_LOG\"\n",
    )
    .expect("write recording sudo");
    fs::set_permissions(&fake_sudo, fs::Permissions::from_mode(0o755))
        .expect("make recording sudo executable");
    let sudo_log = temp.path().join("sudo.args");
    let path = format!("{}:/usr/bin:/bin", fake_bin.display());
    let bash = which::which("bash").expect("locate Bash before constraining the shim PATH");

    let output = Command::new(bash)
        .arg(&shim_path)
        .env_remove("AH_BOOTSTRAP_PAYLOAD_BASE64")
        .env("AH_TEST_SUDO_LOG", &sudo_log)
        .env("PATH", &path)
        .env("SSL_CERT_FILE", "/test/ssl.pem")
        .env("NIX_SSL_CERT_FILE", "/test/nix-ssl.pem")
        .env("NIX_CONFIG", "experimental-features = nix-command flakes")
        .env("AH_NIX_DEVSHELL", "ci")
        .env("AH_AGENT_NIX_DEVELOP", "always")
        .env("AGENTHARBORFS_INTERPOSE_SOCKET", "/run/agentharborfs.sock")
        .env("AH_EXTRAS_BUNDLE_BASE64", "extras")
        .reliable_output()
        .expect("execute extracted tini entrypoint");
    let output_log = write_test_log("devcontainer_tini_privilege_drop", &output);
    assert!(
        output.status.success(),
        "entrypoint failed before privilege drop; log={}",
        output_log.display()
    );

    let actual: Vec<_> = fs::read_to_string(&sudo_log)
        .expect("recording sudo invocation")
        .lines()
        .map(str::to_owned)
        .collect();
    let expected = vec![
        "-n".to_string(),
        "-u".to_string(),
        "ah-enroll".to_string(),
        "--".to_string(),
        "env".to_string(),
        "HOME=/var/lib/ah/enrollment-daemon".to_string(),
        "XDG_DATA_HOME=/var/lib/ah/enrollment-daemon/.local/share".to_string(),
        "XDG_STATE_HOME=/var/lib/ah/enrollment-daemon/.local/state".to_string(),
        "XDG_CACHE_HOME=/var/lib/ah/enrollment-daemon/.cache".to_string(),
        format!("PATH={path}"),
        "SSL_CERT_FILE=/test/ssl.pem".to_string(),
        "NIX_SSL_CERT_FILE=/test/nix-ssl.pem".to_string(),
        "NIX_CONFIG=experimental-features = nix-command flakes".to_string(),
        "AH_NIX_DEVSHELL=ci".to_string(),
        "AH_AGENT_NIX_DEVELOP=always".to_string(),
        "AGENTHARBORFS_INTERPOSE_SOCKET=/run/agentharborfs.sock".to_string(),
        "AH_EXTRAS_BUNDLE_BASE64=extras".to_string(),
        "/usr/local/bin/ah".to_string(),
        "server".to_string(),
        "enrollment-agent".to_string(),
        "--state-dir".to_string(),
        "/var/lib/ah/enrollment-daemon".to_string(),
        "--idle-shutdown".to_string(),
        "never".to_string(),
    ];
    assert_eq!(
        actual,
        expected,
        "the generated entrypoint must hand the sole long-lived daemon to ah-enroll with only service-state paths; log={}",
        output_log.display()
    );
}

#[test]
fn production_devcontainer_and_ubuntu_images_normalize_fuse_allow_other() {
    let repo = repo_root();
    let sc28_path = repo.join("nix/sc28-devcontainer-images.nix");
    let sc28 = fs::read_to_string(&sc28_path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", sc28_path.display()));
    let fuse_heredoc = sc28
        .split_once("cat >$out/etc/fuse.conf <<'FUSE_CONF'\n")
        .and_then(|(_, rest)| rest.split_once("\n        FUSE_CONF"))
        .map(|(body, _)| body)
        .unwrap_or_else(|| {
            panic!(
                "{} must materialize /etc/fuse.conf in its immutable runtime files",
                sc28_path.display()
            )
        });
    assert_eq!(
        active_fuse_allow_other_directives(fuse_heredoc),
        1,
        "the pure-Nix devcontainer rootfs must contain exactly one active user_allow_other directive"
    );
    assert!(
        sc28.contains("chmod 0444 $out/etc/fuse.conf")
            && sc28.contains("runtimeFiles")
            && sc28.contains("contents = lib.unique ("),
        "the pure-Nix devcontainer must install the immutable fuse.conf through runtimeFiles"
    );

    for (label, relative_path) in [
        (
            "nix_on_ubuntu_devcontainer",
            "packaging/devcontainers/nix-on-ubuntu-base/Dockerfile",
        ),
        (
            "ubuntu_devcontainer",
            "packaging/devcontainers/ubuntu-base/Dockerfile",
        ),
        (
            "ubuntu_vm_cloud_image",
            "packaging/sc27-base-images/ubuntu/Dockerfile",
        ),
    ] {
        let source = repo.join(relative_path);
        let dockerfile = fs::read_to_string(&source)
            .unwrap_or_else(|error| panic!("failed to read {}: {error}", source.display()));
        let run_block = docker_run_block_containing(&dockerfile, "touch /etc/fuse.conf", &source);
        assert!(
            run_block.contains("printf '%s\\n' user_allow_other >>/etc/fuse.conf")
                && run_block.contains("'/^[[:space:]]*user_allow_other[[:space:]]*$/d'")
                && run_block.contains("'/^[[:space:]]*user_allow_other[[:space:]]*#/d'"),
            "{relative_path} must remove active duplicates and append one canonical directive"
        );

        let temp = tempfile::tempdir().expect("create fuse.conf test directory");
        let fuse_conf = temp.path().join("fuse.conf");
        let first_result = temp.path().join("fuse.conf.first");
        fs::write(
            &fuse_conf,
            "# distro default\n  # user_allow_other\nuser_allow_other\n  user_allow_other # duplicate\nmount_max = 42\n",
        )
        .expect("write representative distro fuse.conf");

        let testable_block = run_block.replace("/etc/fuse.conf", "\"${AH_TEST_FUSE_CONF}\"");
        let script = format!(
            "set -euo pipefail\n{testable_block}\ncp -- \"$AH_TEST_FUSE_CONF\" \"$AH_TEST_FIRST_RESULT\"\n{testable_block}\ncmp -- \"$AH_TEST_FIRST_RESULT\" \"$AH_TEST_FUSE_CONF\"\ncat -- \"$AH_TEST_FUSE_CONF\"\n"
        );
        let output = Command::new("bash")
            .args(["-c", &script])
            .env("AH_TEST_FUSE_CONF", &fuse_conf)
            .env("AH_TEST_FIRST_RESULT", &first_result)
            .reliable_output()
            .unwrap_or_else(|error| panic!("failed to execute {relative_path} RUN block: {error}"));
        let log = write_test_log(&format!("{label}_fuse_allow_other"), &output);
        assert!(
            output.status.success(),
            "{relative_path} FUSE normalization must be portable and byte-idempotent; full output written to {}",
            log.display()
        );

        let normalized = fs::read_to_string(&fuse_conf).expect("read normalized fuse.conf");
        assert_eq!(
            active_fuse_allow_other_directives(&normalized),
            1,
            "{relative_path} must leave exactly one active user_allow_other directive; see {}",
            log.display()
        );
        assert!(
            normalized.contains("  # user_allow_other")
                && normalized.contains("mount_max = 42")
                && normalized.ends_with("user_allow_other\n"),
            "{relative_path} must preserve unrelated/commented policy and append the canonical directive; see {}",
            log.display()
        );
    }
}

#[test]
fn nixos_layer2_shipped_archive_obeys_declared_oci_layer_budget() {
    run_logged_dependency_recipe_test("nixos-layer2-shipped-archive-budget", |log| {
        let repo = repo_root();
        let system = match std::env::consts::ARCH {
            "x86_64" => "x86_64-linux",
            "aarch64" => "aarch64-linux",
            architecture => {
                anyhow::bail!("unsupported SC28 Layer-2 test architecture: {architecture}")
            }
        };
        let output = append_command_output(
            log,
            "build shipped Layer-2 archive",
            Command::new("nix")
                .args([
                    "build",
                    "--accept-flake-config",
                    "--no-link",
                    "--print-out-paths",
                    &format!(".#packages.{system}.ah-devcontainer-nixos-base"),
                ])
                .current_dir(&repo),
        )?;
        let archive_path = PathBuf::from(String::from_utf8(output.stdout)?.trim());
        anyhow::ensure!(
            archive_path.is_absolute() && archive_path.is_file(),
            "Nix returned an invalid Layer-2 archive path: {}",
            archive_path.display()
        );
        let archive_size = fs::metadata(&archive_path)?.len();
        writeln!(
            log,
            "archive-path={} archive-size={archive_size}",
            archive_path.display()
        )?;

        let archive = read_layered_archive_index(&archive_path, log)?;
        let manifest_member = archive
            .members
            .get("manifest.json")
            .ok_or_else(|| anyhow::anyhow!("Layer-2 archive omitted manifest.json"))?;
        anyhow::ensure!(
            manifest_member.is_regular_file,
            "Layer-2 archive manifest.json was not a regular file"
        );
        let manifest_bytes = archive
            .top_level_json
            .get("manifest.json")
            .ok_or_else(|| anyhow::anyhow!("Layer-2 archive omitted manifest.json"))?;
        let manifest: serde_json::Value = serde_json::from_slice(manifest_bytes)?;
        let image = manifest
            .as_array()
            .and_then(|images| (images.len() == 1).then(|| &images[0]))
            .ok_or_else(|| anyhow::anyhow!("Layer-2 archive must contain exactly one image"))?;
        let layers = image["Layers"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("Layer-2 manifest Layers was not an array"))?;
        let config_name = image["Config"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("Layer-2 manifest Config was not a string"))?;
        let validated_config_name = validated_archive_member_name(Path::new(config_name))?;
        anyhow::ensure!(
            validated_config_name == config_name
                && Path::new(config_name).components().count() == 1,
            "Layer-2 manifest Config was not a normalized top-level member: {config_name}"
        );
        let config_member = archive.members.get(config_name).ok_or_else(|| {
            anyhow::anyhow!("Layer-2 archive omitted manifest config {config_name}")
        })?;
        anyhow::ensure!(
            config_member.is_regular_file && config_member.size > 0,
            "Layer-2 manifest config {config_name} was not a non-empty regular file"
        );
        let config_bytes = archive.top_level_json.get(config_name).ok_or_else(|| {
            anyhow::anyhow!("Layer-2 archive did not parse manifest config {config_name} as JSON")
        })?;
        let config: serde_json::Value = serde_json::from_slice(config_bytes)?;
        let labels = config["config"]["Labels"]
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("Layer-2 image config Labels was not an object"))?;
        writeln!(log, "manifest-layer-count={}", layers.len())?;
        writeln!(log, "image-config={config_name}")?;
        writeln!(
            log,
            "layer-budget-labels={}",
            serde_json::to_string(labels)?
        )?;

        let mut unique_layers = BTreeSet::new();
        for layer in layers {
            let layer_name = layer
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("Layer-2 manifest layer was not a string"))?;
            let validated_layer_name = validated_archive_member_name(Path::new(layer_name))?;
            anyhow::ensure!(
                validated_layer_name == layer_name,
                "Layer-2 manifest layer was not a normalized archive member: {layer_name}"
            );
            anyhow::ensure!(
                unique_layers.insert(layer_name),
                "Layer-2 manifest referenced duplicate layer {layer_name}"
            );
            let member = archive.members.get(layer_name).ok_or_else(|| {
                anyhow::anyhow!("Layer-2 archive omitted manifest layer {layer_name}")
            })?;
            anyhow::ensure!(
                member.is_regular_file && member.size > 0,
                "Layer-2 manifest layer {layer_name} was not a non-empty regular file"
            );
        }

        anyhow::ensure!(
            layers.len() as u64 <= NIXOS_LAYER2_MAX_LAYERS,
            "shipped Layer-2 archive has {} layers, exceeding its {NIXOS_LAYER2_MAX_LAYERS}-layer budget",
            layers.len()
        );
        for (name, expected) in [
            (LAYER2_MAX_LABEL, NIXOS_LAYER2_MAX_LAYERS),
            (DOWNSTREAM_RESERVE_LABEL, NIXOS_DOWNSTREAM_LAYER_RESERVE),
            (SUPPORTED_DEPTH_LABEL, DOCKER_RUNNABLE_IMAGE_MAX_LAYERS),
            (OVERLAY2_DEPTH_LABEL, OVERLAY2_MAX_DEPTH),
        ] {
            let expected = expected.to_string();
            anyhow::ensure!(
                labels.get(name).and_then(serde_json::Value::as_str) == Some(expected.as_str()),
                "shipped Layer-2 archive label {name} must declare {expected}, got {:?}",
                labels.get(name)
            );
        }
        Ok(())
    });
}

#[test]
fn nixos_layer2_devcontainer_exposes_python3_before_devshell_bootstrap() {
    let repo = repo_root();
    let system = match std::env::consts::ARCH {
        "x86_64" => "x86_64-linux",
        "aarch64" => "aarch64-linux",
        architecture => panic!("unsupported SC28 Layer-2 test architecture: {architecture}"),
    };

    // Replace only the final image builder so Nix evaluates the production
    // module's complete arguments without realizing the large OCI closure.
    let expression = format!(
        r#"
let
  system = "{system}";
  flake = builtins.getFlake ("git+file://" + toString ./.);
  upstreamPkgs = import flake.inputs.nixpkgs {{ inherit system; }};
  pkgs = upstreamPkgs // {{
    dockerTools = upstreamPkgs.dockerTools // {{
      buildLayeredImage = args: args;
    }};
  }};
  module = import ./nix/sc28-devcontainer-images.nix {{ lib = upstreamPkgs.lib; }};
  image = (module.perSystem {{
    inherit pkgs;
    config = {{
      legacyPackages = flake.legacyPackages.${{system}};
      devShells = flake.devShells.${{system}};
    }};
  }}).packages.ah-devcontainer-nixos-base;
in
{{
  includeNixDB = image.includeNixDB;
  path = upstreamPkgs.lib.removePrefix "PATH=" (
    upstreamPkgs.lib.findFirst (upstreamPkgs.lib.hasPrefix "PATH=") null image.config.Env
  );
  python3Count = builtins.length (
    builtins.filter (
      package: package.outPath == upstreamPkgs.python3.outPath
    ) image.contents
  );
}}
"#
    );

    let output = Command::new("nix")
        .args(["eval", "--json", "--impure", "--expr", &expression])
        .current_dir(&repo)
        .reliable_output()
        .expect("evaluate NixOS Layer-2 devcontainer image arguments");
    let log = write_test_log(
        "nixos_layer2_devcontainer_exposes_python3_before_devshell_bootstrap",
        &output,
    );
    assert!(
        output.status.success(),
        "NixOS Layer-2 devcontainer image arguments failed to evaluate; full output written to {}",
        log.display()
    );
    let evaluated: serde_json::Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!(
                "evaluated Layer-2 image arguments were not JSON ({error}); see {}",
                log.display()
            )
        });
    assert_eq!(
        evaluated["python3Count"],
        1,
        "the Layer-2 image contents must include exactly one trusted pkgs.python3 output; see {}",
        log.display()
    );
    assert_eq!(
        evaluated["includeNixDB"],
        true,
        "the Layer-2 image must register the Python closure in its Nix DB; see {}",
        log.display()
    );
    assert!(
        evaluated["path"]
            .as_str()
            .expect("evaluated image PATH is a string")
            .split(':')
            .any(|entry| entry == "/bin"),
        "the Layer-2 image PATH must expose the root-linked Python binary before devshell bootstrap; see {}",
        log.display()
    );
}

#[test]
fn nixos_layer2_devcontainer_provisions_restricted_privileged_home() {
    let repo = repo_root();
    let system = match std::env::consts::ARCH {
        "x86_64" => "x86_64-linux",
        "aarch64" => "aarch64-linux",
        architecture => panic!("unsupported SC28 Layer-2 test architecture: {architecture}"),
    };

    // Realize the production users fragment and run the production image
    // customization under fakeroot. Replacing only the final OCI builder
    // keeps this ownership test small while preserving dockerTools' relevant
    // realization semantics for fakeRootCommands.
    let expression = format!(
        r#"
let
  system = "{system}";
  flake = builtins.getFlake ("git+file://" + toString ./.);
  upstreamPkgs = import flake.inputs.nixpkgs {{ inherit system; }};
  pkgs = upstreamPkgs // {{
    dockerTools = upstreamPkgs.dockerTools // {{
      buildLayeredImage = args:
        let
          usersFiles = upstreamPkgs.lib.findFirst
            (package: (package.name or "") == "ah-devcontainer-users")
            (throw "SC28 image contents omitted the users rootfs fragment")
            args.contents;
        in
        upstreamPkgs.runCommand "ah-devcontainer-privileged-home-contract" {{
          inherit (args) fakeRootCommands;
          nativeBuildInputs = [ upstreamPkgs.fakeroot ];
        }} ''
          mkdir -p rootfs/bin rootfs/tmp
          cp -a ${{usersFiles}}/. rootfs/
          chmod -R u+w rootfs
          touch rootfs/bin/sudo

          test -d rootfs/root
          test ! -L rootfs/root
          fakeroot bash -e -c '
            source "$stdenv/setup"
            cd rootfs
            eval "$fakeRootCommands"
            test -d ./root
            test ! -L ./root
            test "$(stat -c %u ./root)" = 0
            test "$(stat -c %g ./root)" = 0
            test "$(stat -c %a ./root)" = 700
            mkdir -p "$out"
            printf "%s\n" \
              "{{\"directory\":true,\"symlink\":false,\"uid\":$(stat -c %u ./root),\"gid\":$(stat -c %g ./root),\"mode\":\"$(stat -c %a ./root)\"}}" \
              >"$out/root-metadata.json"
          '

          rm -rf rootfs/root
          ln -s tmp rootfs/root
          if symlink_output="$(fakeroot bash -e -c '
            source "$stdenv/setup"
            cd rootfs
            eval "$fakeRootCommands"
          ' 2>&1)"; then
            echo "production fakeRootCommands accepted a symlinked privileged home" >&2
            exit 1
          fi
          case "$symlink_output" in
            *"the privileged home must be a real directory"*) ;;
            *)
              echo "production fakeRootCommands failed before validating the privileged home" >&2
              printf "%s\n" "$symlink_output" >&2
              exit 1
              ;;
          esac
        '';
    }};
  }};
  module = import ./nix/sc28-devcontainer-images.nix {{ lib = upstreamPkgs.lib; }};
in
(module.perSystem {{
  inherit pkgs;
  config = {{
    legacyPackages = flake.legacyPackages.${{system}};
    devShells = flake.devShells.${{system}};
  }};
}}).packages.ah-devcontainer-nixos-base
"#
    );

    let output = Command::new("nix")
        .args([
            "build",
            "--no-link",
            "--print-out-paths",
            "--impure",
            "--expr",
            &expression,
        ])
        .current_dir(&repo)
        .reliable_output()
        .expect("realize NixOS Layer-2 privileged-home contract");
    let log = write_test_log(
        "nixos_layer2_devcontainer_provisions_restricted_privileged_home",
        &output,
    );
    assert!(
        output.status.success(),
        "NixOS Layer-2 privileged-home contract failed to realize; full output written to {}",
        log.display()
    );

    let output_path = String::from_utf8(output.stdout)
        .expect("Nix privileged-home output path is UTF-8")
        .trim()
        .to_owned();
    assert!(
        !output_path.is_empty() && !output_path.contains('\n'),
        "Nix must return exactly one privileged-home contract output; see {}",
        log.display()
    );
    let metadata_path = Path::new(&output_path).join("root-metadata.json");
    let metadata: serde_json::Value =
        serde_json::from_slice(&fs::read(&metadata_path).unwrap_or_else(|error| {
            panic!(
                "failed to read realized root metadata {}: {error}; see {}",
                metadata_path.display(),
                log.display()
            )
        }))
        .unwrap_or_else(|error| {
            panic!(
                "realized root metadata was not JSON ({error}); see {}",
                log.display()
            )
        });
    assert_eq!(
        metadata,
        serde_json::json!({
            "directory": true,
            "symlink": false,
            "uid": 0,
            "gid": 0,
            "mode": "700",
        }),
        "the realized Layer-2 rootfs must provision a non-replaceable privileged home; see {}",
        log.display()
    );
}

#[test]
fn ubuntu_test_vm_fuse_policy_normalizer_is_portable_and_idempotent() {
    let repo = repo_root();
    let normalizer = repo.join("nix/vm-recipes/normalize-fuse-conf.sh");
    let temp = tempfile::tempdir().expect("create FUSE policy test directory");
    let fuse_conf = temp.path().join("fuse.conf");
    let first_result = temp.path().join("fuse.conf.first");
    fs::write(
        &fuse_conf,
        "# distro default\n  # user_allow_other\nuser_allow_other\n  user_allow_other # duplicate\nuser_allow_other invalid-extra-token\nmount_max = 42\n",
    )
    .expect("write representative distro fuse.conf");
    fs::set_permissions(&fuse_conf, fs::Permissions::from_mode(0o640))
        .expect("set representative fuse.conf mode");

    let script = format!(
        "set -euo pipefail\nsh {normalizer:?} {fuse_conf:?}\ncp -- {fuse_conf:?} {first_result:?}\nsh {normalizer:?} {fuse_conf:?}\ncmp -- {first_result:?} {fuse_conf:?}\ncat -- {fuse_conf:?}\n"
    );
    let output = Command::new("bash")
        .args(["-c", &script])
        .reliable_output()
        .expect("execute VM FUSE policy normalizer twice");
    let log = write_test_log("ubuntu_test_vm_fuse_policy_normalizer", &output);
    assert!(
        output.status.success(),
        "VM FUSE normalizer must be byte-idempotent; full output written to {}",
        log.display()
    );

    let normalized = fs::read_to_string(&fuse_conf).expect("read normalized fuse.conf");
    assert_eq!(
        active_fuse_allow_other_directives(&normalized),
        1,
        "VM policy must leave exactly one active directive; see {}",
        log.display()
    );
    assert!(
        normalized.contains("  # user_allow_other")
            && normalized.contains("mount_max = 42")
            && normalized.ends_with("user_allow_other\n")
            && !normalized.contains("invalid-extra-token"),
        "VM policy must preserve comments/unrelated settings and remove all active variants; see {}",
        log.display()
    );
    assert_eq!(
        fs::metadata(&fuse_conf)
            .expect("stat normalized fuse.conf")
            .permissions()
            .mode()
            & 0o777,
        0o640,
        "normalization must preserve policy file permissions; see {}",
        log.display()
    );
}

#[test]
fn generated_ubuntu_test_vm_cloud_init_provisions_non_root_fuse() {
    let repo = repo_root();
    let selector = ".#packages.x86_64-linux.ubuntu-2404-vm-with-nix-ci.cloudInitUserData";
    let output = Command::new("nix")
        .args(["build", "--no-link", "--print-out-paths", selector])
        .current_dir(&repo)
        .reliable_output()
        .expect("build generated Ubuntu test VM cloud-init");
    let log = write_test_log("generated_ubuntu_test_vm_cloud_init_fuse", &output);
    assert!(
        output.status.success(),
        "generated cloud-init must evaluate and build; full output written to {}",
        log.display()
    );
    let cloud_init_path = PathBuf::from(
        String::from_utf8(output.stdout.clone())
            .expect("Nix output path is UTF-8")
            .trim(),
    );
    let cloud_init = fs::read_to_string(&cloud_init_path).unwrap_or_else(|error| {
        panic!(
            "read generated cloud-init {}: {error}; see {}",
            cloud_init_path.display(),
            log.display()
        )
    });
    let generated: serde_yaml::Value = serde_yaml::from_str(&cloud_init).unwrap_or_else(|error| {
        panic!(
            "generated cloud-init is invalid YAML: {error}; see {}",
            log.display()
        )
    });

    let packages = generated["packages"].as_sequence().expect("cloud-init packages");
    assert!(
        packages.iter().any(|package| package.as_str() == Some("fuse3")),
        "generated image must install fuse3; see {}",
        log.display()
    );
    let write_files = generated["write_files"].as_sequence().expect("cloud-init write_files");
    let file_content = |path: &str| {
        write_files
            .iter()
            .find(|entry| entry["path"].as_str() == Some(path))
            .and_then(|entry| entry["content"].as_str())
            .unwrap_or_else(|| panic!("generated cloud-init missing {path}; see {}", log.display()))
    };
    assert_eq!(
        file_content("/usr/local/sbin/ah-normalize-fuse-conf"),
        fs::read_to_string(repo.join("nix/vm-recipes/normalize-fuse-conf.sh"))
            .expect("read canonical VM FUSE normalizer"),
        "cloud-init must embed the canonical normalizer byte-for-byte; see {}",
        log.display()
    );
    assert_eq!(
        file_content("/etc/modules-load.d/agent-harbor-fuse.conf"),
        "fuse\n"
    );
    assert_eq!(
        file_content("/etc/udev/rules.d/99-agent-harbor-fuse.rules"),
        "KERNEL==\"fuse\", MODE=\"0666\"\n"
    );
    let runcmd = generated["runcmd"][0][2].as_str().expect("cloud-init root runcmd script");
    for required in [
        "/usr/local/sbin/ah-normalize-fuse-conf /etc/fuse.conf",
        "udevadm control --reload-rules",
        "modprobe fuse",
        "command -v fusermount3",
        "test -c /dev/fuse",
        "expected exactly one active user_allow_other directive",
    ] {
        assert!(
            runcmd.contains(required),
            "generated image initialization must contain {required:?}; see {}",
            log.display()
        );
    }

    let recipe_source =
        fs::read_to_string(repo.join("nix/vm-recipes/default.nix")).expect("read VM recipe source");
    assert!(
        recipe_source.contains("cp ${cloudInitUserData} \"$user_data\"")
            && recipe_source
                .contains("cloud-localds \"$out/seed.iso\" \"$user_data\" \"$meta_data\"")
            && recipe_source.contains("cp \"$user_data\" \"$out/cloud-init/user-data\""),
        "the tested cloud-init must be the exact seed/image input and remain inspectable in the package; see {}",
        log.display()
    );
}

#[test]
fn production_nixos_guest_evaluates_active_fuse_allow_other() {
    let repo = repo_root();
    let output = Command::new("nix")
        .arg("eval")
        .arg("--json")
        .arg("--apply")
        .arg(
            r#"cfg: {
  enabled = cfg.programs.fuse.userAllowOther;
  fuseConf = cfg.environment.etc."fuse.conf".text;
}"#,
        )
        .arg(".#nixosConfigurations.ah-linux-nixos-base-qemu-x86_64-linux.config")
        .current_dir(&repo)
        .reliable_output()
        .expect("evaluate production QEMU NixOS FUSE configuration");
    let log = write_test_log(
        "production_nixos_guest_evaluates_active_fuse_allow_other",
        &output,
    );
    assert!(
        output.status.success(),
        "production QEMU NixOS FUSE configuration failed to evaluate; full output written to {}",
        log.display()
    );

    let evaluated: serde_json::Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!(
                "NixOS FUSE evaluation did not return JSON ({error}); see {}",
                log.display()
            )
        });
    assert_eq!(
        evaluated["enabled"],
        true,
        "the production NixOS image must enable programs.fuse.userAllowOther; see {}",
        log.display()
    );
    let fuse_conf = evaluated["fuseConf"].as_str().expect("evaluated fuse.conf is a string");
    assert_eq!(
        active_fuse_allow_other_directives(fuse_conf),
        1,
        "the generated production /etc/fuse.conf must contain exactly one active user_allow_other directive; got {fuse_conf:?}; see {}",
        log.display()
    );
}

#[test]
fn production_webui_csr_builds_offline_with_complete_yarn_cache() {
    let repo = repo_root();
    let derivation_output = Command::new("nix")
        .args(["derivation", "show", ".#webui-csr", ".#webui-csr-deps"])
        .current_dir(&repo)
        .reliable_output()
        .expect("evaluate the production WebUI CSR derivations");
    let build_output = Command::new("nix")
        .args(["build", "--no-link", ".#webui-csr", ".#webui-csr-deps"])
        .current_dir(&repo)
        .reliable_output()
        .expect("build the production WebUI CSR and its Yarn cache");
    let mut evidence = Vec::new();
    for (label, output) in [
        ("nix derivation show", &derivation_output),
        ("nix build", &build_output),
    ] {
        evidence.extend_from_slice(
            format!("{label}\nstatus: {}\n\nstdout:\n", output.status).as_bytes(),
        );
        evidence.extend_from_slice(&output.stdout);
        evidence.extend_from_slice(b"\n\nstderr:\n");
        evidence.extend_from_slice(&output.stderr);
        evidence.extend_from_slice(b"\n\n");
    }
    let log = write_test_evidence_log(
        "production_webui_csr_builds_offline_with_complete_yarn_cache",
        &evidence,
    );
    assert!(
        derivation_output.status.success(),
        "production WebUI CSR derivations must evaluate; full output written to {}",
        log.display()
    );
    assert!(
        build_output.status.success(),
        "production WebUI CSR must build from the pinned offline Yarn cache; full output written to {}",
        log.display()
    );

    let derivations: serde_json::Value = serde_json::from_slice(&derivation_output.stdout)
        .unwrap_or_else(|error| {
            panic!(
                "nix derivation show did not return JSON ({error}); see {}",
                log.display()
            )
        });
    let derivations = derivations.as_object().unwrap_or_else(|| {
        panic!(
            "nix derivation show must return a JSON object; see {}",
            log.display()
        )
    });
    let find_derivation_env = |name: &str| {
        derivations
            .values()
            .find_map(|derivation| {
                let env = derivation.get("env")?.as_object()?;
                (env.get("name")?.as_str()? == name).then_some(env)
            })
            .unwrap_or_else(|| {
                panic!(
                    "nix derivation show omitted {name}; full output written to {}",
                    log.display()
                )
            })
    };
    let csr_env = find_derivation_env("ah-webui-csr");
    let deps_env = find_derivation_env("ah-webui-csr-deps");
    let build_phase = csr_env
        .get("buildPhase")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_else(|| panic!("CSR derivation omitted buildPhase; see {}", log.display()));
    let offline_export =
        build_phase.find("export YARN_ENABLE_NETWORK=false").unwrap_or_else(|| {
            panic!(
                "the evaluated production CSR build phase must disable Yarn network access; see {}",
                log.display()
            )
        });
    let yarn_install = build_phase.find("yarn install --immutable").unwrap_or_else(|| {
        panic!(
            "the evaluated production CSR build phase must install immutable dependencies; see {}",
            log.display()
        )
    });
    assert!(
        offline_export < yarn_install,
        "the production CSR build must disable Yarn network access before installation; see {}",
        log.display()
    );
    assert!(
        !csr_env.contains_key("outputHash"),
        "the CSR bundle must remain a normal sandboxed derivation, not a network-capable fixed-output derivation; see {}",
        log.display()
    );
    assert_eq!(
        deps_env.get("outputHashMode").and_then(serde_json::Value::as_str),
        Some("recursive"),
        "the Yarn cache must use a recursive fixed-output hash; see {}",
        log.display()
    );
    let csr_path = PathBuf::from(
        csr_env.get("out").and_then(serde_json::Value::as_str).unwrap_or_else(|| {
            panic!(
                "CSR derivation omitted its output path; see {}",
                log.display()
            )
        }),
    );
    let deps_path = PathBuf::from(
        deps_env.get("out").and_then(serde_json::Value::as_str).unwrap_or_else(|| {
            panic!(
                "CSR dependency derivation omitted its output path; see {}",
                log.display()
            )
        }),
    );

    let index_path = csr_path.join("index.html");
    let index = fs::read_to_string(&index_path).unwrap_or_else(|error| {
        panic!(
            "production CSR output is missing readable {}: {error}; see {}",
            index_path.display(),
            log.display()
        )
    });
    let entrypoint = index
        .split("src=\"")
        .skip(1)
        .filter_map(|tail| tail.split_once('"').map(|(src, _)| src))
        .find(|src| src.starts_with("/assets/") && src.ends_with(".js"))
        .unwrap_or_else(|| {
            panic!(
                "production CSR index must reference a generated JavaScript entrypoint; see {}",
                log.display()
            )
        });
    let entrypoint_path = csr_path.join(entrypoint.trim_start_matches('/'));
    let entrypoint_size = fs::metadata(&entrypoint_path)
        .unwrap_or_else(|error| {
            panic!(
                "production CSR entrypoint {} is missing: {error}; see {}",
                entrypoint_path.display(),
                log.display()
            )
        })
        .len();
    assert!(
        entrypoint_size > 0,
        "production CSR JavaScript entrypoint must not be empty; see {}",
        log.display()
    );
    fn output_tree_stats(path: &Path) -> std::io::Result<(usize, u64)> {
        let mut files = 0;
        let mut bytes = 0;
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let metadata = entry.metadata()?;
            if metadata.is_dir() {
                let (child_files, child_bytes) = output_tree_stats(&entry.path())?;
                files += child_files;
                bytes += child_bytes;
            } else if metadata.is_file() {
                files += 1;
                bytes += metadata.len();
            }
        }
        Ok((files, bytes))
    }
    let (bundle_files, bundle_bytes) = output_tree_stats(&csr_path).unwrap_or_else(|error| {
        panic!(
            "failed to inspect production CSR output {}: {error}; see {}",
            csr_path.display(),
            log.display()
        )
    });
    assert!(
        bundle_files >= 10 && bundle_bytes >= 1024 * 1024,
        "production CSR bundle must be nontrivial, found {bundle_files} files totaling {bundle_bytes} bytes; see {}",
        log.display()
    );

    let yaml_archives: Vec<PathBuf> = fs::read_dir(&deps_path)
        .unwrap_or_else(|error| {
            panic!(
                "failed to inspect production Yarn cache {}: {error}; see {}",
                deps_path.display(),
                log.display()
            )
        })
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name().is_some_and(|name| {
                let name = name.to_string_lossy();
                name.starts_with("yaml-npm-2.9.0-") && name.ends_with(".zip")
            })
        })
        .collect();
    assert_eq!(
        yaml_archives.len(),
        1,
        "production Yarn cache must contain exactly one yaml@2.9.0 archive, found {yaml_archives:?}; see {}",
        log.display()
    );
    let yaml_size = fs::metadata(&yaml_archives[0])
        .unwrap_or_else(|error| panic!("failed to stat {}: {error}", yaml_archives[0].display()))
        .len();
    assert!(
        yaml_size >= 1024,
        "yaml@2.9.0 cache archive must not be empty; see {}",
        log.display()
    );
}

#[test]
fn nixos_aarch64_base_embeds_aarch64_remote_session_daemon() {
    let repo = repo_root();
    let output = Command::new("nix")
        .arg("eval")
        .arg("--json")
        .arg("--apply")
        .arg(
            r#"cfg:
let
  ahPackages = builtins.filter
    (package: package ? remoteSessionDaemon && package ? remoteSessionDaemonArtifact)
    cfg.environment.systemPackages;
  ah =
    if
      ahPackages != [ ]
      && builtins.all
        (package: package.outPath == (builtins.head ahPackages).outPath)
        ahPackages
    then
      builtins.head ahPackages
    else
      throw "expected one distinct Agent Harbor package with a bundled remote-session daemon";
  daemon = ah.remoteSessionDaemon;
in
{
  toplevelDrv = cfg.system.build.toplevel.drvPath;
  ahSystem = ah.stdenv.hostPlatform.system;
  artifact = ah.remoteSessionDaemonArtifact;
  daemonSystem = daemon.stdenv.hostPlatform.system;
  daemonRustTarget = daemon.CARGO_BUILD_TARGET;
  daemonOutPath = daemon.outPath;
  ahPostInstall = ah.postInstall;
}"#,
        )
        .arg(".#nixosConfigurations.ah-linux-nixos-base-aarch64-linux.config")
        .current_dir(&repo)
        .reliable_output()
        .expect("run nix eval for ah-linux-nixos-base-aarch64-linux daemon bundle");
    let log = write_test_log(
        "nixos_aarch64_base_embeds_aarch64_remote_session_daemon",
        &output,
    );

    if !output.status.success() {
        panic!(
            "aarch64 NixOS base daemon bundle failed to evaluate; full output written to {}",
            log.display()
        );
    }

    let evaluated: serde_json::Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!(
                "nix eval output is not JSON ({error}); see {}",
                log.display()
            )
        });
    assert_eq!(
        evaluated["ahSystem"],
        "aarch64-linux",
        "the aarch64 NixOS base must install an aarch64 ah package; see {}",
        log.display()
    );
    assert_eq!(
        evaluated["artifact"],
        "ah-remote-session-daemon-aarch64-linux",
        "the bundled filename must match the remote platform probe contract; see {}",
        log.display()
    );
    assert_eq!(
        evaluated["daemonSystem"],
        "aarch64-linux",
        "the bundled daemon derivation must target the aarch64 guest platform; see {}",
        log.display()
    );
    assert_eq!(
        evaluated["daemonRustTarget"],
        "aarch64-unknown-linux-musl",
        "the bundled daemon must compile for the aarch64 musl target; see {}",
        log.display()
    );

    let toplevel_drv =
        evaluated["toplevelDrv"].as_str().expect("evaluated toplevelDrv is a string");
    assert!(
        toplevel_drv.ends_with(".drv"),
        "the production NixOS toplevel must evaluate to a derivation; got {toplevel_drv:?}; see {}",
        log.display()
    );
    let daemon_out_path = evaluated["daemonOutPath"]
        .as_str()
        .expect("evaluated daemonOutPath is a string");
    let post_install = evaluated["ahPostInstall"]
        .as_str()
        .expect("evaluated ahPostInstall is a string");
    let bundled_daemon_path = "$out/libexec/agent-harbor/ah-remote-session-daemon-aarch64-linux";
    assert!(
        post_install.contains(&format!(
            "cp {daemon_out_path}/bin/ah-remote-session-daemon"
        )) && post_install.contains(bundled_daemon_path)
            && post_install.contains(&format!("chmod 0755 {bundled_daemon_path}")),
        "the ah package installed in the aarch64 image must copy its aarch64 daemon into the probe-visible libexec path; see {}",
        log.display()
    );
}

#[test]
fn nixos_layer2_qemu_exposes_python3_before_devshell_bootstrap() {
    let repo = repo_root();
    let output = Command::new("nix")
        .arg("eval")
        .arg("--json")
        .arg("--apply")
        .arg(
            r#"nixos:
let
  trustedPython = nixos.pkgs.python3;
  trustedTar = nixos.pkgs.gnutar;
  directPython = builtins.filter
    (package: package.outPath == trustedPython.outPath)
    nixos.config.environment.systemPackages;
  exposedPython = builtins.filter
    (package: package.outPath == trustedPython.outPath)
    nixos.config.system.path.paths;
  directTar = builtins.filter
    (package: package.outPath == trustedTar.outPath)
    nixos.config.environment.systemPackages;
  exposedTar = builtins.filter
    (package: package.outPath == trustedTar.outPath)
    nixos.config.system.path.paths;
in
{
  trustedPythonOutPath = trustedPython.outPath;
  directPythonOutPaths = map (package: package.outPath) directPython;
  exposedPythonOutPaths = map (package: package.outPath) exposedPython;
  trustedTarOutPath = trustedTar.outPath;
  directTarOutPaths = map (package: package.outPath) directTar;
  exposedTarOutPaths = map (package: package.outPath) exposedTar;
  pathsToLink = nixos.config.system.path.pathsToLink;
}"#,
        )
        .arg(".#nixosConfigurations.ah-linux-nixos-base-qemu-x86_64-linux")
        .current_dir(&repo)
        .reliable_output()
        .expect("evaluate production QEMU NixOS Layer-2 Python bootstrap configuration");
    let log = write_test_log(
        "nixos_layer2_qemu_exposes_python3_before_devshell_bootstrap",
        &output,
    );
    assert!(
        output.status.success(),
        "production QEMU NixOS Layer-2 Python bootstrap configuration failed to evaluate; full output written to {}",
        log.display()
    );

    let evaluated: serde_json::Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!(
                "evaluated QEMU NixOS Layer-2 Python bootstrap configuration was not JSON ({error}); see {}",
                log.display()
            )
        });
    let trusted_python = evaluated["trustedPythonOutPath"]
        .as_str()
        .expect("trusted Python output path is a string");
    let expected_python = serde_json::json!([trusted_python]);
    assert_eq!(
        evaluated["directPythonOutPaths"],
        expected_python,
        "the QEMU Layer-2 systemPackages must contain exactly its trusted pkgs.python3 output before project devshell execution; see {}",
        log.display()
    );
    assert_eq!(
        evaluated["exposedPythonOutPaths"],
        expected_python,
        "the QEMU Layer-2 system path must expose exactly its trusted pkgs.python3 output before project devshell execution; see {}",
        log.display()
    );
    let trusted_tar = evaluated["trustedTarOutPath"]
        .as_str()
        .expect("trusted tar output path is a string");
    let expected_tar = serde_json::json!([trusted_tar]);
    assert_eq!(
        evaluated["directTarOutPaths"],
        expected_tar,
        "the QEMU Layer-2 systemPackages must contain exactly its trusted pkgs.gnutar output before the first upload; see {}",
        log.display()
    );
    assert_eq!(
        evaluated["exposedTarOutPaths"],
        expected_tar,
        "the QEMU Layer-2 system path must expose exactly its trusted pkgs.gnutar output before the first upload; see {}",
        log.display()
    );
    assert!(
        evaluated["pathsToLink"]
            .as_array()
            .expect("evaluated system path links are an array")
            .iter()
            .any(|path| path.as_str() == Some("/bin")),
        "the QEMU Layer-2 system path must link Python's bin directory; see {}",
        log.display()
    );
}

#[test]
fn nixos_qemu_base_evaluates_enrollment_daemon_runtime_path() {
    let repo = repo_root();
    let output = Command::new("nix")
        .arg("eval")
        .arg("--raw")
        .arg(".#nixosConfigurations.ah-linux-nixos-base-qemu-x86_64-linux.config.systemd.services.ah-enrollment-daemon.environment.PATH")
        .current_dir(&repo)
        .reliable_output()
        .expect("run nix eval for ah-linux-nixos-base-qemu-x86_64-linux service PATH");

    if !output.status.success() {
        let log = write_test_log(
            "nixos_qemu_base_evaluates_enrollment_daemon_runtime_path",
            &output,
        );
        panic!(
            "QEMU NixOS base enrollment-daemon PATH failed to evaluate; full output written to {}",
            log.display()
        );
    }

    let path =
        String::from_utf8(output.stdout).expect("nix eval enrollment-daemon PATH output is utf-8");
    let entries: Vec<&str> = path.split(':').collect();
    let expected_prefix = [
        "/usr/local/bin",
        "/home/agent/.nix-profile/bin",
        "/home/agent/.local/bin",
        "/nix/var/nix/profiles/default/bin",
        "/run/wrappers/bin",
        "/run/current-system/sw/bin",
    ];
    for (index, expected) in expected_prefix.iter().enumerate() {
        assert!(
            entries.get(index) == Some(expected),
            "enrollment-daemon PATH must prepend {expected} at position {index}; evaluated PATH={path:?}"
        );
    }
    let root_bin = entries.get(expected_prefix.len()).copied();
    assert!(
        matches!(root_bin, Some("/bin" | "//bin")),
        "enrollment-daemon PATH must retain the root bin fallback; evaluated PATH={path:?}"
    );
    assert!(
        entries.get(expected_prefix.len() + 1) == Some(&"/usr/bin"),
        "enrollment-daemon PATH must retain /usr/bin after the root bin fallback; evaluated PATH={path:?}"
    );
}

#[test]
fn nixos_qemu_base_handles_acpi_powerdown() {
    let repo = repo_root();
    let output = Command::new("nix")
        .arg("eval")
        .arg("--json")
        .arg("--apply")
        .arg(
            r#"cfg: {
  acpidEnable = cfg.services.acpid.enable;
  acpidPowerEventCommands = cfg.services.acpid.powerEventCommands;
  logindEnable = cfg.services.logind.enable;
  handlePowerKey = cfg.services.logind.settings.Login.HandlePowerKey or null;
  handlePowerKeyLongPress = cfg.services.logind.settings.Login.HandlePowerKeyLongPress or null;
  logindConf = cfg.environment.etc."systemd/logind.conf".text;
}"#,
        )
        .arg(".#nixosConfigurations.ah-linux-nixos-base-qemu-x86_64-linux.config")
        .current_dir(&repo)
        .reliable_output()
        .expect("run nix eval for ah-linux-nixos-base-qemu-x86_64-linux powerdown config");

    if !output.status.success() {
        let log = write_test_log("nixos_qemu_base_handles_acpi_powerdown", &output);
        panic!(
            "QEMU NixOS base powerdown config failed to evaluate; full output written to {}",
            log.display()
        );
    }

    let config: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("nix eval powerdown output is JSON");
    assert_eq!(
        config["acpidEnable"], true,
        "QEMU NixOS base must enable acpid so QEMU system_powerdown has an ACPI event listener"
    );
    let acpid_command = config["acpidPowerEventCommands"]
        .as_str()
        .expect("acpid power event command is a string");
    assert!(
        acpid_command.contains("/bin/systemctl poweroff"),
        "QEMU NixOS base must turn ACPI power-button events into a clean poweroff; evaluated command={acpid_command:?}"
    );
    assert_eq!(
        config["logindEnable"], true,
        "QEMU NixOS base must keep systemd-logind enabled for power-key policy"
    );
    assert_eq!(
        config["handlePowerKey"], "poweroff",
        "QEMU NixOS base must pin logind HandlePowerKey=poweroff"
    );
    assert_eq!(
        config["handlePowerKeyLongPress"], "poweroff",
        "QEMU NixOS base must pin logind HandlePowerKeyLongPress=poweroff"
    );
    let logind_conf = config["logindConf"].as_str().expect("generated logind.conf is a string");
    assert!(
        logind_conf.contains("HandlePowerKey=poweroff")
            && logind_conf.contains("HandlePowerKeyLongPress=poweroff"),
        "generated logind.conf must carry the evaluated power-key policy; got {logind_conf:?}"
    );
}

#[test]
fn agent_harbor_starting_point_fetches_submodules_from_bundles_when_guest_url_is_stale() {
    let repo = repo_root();
    let stage_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-starting-point.sh");
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let platform_source = temp.path().join("platform-source");
    let superproject_source = temp.path().join("superproject-source");
    let guest = temp.path().join("guest-agent-harbor");
    let bundle_dir = temp.path().join("bundles");
    fs::create_dir_all(&bundle_dir).expect("create bundle dir");

    fs::create_dir_all(&platform_source).expect("create platform source");
    run_command_for_test(
        "git init platform source",
        Command::new("git").arg("-C").arg(&platform_source).arg("init"),
    );
    fs::write(platform_source.join("platform.txt"), "old\n").expect("write old platform");
    run_command_for_test(
        "git add old platform file",
        Command::new("git")
            .arg("-C")
            .arg(&platform_source)
            .args(["add", "platform.txt"]),
    );
    git_commit_all_for_test(&platform_source, "old platform commit");
    let old_platform_commit = command_stdout_for_test(
        "git rev-parse old platform commit",
        Command::new("git").arg("-C").arg(&platform_source).args(["rev-parse", "HEAD"]),
    );

    fs::create_dir_all(&superproject_source).expect("create superproject source");
    run_command_for_test(
        "git init superproject source",
        Command::new("git").arg("-C").arg(&superproject_source).arg("init"),
    );
    let common_dest = superproject_source
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    fs::create_dir_all(common_dest.parent().expect("common parent"))
        .expect("create common script parent");
    fs::copy(&common_script, &common_dest).expect("copy common script fixture");
    run_command_for_test(
        "git add platform submodule",
        Command::new("git")
            .arg("-C")
            .arg(&superproject_source)
            .args(["-c", "protocol.file.allow=always", "submodule", "add"])
            .arg(&platform_source)
            .arg("platform"),
    );
    run_command_for_test(
        "checkout old platform gitlink",
        Command::new("git")
            .arg("-C")
            .arg(superproject_source.join("platform"))
            .args(["checkout", old_platform_commit.trim()]),
    );
    run_command_for_test(
        "git add old superproject",
        Command::new("git").arg("-C").arg(&superproject_source).args([
            "add",
            ".gitmodules",
            "platform",
            "scripts/dev-vm/stages/agent-harbor-project-common.sh",
        ]),
    );
    git_commit_all_for_test(&superproject_source, "old superproject commit");
    let old_superproject_commit = command_stdout_for_test(
        "git rev-parse old superproject commit",
        Command::new("git")
            .arg("-C")
            .arg(&superproject_source)
            .args(["rev-parse", "HEAD"]),
    );

    run_command_for_test(
        "clone stale guest checkout",
        Command::new("git")
            .arg("clone")
            .arg("--quiet")
            .arg(&superproject_source)
            .arg(&guest),
    );
    run_command_for_test(
        "checkout stale guest commit",
        Command::new("git").arg("-C").arg(&guest).args([
            "checkout",
            "--quiet",
            old_superproject_commit.trim(),
        ]),
    );
    run_command_for_test(
        "initialize stale guest platform submodule",
        Command::new("git").arg("-C").arg(&guest).args([
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "update",
            "--init",
        ]),
    );

    fs::write(platform_source.join("platform.txt"), "new\n").expect("write new platform");
    run_command_for_test(
        "git add new platform file",
        Command::new("git")
            .arg("-C")
            .arg(&platform_source)
            .args(["add", "platform.txt"]),
    );
    git_commit_all_for_test(&platform_source, "new platform commit");
    let new_platform_commit = command_stdout_for_test(
        "git rev-parse new platform commit",
        Command::new("git").arg("-C").arg(&platform_source).args(["rev-parse", "HEAD"]),
    );
    run_command_for_test(
        "fetch new platform commit in source submodule",
        Command::new("git")
            .arg("-C")
            .arg(superproject_source.join("platform"))
            .args(["fetch", "origin"]),
    );
    run_command_for_test(
        "checkout new platform gitlink",
        Command::new("git")
            .arg("-C")
            .arg(superproject_source.join("platform"))
            .args(["checkout", new_platform_commit.trim()]),
    );
    run_command_for_test(
        "git add new platform gitlink",
        Command::new("git")
            .arg("-C")
            .arg(&superproject_source)
            .args(["add", "platform"]),
    );
    git_commit_all_for_test(&superproject_source, "new superproject commit");
    let new_superproject_commit = command_stdout_for_test(
        "git rev-parse new superproject commit",
        Command::new("git")
            .arg("-C")
            .arg(&superproject_source)
            .args(["rev-parse", "HEAD"]),
    );

    let superproject_bundle = bundle_dir.join("superproject.bundle");
    let platform_bundle = bundle_dir.join("submodule-platform.bundle");
    create_git_bundle_for_test(
        &superproject_source,
        &superproject_bundle,
        new_superproject_commit.trim(),
    );
    create_git_bundle_for_test(
        &platform_source,
        &platform_bundle,
        new_platform_commit.trim(),
    );
    let manifest = bundle_dir.join("manifest.tsv");
    fs::write(
        &manifest,
        format!(
            "platform\t{}\t{}\n",
            platform_bundle.display(),
            new_platform_commit.trim()
        ),
    )
    .expect("write submodule bundle manifest");

    run_command_for_test(
        "poison guest recursive submodule fetch config",
        Command::new("git").arg("-C").arg(&guest).args([
            "config",
            "fetch.recurseSubmodules",
            "true",
        ]),
    );
    run_command_for_test(
        "poison guest platform submodule url",
        Command::new("git").arg("-C").arg(&guest).args([
            "config",
            "submodule.platform.url",
            "/mnt/workspaces/platform",
        ]),
    );
    run_command_for_test(
        "poison guest platform remote url",
        Command::new("git").arg("-C").arg(guest.join("platform")).args([
            "config",
            "remote.origin.url",
            "/mnt/workspaces/platform",
        ]),
    );

    let output = Command::new("bash")
        .arg(&stage_script)
        .env("AH_PROJECT_BUILD_ROOT", &guest)
        .env("AH_STARTING_POINT_MODE", "clean")
        .env("AH_STARTING_POINT_REF", new_superproject_commit.trim())
        .env(
            "AH_STARTING_POINT_SUPERPROJECT_BUNDLE",
            &superproject_bundle,
        )
        .env("AH_STARTING_POINT_BUNDLE_MANIFEST", &manifest)
        .env("AH_STARTING_POINT_BUILD_COMMAND", "")
        .env("AH_STARTING_POINT_VERIFY_COMMAND", "")
        .reliable_output()
        .expect("run starting-point stage");
    if !output.status.success() {
        let log = write_test_log(
            "agent_harbor_starting_point_fetches_submodules_from_bundles_when_guest_url_is_stale",
            &output,
        );
        panic!(
            "starting-point stage failed; full output written to {}",
            log.display()
        );
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("fetching target commit from host git bundle"),
        "stage must fetch the superproject from the generated bundle; stderr={stderr}"
    );
    assert!(
        stderr.contains("fetching submodule gitlinks from host git bundles"),
        "stage must apply the generated submodule bundle before submodule reset; stderr={stderr}"
    );
    assert!(
        !stderr.contains("Errors during submodule fetch")
            && !stderr.contains("/mnt/workspaces/platform"),
        "superproject fetch must not recurse into stale guest submodule URLs; stderr={stderr}"
    );

    let actual_platform_commit = command_stdout_for_test(
        "git rev-parse bundled platform commit",
        Command::new("git")
            .arg("-C")
            .arg(guest.join("platform"))
            .args(["rev-parse", "HEAD"]),
    );
    assert_eq!(
        actual_platform_commit.trim(),
        new_platform_commit.trim(),
        "starting point must materialize the platform gitlink from the submodule bundle"
    );
    let clean_status = command_stdout_for_test(
        "git status after bundle-backed starting-point stage",
        Command::new("git").arg("-C").arg(&guest).args(["status", "--short"]),
    );
    assert_eq!(
        clean_status.trim(),
        "",
        "bundle-backed starting point must leave the superproject and platform submodule clean"
    );
}

#[test]
fn agent_harbor_project_common_rewrites_all_available_submodules_from_source() {
    let repo = repo_root();
    let common_script = repo
        .join("scripts")
        .join("dev-vm")
        .join("stages")
        .join("agent-harbor-project-common.sh");
    let temp = tempfile::tempdir().expect("create temp dir");
    let source_root = temp.path().join("source");
    let build_root = temp.path().join("build");
    fs::create_dir_all(&source_root).expect("create source root");
    fs::create_dir_all(&build_root).expect("create build root");
    run_command_for_test(
        "git init build repo",
        Command::new("git").arg("-C").arg(&build_root).arg("init"),
    );

    fs::write(
        build_root.join(".gitmodules"),
        r#"[submodule "platform"]
	path = platform
	url = https://github.com/agent-harbor/platform.git
[submodule "agent-harbor-public"]
	path = agent-harbor-public
	url = https://github.com/agent-harbor/agent-harbor-public.git
"#,
    )
    .expect("write .gitmodules fixture");
    fs::create_dir_all(source_root.join("platform/.git")).expect("create platform git dir");
    fs::create_dir_all(source_root.join("agent-harbor-public/.git"))
        .expect("create public git dir");

    let output = Command::new("bash")
        .arg("-c")
        .arg(
            r#"
set -euo pipefail
source "$1"
ah_project_rewrite_submodule_urls_from_source "$2" "$3" 1
git -C "$3" config --get submodule.platform.url
git -C "$3" config --get submodule.agent-harbor-public.url
"#,
        )
        .arg("--")
        .arg(&common_script)
        .arg(&source_root)
        .arg(&build_root)
        .reliable_output()
        .expect("run project common helper");

    if !output.status.success() {
        let log = write_test_log(
            "agent_harbor_project_common_rewrites_all_available_submodules_from_source",
            &output,
        );
        panic!(
            "project common helper failed; full output written to {}",
            log.display()
        );
    }

    let stdout = String::from_utf8(output.stdout).expect("helper stdout is utf-8");
    let urls: Vec<_> = stdout.lines().collect();
    assert_eq!(
        urls,
        vec![
            source_root.join("platform").display().to_string(),
            source_root.join("agent-harbor-public").display().to_string(),
        ],
        "all submodules present in the source checkout must be rewritten to local paths"
    );
}

fn run_command_for_test(label: &str, command: &mut Command) {
    let output = command
        .reliable_output()
        .unwrap_or_else(|error| panic!("failed to run {label}: {error}"));
    if !output.status.success() {
        let log = write_test_log(label, &output);
        panic!("{label} failed; full output written to {}", log.display());
    }
}

fn command_stdout_for_test(label: &str, command: &mut Command) -> String {
    let output = command
        .reliable_output()
        .unwrap_or_else(|error| panic!("failed to run {label}: {error}"));
    if !output.status.success() {
        let log = write_test_log(label, &output);
        panic!("{label} failed; full output written to {}", log.display());
    }
    String::from_utf8(output.stdout)
        .unwrap_or_else(|error| panic!("{label} produced non-utf8 stdout: {error}"))
}

fn git_commit_all_for_test(repo: &std::path::Path, message: &str) {
    run_command_for_test(
        &format!("git commit {message}"),
        Command::new("git").arg("-C").arg(repo).args([
            "-c",
            "user.name=Agent Harbor Test",
            "-c",
            "user.email=agent-harbor-test@example.invalid",
            "commit",
            "-m",
            message,
        ]),
    );
}

fn create_git_bundle_for_test(repo: &Path, bundle: &Path, commit: &str) {
    let ref_name = format!("refs/ah-test-bundles/{}", &commit[..12]);
    run_command_for_test(
        "git update-ref test bundle ref",
        Command::new("git").arg("-C").arg(repo).args(["update-ref", &ref_name, commit]),
    );
    run_command_for_test(
        "git bundle create",
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["bundle", "create"])
            .arg(bundle)
            .arg(&ref_name),
    );
    run_command_for_test(
        "git delete test bundle ref",
        Command::new("git").arg("-C").arg(repo).args(["update-ref", "-d", &ref_name]),
    );
}

fn write_test_log(label: &str, output: &std::process::Output) -> PathBuf {
    let mut body = Vec::new();
    body.extend_from_slice(format!("status: {}\n\nstdout:\n", output.status).as_bytes());
    body.extend_from_slice(&output.stdout);
    body.extend_from_slice(b"\n\nstderr:\n");
    body.extend_from_slice(&output.stderr);
    write_test_evidence_log(label, &body)
}

fn write_test_log_with_artifacts(
    label: &str,
    output: &std::process::Output,
    artifacts: &[(&str, &Path)],
) -> (PathBuf, u64) {
    let mut body = Vec::new();
    body.extend_from_slice(format!("status: {}\n\nstdout:\n", output.status).as_bytes());
    body.extend_from_slice(&output.stdout);
    body.extend_from_slice(b"\n\nstderr:\n");
    body.extend_from_slice(&output.stderr);
    for (artifact_label, artifact_path) in artifacts {
        body.extend_from_slice(
            format!(
                "\n\nartifact {artifact_label} ({}):\n",
                artifact_path.display()
            )
            .as_bytes(),
        );
        match fs::read(artifact_path) {
            Ok(contents) => body.extend_from_slice(&contents),
            Err(error) => body.extend_from_slice(format!("<unavailable: {error}>\n").as_bytes()),
        }
    }

    let log_path = write_test_evidence_log(label, &body);
    let log_size = fs::metadata(&log_path)
        .unwrap_or_else(|error| {
            panic!("read test log metadata for {}: {error}", log_path.display())
        })
        .len();
    (log_path, log_size)
}

fn write_test_evidence_log(label: &str, body: &[u8]) -> PathBuf {
    let safe_label = label.replace(|c: char| !c.is_ascii_alphanumeric() && c != '_', "_");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after unix epoch")
        .as_nanos();
    let log_dir = repo_root().join("target").join("test-logs");
    fs::create_dir_all(&log_dir).expect("create test log dir");
    let log_path = log_dir.join(format!("{safe_label}-{}-{now}.log", std::process::id()));
    fs::write(&log_path, body).expect("write test log");
    log_path
}
