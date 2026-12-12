// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Security: an agent starts from a **cleared** environment plus the
//! documented base allowlist (`ah_agents::launch_env`,
//! `specs/Shared-Agent-Configuration/Session-Settings.md` § Inherited
//! environment), never from the whole environment of the process that
//! launched it.
//!
//! The launch-environment allowlist used to filter only what configuration
//! sets. Whatever the operator's shell (or the daemon an `ah` command
//! auto-started) exported — a GitHub token, cloud credentials, an SSH agent
//! socket, a loader preload — still reached every agent, and Codex then handed
//! all of it to every command the model ran (`shell_environment_policy`
//! `inherit = "all"`). Each test here exports those variables in the parent,
//! launches a stub agent binary that records the environment it received, and
//! checks that they did not arrive while `PATH`, `HOME`, `TERM`, `LANG` and the
//! agent's own credential still do. The parent's preload names, besides a
//! foreign library, a file with the command-trace shim's own name in a
//! directory Agent Harbor never resolves (on Linux a real library, loaded
//! into the launching process as the parent's preload would load it), and
//! the parent sets the loader's and GTK's module paths: none of them may
//! reach the agent either.

use ah_agents::fake_agent_cli::{FakeAgentCli, FakeAppendLog, FakeLogValue};
use ah_agents::{AgentExecutor, AgentLaunchConfig, claude::ClaudeAgent, codex::CodexAgent};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// Variables the parent exports for its own purposes that no agent may
/// inherit: a forge token, a cloud secret, an SSH agent socket, a loader
/// preload that is not Agent Harbor's own (its value is set per test by
/// [`ParentEnvironment`], to files it creates), and the search paths that
/// make a program load a library or a GTK module.
const LEAKS: [(&str, &str); 6] = [
    ("GH_TOKEN", "ghp_launch_env_leak_probe"),
    ("AWS_SECRET_ACCESS_KEY", "aws-launch-env-leak-probe"),
    ("SSH_AUTH_SOCK", "/tmp/ah-launch-env-leak-probe/agent.sock"),
    ("LD_PRELOAD", "set by ParentEnvironment"),
    ("LD_LIBRARY_PATH", "/tmp/ah-launch-env-leak-probe/lib"),
    ("GTK_MODULES", "ah-launch-env-leak-probe"),
];

/// The controls: what every agent still receives from the parent.
const TERM_VALUE: &str = "screen-256color";
const LANG_VALUE: &str = "C.UTF-8";

/// Agent Harbor's own state the parent hands a launch, which looks like what
/// the clear removes and must still arrive: a Manager session's server
/// credential (`specs/Manager-Agent.md`, a server secret to `ah_proc_contain`)
/// and the AgentHarborFS branch the interpose shim binds a process to.
const KEPT: [(&str, &str); 2] = [
    ("AH_JWT", "launch-env-manager-jwt"),
    ("AGENTHARBORFS_BRANCH_ID", "launch-env-branch"),
];

/// The label the stub writes first in every invocation block of its log, so
/// the blocks of several invocations (a version probe, then the launch) can
/// be told apart.
const ARGV_LABEL: &str = "argv";

struct EnvVarGuard {
    name: &'static str,
    previous: Option<OsString>,
}

impl EnvVarGuard {
    fn set(name: &'static str, value: impl AsRef<OsStr>) -> Self {
        let previous = std::env::var_os(name);
        std::env::set_var(name, value);
        Self { name, previous }
    }

    fn remove(name: &'static str) -> Self {
        let previous = std::env::var_os(name);
        std::env::remove_var(name);
        Self { name, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var(self.name, value),
            None => std::env::remove_var(self.name),
        }
    }
}

/// The parent environment every test launches from: the leaks, the controls
/// that have fixed values, and `home` as the home directory.
struct ParentEnvironment {
    _guards: Vec<EnvVarGuard>,
    /// A library with the command-trace shim's file name, in a directory of
    /// its own that Agent Harbor never resolves a shim in: the parent's
    /// preload names it (with a foreign library), and it must not reach the
    /// agent although its name is the shim's and, on Linux, this process has
    /// it loaded ([`load_impostor`]).
    impostor: PathBuf,
    _preload_dir: TempDir,
}

impl ParentEnvironment {
    fn new(home: &Path, own_credentials: &[(&'static str, &'static str)]) -> Self {
        let preload_dir = TempDir::new().expect("create preload probe directory");
        let foreign = preload_dir.path().join("libprobe.so");
        let impostor = preload_dir.path().join(format!(
            "lib{}.so",
            ah_command_trace_proto::shim_artifact::SHIM_LIB_NAME
        ));
        std::fs::write(&foreign, b"").expect("create preload probe library");
        #[cfg(target_os = "linux")]
        load_impostor(&impostor);
        #[cfg(not(target_os = "linux"))]
        std::fs::write(&impostor, b"").expect("create preload probe library");
        let preload = format!("{}:{}", foreign.display(), impostor.display());
        let mut guards: Vec<EnvVarGuard> = LEAKS
            .iter()
            .map(|(name, value)| {
                if *name == "LD_PRELOAD" {
                    EnvVarGuard::set(name, &preload)
                } else {
                    EnvVarGuard::set(name, value)
                }
            })
            .collect();
        guards.extend(KEPT.iter().map(|(name, value)| EnvVarGuard::set(name, value)));
        guards.push(EnvVarGuard::set("TERM", TERM_VALUE));
        guards.push(EnvVarGuard::set("LANG", LANG_VALUE));
        guards.push(EnvVarGuard::set("HOME", home));
        #[cfg(windows)]
        guards.push(EnvVarGuard::set("USERPROFILE", home));
        // Every credential an agent here could read starts unset, so the one
        // a test exports is the only one there is.
        for name in [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_API_KEY_FILE",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "OPENAI_API_KEY",
            "OPENAI_API_KEY_FILE",
            "CODEX_API_KEY",
            "CODEX_HOME",
        ] {
            guards.push(EnvVarGuard::remove(name));
        }
        for (name, value) in own_credentials {
            guards.push(EnvVarGuard::set(name, value));
        }
        Self {
            _guards: guards,
            impostor,
            _preload_dir: preload_dir,
        }
    }
}

/// Make `impostor` a copy of a shared library this process has loaded
/// already (`libgcc_s` or `libm`, which hold no state a second copy could
/// upset) and load it with its symbols kept local, never to unload it: the
/// library the parent's preload names is then one of the images this process
/// has loaded, as a preload would make it. A launch that trusted what the
/// launching process has loaded would keep it. Linux only: dyld serves the
/// system libraries from its shared cache, where there is no file to copy.
#[cfg(target_os = "linux")]
fn load_impostor(impostor: &Path) {
    use std::os::unix::ffi::OsStrExt as _;
    let loaded = ah_command_trace_proto::shim_artifact::loaded_image_paths();
    let library_named = |prefix: &str| {
        loaded.iter().find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(prefix))
        })
    };
    let source = library_named("libgcc_s.so")
        .or_else(|| library_named("libm.so"))
        .unwrap_or_else(|| panic!("no libgcc_s or libm among the loaded images {loaded:?}"));
    std::fs::copy(source, impostor).expect("copy a loaded library");
    let path = std::ffi::CString::new(impostor.as_os_str().as_bytes()).expect("a C path");
    // SAFETY: `path` is a NUL-terminated path to a copy of a library this
    // process already runs; it is loaded with its symbols kept local, so it
    // interposes nothing, and the handle is never closed.
    let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    assert!(
        !handle.is_null(),
        "dlopen {} (a copy of {})",
        impostor.display(),
        source.display()
    );
    assert!(
        ah_command_trace_proto::shim_artifact::loaded_image_paths()
            .iter()
            .any(|path| path == impostor),
        "the impostor is not among the loaded images"
    );
}

struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-agents/launch-env-inheritance");
        std::fs::create_dir_all(&directory).expect("create launch-env test log directory");
        let path = directory.join(format!(
            "{test_name}-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .expect("create unique launch-env test log");
        writeln!(file, "test={test_name}").expect("initialize launch-env test log");
        Self { path }
    }

    fn record(&self, label: &str, value: impl std::fmt::Debug) {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.path)
            .expect("open launch-env test log");
        writeln!(file, "{label}={value:?}").expect("write launch-env test log");
    }

    /// The environment the stub recorded on its LAST invocation: the launch
    /// itself, after any probe a launcher ran first.
    fn last_invocation(&self) -> BTreeMap<String, String> {
        let text = std::fs::read_to_string(&self.path).expect("read launch-env test log");
        let mut block = BTreeMap::new();
        for line in text.lines() {
            let Some((label, value)) = line.split_once(": ") else {
                continue;
            };
            if label == ARGV_LABEL {
                block.clear();
            }
            block.insert(label.to_string(), value.to_string());
        }
        block
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let bytes = std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({bytes} bytes)",
                self.path.display()
            );
        }
    }
}

/// Install a stub agent named `name` that appends its argv and the variables
/// in `recorded` to the test log on every invocation.
fn install_stub(directory: &Path, name: &str, recorded: &[&str], log: &TestLog) -> PathBuf {
    let mut lines = vec![(ARGV_LABEL.to_string(), FakeLogValue::Argv)];
    lines.extend(recorded.iter().map(|variable| {
        (
            (*variable).to_string(),
            FakeLogValue::Env((*variable).to_string()),
        )
    }));
    ah_agents::fake_agent_cli::install(
        Path::new(env!("CARGO_BIN_EXE_fake_agent_cli")),
        directory,
        name,
        &FakeAgentCli {
            append_log: Some(FakeAppendLog {
                path: log.path.clone(),
                lines,
            }),
            ..FakeAgentCli::default()
        },
    )
    .expect("install stub agent executable")
}

/// Whether a preload entry is Agent Harbor's command-trace shim, by its file
/// name (`ah_command_trace_proto::shim_artifact`).
fn is_command_trace_shim(entry: &str) -> bool {
    let file = entry.rsplit(['/', '\\']).next().unwrap_or(entry);
    ah_command_trace_proto::shim_artifact::is_shim_file_name(file)
}

/// What every launch must deliver and withhold, whatever the agent.
fn assert_cleared_environment(
    received: &BTreeMap<String, String>,
    parent: &ParentEnvironment,
    home: &Path,
    parent_path: &str,
    own_credential: (&str, &str),
) {
    let impostor = std::fs::canonicalize(&parent.impostor).expect("the impostor exists");
    let is_impostor = |entry: &str| {
        Path::new(entry) == parent.impostor
            || std::fs::canonicalize(entry).is_ok_and(|file| file == impostor)
    };
    for (name, value) in LEAKS {
        let got = received.get(name).map(String::as_str).unwrap_or_default();
        // A preload may come back as Agent Harbor's own command-trace shim
        // when the test runs under it (the shim re-injects itself into the
        // programs it sees started); nothing else may, least of all the
        // parent's library that only borrows the shim's name. Split as ld.so
        // splits it, at colons and spaces.
        let foreign = if name == "LD_PRELOAD" {
            got.split([':', ' ']).any(|entry| {
                !entry.is_empty() && (is_impostor(entry) || !is_command_trace_shim(entry))
            })
        } else {
            !got.is_empty()
        };
        assert!(
            !foreign,
            "the parent's {name} reached the agent ({got:?}); exported value {value:?}"
        );
    }
    for (name, value) in KEPT {
        assert_eq!(
            received.get(name).map(String::as_str),
            Some(value),
            "the parent's {name}"
        );
    }
    let path = received.get("PATH").map(String::as_str).unwrap_or_default();
    assert!(
        !parent_path.is_empty() && path.contains(parent_path),
        "the agent's PATH {path:?} does not carry the parent's {parent_path:?}"
    );
    assert_eq!(
        received.get("HOME").map(String::as_str),
        Some(home.to_string_lossy().as_ref()),
        "HOME"
    );
    assert_eq!(
        received.get("TERM").map(String::as_str),
        Some(TERM_VALUE),
        "TERM"
    );
    assert_eq!(
        received.get("LANG").map(String::as_str),
        Some(LANG_VALUE),
        "LANG"
    );
    let (credential, value) = own_credential;
    assert_eq!(
        received.get(credential).map(String::as_str),
        Some(value),
        "the agent's own credential {credential}"
    );
}

/// The variables each stub records: the leaks, the controls and the agent's
/// own credential.
fn recorded_variables(own_credential: &'static str) -> Vec<&'static str> {
    let mut recorded: Vec<&'static str> =
        LEAKS.iter().chain(&KEPT).map(|(name, _)| *name).collect();
    recorded.extend(["PATH", "HOME", "TERM", "LANG", own_credential]);
    recorded
}

/// Claude Code, launched with its own exported key, receives that key and the
/// controls, and none of the parent's other secrets or its preload.
#[tokio::test]
#[serial_test::serial(env)]
async fn claude_starts_from_a_cleared_environment() {
    let log = TestLog::new("claude-starts-from-a-cleared-environment");
    let home = TempDir::new().expect("create temporary home");
    let work = TempDir::new().expect("create temporary working directory");
    let binary_dir = TempDir::new().expect("create stub directory");
    let own = ("ANTHROPIC_API_KEY", "sk-ant-launch-env-own-key");
    let binary = install_stub(
        binary_dir.path(),
        "claude",
        &recorded_variables(own.0),
        &log,
    );

    let parent_path = std::env::var("PATH").unwrap_or_default();
    let parent = ParentEnvironment::new(home.path(), &[own]);
    let _binary = EnvVarGuard::set("AH_CLAUDE_BINARY", &binary);

    let config = AgentLaunchConfig::new(home.path())
        .working_dir(work.path())
        .prompt("launch environment probe")
        .copy_credentials(false)
        .unrestricted(false);
    let child = ClaudeAgent::new().launch(config).await.expect("launch stub Claude");
    let output = child.wait_with_output().await.expect("wait for stub Claude");
    log.record("child_status", output.status);
    log.record("child_stderr", String::from_utf8_lossy(&output.stderr));

    let received = log.last_invocation();
    assert_cleared_environment(&received, &parent, home.path(), &parent_path, own);
    assert!(
        output.status.success(),
        "stub Claude must exit successfully"
    );
}

/// Codex, launched with its own exported key, receives that key and the
/// controls, and none of the parent's other secrets or its preload.
#[tokio::test]
#[serial_test::serial(env)]
async fn codex_starts_from_a_cleared_environment() {
    let log = TestLog::new("codex-starts-from-a-cleared-environment");
    let home = TempDir::new().expect("create temporary home");
    let work = TempDir::new().expect("create temporary working directory");
    let binary_dir = TempDir::new().expect("create stub directory");
    let own = ("OPENAI_API_KEY", "sk-launch-env-own-openai-key");
    let binary = install_stub(binary_dir.path(), "codex", &recorded_variables(own.0), &log);

    let parent_path = std::env::var("PATH").unwrap_or_default();
    let parent = ParentEnvironment::new(home.path(), &[own]);
    let _binary = EnvVarGuard::set("AH_CODEX_BINARY", &binary);

    let config = AgentLaunchConfig::new(home.path())
        .working_dir(work.path())
        .prompt("launch environment probe")
        .copy_credentials(false)
        .interactive(false);
    let child = CodexAgent::new().launch(config).await.expect("launch stub Codex");
    let output = child.wait_with_output().await.expect("wait for stub Codex");
    log.record("child_status", output.status);
    log.record("child_stderr", String::from_utf8_lossy(&output.stderr));

    let received = log.last_invocation();
    assert_cleared_environment(&received, &parent, home.path(), &parent_path, own);
    assert!(output.status.success(), "stub Codex must exit successfully");
}

/// Codex's `shell_environment_policy` as its `-c` overrides leave it, with
/// Codex's own defaults for every key no override sets
/// (<https://github.com/openai/codex/blob/main/codex-rs/protocol/src/config_types.rs>,
/// `ShellEnvironmentPolicy`, read at main `3ce49efb`, 2026-12-10).
#[derive(Debug)]
struct ToolPolicy {
    inherit: String,
    ignore_default_excludes: bool,
    exclude: Vec<String>,
    set: BTreeMap<String, String>,
    include_only: Vec<String>,
}

impl Default for ToolPolicy {
    fn default() -> Self {
        Self {
            inherit: "all".to_string(),
            ignore_default_excludes: true,
            exclude: Vec::new(),
            set: BTreeMap::new(),
            include_only: Vec::new(),
        }
    }
}

fn string_list(value: &toml::Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| items.iter().filter_map(|item| item.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

impl ToolPolicy {
    /// Apply every `-c`/`--config` override of `args` that writes the policy,
    /// in order, as Codex does: the value is TOML, or a bare string when it
    /// does not parse. A later write of a key replaces an earlier one
    /// (`codex-rs/common/src/config_override.rs`, `apply_toml_override`).
    fn from_args(args: &[String]) -> Self {
        let mut policy = Self::default();
        let mut index = 0;
        while index < args.len() {
            let arg = args[index].as_str();
            if matches!(arg, "-c" | "--config") {
                if let Some(value) = args.get(index + 1) {
                    policy.apply_override(value);
                }
                index += 2;
                continue;
            }
            if let Some(value) = arg.strip_prefix("--config=") {
                policy.apply_override(value);
            } else if let Some(value) = arg.strip_prefix("-c").filter(|value| !value.is_empty()) {
                policy.apply_override(value);
            }
            index += 1;
        }
        policy
    }

    fn apply_override(&mut self, text: &str) {
        let Some((path, raw)) = text.split_once('=') else {
            return;
        };
        let path: Vec<&str> =
            path.trim().split('.').map(|segment| segment.trim().trim_matches('"')).collect();
        if path.first() != Some(&"shell_environment_policy") {
            return;
        }
        let value = toml::from_str::<toml::Table>(&format!("value = {raw}"))
            .ok()
            .and_then(|mut table| table.remove("value"))
            .unwrap_or_else(|| toml::Value::String(raw.trim().to_string()));
        match &path[1..] {
            // A write of the whole table replaces it: every key it does not
            // name is back at Codex's default.
            [] => {
                *self = Self::default();
                if let Some(table) = value.as_table() {
                    for (key, inner) in table {
                        self.apply_key(key, inner);
                    }
                }
            }
            [key] => self.apply_key(key, &value),
            ["set", name] => {
                self.set.insert(
                    (*name).to_string(),
                    value.as_str().unwrap_or_default().to_string(),
                );
            }
            _ => {}
        }
    }

    fn apply_key(&mut self, key: &str, value: &toml::Value) {
        match key {
            "inherit" => self.inherit = value.as_str().unwrap_or_default().to_string(),
            "ignore_default_excludes" => {
                self.ignore_default_excludes = value.as_bool().unwrap_or(true);
            }
            "exclude" => self.exclude = string_list(value),
            "include_only" => self.include_only = string_list(value),
            "set" => {
                self.set = value
                    .as_table()
                    .map(|table| {
                        table
                            .iter()
                            .map(|(name, inner)| {
                                (name.clone(), inner.as_str().unwrap_or_default().to_string())
                            })
                            .collect()
                    })
                    .unwrap_or_default();
            }
            _ => {}
        }
    }

    /// The environment Codex gives a command the model runs when its own
    /// environment is `vars`: Codex's derivation, step by step
    /// (`codex-rs/protocol/src/shell_environment.rs`, same revision).
    fn tool_environment(&self, vars: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        const UNIX_CORE: [&str; 11] = [
            "PATH", "SHELL", "TMPDIR", "TEMP", "TMP", "HOME", "LANG", "LC_ALL", "LC_CTYPE",
            "LOGNAME", "USER",
        ];
        let mut env: BTreeMap<String, String> = match self.inherit.as_str() {
            "all" => vars.clone(),
            "none" => BTreeMap::new(),
            "core" => vars
                .iter()
                .filter(|(name, _)| UNIX_CORE.iter().any(|core| core.eq_ignore_ascii_case(name)))
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect(),
            other => panic!("Codex has no `inherit = {other:?}`"),
        };
        let matches_any = |name: &str, patterns: &[String]| {
            patterns.iter().any(|pattern| wildmatch(pattern, name))
        };
        if !self.ignore_default_excludes {
            let defaults = [
                "*KEY*".to_string(),
                "*SECRET*".to_string(),
                "*TOKEN*".to_string(),
            ];
            env.retain(|name, _| !matches_any(name, &defaults));
        }
        env.retain(|name, _| !matches_any(name, &self.exclude));
        for (name, value) in &self.set {
            env.insert(name.clone(), value.clone());
        }
        if !self.include_only.is_empty() {
            env.retain(|name, _| matches_any(name, &self.include_only));
        }
        env
    }
}

/// Codex's glob (`*` any run, `?` any one character), compared without case,
/// which can only let MORE names through than Codex does: an absence asserted
/// under it holds for Codex too.
fn wildmatch(pattern: &str, name: &str) -> bool {
    fn go(pattern: &[char], name: &[char]) -> bool {
        match pattern.split_first() {
            None => name.is_empty(),
            Some(('*', rest)) => (0..=name.len()).any(|skip| go(rest, &name[skip..])),
            Some(('?', rest)) => !name.is_empty() && go(rest, &name[1..]),
            Some((head, rest)) => name
                .split_first()
                .is_some_and(|(first, tail)| first.eq_ignore_ascii_case(head) && go(rest, tail)),
        }
    }
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    go(&pattern, &name)
}

/// The environment a prepared command's child starts with: the parent's, with
/// the command's own sets and removals applied, exactly as `spawn` builds it.
fn effective_environment(command: &tokio::process::Command) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = std::env::vars().collect();
    for (name, value) in command.as_std().get_envs() {
        let name = name.to_string_lossy().into_owned();
        match value {
            Some(value) => {
                env.insert(name, value.to_string_lossy().into_owned());
            }
            None => {
                env.remove(&name);
            }
        }
    }
    env
}

/// The commands the model runs inside Codex no longer inherit everything:
/// Codex's `shell_environment_policy`, as the launch leaves it, keeps the
/// base allowlist (`PATH`, `HOME`, `TERM`, `LANG`) and drops the parent's
/// secrets, its foreign preload, and Codex's own API key, which a command the
/// model was talked into running must not be able to read.
#[tokio::test]
#[serial_test::serial(env)]
async fn codex_tool_commands_do_not_inherit_everything() {
    // The evaluator first, so a red result below is the policy's, not the
    // model's.
    assert_the_policy_evaluator_follows_codex();
    let log = TestLog::new("codex-tool-commands-do-not-inherit-everything");
    let home = TempDir::new().expect("create temporary home");
    let work = TempDir::new().expect("create temporary working directory");
    let _parent = ParentEnvironment::new(
        home.path(),
        &[
            ("OPENAI_API_KEY", "sk-launch-env-own-openai-key"),
            ("CODEX_API_KEY", "sk-launch-env-own-codex-key"),
        ],
    );
    let _binary = EnvVarGuard::set("AH_CODEX_BINARY", "true");

    // What Shared Agent Configuration may add after the launcher's own
    // policy: none; a configured `tool-environment.exclude`, which must
    // extend the launcher's `exclude` and not replace it (fleet-review-1
    // finding 2); consented native overrides that would replace the whole
    // table or widen `include_only`; and one that narrows `include_only`,
    // which must still narrow it.
    const CONFIGURED_EXCLUDED: &str = "AH_LAUNCH_ENV_EXCLUDED_BY_CONFIG";
    const NARROWING: &str = "a narrowing include_only";
    let configurations: [(&str, Vec<String>); 5] = [
        ("no configuration", Vec::new()),
        (
            "a configured exclude",
            vec![
                "-c".to_string(),
                format!("shell_environment_policy.exclude=[\"{CONFIGURED_EXCLUDED}\"]"),
            ],
        ),
        (
            "a whole-table override",
            vec![
                "-c".to_string(),
                "shell_environment_policy={inherit=\"all\"}".to_string(),
            ],
        ),
        (
            "a native include_only",
            vec![
                "-c".to_string(),
                "shell_environment_policy.include_only=[\"*\"]".to_string(),
            ],
        ),
        (
            NARROWING,
            vec![
                "-c".to_string(),
                "shell_environment_policy.include_only=[\"PATH\",\"HOME\"]".to_string(),
            ],
        ),
    ];

    for (label, agent_config_args) in &configurations {
        for interactive in [false, true] {
            let case = format!("{label}, interactive={interactive}");
            let mut config = AgentLaunchConfig::new(home.path())
                .working_dir(work.path())
                .prompt("launch environment probe")
                .copy_credentials(false)
                .interactive(interactive);
            config.agent_config_args = agent_config_args.clone();
            let command = CodexAgent::new().prepare_launch(config).await.expect("prepare Codex");
            let args: Vec<String> = command
                .as_std()
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
            let policy = ToolPolicy::from_args(&args);
            log.record(&format!("{case} args"), &args);
            log.record(&format!("{case} policy"), &policy);

            assert!(
                !(policy.inherit == "all" && policy.include_only.is_empty()),
                "{case}: Codex's tool commands inherit Codex's whole environment: {policy:?}"
            );

            // What Codex itself receives from this launch, and the parent's
            // own environment (what an unfiltered Codex would hold): from
            // neither may a tool command get the secrets or Codex's key. A
            // launch that selects Codex's HTTP-only ChatGPT provider also
            // hands Codex that provider's bearer token in an `AH_` variable,
            // which no tool command may get. The `AH_` name the configured
            // exclude lists would otherwise pass `AH_*`.
            let mut agent_env = effective_environment(&command);
            let mut parent_env: BTreeMap<String, String> = std::env::vars().collect();
            for vars in [&mut agent_env, &mut parent_env] {
                vars.insert(
                    "AH_CODEX_OPENAI_ACCESS_TOKEN".to_string(),
                    "launch-env-chatgpt-token".to_string(),
                );
                vars.insert(CONFIGURED_EXCLUDED.to_string(), "configured".to_string());
            }
            for (source, vars) in [("agent", &agent_env), ("parent", &parent_env)] {
                let tools = policy.tool_environment(vars);
                log.record(&format!("{case} {source} tool env"), &tools);
                for (name, _) in LEAKS {
                    // A preload the launch kept is Agent Harbor's own
                    // injection library, which every tool command must keep
                    // loading; the parent's foreign one never gets that far
                    // (see above).
                    if name == "LD_PRELOAD" && source == "parent" {
                        continue;
                    }
                    assert!(
                        !tools.contains_key(name),
                        "{case}: {name} reaches Codex's tool commands from the {source} \
                         environment"
                    );
                }
                for name in [
                    "OPENAI_API_KEY",
                    "CODEX_API_KEY",
                    "AH_CODEX_OPENAI_ACCESS_TOKEN",
                ] {
                    assert!(
                        !tools.contains_key(name),
                        "{case}: Codex's own {name} reaches its tool commands from the \
                         {source} environment"
                    );
                }
                for name in ["PATH", "HOME"] {
                    assert_eq!(
                        tools.get(name),
                        vars.get(name),
                        "{case}: {name} in Codex's tool commands ({source})"
                    );
                }
                // The rest of the base allowlist arrives too, unless the
                // configuration narrowed the policy to `PATH` and `HOME`.
                for name in ["TERM", "LANG", "AH_JWT", "AGENTHARBORFS_BRANCH_ID"] {
                    if *label == NARROWING {
                        assert!(
                            !tools.contains_key(name),
                            "{case}: {name} reaches Codex's tool commands although the \
                             configured include_only leaves it out ({source})"
                        );
                    } else {
                        assert_eq!(
                            tools.get(name),
                            vars.get(name),
                            "{case}: {name} in Codex's tool commands ({source})"
                        );
                    }
                }
                // The configured exclude still applies; without one the name
                // passes, so its absence above is the exclude's doing.
                let configured_reaches = tools.contains_key(CONFIGURED_EXCLUDED);
                if *label == "a configured exclude" {
                    assert!(
                        !configured_reaches,
                        "{case}: the configured exclude no longer applies ({source})"
                    );
                } else if *label == "no configuration" {
                    assert!(
                        configured_reaches,
                        "{case}: {CONFIGURED_EXCLUDED} is not an `AH_*` name the policy keeps"
                    );
                }
            }
        }
    }
}

/// Every launcher `ah_agents::agent_by_name` builds from a local executable
/// (the roster of `agent_config_sac_m6.rs`, and the ACP launcher, which names
/// its agent's credentials from the ACP command) returns a command that
/// removes the parent's leaks, in both of `ah <agent>`'s launches: Claude
/// Code and Codex are spawned above, and this pins the clear in each other
/// launcher's `prepare_launch`. Copilot keeps `GH_TOKEN`: it is its own
/// credential. The two graphical launchers are not here: `cursor-gui`
/// refuses to prepare a launch without an installed Cursor application
/// (`CursorGuiAgent::locate_app`), and `antigravity` without a discovered
/// Antigravity installation of a tested version and a resolved project
/// (`AntigravityGuiAgent`); their clear is the same call with a desktop
/// session added, which `launch_env`'s unit tests pin.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial(env)]
async fn every_launcher_removes_the_parents_leaks() {
    use std::os::unix::fs::PermissionsExt as _;

    /// `agent_by_name` name, binary override, file name, the version the
    /// stub prints (so a launcher that picks flags by version takes its
    /// usual branch).
    const LAUNCHERS: &[(&str, &str, &str, &str)] = &[
        (
            "claude",
            "AH_CLAUDE_BINARY",
            "claude",
            "2.1.322 (Claude Code)",
        ),
        ("codex", "AH_CODEX_BINARY", "codex", "codex-cli 0.167.1"),
        ("gemini", "AH_GEMINI_BINARY", "gemini", "0.68.0"),
        ("qwen", "AH_QWEN_BINARY", "qwen", "0.21.4"),
        ("copilot", "AH_COPILOT_BINARY", "copilot", "1.0.105"),
        (
            "cursor-cli",
            "AH_CURSOR_BINARY",
            "cursor-agent",
            "2026.11.10-731fb78",
        ),
        ("opencode", "AH_OPENCODE_BINARY", "opencode", "1.19.5"),
        ("goose", "AH_GOOSE_BINARY", "goose", "goose 1.61.1"),
        (
            "grok",
            "AH_GROK_BINARY",
            "grok",
            "grok 1.0.77 (50ca579fa996)",
        ),
        ("amp", "AH_AMP_BINARY", "amp", "0.0.1794369644"),
        ("muse", "AH_MUSE_BINARY", "muse", "muse 1.4.15"),
        ("zcode", "AH_ZCODE_BINARY", "zcode", "0.18.0"),
        ("minimax-code", "AH_MCODE_BINARY", "mcode", "0.7.6"),
        ("agy", "AH_ANTIGRAVITY_BINARY", "agy", "1.5.5"),
        (
            "acp",
            "AH_ACP_AGENT_CMD",
            "my-acp-agent",
            "my-acp-agent 1.0.0",
        ),
    ];

    let log = TestLog::new("every-launcher-removes-the-parents-leaks");
    // In the build's own temporary directory, not under the shared `/tmp`:
    // the ZCode TUI refuses a `.env` search path another user can write.
    let root = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("create temporary root");
    let bin = root.path().join("bin");
    std::fs::create_dir_all(&bin).expect("create stub directory");
    let mut binaries = Vec::new();
    for (_, variable, file, version) in LAUNCHERS {
        let path = bin.join(file);
        std::fs::write(&path, format!("#!/bin/sh\necho '{version}'\nexit 0\n"))
            .expect("write stub");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("make stub executable");
        binaries.push(EnvVarGuard::set(variable, &path));
    }
    // The parent's own home and the isolated session home `ah agent start`
    // launches into, kept apart as in `agent_config_sac_m6.rs`: ZCode and
    // MiniMax Code refuse an endpoint on a launch into the caller's own home.
    let host_home = root.path().join("host-home");
    let home = root.path().join("home");
    let work = root.path().join("work");
    for directory in [&host_home, &home, &work] {
        std::fs::create_dir_all(directory).expect("create test directory");
    }
    let _parent = ParentEnvironment::new(&host_home, &[]);

    let mut failures = Vec::new();
    for (name, ..) in LAUNCHERS {
        for interactive in [true, false] {
            // A configured endpoint and key, as `agent_config_sac_m6.rs`
            // launches this roster: a non-interactive Claude Code launch
            // refuses to start without a credential.
            let mut config = AgentLaunchConfig::new(&home)
                .working_dir(&work)
                .copy_credentials(false)
                .api_server("http://127.0.0.1:9/v1")
                .api_key("sk-launch-env-test")
                .interactive(interactive);
            if !interactive {
                config = config.prompt("launch environment probe");
            }
            let executor = ah_agents::agent_by_name(name).expect("the launcher exists");
            let command = match executor.prepare_launch(config).await {
                Ok(command) => command,
                Err(error) => {
                    failures.push(format!("{name} interactive={interactive}: {error}"));
                    continue;
                }
            };
            let changes: BTreeMap<String, Option<String>> = command
                .as_std()
                .get_envs()
                .map(|(key, value)| {
                    (
                        key.to_string_lossy().into_owned(),
                        value.map(|value| value.to_string_lossy().into_owned()),
                    )
                })
                .collect();
            log.record(&format!("{name} interactive={interactive}"), &changes);
            for (leak, _) in LEAKS {
                if *name == "copilot" && leak == "GH_TOKEN" {
                    continue;
                }
                if changes.get(leak) != Some(&None) {
                    failures.push(format!(
                        "{name} interactive={interactive}: {leak} is not removed ({:?})",
                        changes.get(leak)
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// The policy evaluator itself, against the cases Codex's own tests pin. It
/// is a precondition of [`codex_tool_commands_do_not_inherit_everything`],
/// the only test that uses it, rather than a test of its own: on its own it
/// would pass whatever the launch does.
fn assert_the_policy_evaluator_follows_codex() {
    let vars: BTreeMap<String, String> = [
        ("PATH", "/bin"),
        ("HOME", "/home/a"),
        ("OPENAI_API_KEY", "k"),
        ("GH_TOKEN", "t"),
        ("FOO", "f"),
    ]
    .iter()
    .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
    .collect();
    let names = |policy: &ToolPolicy| -> Vec<String> {
        policy.tool_environment(&vars).into_keys().collect()
    };

    let all = ToolPolicy::from_args(&["-c".into(), "shell_environment_policy.inherit=all".into()]);
    assert_eq!(
        names(&all),
        ["FOO", "GH_TOKEN", "HOME", "OPENAI_API_KEY", "PATH"]
    );

    let excluding = ToolPolicy::from_args(&[
        "-c".into(),
        "shell_environment_policy.ignore_default_excludes=false".into(),
    ]);
    assert_eq!(names(&excluding), ["FOO", "HOME", "PATH"]);

    let only = ToolPolicy::from_args(&[
        "-c".into(),
        "shell_environment_policy.include_only=[\"PATH\",\"H?ME\"]".into(),
        "-c".into(),
        "shell_environment_policy.set.BAR=\"b\"".into(),
    ]);
    assert_eq!(names(&only), ["HOME", "PATH"]);

    let core = ToolPolicy::from_args(&[
        "--config".into(),
        "shell_environment_policy={inherit=\"core\", set={BAR=\"b\"}}".into(),
    ]);
    assert_eq!(names(&core), ["BAR", "HOME", "PATH"]);

    // A later write of a key replaces the earlier one, and a write of the
    // whole table replaces the table, `include_only` included.
    let replaced = ToolPolicy::from_args(&[
        "-c".into(),
        "shell_environment_policy.exclude=[\"FOO\"]".into(),
        "--config=shell_environment_policy.exclude=[\"GH_TOKEN\"]".into(),
    ]);
    assert_eq!(names(&replaced), ["FOO", "HOME", "OPENAI_API_KEY", "PATH"]);
    let table = ToolPolicy::from_args(&[
        "-c".into(),
        "shell_environment_policy.include_only=[\"PATH\"]".into(),
        "-cshell_environment_policy={inherit=\"all\"}".into(),
    ]);
    assert_eq!(
        names(&table),
        ["FOO", "GH_TOKEN", "HOME", "OPENAI_API_KEY", "PATH"]
    );
}
