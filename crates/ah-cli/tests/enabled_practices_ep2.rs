// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Enabled-Practices **EP2**: shared prompt assembly and prompt fragments
//! (`milestones/2026-10-06-Enabled-Practices.milestones.org`;
//! `specs/Enabled-Practices.md` § "Prompt assembly", `specs/Extensions.md`
//! § "`[[prompt_fragments]]`", `specs/Workflows.md` § "Planned Changes: Prompt
//! Programs for Extensions").
//!
//! The cells here exercise assembly on the real filesystem: the real ah-lib
//! base and role prompts compiled into the binary, Extension payloads captured
//! from real directories (`tests/fixtures/enabled-practices-ep2/extensions/`),
//! prompt programs run as real processes, and — for the launch refusals — the
//! **real `ah` binary** over real scoped TOML files and an Extension store under
//! a temporary `AH_HOME`. The cells that need a real agent and the scenario LLM
//! mock (what reaches the provider per launch path, the byte-identical system
//! prefix, snapshots across disable, resume and sub-sessions, per-role
//! fragments) are in `tests/e2e-tests/loop-modes/tests/enabled_practices_ep2.rs`.
//!
//! # Mocks
//!
//! None. A launch is driven only as far as Agent Harbor's own refusal: the
//! fixture launch (`ah agent start --agent claude --role … --requires
//! os.linux`, with a prompt) assembles the session's prompt in argument
//! validation and is then refused by the `--requires` check that follows it
//! ("this launch has no server"). That refusal's message is therefore proof
//! that assembly *passed*, its absence together with an assembly message proof
//! that assembly refused the launch — before any workspace, credential or agent
//! process exists. No agent binary is started.
//!
//! Each test writes its full output to its own log under
//! `target/test-logs/enabled-practices-ep2/` and prints the path only on
//! failure. Set `AH_UPDATE_GOLDEN=1` to rewrite the golden files of
//! `e2e_practices_prompt_golden_per_combination` after an intended change; the
//! diff then shows in review. The golden files are named `*.golden` so no
//! Markdown formatter or linter rewrites them.

#![allow(clippy::disallowed_methods)] // tests print diagnostics (repo convention)

// Its only user, the program-purity test, is Unix-only.
use ah_process_output::ReliableOutput;
#[cfg(unix)]
#[path = "common/env_snapshot.rs"]
mod env_snapshot;
#[path = "common/user_profile.rs"]
mod user_profile;

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_domain_types::AgentSoftware;
use ah_lib_loader::AhLib;
use ah_prompt_assembly::role::BUILT_IN_ROLES;
use ah_prompt_assembly::{AssemblyExtension, AssemblyRequest, PromptSnapshot, assemble};
use ah_workflows::prompt_program::PromptProgramRuntime;
use serde_json::{Value, json};

// ---------------------------------------------------------------------------
// Logging
// ---------------------------------------------------------------------------

/// A per-test log file; its path and size are printed only when the test
/// panics.
struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/enabled-practices-ep2");
        fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn record(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("write the test log");
    }
}

impl Drop for TestLog {
    // Test-failure output pointing at the log (allowed for tests by
    // specs/Logging-Guidelines.md); no tracing subscriber is installed.
    #[allow(clippy::disallowed_methods)]
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

/// The committed fixture Extensions.
#[cfg(unix)]
fn fixture_extensions_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/enabled-practices-ep2/extensions")
}

/// The committed golden files.
#[cfg(unix)]
fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/enabled-practices-ep2")
}

/// Load a fixture Extension (or any Extension directory) for assembly.
#[cfg(unix)]
fn load(dir: &Path, options: &[(&str, &str)]) -> AssemblyExtension {
    let overrides: BTreeMap<String, String> =
        options.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect();
    AssemblyExtension::load(dir, overrides, "fixture").expect("load the fixture Extension")
}

/// The tier each mode selects for Claude, which has both channels.
const TIERS: [(&str, &str); 2] = [("lite", "lite"), ("full", "full")];

/// Assemble `role` at `mode` for Claude over `extensions` with `config` merged
/// under `prompts.system-prompt-mode`.
fn assemble_for(
    role: &str,
    mode: &str,
    mut config: Value,
    extensions: &[AssemblyExtension],
    ah_lib: &AhLib,
) -> anyhow::Result<PromptSnapshot> {
    config
        .as_object_mut()
        .expect("config object")
        .entry("prompts")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .expect("prompts object")
        .insert("system-prompt-mode".to_string(), json!(mode));
    let runtime = PromptProgramRuntime::of_current_process();
    assemble(&AssemblyRequest {
        role: Some(role),
        agent: AgentSoftware::Claude,
        config: &config,
        extensions,
        task_extensions: Vec::new(),
        per_task_options: &BTreeMap::new(),
        role_selections: &BTreeMap::new(),
        config_origin: &|_| None,
        ah_lib,
        runtime: &runtime,
        virtual_files: None,
    })
}

/// Record that a known publisher signed the Extension at `dir` as it is now.
#[cfg(unix)]
fn record_as_signed(dir: &Path) {
    ah_extensions::provenance::ExtensionProvenance::known_publisher(
        ah_extensions::provenance::InstallSource::Marketplace,
        "fixtures",
        ah_extensions::load_extension(dir)
            .expect("a fixture Extension")
            .version_identity()
            .to_string(),
    )
    .write_to_store_dir(dir)
    .expect("the record of a signed install");
}

/// An isolated home with an Extension store and a repository.
struct LaunchFixture {
    _temp: tempfile::TempDir,
    home: PathBuf,
    repo: PathBuf,
}

/// The refusal that follows a successful assembly in the fixture launch.
const PAST_ASSEMBLY: &str = "this launch has no server";

impl LaunchFixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("home");
        let repo = temp.path().join("repo");
        for dir in [&home.join("extensions"), &repo.join(".agents")] {
            fs::create_dir_all(dir).expect("create fixture directory");
        }
        Self {
            _temp: temp,
            home,
            repo,
        }
    }

    #[cfg(unix)]
    fn store(&self) -> PathBuf {
        self.home.join("extensions")
    }

    /// Install a committed fixture Extension into the store, recorded as signed
    /// by a known publisher: the prompt program of another doesn't run.
    #[cfg(unix)]
    fn install_fixture(&self, name: &str) -> PathBuf {
        let target = self.store().join(name);
        copy_tree(&fixture_extensions_dir().join(name), &target);
        record_as_signed(&target);
        target
    }

    fn write_user(&self, contents: &str) {
        fs::write(self.home.join("config.toml"), contents).expect("write the user config");
    }

    /// `ah agent start` with this home; `(succeeded, stderr)`.
    fn launch(&self, log: &mut TestLog, role: &str) -> (bool, String) {
        let repo = self.repo.clone();
        self.launch_from(log, role, &repo, &[])
    }

    /// [`Self::launch`] with `extra` environment variables set.
    #[cfg(unix)]
    fn launch_with_env(
        &self,
        log: &mut TestLog,
        role: &str,
        extra: &[(&str, &str)],
    ) -> (bool, String) {
        let repo = self.repo.clone();
        self.launch_in(log, role, &repo, &[], extra)
    }

    /// [`Self::launch`] with `--cwd <cwd>` (and the process started there)
    /// and `extra` flags appended.
    fn launch_from(
        &self,
        log: &mut TestLog,
        role: &str,
        cwd: &Path,
        extra: &[&str],
    ) -> (bool, String) {
        self.launch_in(log, role, cwd, extra, &[])
    }

    /// [`Self::launch_from`] with `env` environment variables also set.
    fn launch_in(
        &self,
        log: &mut TestLog,
        role: &str,
        cwd: &Path,
        extra: &[&str],
        env: &[(&str, &str)],
    ) -> (bool, String) {
        let repo = cwd.to_string_lossy().to_string();
        let mut args = vec![
            "agent",
            "start",
            "--no-sandbox",
            "--agent",
            "claude",
            "--role",
            role,
            "--non-interactive",
            "--prompt",
            "EP2 fixture task",
            "--requires",
            "os.linux",
            "--cwd",
            &repo,
        ];
        args.extend_from_slice(extra);
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        command
            .current_dir(cwd)
            .env("AH_HOME", &self.home)
            .envs(user_profile::user_profile_env(&self.home.join("profile")))
            .args(&args);
        for key in [
            "AH_API_BASE_URL",
            "AH_REMOTE_SERVER",
            "AH_DAEMON_DB_PATH",
            "AH_LIB_DIR",
            "AH_SESSION_ID",
        ] {
            command.env_remove(key);
        }
        let git: Vec<_> = std::env::vars_os()
            .map(|(key, _)| key)
            .filter(|key| key.to_string_lossy().to_ascii_uppercase().starts_with("GIT_"))
            .collect();
        for key in git {
            command.env_remove(key);
        }
        command.envs(env.iter().copied());
        let output = command.reliable_output().expect("run the ah binary");
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        log.record(format!(
            "$ ah {}\nstatus: {}\nstdout:\n{stdout}\nstderr:\n{stderr}\n",
            args.join(" "),
            output.status
        ));
        (output.status.success(), stderr)
    }
}

#[cfg(unix)]
fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create the copy");
    for entry in fs::read_dir(from).expect("read the source tree") {
        let entry = entry.expect("dir entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("copy a fixture file");
        }
    }
}

fn toml_string(path: &Path) -> String {
    toml::Value::String(path.to_string_lossy().to_string()).to_string()
}

#[cfg(unix)]
fn set_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let mut permissions = fs::metadata(path).expect("metadata").permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions).expect("chmod +x");
}

// ---------------------------------------------------------------------------
// Verification entries
// ---------------------------------------------------------------------------

/// Golden files of the assembled full and lite prompts for each built-in role
/// and three representative Extension sets: none (the base and role prompts
/// alone); the built-in Extensions that are enabled by default (what a user
/// who configures nothing receives: the base prompt, the
/// `spec-driven-development` practice EP3 moved the spec-driven guidance into,
/// and the role prompt); and the two fixture practices (a file-form practice
/// with base, role and task fragments, an interpolated option and a role- and
/// tier-limited fragment; and a prompt-program practice filling the
/// `build-tool` slot). Any drift in a base prompt, a role prompt, a fragment or
/// the assembly rule shows as a golden diff in review.
///
/// Anti-vacuity: the cell first proves the two sets assemble differently and
/// that the fixtures' markers land where their targets say, so a golden file
/// cannot be a byte-for-byte copy of another by accident.
///
/// @tag ah-cli
/// @tag enabled-practices
/// @tag integration
#[cfg(unix)]
#[test]
#[serial_test::parallel(env)]
fn e2e_practices_prompt_golden_per_combination() {
    let mut log = TestLog::new("e2e_practices_prompt_golden_per_combination");
    let ah_lib = AhLib::embedded();
    let fixtures = fixture_extensions_dir();
    let practices = vec![
        load(
            &fixtures.join("branch-rules"),
            &[("landing-branch", "agents")],
        ),
        load(&fixtures.join("computed-guidance"), &[]),
    ];
    let temp = tempfile::tempdir().expect("tempdir");
    let catalog = ah_extensions::builtin::BuiltinCatalog::discover(&ah_lib)
        .with_cache_root(temp.path().join("builtin-cache"));
    let defaults: Vec<AssemblyExtension> = catalog
        .entries()
        .filter(|entry| entry.manifest.declared_default_enabled())
        .map(|entry| {
            let dir = catalog
                .materialized_dir(&entry.manifest.name)
                .expect("materialize")
                .expect("a directory");
            AssemblyExtension::load(&dir, BTreeMap::new(), "built-in").expect("load")
        })
        .collect();
    assert_eq!(
        defaults.iter().map(AssemblyExtension::name).collect::<Vec<_>>(),
        vec!["spec-driven-development"],
        "the built-ins enabled by default"
    );
    let sets: [(&str, &[AssemblyExtension]); 3] = [
        ("none", &[]),
        ("default", &defaults),
        ("practices", &practices),
    ];
    let update = std::env::var_os("AH_UPDATE_GOLDEN").is_some();
    let mut mismatches = Vec::new();
    let mut compared = 0;
    for (set, extensions) in sets {
        for role in BUILT_IN_ROLES {
            for (tier, mode) in TIERS {
                let snapshot = assemble_for(role, mode, json!({}), extensions, &ah_lib)
                    .unwrap_or_else(|error| panic!("{set}/{role}/{tier}: {error:#}"));
                assert_eq!(
                    snapshot.tier, tier,
                    "{set}/{role}: mode {mode} selects {tier}"
                );
                if set == "practices" {
                    assert!(snapshot.system_text.contains("EP2-FIXTURE-BASE"));
                    assert!(snapshot.system_text.contains("EP2-FIXTURE-PROGRAM"));
                    assert_eq!(
                        snapshot.system_text.contains("EP2-FIXTURE-REVIEWER-FULL"),
                        *role == "reviewer" && tier == "full",
                        "{role}/{tier}: the reviewer checklist is limited to reviewer/full"
                    );
                    assert_eq!(
                        snapshot.task_text.contains("EP2-FIXTURE-TASK"),
                        matches!(*role, "implementation" | "reviewer"),
                        "{role}/{tier}: the task brief is limited to two roles"
                    );
                    assert!(!snapshot.system_text.contains("EP2-FIXTURE-TASK"));
                    // Base fragments follow the base and precede the role
                    // prompt; role fragments follow the role prompt.
                    let base = snapshot.system_text.find("EP2-FIXTURE-BASE").expect("base");
                    let program = snapshot.system_text.find("EP2-FIXTURE-PROGRAM").expect("role");
                    assert!(base < program, "{role}/{tier}: target order");
                } else {
                    assert!(snapshot.task_text.is_empty());
                    assert!(!snapshot.system_text.contains("EP2-FIXTURE"));
                    assert_eq!(
                        snapshot.system_text.contains("the `spec-driven-development` practice"),
                        set == "default",
                        "{set}/{role}/{tier}: only the default set carries the default practice"
                    );
                }
                let rendered = format!(
                    "<!-- golden: role={role} tier={tier} set={set} delivery={} \
                     system_sha256={} -->\n<!-- system text -->\n{}<!-- task text -->\n{}\n",
                    snapshot.delivery,
                    snapshot.system_sha256,
                    snapshot.system_text,
                    snapshot.task_text
                );
                let path = golden_dir().join(set).join(format!("{role}-{tier}.golden"));
                compared += 1;
                if update {
                    fs::create_dir_all(path.parent().expect("parent")).expect("golden dir");
                    fs::write(&path, &rendered).expect("write golden");
                    log.record(format!("updated {}", path.display()));
                    continue;
                }
                match fs::read_to_string(&path) {
                    Ok(expected) if expected == rendered => {
                        log.record(format!("matched {}", path.display()));
                    }
                    Ok(expected) => {
                        log.record(format!(
                            "MISMATCH {}\n--- expected ---\n{expected}\n--- actual ---\n{rendered}",
                            path.display()
                        ));
                        mismatches.push(path.display().to_string());
                    }
                    Err(error) => {
                        log.record(format!("MISSING {}: {error}", path.display()));
                        mismatches.push(path.display().to_string());
                    }
                }
            }
        }
    }
    assert_eq!(compared, sets.len() * BUILT_IN_ROLES.len() * TIERS.len());
    assert!(
        mismatches.is_empty(),
        "assembled prompts drifted from their golden files (rerun with AH_UPDATE_GOLDEN=1 \
         if the change is intended): {mismatches:?}"
    );
}

/// A prompt program receives no time-, cwd- or environment-derived input: a
/// fixture program that prints its stdin, its environment and its working
/// directory's listing gives identical output when assembled under a varied
/// clock, working directory and parent environment. Each built-in practice's
/// prompt programs give byte-identical output across two runs.
///
/// The probe filters the three variables a POSIX shell sets from its own state
/// (`PWD`, `SHLVL`, `_`): they are synthesized by the program's interpreter,
/// not passed by the runner, and `PWD` names the runner's fresh temporary
/// directory, whose listing — not path — is the input the spec governs. The
/// unfiltered names are asserted separately to be exactly `PATH`, `LANG`,
/// `TZ` plus those shell variables.
///
/// @tag ah-cli
/// @tag enabled-practices
/// @tag integration
#[cfg(unix)]
#[test]
#[serial_test::serial(env)]
fn e2e_practices_prompt_program_is_pure() {
    let _env = env_snapshot::EnvSnapshot::take();
    let mut log = TestLog::new("e2e_practices_prompt_program_is_pure");
    let temp = tempfile::tempdir().expect("tempdir");
    let probe_dir = temp.path().join("purity-probe");
    fs::create_dir_all(probe_dir.join("prompts")).expect("probe dirs");
    fs::write(
        probe_dir.join("extension.toml"),
        "name = \"purity-probe\"\nversion = \"1.0.0\"\ndescription = \"EP2 purity probe\"\n\n\
         [[options]]\nkey = \"flavour\"\ntype = \"string\"\ndefault = \"plain\"\n\n\
         [[prompt_fragments]]\nid = \"probe\"\ntarget = \"role\"\nprogram = \"prompts/probe.sh\"\n",
    )
    .expect("probe manifest");
    let probe = probe_dir.join("prompts/probe.sh");
    fs::write(
        &probe,
        "#!/bin/sh\n\
         echo '## stdin'\ncat\necho\n\
         echo '## raw environment names'\nenv | sed 's/=.*//' | LC_ALL=C sort\n\
         echo '## environment'\nenv | grep -v -E '^(PWD|OLDPWD|SHLVL|_)=' | LC_ALL=C sort\n\
         echo '## working directory entries'\nls -A | LC_ALL=C sort\necho '## end'\n",
    )
    .expect("probe program");
    set_executable(&probe);
    let extension = load(&probe_dir, &[]);
    let ah_lib = AhLib::embedded();

    // Two runs whose parents differ in everything a careless runner could
    // pass on: the working directory (one empty, one full), the clock, and the
    // environment (session, repository and credential variables, the time
    // zone, the locale). `PATH` is the runtime's own and is the one value the
    // runner passes through.
    let cwd_a = temp.path().join("cwd-a");
    let cwd_b = temp.path().join("cwd-b");
    fs::create_dir_all(&cwd_a).expect("cwd a");
    fs::create_dir_all(cwd_b.join("subdir")).expect("cwd b");
    fs::write(cwd_b.join("README.md"), "repository content").expect("cwd b file");
    let runs = [
        (
            &cwd_a,
            [
                ("AH_SESSION_ID", "session-a"),
                ("GIT_DIR", "/repo-a/.git"),
                ("ANTHROPIC_API_KEY", "sk-a"),
                ("TZ", "America/New_York"),
                ("LANG", "en_US.UTF-8"),
                ("EP2_PARENT_ONLY", "a"),
            ],
        ),
        (
            &cwd_b,
            [
                ("AH_SESSION_ID", "session-b"),
                ("GIT_DIR", "/repo-b/.git"),
                ("ANTHROPIC_API_KEY", "sk-b"),
                ("TZ", "Asia/Tokyo"),
                ("LANG", "de_DE.UTF-8"),
                ("EP2_PARENT_ONLY", "b"),
            ],
        ),
    ];
    let mut outputs = Vec::new();
    for (index, (cwd, environment)) in runs.iter().enumerate() {
        if index > 0 {
            // A different second on the clock: a program handed a timestamp,
            // or run under a time-dependent environment, would differ.
            std::thread::sleep(std::time::Duration::from_millis(1_100));
        }
        std::env::set_current_dir(cwd).expect("chdir");
        for (key, value) in environment {
            std::env::set_var(key, value);
        }
        let snapshot = assemble_for(
            "implementation",
            "lite",
            json!({}),
            std::slice::from_ref(&extension),
            &ah_lib,
        )
        .expect("the probe assembles");
        let start = snapshot.system_text.find("## stdin").expect("probe output");
        let output = snapshot.system_text[start..].to_string();
        log.record(format!("run {index} in {}:\n{output}", cwd.display()));
        outputs.push(output);
    }
    assert_eq!(
        outputs[0], outputs[1],
        "the probe's output differs between runs, so the runner passed it time-, cwd- or \
         environment-derived input"
    );
    let output = &outputs[0];
    // Non-vacuity: the probe really printed its input, environment and listing.
    assert!(output.contains("\"role\":\"implementation\""), "{output}");
    assert!(
        output.contains("\"options\":{\"flavour\":\"plain\"}"),
        "{output}"
    );
    assert!(
        output.contains("LANG=C.UTF-8") && output.contains("TZ=UTC"),
        "{output}"
    );
    assert!(output.contains("PATH="), "{output}");
    let raw_names: Vec<&str> = output
        .split("## raw environment names\n")
        .nth(1)
        .and_then(|rest| rest.split("## environment").next())
        .expect("raw names section")
        .lines()
        .collect();
    for name in &raw_names {
        assert!(
            matches!(
                *name,
                "PATH" | "LANG" | "TZ" | "PWD" | "OLDPWD" | "SHLVL" | "_"
            ),
            "the runner passed '{name}' to the program: {raw_names:?}"
        );
    }
    let listing = output
        .split("## working directory entries\n")
        .nth(1)
        .and_then(|rest| rest.split("## end").next())
        .expect("listing section");
    assert!(
        listing.trim().is_empty(),
        "the working directory is not empty: {listing:?}"
    );
    for leaked in [
        "session-a",
        "session-b",
        "sk-a",
        "sk-b",
        "README.md",
        "EP2_PARENT_ONLY",
    ] {
        assert!(
            !output.contains(leaked),
            "'{leaked}' reached the program: {output}"
        );
    }

    // Each built-in practice's prompt programs are byte-identical across two
    // runs, for every role and tier they apply to.
    let cache = temp.path().join("builtin-cache");
    let catalog = ah_extensions::builtin::BuiltinCatalog::discover(&ah_lib).with_cache_root(cache);
    let mut checked = 0usize;
    for entry in catalog.entries() {
        let name = entry.reference();
        let has_program = entry
            .manifest
            .prompt_fragments
            .iter()
            .any(|fragment| fragment.program.is_some());
        if !has_program {
            log.record(format!("built-in {name}: no prompt program"));
            continue;
        }
        let dir = catalog
            .materialized_dir(&entry.manifest.name)
            .expect("materialize the built-in")
            .expect("a built-in directory");
        let builtin =
            AssemblyExtension::load(&dir, BTreeMap::new(), "built-in").expect("load the built-in");
        for role in BUILT_IN_ROLES {
            for (_, mode) in TIERS {
                let first = assemble_for(
                    role,
                    mode,
                    json!({}),
                    std::slice::from_ref(&builtin),
                    &ah_lib,
                )
                .expect("assemble");
                let second = assemble_for(
                    role,
                    mode,
                    json!({}),
                    std::slice::from_ref(&builtin),
                    &ah_lib,
                )
                .expect("assemble");
                assert_eq!(
                    first.system_text, second.system_text,
                    "built-in {name}'s programs are not pure for {role}/{mode}"
                );
                assert_eq!(first.task_text, second.task_text);
                checked += 1;
            }
        }
    }
    log.record(format!("built-in program checks: {checked}"));
}

/// For every built-in role and tier, with all built-in Extensions enabled and
/// with none, the assembled system text starts with the resolved base prompt
/// and keeps the milestone closure-gate rule; a missing or empty
/// `prompts.base-lite-prompt` asset refuses the launch (the real `ah` binary);
/// and a role prompt set through `prompts.lite-prompt` still follows the base
/// rather than replacing it.
///
/// @tag ah-cli
/// @tag enabled-practices
/// @tag integration
#[test]
#[serial_test::parallel(env)]
fn e2e_practices_base_prompt_mandatory() {
    let mut log = TestLog::new("e2e_practices_base_prompt_mandatory");
    let ah_lib = AhLib::embedded();
    let temp = tempfile::tempdir().expect("tempdir");
    let catalog = ah_extensions::builtin::BuiltinCatalog::discover(&ah_lib)
        .with_cache_root(temp.path().join("builtin-cache"));
    let builtins: Vec<AssemblyExtension> = catalog
        .entries()
        .map(|entry| {
            let dir = catalog
                .materialized_dir(&entry.manifest.name)
                .expect("materialize")
                .expect("a directory");
            // A required option without a default (`agents-branch-workflow`'s
            // `repository-class`) needs a value to assemble; take its first
            // allowed value.
            let options: BTreeMap<String, String> = entry
                .manifest
                .options
                .iter()
                .filter(|option| option.required && option.default.is_none())
                .map(|option| {
                    let value = option.enum_values.first().cloned().unwrap_or_else(|| {
                        panic!(
                            "{}: required option {} has no enum",
                            entry.manifest.name, option.key
                        )
                    });
                    (option.key.clone(), value)
                })
                .collect();
            AssemblyExtension::load(&dir, options, "built-in").expect("load")
        })
        .collect();
    assert!(
        !builtins.is_empty(),
        "the embedded ah-lib ships built-in Extensions"
    );
    log.record(format!(
        "built-ins: {:?}",
        builtins.iter().map(|b| b.name().to_string()).collect::<Vec<_>>()
    ));

    for (set, extensions) in [("all built-ins", builtins.as_slice()), ("none", &[][..])] {
        for role in BUILT_IN_ROLES {
            for (tier, mode) in TIERS {
                let snapshot = assemble_for(role, mode, json!({}), extensions, &ah_lib)
                    .unwrap_or_else(|error| panic!("{set}/{role}/{tier}: {error:#}"));
                let base = ah_lib
                    .load_path(if tier == "full" {
                        "AH-full-system-prompt.md"
                    } else {
                        "AH-lite-system-prompt.md"
                    })
                    .expect("the base prompt ships");
                assert!(
                    snapshot.system_text.starts_with(base.trim_end()),
                    "{set}/{role}/{tier}: the system text does not start with the base prompt"
                );
                assert_eq!(
                    snapshot.base_reference,
                    format!("ah-lib://AH-{tier}-system-prompt.md")
                );
                // The milestone closure gate: completion through `ah milestone
                // complete`, and `:status:` never hand-edited.
                let base_section = &snapshot.system_text[..base.trim_end().len()];
                assert!(
                    base_section.contains("ah milestone complete"),
                    "{role}/{tier}"
                );
                assert!(base_section.contains(":status:"), "{role}/{tier}");
                let role_prompt = ah_lib.role_prompt(role, tier).expect("role prompt");
                let heading = role_prompt.lines().next().expect("heading");
                let role_at = snapshot.system_text.find(heading).expect("role prompt present");
                assert!(
                    role_at >= base.trim_end().len(),
                    "{role}/{tier}: role follows base"
                );
            }
        }
    }

    // A role prompt configured through `prompts.lite-prompt` still FOLLOWS the
    // base; it replaces only the built-in role prompt.
    let custom = temp.path().join("house-style-lite.md");
    fs::write(
        &custom,
        "# House style (EP2-CUSTOM-ROLE)\n\nFollow the house style.\n",
    )
    .expect("custom role prompt");
    let config = json!({ "prompts": { "lite-prompt": custom.to_string_lossy() } });
    let snapshot =
        assemble_for("reviewer", "lite", config, &[], &ah_lib).expect("a custom role prompt");
    let base = ah_lib.load_path("AH-lite-system-prompt.md").expect("lite base");
    assert!(snapshot.system_text.starts_with(base.trim_end()));
    assert!(snapshot.system_text.contains("EP2-CUSTOM-ROLE"));
    let builtin_reviewer = ah_lib.role_prompt("reviewer", "lite").expect("reviewer");
    assert!(
        !snapshot.system_text.contains(builtin_reviewer.lines().next().expect("heading")),
        "the configured role prompt replaces the built-in role prompt"
    );
    assert_eq!(snapshot.role_reference, custom.to_string_lossy());

    // The launch refusals, through the real `ah` binary. Control first: the
    // same launch with the default base passes assembly.
    let fixture = LaunchFixture::new();
    fixture.write_user("");
    let (ok, stderr) = fixture.launch(&mut log, "reviewer");
    assert!(!ok && stderr.contains(PAST_ASSEMBLY), "control: {stderr}");

    let missing = fixture.home.join("no-such-base.md");
    fixture.write_user(&format!(
        "[prompts]\nbase-lite-prompt = {}\n",
        toml_string(&missing)
    ));
    let (ok, stderr) = fixture.launch(&mut log, "reviewer");
    assert!(!ok, "a missing base prompt refuses the launch");
    assert!(
        stderr.contains("prompts.base-lite-prompt"),
        "names the key: {stderr}"
    );
    assert!(stderr.contains("missing"), "says it is missing: {stderr}");
    assert!(
        !stderr.contains(PAST_ASSEMBLY),
        "refused at assembly: {stderr}"
    );

    let empty = fixture.home.join("empty-base.md");
    fs::write(&empty, "  \n\n").expect("empty base");
    fixture.write_user(&format!(
        "[prompts]\nbase-lite-prompt = {}\n",
        toml_string(&empty)
    ));
    let (ok, stderr) = fixture.launch(&mut log, "reviewer");
    assert!(!ok, "an empty base prompt refuses the launch");
    assert!(
        stderr.contains("prompts.base-lite-prompt") && stderr.contains("empty"),
        "{stderr}"
    );
    assert!(
        !stderr.contains(PAST_ASSEMBLY),
        "refused at assembly: {stderr}"
    );
}

/// Plugin Framework X10 (`specs/Configuration.md` §"Repository discovery"):
/// `ah agent start --role` resolves the role from the repository the launch is
/// in — the nearest version-control root above `--cwd`, the same repository its
/// policy-floor gate reads — not from `--cwd` taken literally. A role defined
/// only in the repository's `.agents/config.toml` is known to a launch from a
/// subdirectory, both where a local launch assembles the prompt and where a
/// remote (`--server`) launch checks the role before dispatch; an unknown role
/// is still refused at both. Before, a subdirectory launch read
/// `<subdirectory>/.agents/config.toml`, which does not exist, and refused the
/// repository's role as unknown.
///
/// @tag ah-cli
/// @tag integration
#[test]
#[serial_test::parallel(env)]
fn e2e_role_prompt_resolves_from_the_repository_of_a_subdirectory_launch() {
    let mut log =
        TestLog::new("e2e_role_prompt_resolves_from_the_repository_of_a_subdirectory_launch");
    let fixture = LaunchFixture::new();
    fixture.write_user("");
    fs::create_dir_all(fixture.repo.join(".git")).expect("the repository's .git");
    let sub = fixture.repo.join("sub").join("dir");
    fs::create_dir_all(&sub).expect("a subdirectory");
    let custom = fixture.repo.join("house-lite.md");
    fs::write(
        &custom,
        "# House role (X10-REPO-ROLE)\n\nFollow the house style.\n",
    )
    .expect("the role prompt");
    fs::write(
        fixture.repo.join(".agents").join("config.toml"),
        format!(
            "[prompts.roles.house]\nlite-prompt = {}\n",
            toml_string(&custom)
        ),
    )
    .expect("the repository configuration");
    let remote = ["--server", "http://127.0.0.1:9"];

    let (ok, stderr) = fixture.launch_from(&mut log, "house", &sub, &[]);
    assert!(
        !ok && stderr.contains(PAST_ASSEMBLY),
        "a local launch from {} assembles the repository's role: {stderr}",
        sub.display()
    );
    let (ok, stderr) = fixture.launch_from(&mut log, "house", &sub, &remote);
    assert!(!ok, "the remote launch has no server to reach: {stderr}");
    assert!(
        !stderr.contains("unknown --role"),
        "a remote launch from {} knows the repository's role: {stderr}",
        sub.display()
    );

    for extra in [&[][..], &remote[..]] {
        let (ok, stderr) = fixture.launch_from(&mut log, "nonesuch", &sub, extra);
        assert!(
            !ok && stderr.contains("unknown --role 'nonesuch'"),
            "an unknown role is refused ({extra:?}): {stderr}"
        );
    }
}

/// A missing fragment file, a failing prompt program and an unresolved option
/// each fail assembly before launch, through the real `ah` binary over an
/// Extension store and scoped TOML, each naming what failed. A control launch
/// with the same Extensions intact passes assembly. A fragment naming an admin
/// `ah-db://` virtual file refuses when no local database holds the file and
/// when the launch is configured to use a remote server (whose files a local
/// launch cannot read), and passes assembly once the local deployment's
/// database holds it.
///
/// @tag ah-cli
/// @tag enabled-practices
/// @tag integration
#[cfg(unix)]
#[test]
#[serial_test::parallel(env)]
fn e2e_practices_prompt_assembly_refuses_missing_assets() {
    let mut log = TestLog::new("e2e_practices_prompt_assembly_refuses_missing_assets");
    let enable = "[extensions.branch-rules]\nenabled = true\n\n\
                  [extensions.computed-guidance]\nenabled = true\n";

    // Control: both fixture practices installed and enabled; assembly passes.
    let control = LaunchFixture::new();
    control.install_fixture("branch-rules");
    control.install_fixture("computed-guidance");
    control.write_user(enable);
    let (ok, stderr) = control.launch(&mut log, "reviewer");
    assert!(
        !ok && stderr.contains(PAST_ASSEMBLY),
        "control passes assembly: {stderr}"
    );

    // A missing fragment file.
    let missing = LaunchFixture::new();
    let installed = missing.install_fixture("branch-rules");
    missing.install_fixture("computed-guidance");
    fs::remove_file(installed.join("prompts/base-rules.md")).expect("remove the fragment");
    missing.write_user(enable);
    let (ok, stderr) = missing.launch(&mut log, "reviewer");
    assert!(!ok, "a missing fragment file refuses the launch");
    assert!(
        stderr.contains("prompts/base-rules.md"),
        "names the file: {stderr}"
    );
    assert!(
        !stderr.contains(PAST_ASSEMBLY),
        "refused before launch: {stderr}"
    );

    // A failing prompt program.
    let failing = LaunchFixture::new();
    failing.install_fixture("branch-rules");
    let program = failing.install_fixture("computed-guidance").join("prompts/computed.sh");
    fs::write(
        &program,
        "#!/bin/sh\necho 'EP2 fixture program failure' >&2\nexit 3\n",
    )
    .expect("failing program");
    set_executable(&program);
    record_as_signed(&failing.store().join("computed-guidance"));
    failing.write_user(enable);
    let (ok, stderr) = failing.launch(&mut log, "reviewer");
    assert!(!ok, "a failing prompt program refuses the launch");
    assert!(
        stderr.contains("EP2 fixture program failure"),
        "carries its stderr: {stderr}"
    );
    assert!(stderr.contains("computed"), "names the fragment: {stderr}");
    assert!(
        !stderr.contains(PAST_ASSEMBLY),
        "refused before launch: {stderr}"
    );

    // An unresolved option: the fragment names an option with no value.
    let unresolved = LaunchFixture::new();
    let dir = unresolved.store().join("needs-option");
    fs::create_dir_all(dir.join("prompts")).expect("dirs");
    fs::write(
        dir.join("extension.toml"),
        "name = \"needs-option\"\nversion = \"1.0.0\"\ndescription = \"EP2 fixture\"\n\n\
         [[options]]\nkey = \"reviewer-name\"\ntype = \"string\"\n\n\
         [[prompt_fragments]]\nid = \"greeting\"\ntarget = \"role\"\npath = \"prompts/greeting.md\"\n",
    )
    .expect("manifest");
    fs::write(
        dir.join("prompts/greeting.md"),
        "Ask ${options.reviewer-name} for approval.\n",
    )
    .expect("fragment");
    unresolved.write_user("[extensions.needs-option]\nenabled = true\n");
    let (ok, stderr) = unresolved.launch(&mut log, "reviewer");
    assert!(!ok, "an unresolved option refuses the launch");
    assert!(
        stderr.contains("reviewer-name"),
        "names the option: {stderr}"
    );
    assert!(stderr.contains("unresolved option"), "says why: {stderr}");
    assert!(
        !stderr.contains(PAST_ASSEMBLY),
        "refused before launch: {stderr}"
    );
    // …and the same Extension with the option set passes.
    unresolved.write_user(
        "[extensions.needs-option]\nenabled = true\n\n\
         [extensions.needs-option.options]\nreviewer-name = \"Ada\"\n",
    );
    let (ok, stderr) = unresolved.launch(&mut log, "reviewer");
    assert!(
        !ok && stderr.contains(PAST_ASSEMBLY),
        "the option resolved: {stderr}"
    );

    // An admin `ah-db://` virtual-file fragment. A local launch with no server
    // configured reads it from this machine's database (the local deployment's,
    // tenant zero); one configured to use a remote server cannot read that
    // server's files and refuses naming the route that resolves them. (The
    // server-side resolution and the delivered text are cells of
    // `tests/e2e-tests/loop-modes/tests/enabled_practices_ep2.rs`.)
    let virtual_file = LaunchFixture::new();
    let dir = virtual_file.store().join("org-guidance");
    fs::create_dir_all(&dir).expect("dirs");
    fs::write(
        dir.join("extension.toml"),
        "name = \"org-guidance\"\nversion = \"1.0.0\"\ndescription = \"EP2 fixture\"\n\n\
         [[prompt_fragments]]\nid = \"org\"\ntarget = \"role\"\n\
         path = \"ah-db://$org/prompts/guidance.md\"\n",
    )
    .expect("manifest");
    virtual_file.write_user("[extensions.org-guidance]\nenabled = true\n");
    // No local database holds the file: a missing virtual file refuses.
    let (ok, stderr) = virtual_file.launch(&mut log, "reviewer");
    assert!(!ok, "a missing virtual file refuses a local launch");
    assert!(
        stderr.contains("ah-db://$org/prompts/guidance.md") && stderr.contains("does not exist"),
        "names the missing virtual file: {stderr}"
    );
    assert!(
        !stderr.contains(PAST_ASSEMBLY),
        "refused before launch: {stderr}"
    );
    // The local deployment's database holds it: assembly reads it.
    tokio::runtime::Runtime::new().expect("a runtime").block_on(async {
        let db = ah_local_db::Database::open_sqlite_path(
            &virtual_file.home.join("daemon.sqlite"),
            &Default::default(),
        )
        .await
        .expect("create the local database");
        ah_local_db::ConfigFilesStore::new(db.pool())
            .upsert_file(
                ah_local_db::DEFAULT_TENANT_ID,
                &ah_local_db::NewConfigFile {
                    scope: ah_local_db::FileScope::Org,
                    scope_key: String::new(),
                    name: "prompts/guidance.md".to_string(),
                    content: "## Org guidance\n\nCite the org policy.\n".to_string(),
                    content_type: None,
                    updated_by: Some("admin".to_string()),
                },
            )
            .await
            .expect("write the org virtual file");
    });
    let (ok, stderr) = virtual_file.launch(&mut log, "reviewer");
    assert!(
        !ok && stderr.contains(PAST_ASSEMBLY),
        "the local virtual file was read and assembled: {stderr}"
    );
    // A launch configured to use a remote server cannot read its files.
    let (ok, stderr) = virtual_file.launch_with_env(
        &mut log,
        "reviewer",
        &[("AH_REMOTE_SERVER", "http://127.0.0.1:9")],
    );
    assert!(
        !ok,
        "a remote server's ah-db:// fragment refuses a local launch"
    );
    assert!(
        stderr.contains("ah-db://$org/prompts/guidance.md") && stderr.contains("--server"),
        "names the virtual file and the route that resolves it: {stderr}"
    );
    assert!(
        !stderr.contains(PAST_ASSEMBLY),
        "refused before launch: {stderr}"
    );
}
