// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sandbox Profiles SBP-M3 (`milestones/2026-09-29-Sandbox-Profiles.milestones.org`):
//! every launching command reduces its sandbox flags, `AH_SANDBOX_*` and the
//! layered configuration through the same resolver
//! (`specs/CLI/sandbox.md` § Sandbox Profile Selection and Shared Flags), and
//! a child process runs under the spec its parent resolved
//! (`specs/Sandboxing/Sandbox-Spec.md` § Crossing process boundaries). The
//! one difference the spec makes between them is the default: with nothing
//! selected, `ah ssh` / `ah winrm` run unsandboxed and every other command
//! under `local` (decided 2026-12-01), and a launch `ah-core` builds with no
//! sandbox request leaves the choice to the launcher's resolver, so it runs
//! under `local` too.
//!
//! Nothing is mocked. Every command is the real `ah` binary, run in a
//! temporary `HOME`/`AH_HOME` with a real user configuration file and a real
//! repository `.agents/config.toml`. The one stand-in is the agent of the
//! child-process test: a shell script named `claude` (`AH_CLAUDE_BINARY`) that
//! records the cgroup limits it runs under, because the property under test is
//! the sandbox Agent Harbor builds around an agent, not what a real agent does
//! inside it. The parent's launch command is built by `ah-core`'s
//! `AgentExecutor::get_agent_command_with_options`, the function the local task
//! manager calls for every `ah task create` agent, so the hand-over tested is
//! the production one.
//!
//! Each test writes its full output to a log under
//! `target/test-logs/sandbox_selection_parity/`, whose path is printed on
//! failure.

use ah_domain_types::sandbox::SandboxSpec;
use ah_process_output::ReliableOutput as _;
use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const AH: &str = env!("CARGO_BIN_EXE_ah");

/// A per-test log, whose path is printed when the test fails.
struct Log {
    path: PathBuf,
    file: std::fs::File,
}

impl Log {
    fn new(test: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/sandbox_selection_parity");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn note(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

impl Drop for Log {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            // The failure pointer the test-writing guidelines ask for.
            #[allow(clippy::disallowed_methods)]
            {
                eprintln!("test log: {} ({size} bytes)", self.path.display());
            }
        }
    }
}

/// A scratch `HOME` with an `AH_HOME` (whose `config.toml` is the user layer)
/// and a git repository (whose `.agents/config.toml` is the repo layer).
struct Scratch {
    _dir: tempfile::TempDir,
    home: PathBuf,
    ah_home: PathBuf,
    repo: PathBuf,
}

impl Scratch {
    fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("ah-sbp-parity-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("scratch");
        let home = dir.path().join("home");
        let ah_home = home.join("ah");
        let repo = dir.path().join("repo");
        for path in [&ah_home, &repo.join(".agents")] {
            std::fs::create_dir_all(path).expect("scratch dirs");
        }
        for args in [
            vec!["init", "-q"],
            vec![
                "-c",
                "user.name=T",
                "-c",
                "user.email=test-user",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "x",
            ],
        ] {
            let status = Command::new("git")
                .args(&args)
                .current_dir(&repo)
                .env("HOME", &home)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .expect("git");
            assert!(status.success(), "git {args:?}");
        }
        Self {
            _dir: dir,
            home,
            ah_home,
            repo,
        }
    }

    fn write_user_config(&self, text: &str) {
        std::fs::write(self.ah_home.join("config.toml"), text).expect("user config");
    }

    fn write_repo_config(&self, text: &str) {
        std::fs::write(self.repo.join(".agents/config.toml"), text).expect("repo config");
    }

    /// The declaration of the workspace whose root is the repository.
    fn write_marker(&self, text: &str) {
        std::fs::write(self.repo.join(".ah-workspace"), text).expect("workspace marker");
    }

    /// `ah` in this scratch tree, with no ambient sandbox or session variable.
    fn ah(&self, args: &[String], env: &BTreeMap<String, String>) -> Command {
        let mut command = Command::new(AH);
        command
            .current_dir(&self.repo)
            .args(args)
            .env("HOME", &self.home)
            .env("AH_HOME", &self.ah_home)
            .env("AH_SKIP_ONBOARDING", "1")
            .env("AH_LEAK_GC_ENABLED", "0")
            .env("RUST_LOG", "warn")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("XDG_CONFIG_HOME")
            .stdin(Stdio::null());
        for (name, _) in std::env::vars() {
            if name.starts_with("AH_SANDBOX_")
                || matches!(
                    name.as_str(),
                    "AH_SESSION_ID"
                        | "AH_THIRD_PARTY_GRANT"
                        | "AH_REMOTE_SERVER"
                        | "AH_REST_BASE_URL"
                        | "AH_API_BASE_URL"
                        | "AH_TASK_MANAGER_SOCKET"
                        | "AH_DAEMON_DB_PATH"
                        | "AH_DETACHED_CHILD"
                        | "AH_BRANCH_ID"
                        | "AH_BRANCH_PATH"
                        | "IN_AGENT_SHELL"
                )
            {
                command.env_remove(name);
            }
        }
        command.envs(env);
        command
    }
}

/// The launching commands, each as the argv that prints the spec for `flags`.
const COMMANDS: &[&str] = &["sandbox", "agent start", "claude", "task create", "ssh"];

/// The remote-session command, whose default profile is `disabled`
/// (`specs/CLI/sandbox.md`; SSH-Remote-Sessions §1.3).
const REMOTE_SESSION: &str = "ssh";

/// The selection flags. A row with none of them selects nothing by flag.
const SELECTION_FLAGS: &[&str] = &["--sandbox-profile", "--sandbox", "--no-sandbox"];

/// Whether `flags` hold a selection flag (`--sandbox=NAME` included).
fn selects(flags: &[&str]) -> bool {
    flags
        .iter()
        .any(|flag| SELECTION_FLAGS.contains(flag) || flag.starts_with("--sandbox="))
}

fn argv(command: &str, flags: &[&str]) -> Vec<String> {
    let mut args: Vec<String> = match command {
        "sandbox" => vec!["sandbox".into()],
        "agent start" => ["agent", "start", "--agent", "claude"].map(String::from).to_vec(),
        "claude" => vec!["claude".into()],
        "task create" => ["task", "create"].map(String::from).to_vec(),
        "ssh" => ["ssh", "nobody@host.invalid"].map(String::from).to_vec(),
        other => panic!("unknown command {other}"),
    };
    args.extend(flags.iter().map(|flag| flag.to_string()));
    args.push("--print-sandbox-spec".into());
    if command == "sandbox" {
        args.extend(["--".into(), "true".into()]);
    }
    args
}

/// What one command answered for one row.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Outcome {
    /// Exit 0 with this spec digest.
    Spec(String),
    /// Exit 2 with this error id (the first `sandbox_…` word of stderr).
    Refused(String),
    /// Anything else.
    Other(String),
}

struct Run {
    outcome: Outcome,
    stdout: String,
    stderr: String,
}

fn run(scratch: &Scratch, log: &mut Log, args: &[String], env: &BTreeMap<String, String>) -> Run {
    let output = scratch.ah(args, env).reliable_output().expect("ah runs");
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    log.note(format!(
        "$ ah {}\n  env {env:?}\n  exit {:?}\n  stdout {stdout}\n  stderr {stderr}",
        args.join(" "),
        output.status.code()
    ));
    let outcome = match output.status.code() {
        Some(0) => {
            let line = stdout.lines().find(|l| l.starts_with('{')).unwrap_or_default();
            match SandboxSpec::from_json_str(line) {
                Ok(spec) => {
                    // The printed line is the canonical form: its SHA-256 is
                    // the digest.
                    let canonical = spec.canonical_json();
                    assert_eq!(line, canonical, "the printed spec is canonical JSON");
                    Outcome::Spec(spec.digest().as_str().to_string())
                }
                Err(error) => Outcome::Other(format!("exit 0 without a spec: {error}")),
            }
        }
        Some(2) => match stderr
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .find(|word| word.starts_with("sandbox_"))
        {
            Some(id) => Outcome::Refused(id.to_string()),
            None => Outcome::Other(format!("exit 2 without an error id: {stderr}")),
        },
        other => Outcome::Other(format!("exit {other:?}: {stderr}")),
    };
    Run {
        outcome,
        stdout,
        stderr,
    }
}

/// One input row: flags, environment and configuration files.
struct Row {
    name: &'static str,
    flags: &'static [&'static str],
    env: &'static [(&'static str, &'static str)],
    user_config: &'static str,
    repo_config: &'static str,
    /// `None`: every command prints a spec; `Some(id)`: every command refuses.
    refused: Option<&'static str>,
}

const TEAM_PROFILE: &str = "[sandbox-profiles.team-tight]\nextends = \"default-tight\"\n\
                            limits = { pids-max = 300 }\n";

const ROWS: &[Row] = &[
    Row {
        name: "no selection",
        flags: &[],
        env: &[],
        user_config: "",
        repo_config: "",
        refused: None,
    },
    Row {
        name: "--sandbox-profile vm",
        flags: &["--sandbox-profile", "vm"],
        env: &[],
        user_config: "",
        repo_config: "",
        refused: None,
    },
    Row {
        name: "--no-sandbox",
        flags: &["--no-sandbox"],
        env: &[],
        user_config: "",
        repo_config: "",
        refused: None,
    },
    Row {
        name: "--sandbox=default-tight",
        flags: &["--sandbox=default-tight"],
        env: &[],
        user_config: "",
        repo_config: "",
        refused: None,
    },
    Row {
        name: "bare --sandbox with an override",
        flags: &["--sandbox", "--allow-network", "yes"],
        env: &[],
        user_config: "",
        repo_config: "",
        refused: None,
    },
    Row {
        name: "resource overrides",
        flags: &[
            "--pids-max",
            "123",
            "--memory-max",
            "1G",
            "--tmpfs-size",
            "64m",
        ],
        env: &[],
        user_config: "",
        repo_config: "",
        refused: None,
    },
    Row {
        name: "path and posture overrides",
        flags: &[
            "--mode",
            "static",
            "--mount-rw",
            "/tmp/rw",
            "--blacklist",
            "/tmp/hidden",
            "--no-escape",
        ],
        env: &[],
        user_config: "",
        repo_config: "",
        refused: None,
    },
    Row {
        name: "user [sandbox.limits]",
        flags: &[],
        env: &[],
        user_config: "[sandbox.limits]\npids-max = 77\nmemory-max = \"333M\"\n",
        repo_config: "",
        refused: None,
    },
    Row {
        name: "user sandbox.profile",
        flags: &[],
        env: &[],
        user_config: "[sandbox]\nprofile = \"default-tight\"\n",
        repo_config: "",
        refused: None,
    },
    Row {
        name: "user-defined profile",
        flags: &["--sandbox-profile", "team-tight"],
        env: &[],
        user_config: TEAM_PROFILE,
        repo_config: "",
        refused: None,
    },
    Row {
        name: "repo-defined profile",
        flags: &["--sandbox-profile", "repo-tight"],
        env: &[],
        user_config: "",
        repo_config: "[sandbox-profiles.repo-tight]\nextends = \"default-tight\"\n\
                      limits = { pids-max = 200 }\n",
        refused: None,
    },
    Row {
        name: "AH_SANDBOX_PROFILE and an override variable",
        flags: &[],
        env: &[
            ("AH_SANDBOX_PROFILE", "default-tight"),
            ("AH_SANDBOX_LIMITS_PIDS_MAX", "99"),
        ],
        user_config: "",
        repo_config: "",
        refused: None,
    },
    Row {
        name: "unknown profile",
        flags: &["--sandbox-profile", "no-such-profile"],
        env: &[],
        user_config: "",
        repo_config: "",
        refused: Some("sandbox_profile_unknown"),
    },
    Row {
        name: "widening a tighten-only profile",
        flags: &[
            "--sandbox-profile",
            "default-tight",
            "--allow-network",
            "yes",
        ],
        env: &[],
        user_config: "",
        repo_config: "",
        refused: Some("sandbox_override_widens_profile"),
    },
    Row {
        name: "conflicting selections",
        flags: &["--sandbox-profile", "vm", "--no-sandbox"],
        env: &[],
        user_config: "",
        repo_config: "",
        refused: Some("sandbox_keys_conflict"),
    },
    Row {
        name: "a repository disabling the sandbox",
        flags: &[],
        env: &[],
        user_config: "",
        repo_config: "[sandbox]\nprofile = \"disabled\"\n",
        refused: Some("sandbox_untrusted_layer_widens"),
    },
    Row {
        name: "a repository's tmpfs-size above the user's",
        flags: &[],
        env: &[],
        user_config: "[sandbox]\nprofile = \"local\"\ntmpfs-size = \"64m\"\n",
        repo_config: "[sandbox]\ntmpfs-size = \"0\"\n",
        refused: Some("sandbox_untrusted_layer_widens"),
    },
    Row {
        name: "the user's variable over both",
        flags: &[],
        env: &[("AH_SANDBOX_TMPFS_SIZE", "128m")],
        user_config: "[sandbox]\nprofile = \"local\"\ntmpfs-size = \"64m\"\n",
        repo_config: "[sandbox]\ntmpfs-size = \"0\"\n",
        refused: None,
    },
    Row {
        name: "a repository selecting another kind",
        flags: &[],
        env: &[],
        user_config: "",
        repo_config: "[sandbox]\nprofile = \"vm\"\n",
        refused: Some("sandbox_untrusted_layer_widens"),
    },
];

/// One row's answers: every command's outcome, in `COMMANDS` order, and, for
/// a row that selects nothing by flag, what `ah sandbox` answers for the same
/// inputs with `--no-sandbox` added (the outcome the remote-session command's
/// `disabled` default must give).
struct Answers {
    commands: Vec<Outcome>,
    unselected_remote: Option<Outcome>,
}

/// Every command's outcome for every row, in `ROWS` order. One scratch tree
/// serves every row (its files rewritten per row), so the Agent Harbor state
/// paths every spec hides are the same in every row and rows can be compared.
fn outcomes(log: &mut Log) -> Vec<Answers> {
    let scratch = Scratch::new();
    ROWS.iter()
        .map(|row| {
            scratch.write_user_config(row.user_config);
            scratch.write_repo_config(row.repo_config);
            let env: BTreeMap<String, String> =
                row.env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            log.note(format!("== row: {}", row.name));
            let commands = COMMANDS
                .iter()
                .map(|command| run(&scratch, log, &argv(command, row.flags), &env).outcome)
                .collect();
            let unselected_remote = (!selects(row.flags)).then(|| {
                let mut flags = vec!["--no-sandbox"];
                flags.extend_from_slice(row.flags);
                run(&scratch, log, &argv("sandbox", &flags), &env).outcome
            });
            Answers {
                commands,
                unselected_remote,
            }
        })
        .collect()
}

/// For each row of inputs, `ah sandbox`, `ah agent start`, `ah claude`,
/// `ah task create` and `ah ssh` (the remote-session command) with
/// `--print-sandbox-spec` print the same spec digest, or all exit 2 with the
/// same error id. The one exception is the default: when no flag selects a
/// profile, `ah ssh` answers what the others answer for the same inputs plus
/// `--no-sandbox` (decided 2026-12-01: an `ah ssh` / `ah winrm` session is
/// unsandboxed by default, SSH-Remote-Sessions §1.3), while a configured
/// `sandbox.profile` or `AH_SANDBOX_PROFILE` still selects for it.
#[test]
fn e2e_sandbox_selection_parity_across_commands() {
    let mut log = Log::new("e2e_sandbox_selection_parity_across_commands");
    // Vacuity guard: enough rows, and every command answered every row.
    assert!(ROWS.len() >= 12, "at least 12 input rows");
    let table = outcomes(&mut log);
    let remote_at = COMMANDS.iter().position(|c| *c == REMOTE_SESSION).expect("ssh is a command");
    for (row, answers) in ROWS.iter().zip(&table) {
        let answers_of = &answers.commands;
        assert_eq!(
            answers_of.len(),
            COMMANDS.len(),
            "{}: every command ran",
            row.name
        );
        for (command, answer) in COMMANDS.iter().zip(answers_of) {
            match (row.refused, answer) {
                (None, Outcome::Spec(_)) => {}
                (Some(id), Outcome::Refused(got)) if got == id => {}
                _ => panic!(
                    "row {:?}: ah {command} answered {answer:?}, expected {:?}",
                    row.name,
                    row.refused.map_or("a spec".to_string(), |id| format!("exit 2 {id}"))
                ),
            }
        }
        // The commands whose default is `local` agree with each other.
        let local_default: Vec<(&&str, &Outcome)> = COMMANDS
            .iter()
            .zip(answers_of)
            .filter(|(command, _)| **command != REMOTE_SESSION)
            .collect();
        assert!(
            local_default.windows(2).all(|pair| pair[0].1 == pair[1].1),
            "row {:?}: the commands disagree: {local_default:?}",
            row.name,
        );
        // `ah ssh` agrees with them whenever a flag selects, or the
        // configuration or environment does, or the row is refused; with
        // nothing selected it answers as `--no-sandbox` does.
        let remote = &answers_of[remote_at];
        let configured = row.user_config.contains("profile =")
            || row.repo_config.contains("profile =")
            || row.env.iter().any(|(name, _)| *name == "AH_SANDBOX_PROFILE");
        let expected = match &answers.unselected_remote {
            Some(disabled) if row.refused.is_none() && !configured => disabled,
            _ => &answers_of[0],
        };
        assert_eq!(
            remote, expected,
            "row {:?}: ah ssh answered {remote:?}, expected {expected:?} (the others: \
             {local_default:?})",
            row.name
        );
    }
    // Negative control: rows that differ only in the profile differ in
    // digest, so equal digests above are not equal by construction.
    let digest = |row: usize| table[row].commands[0].clone();
    // The remote-session default is `disabled`, not `local`: its unselected
    // spec is the `--no-sandbox` row's, and differs from the others'.
    let remote_digest = |row: usize| table[row].commands[remote_at].clone();
    assert_eq!(
        remote_digest(0),
        digest(2),
        "ah ssh selects disabled by default"
    );
    assert_ne!(remote_digest(0), digest(0), "ah ssh's default is not local");
    // An explicit bare `--sandbox` gives `ah ssh` the shared default, `local`.
    assert_eq!(remote_digest(4), digest(4), "ah ssh --sandbox is local");
    assert_ne!(digest(0), digest(1), "local and vm specs differ");
    assert_ne!(digest(0), digest(2), "local and disabled specs differ");
    assert_ne!(digest(0), digest(3), "local and default-tight specs differ");
    // The configuration and the environment reach the spec.
    assert_ne!(digest(0), digest(7), "configured limits change the spec");
    assert_eq!(
        digest(3),
        digest(8),
        "sandbox.profile selects like the flag"
    );
    assert_ne!(
        digest(3),
        digest(11),
        "AH_SANDBOX_LIMITS_PIDS_MAX changes the spec"
    );
}

/// An unknown profile exits 2 on every command, listing the names that
/// resolve in that scope: the built-ins and the user's own profile.
#[test]
fn e2e_unknown_profile_exits_2_listing_resolvable_names() {
    let mut log = Log::new("e2e_unknown_profile_exits_2_listing_resolvable_names");
    let scratch = Scratch::new();
    scratch.write_user_config(TEAM_PROFILE);
    for command in COMMANDS {
        let run = run(
            &scratch,
            &mut log,
            &argv(command, &["--sandbox-profile", "no-such-profile"]),
            &BTreeMap::new(),
        );
        assert_eq!(
            run.outcome,
            Outcome::Refused("sandbox_profile_unknown".into()),
            "ah {command}: {}",
            run.stderr
        );
        assert!(run.stdout.trim().is_empty(), "ah {command} printed no spec");
        for name in [
            "local",
            "disabled",
            "devcontainer",
            "vm",
            "default-tight",
            "team-tight",
        ] {
            assert!(
                run.stderr.contains(name),
                "ah {command} lists {name}: {}",
                run.stderr
            );
        }
    }
}

/// `--sandbox-type vm` (and `ah sandbox --type local`) warn once, naming the
/// replacement, and resolve to the same digest as the replacement.
#[test]
fn e2e_deprecated_sandbox_type_alias_selects_the_builtin() {
    let mut log = Log::new("e2e_deprecated_sandbox_type_alias_selects_the_builtin");
    let scratch = Scratch::new();
    let none = BTreeMap::new();
    let mut cases: Vec<(Vec<String>, Vec<String>)> = ["agent start", "claude", "task create"]
        .iter()
        .map(|command| {
            (
                argv(command, &["--sandbox-type", "vm"]),
                argv(command, &["--sandbox-profile", "vm"]),
            )
        })
        .collect();
    cases.push((
        argv("sandbox", &["--type", "local"]),
        argv("sandbox", &["--sandbox-profile", "local"]),
    ));
    cases.push((
        argv("task create", &["--sandbox", "none"]),
        argv("task create", &["--no-sandbox"]),
    ));
    for (deprecated, replacement) in cases {
        let old = run(&scratch, &mut log, &deprecated, &none);
        let new = run(&scratch, &mut log, &replacement, &none);
        assert!(
            matches!(old.outcome, Outcome::Spec(_)),
            "{deprecated:?}: {:?}",
            old.outcome
        );
        assert_eq!(
            old.outcome, new.outcome,
            "{deprecated:?} selects the built-in"
        );
        assert_eq!(
            old.stderr.matches("is deprecated").count(),
            1,
            "{deprecated:?} warns exactly once: {}",
            old.stderr
        );
        assert!(
            old.stderr.contains("--sandbox-profile") || old.stderr.contains("--no-sandbox"),
            "the warning names the replacement: {}",
            old.stderr
        );
        assert_eq!(
            new.stderr.matches("is deprecated").count(),
            0,
            "{replacement:?} does not warn: {}",
            new.stderr
        );
    }
}

/// The agent process `ah-core` would start for a Claude launch with these
/// parameters (`params` sets everything but the agent and the task): the
/// launcher's argv after the recorder's `--`, without the executable.
fn ah_core_agent_args(
    scratch: &Scratch,
    session_id: &str,
    sandbox: impl FnOnce(
        ah_core::task_manager::TaskLaunchParamsBuilder,
    ) -> ah_core::task_manager::TaskLaunchParamsBuilder,
) -> Vec<String> {
    let builder = ah_core::TaskLaunchParams::builder()
        .repository(scratch.repo.to_string_lossy().into_owned())
        .branch("main".to_string())
        .working_copy_mode(ah_domain_types::WorkingCopyMode::InPlace)
        .description("hi".to_string())
        .agents(vec![ah_domain_types::AgentChoice {
            agent: ah_domain_types::AgentSoftwareBuild {
                software: ah_domain_types::AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: String::new(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }])
        .agent_type(ah_domain_types::AgentSoftware::Claude)
        .task_id(session_id.to_string())
        .record(true);
    let params = sandbox(builder).build().expect("launch params");
    let executor = ah_core::AgentExecutor::new(ah_core::AgentExecutionConfig {
        config_file: None,
        mcp_config_path: None,
        recording_disabled: false,
    });
    let full = executor
        .get_agent_command_with_options(
            &params,
            &params.models()[0].clone(),
            ah_core::agent_executor::AgentCommandContext {
                session_id,
                cwd: Some(&scratch.repo),
                snapshot_id: None,
                task_manager_socket_path: None,
                session_socket_path: None,
            },
        )
        .expect("agent command");
    let inner: Vec<String> = full
        .iter()
        .position(|arg| arg == "--")
        .map(|at| full[at + 1..].to_vec())
        .expect("a recorded launch wraps the launcher");
    assert!(inner[0].ends_with("/ah") || inner[0] == AH, "{inner:?}");
    inner[1..].to_vec()
}

/// Sandbox Profiles SBP-M3, decision B (2026-12-01): a launch the execution
/// core builds with no sandbox request (no spec, no profile, as REST and the
/// TUI's instruction launch build it) runs under `local` through the
/// launcher's own resolver, not unsandboxed; a caller that needs the host
/// passes `disabled` and its agent gets `--no-sandbox`.
#[test]
fn e2e_an_ah_core_launch_with_no_request_resolves_local() {
    let mut log = Log::new("e2e_an_ah_core_launch_with_no_request_resolves_local");
    let scratch = Scratch::new();
    let none = BTreeMap::new();
    // SAFETY: set before any thread of this test starts; nextest runs each
    // test in a process of its own.
    unsafe {
        std::env::set_var("AH_HOME", &scratch.ah_home);
        std::env::set_var("AH_BIN", AH);
    }
    let selection = [
        "--no-sandbox",
        "--sandbox",
        "--sandbox-profile",
        "--sandbox-type",
    ];
    let print = |log: &mut Log, args: &[String]| {
        let mut args = args.to_vec();
        args.push("--print-sandbox-spec".into());
        run(&scratch, log, &args, &none).outcome
    };
    let local = run(&scratch, &mut log, &argv("sandbox", &[]), &none).outcome;
    let disabled = run(
        &scratch,
        &mut log,
        &argv("sandbox", &["--no-sandbox"]),
        &none,
    )
    .outcome;
    assert!(matches!(local, Outcome::Spec(_)), "{local:?}");
    // Negative control: the two expected answers differ.
    assert_ne!(local, disabled, "local and disabled specs differ");

    // No request: the agent's command selects nothing, and its resolver
    // picks the default profile.
    let unrequested = ah_core_agent_args(&scratch, "sbp-m3-none", |builder| builder);
    log.note(format!("no request: {unrequested:?}"));
    for flag in selection {
        assert!(
            !unrequested.iter().any(|arg| arg == flag),
            "a launch with no request selects nothing ({flag}): {unrequested:?}"
        );
    }
    assert_eq!(
        print(&mut log, &unrequested),
        local,
        "no request runs under local"
    );

    // `disabled`, explicitly: the agent gets `--no-sandbox`.
    let host = ah_core_agent_args(&scratch, "sbp-m3-host", |builder| {
        builder.sandbox_profile("disabled".to_string())
    });
    log.note(format!("disabled: {host:?}"));
    assert_eq!(
        host.iter().filter(|arg| *arg == "--no-sandbox").count(),
        1,
        "an explicit disabled request says --no-sandbox once: {host:?}"
    );
    assert_eq!(
        print(&mut log, &host),
        disabled,
        "disabled runs unsandboxed"
    );

    // A named profile reaches the launcher as a selection.
    let tight = ah_core_agent_args(&scratch, "sbp-m3-tight", |builder| {
        builder.sandbox_profile("default-tight".to_string())
    });
    let named = run(
        &scratch,
        &mut log,
        &argv("sandbox", &["--sandbox-profile", "default-tight"]),
        &none,
    )
    .outcome;
    assert!(!tight.iter().any(|arg| arg == "--no-sandbox"), "{tight:?}");
    assert_eq!(
        print(&mut log, &tight),
        named,
        "a named profile is selected"
    );
}

/// The id of the refusal of a spec another process resolved.
const HANDOVER_REFUSED: &str = "sandbox_spec_handover_refused";

/// A conversation id in Claude Code's format.
const CONVERSATION: &str = "0b7e6c1e-aaaa-bbbb-cccc-123456789abc";

/// A spec resolved before the launches of a test, in a file, with the
/// environments of a launch that nothing binds and of one under an
/// administrator's file.
struct HandedSpec {
    path: String,
    /// What a launch that takes the file prints.
    taken: Outcome,
    unbound: BTreeMap<String, String>,
    administered: BTreeMap<String, String>,
}

impl HandedSpec {
    fn new(scratch: &Scratch, log: &mut Log) -> Self {
        let managed = |name: &str| {
            let file = scratch.home.join(name).to_string_lossy().into_owned();
            // The harness marker keeps this machine's own system file out.
            BTreeMap::from([
                ("AH_MANAGED_CONFIG".to_string(), file),
                ("NEXTEST".to_string(), "1".to_string()),
            ])
        };
        std::fs::write(
            scratch.home.join("managed.toml"),
            "[sandbox]\ndebug = false\n",
        )
        .expect("the administrator's file");
        let unbound = managed("absent.toml");
        let resolved = run(
            scratch,
            log,
            &argv("claude", &["--pids-max", "4242"]),
            &unbound,
        );
        assert!(
            matches!(resolved.outcome, Outcome::Spec(_)),
            "a spec to hand over: {:?}",
            resolved.outcome
        );
        let path = scratch.home.join("handed-spec.json");
        std::fs::write(&path, resolved.stdout.trim()).expect("the handed spec");
        Self {
            path: path.to_string_lossy().into_owned(),
            taken: resolved.outcome,
            unbound,
            administered: managed("managed.toml"),
        }
    }

    fn flags(&self) -> [&str; 2] {
        ["--resolved-sandbox-spec", &self.path]
    }

    /// The arguments (after the program) of the agent command the server
    /// starts for a session, scheduled ones included, with the handed spec
    /// and then `more` at its end.
    fn server_command(&self, scratch: &Scratch, more: &[String]) -> Vec<String> {
        // SAFETY: set before any thread of this test starts; nextest runs each
        // test in a process of its own.
        unsafe {
            std::env::set_var("AH_HOME", &scratch.ah_home);
            std::env::set_var("AH_BIN", AH);
        }
        let mut extra: Vec<String> = self.flags().map(String::from).to_vec();
        extra.push("--print-sandbox-spec".into());
        extra.extend_from_slice(more);
        let full = ah_core::AgentExecutor::new(ah_core::AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        })
        .prepare_launch_command(
            "handed-spec-session",
            "claude",
            "",
            "hi",
            ah_domain_types::WorkingCopyMode::InPlace,
            Some(&scratch.repo),
            None,
            None,
            None,
            &[],
            &extra,
            true,
        )
        .expect("the server's agent command");
        // The recorder runs the launcher after the first `--`.
        let at = full.iter().position(|arg| arg == "--").expect("a recorded launch");
        full[at + 2..].to_vec()
    }

    /// `args` takes the file where nothing binds the launch (so the refusal
    /// below is not the command line's), and is refused, naming the file,
    /// under an administrator's.
    fn assert_refused_when_administered(
        &self,
        scratch: &Scratch,
        log: &mut Log,
        launch: &str,
        args: &[String],
    ) {
        assert!(
            args.iter().any(|arg| arg == "--resolved-sandbox-spec"),
            "{launch} carries the flag: {args:?}"
        );
        let free = run(scratch, log, args, &self.unbound);
        assert_eq!(
            free.outcome, self.taken,
            "{launch}, with nothing in force, takes the spec: {}",
            free.stderr
        );
        let bound = run(scratch, log, args, &self.administered);
        assert_handover_refused(launch, &bound, "managed.toml");
    }
}

/// `launch` was refused for the handed-over spec, says why with `reason`, and
/// printed no spec.
fn assert_handover_refused(launch: &str, run: &Run, reason: &str) {
    assert_eq!(
        run.outcome,
        Outcome::Refused(HANDOVER_REFUSED.into()),
        "{launch} refuses the handed-over spec: {}",
        run.stderr
    );
    assert!(
        run.stderr.contains("--resolved-sandbox-spec is not accepted here")
            && run.stderr.contains(reason),
        "{launch} names the flag and {reason}: {}",
        run.stderr
    );
    assert_eq!(run.stdout.trim(), "", "{launch} printed no spec");
}

/// Under an administrator's file, no command takes a spec another process
/// resolved.
#[test]
fn e2e_a_handed_over_spec_is_refused_under_an_administrators_file() {
    let mut log = Log::new("e2e_a_handed_over_spec_is_refused_under_an_administrators_file");
    let scratch = Scratch::new();
    let handed = HandedSpec::new(&scratch, &mut log);
    for command in COMMANDS {
        handed.assert_refused_when_administered(
            &scratch,
            &mut log,
            &format!("ah {command}"),
            &argv(command, &handed.flags()),
        );
    }
}

/// An administrator's file and a pin that are not about the sandbox leave the
/// spec in use.
#[test]
fn e2e_what_is_not_about_the_sandbox_refuses_nothing() {
    let mut log = Log::new("e2e_what_is_not_about_the_sandbox_refuses_nothing");
    let scratch = Scratch::new();
    let handed = HandedSpec::new(&scratch, &mut log);
    std::fs::write(
        scratch.home.join("managed.toml"),
        "enforced = [\"editor\"]\neditor = \"vi\"\n",
    )
    .expect("the administrator's file");
    for command in COMMANDS {
        let answer = run(
            &scratch,
            &mut log,
            &argv(command, &handed.flags()),
            &handed.administered,
        );
        assert_eq!(
            answer.outcome, handed.taken,
            "with a file that is not about the sandbox, ah {command} takes the spec: {}",
            answer.stderr
        );
    }
}

/// With a key pinned, here by the user's own file, no command takes one.
#[test]
fn e2e_a_handed_over_spec_is_refused_under_a_pin() {
    let mut log = Log::new("e2e_a_handed_over_spec_is_refused_under_a_pin");
    let scratch = Scratch::new();
    let handed = HandedSpec::new(&scratch, &mut log);
    scratch.write_user_config("enforced = [\"sandbox.debug\"]\n[sandbox]\ndebug = false\n");
    for command in COMMANDS {
        let answer = run(
            &scratch,
            &mut log,
            &argv(command, &handed.flags()),
            &handed.unbound,
        );
        assert_handover_refused(
            &format!("under a pin, ah {command}"),
            &answer,
            "pins `sandbox.debug`",
        );
    }
}

/// Under a third-party grant, whose policy floor is in force, no agent launch
/// takes one.
#[test]
fn e2e_a_handed_over_spec_is_refused_under_a_grant() {
    let mut log = Log::new("e2e_a_handed_over_spec_is_refused_under_a_grant");
    let scratch = Scratch::new();
    let handed = HandedSpec::new(&scratch, &mut log);
    let mut granted = handed.unbound.clone();
    granted.insert("AH_THIRD_PARTY_GRANT".into(), "1".into());
    for command in ["agent start", "claude"] {
        let answer = run(
            &scratch,
            &mut log,
            &argv(command, &handed.flags()),
            &granted,
        );
        assert_handover_refused(
            &format!("under a grant, ah {command}"),
            &answer,
            "a third-party grant is in force",
        );
    }
}

/// The agent command the server starts for a session refuses one.
#[test]
fn e2e_a_server_launch_refuses_a_handed_over_spec() {
    let mut log = Log::new("e2e_a_server_launch_refuses_a_handed_over_spec");
    let scratch = Scratch::new();
    let handed = HandedSpec::new(&scratch, &mut log);
    let args = handed.server_command(&scratch, &[]);
    handed.assert_refused_when_administered(&scratch, &mut log, "a server launch", &args);
}

/// `ah task create --schedule` refuses one, so no schedule is made from it.
/// What a schedule fires is a server launch.
#[test]
fn e2e_a_scheduled_launch_refuses_a_handed_over_spec() {
    let mut log = Log::new("e2e_a_scheduled_launch_refuses_a_handed_over_spec");
    let scratch = Scratch::new();
    let handed = HandedSpec::new(&scratch, &mut log);
    let [flag, path] = handed.flags();
    let args = argv(
        "task create",
        &["--prompt", "hi", "--schedule", "0 * * * *", flag, path],
    );
    handed.assert_refused_when_administered(&scratch, &mut log, "a scheduled launch", &args);
}

/// The agent command the server starts for a fork refuses one.
#[test]
fn e2e_a_forked_launch_refuses_a_handed_over_spec() {
    let mut log = Log::new("e2e_a_forked_launch_refuses_a_handed_over_spec");
    let scratch = Scratch::new();
    let handed = HandedSpec::new(&scratch, &mut log);
    let fork = ah_core::AgentLaunchConfig::for_resumed_fork(
        ah_core::AgentType::ClaudeCode,
        scratch.repo.clone(),
        scratch.repo.join("session.jsonl"),
        Some(CONVERSATION.to_string()),
    );
    let resumed =
        ah_rest_server::executor::resumed_agent_cli_args(&fork).expect("the fork's arguments");
    let args = handed.server_command(&scratch, &resumed);
    assert!(
        args.iter().any(|arg| arg == "--resume-session-file"),
        "a fork's command: {args:?}"
    );
    handed.assert_refused_when_administered(&scratch, &mut log, "a forked launch", &args);
}

/// The arguments of a launch that had the flag, rewritten for a resume, are
/// refused as well. A runner does not replace itself with such a launch today:
/// that is refused earlier, for its sandbox.
#[test]
fn e2e_a_resumed_launch_refuses_a_handed_over_spec() {
    let mut log = Log::new("e2e_a_resumed_launch_refuses_a_handed_over_spec");
    let scratch = Scratch::new();
    let handed = HandedSpec::new(&scratch, &mut log);
    let launched = handed.server_command(&scratch, &[]);
    let args = ah_cli::resume_launch::resume_args(&launched, CONVERSATION)
        .expect("the resumed launch's arguments");
    assert!(
        args.iter().any(|arg| arg == CONVERSATION),
        "a resume's command: {args:?}"
    );
    handed.assert_refused_when_administered(&scratch, &mut log, "a resumed launch", &args);
}

/// `ah task create` says that its agent could not take the spec, before
/// anything is created. A task for a server hands none over and goes on.
#[test]
fn e2e_task_create_says_that_its_spec_would_be_refused() {
    let mut log = Log::new("e2e_task_create_says_that_its_spec_would_be_refused");
    let scratch = Scratch::new();
    let handed = HandedSpec::new(&scratch, &mut log);
    let create = |more: &[&str]| -> Vec<String> {
        [
            "task",
            "create",
            "--prompt",
            "hi",
            "--agent",
            "claude",
            "--dry-run",
        ]
        .iter()
        .chain(more)
        .map(ToString::to_string)
        .collect()
    };
    for (what, args, env) in [
        ("nothing in force", create(&[]), &handed.unbound),
        (
            "a server task",
            create(&["--execution", "server"]),
            &handed.administered,
        ),
    ] {
        let planned = run(&scratch, &mut log, &args, env);
        assert!(
            planned.stdout.contains("## Execution Route"),
            "{what}: the task is planned: {:?}",
            planned.outcome
        );
    }
    let refused = run(&scratch, &mut log, &create(&[]), &handed.administered);
    assert_eq!(
        refused.outcome,
        Outcome::Refused(HANDOVER_REFUSED.into()),
        "a local task is refused: {}",
        refused.stdout
    );
    assert!(
        refused.stderr.contains("the task was not started")
            && refused.stderr.contains("managed.toml"),
        "{}",
        refused.stderr
    );
    assert_eq!(refused.stdout.trim(), "", "nothing was planned");
}

/// An identity a workspace is enrolled under.
const WORKSPACE_ID: &str = "ws_01J0000000000000000000000A";

/// `ah claude` with the handed spec takes it before `break_it` ran and refuses
/// it afterwards, naming `reason`. Nothing else is in force.
fn assert_unreadable_source_refuses(
    test: &str,
    prepare: impl FnOnce(&Scratch),
    break_it: impl FnOnce(&Scratch),
    reason: &str,
) {
    let mut log = Log::new(test);
    let scratch = Scratch::new();
    let handed = HandedSpec::new(&scratch, &mut log);
    let args = argv("claude", &handed.flags());
    prepare(&scratch);
    let readable = run(&scratch, &mut log, &args, &handed.unbound);
    assert_eq!(
        readable.outcome, handed.taken,
        "with nothing unread the spec is taken: {}",
        readable.stderr
    );
    break_it(&scratch);
    let unread = run(&scratch, &mut log, &args, &handed.unbound);
    assert_handover_refused(reason, &unread, reason);
}

/// The database layer of an enrolled workspace that cannot be read may hold a
/// pin. Without a database there is no layer, which is known.
#[test]
fn e2e_an_unreadable_database_layer_refuses_a_handed_over_spec() {
    assert_unreadable_source_refuses(
        "e2e_an_unreadable_database_layer_refuses_a_handed_over_spec",
        |scratch| scratch.write_marker(&format!("id = \"{WORKSPACE_ID}\"\n")),
        |scratch| {
            // A SQLite header, so that no key is looked for, and no database.
            let mut broken = b"SQLite format 3\0".to_vec();
            broken.resize(4096, b'x');
            std::fs::write(scratch.ah_home.join("daemon.sqlite"), broken).expect("the database");
        },
        "the db-workspace configuration (local database",
    );
}

/// A server that only the checkout names is not asked for the database layer
/// of an enrolled workspace, so what that holds is unknown. A workspace that
/// is not enrolled has no such layer, whatever server its checkout names.
#[test]
fn e2e_a_database_layer_that_is_not_read_refuses_a_handed_over_spec() {
    assert_unreadable_source_refuses(
        "e2e_a_database_layer_that_is_not_read_refuses_a_handed_over_spec",
        |scratch| {
            scratch.write_marker("name = \"unenrolled\"\n");
            scratch.write_repo_config("remote-server = \"http://127.0.0.1:9\"\n");
        },
        |scratch| scratch.write_marker(&format!("id = \"{WORKSPACE_ID}\"\n")),
        "the db-workspace configuration (server http://127.0.0.1:9",
    );
}

/// A workspace whose declaration cannot be read may have a configuration
/// source, and an identity, that nothing here knows of.
#[test]
fn e2e_an_unreadable_workspace_source_refuses_a_handed_over_spec() {
    assert_unreadable_source_refuses(
        "e2e_an_unreadable_workspace_source_refuses_a_handed_over_spec",
        |scratch| scratch.write_marker("name = \"readable\"\n"),
        |scratch| scratch.write_marker("id = [unterminated"),
        "the workspace-file configuration (",
    );
}

/// A workspace whose declared configuration repository is not checked out, as
/// in a fresh clone, has a source that is named and cannot be read.
#[test]
fn e2e_a_workspace_source_that_is_not_there_refuses_a_handed_over_spec() {
    assert_unreadable_source_refuses(
        "e2e_a_workspace_source_that_is_not_there_refuses_a_handed_over_spec",
        |scratch| scratch.write_marker("name = \"readable\"\n"),
        |scratch| {
            scratch.write_marker(&format!(
                "name = \"readable\"\n[source]\nkind = \"dedicated\"\nrepo = \"settings\"\n\
                 rev = \"{}\"\npath = \"workspace.toml\"\n",
                "1".repeat(40)
            ));
        },
        "the workspace-file configuration (dedicated source",
    );
}

/// The task's repository decides, not the folder the command runs in: a
/// repository named by its catalog name is judged before anything is created.
#[test]
fn e2e_task_create_judges_the_repository_it_names() {
    let mut log = Log::new("e2e_task_create_judges_the_repository_it_names");
    let scratch = Scratch::new();
    let handed = HandedSpec::new(&scratch, &mut log);
    let named = Scratch::new();
    let add = [
        "repo",
        "add",
        &named.repo.to_string_lossy(),
        "--name",
        "handover-target",
    ]
    .map(String::from);
    let added = run(&scratch, &mut log, &add, &handed.unbound);
    assert!(
        added.stdout.contains("handover-target"),
        "the repository is in the catalog: {}",
        added.stderr
    );
    let args = [
        "--repo",
        "handover-target",
        "task",
        "create",
        "--prompt",
        "hi",
        "--agent",
        "claude",
        "--dry-run",
    ]
    .map(String::from);
    let planned = run(&scratch, &mut log, &args, &handed.unbound);
    assert!(
        planned.stdout.contains("this machine"),
        "with nothing in force the task is planned: {:?}",
        planned.outcome
    );
    named.write_marker("id = [unterminated");
    let refused = run(&scratch, &mut log, &args, &handed.unbound);
    assert_eq!(
        refused.outcome,
        Outcome::Refused(HANDOVER_REFUSED.into()),
        "the named repository's workspace decides: {}",
        refused.stdout
    );
}

/// From a folder inside a repository, the server that the repository's
/// configuration names is seen: such a task is not one for this machine.
#[test]
fn e2e_task_create_takes_its_route_from_the_repository_root() {
    let mut log = Log::new("e2e_task_create_takes_its_route_from_the_repository_root");
    let scratch = Scratch::new();
    let handed = HandedSpec::new(&scratch, &mut log);
    scratch.write_repo_config("remote-server = \"http://127.0.0.1:9\"\n");
    let inside = scratch.repo.join("inside");
    std::fs::create_dir_all(&inside).expect("a folder in the repository");
    let args = [
        "--repo",
        &inside.to_string_lossy(),
        "task",
        "create",
        "--prompt",
        "hi",
        "--agent",
        "claude",
        "--dry-run",
    ]
    .map(String::from);
    let planned = run(&scratch, &mut log, &args, &handed.administered);
    assert!(
        planned.stdout.contains("REST server http://127.0.0.1:9"),
        "the route is the repository's: {:?}",
        planned.outcome
    );
}

/// `--schedule` starts no agent here and hands no spec over, so it is not
/// refused. Without a prompt it ends before any server is asked.
#[test]
fn e2e_a_schedule_without_a_handed_over_spec_is_not_refused() {
    let mut log = Log::new("e2e_a_schedule_without_a_handed_over_spec_is_not_refused");
    let scratch = Scratch::new();
    let handed = HandedSpec::new(&scratch, &mut log);
    let args = ["task", "create", "--schedule", "0 * * * *"].map(String::from);
    let answer = run(&scratch, &mut log, &args, &handed.administered);
    assert!(
        answer.stderr.contains("Scheduled tasks require a prompt"),
        "a schedule passes the check: {}",
        answer.stderr
    );
}

/// `ah ssh` says that there are no remote sessions here, and names no command
/// that cannot replace one.
#[test]
fn e2e_a_refused_remote_session_says_so() {
    let mut log = Log::new("e2e_a_refused_remote_session_says_so");
    let scratch = Scratch::new();
    let handed = HandedSpec::new(&scratch, &mut log);
    let args = ["ssh", "nobody@host.invalid", "--prompt", "hi"].map(String::from);
    let refused = run(&scratch, &mut log, &args, &handed.administered);
    assert_eq!(
        refused.outcome,
        Outcome::Refused(HANDOVER_REFUSED.into()),
        "{}",
        refused.stderr
    );
    assert!(
        refused.stderr.contains("not available under this configuration")
            && refused.stderr.contains("managed.toml")
            && !refused.stderr.contains("--execution server"),
        "ah ssh says that remote sessions are not available: {}",
        refused.stderr
    );
}

/// `ah winrm` answers what it always answers: no such session can be opened
/// yet.
#[test]
fn e2e_winrm_keeps_its_own_answer() {
    let mut log = Log::new("e2e_winrm_keeps_its_own_answer");
    let scratch = Scratch::new();
    let handed = HandedSpec::new(&scratch, &mut log);
    let args = ["winrm", "nobody@host.invalid", "--prompt", "hi"].map(String::from);
    let answer = run(&scratch, &mut log, &args, &handed.administered);
    assert!(
        matches!(answer.outcome, Outcome::Other(_))
            && answer.stderr.contains("not yet implemented")
            && !answer.stderr.contains(HANDOVER_REFUSED),
        "ah winrm keeps its own answer: {}",
        answer.stderr
    );
}

/// `ah repo init` names the two ways that work here. The first is followed:
/// `--dry-run` prints the prompt under the same administrator's file.
#[test]
fn e2e_a_refused_repo_init_names_the_ways_that_work() {
    let mut log = Log::new("e2e_a_refused_repo_init_names_the_ways_that_work");
    let scratch = Scratch::new();
    let handed = HandedSpec::new(&scratch, &mut log);
    let ah_lib = scratch.home.join("ah-lib");
    std::fs::create_dir_all(ah_lib.join("workflows")).expect("the ah-lib");
    std::fs::write(ah_lib.join("workflows/repo-init.md"), "prepare {{VCS}}\n")
        .expect("the prompt template");
    let init = |more: &[&str]| -> Vec<String> {
        ["--ah-lib", &ah_lib.to_string_lossy(), "repo", "init"]
            .iter()
            .chain(more)
            .map(ToString::to_string)
            .collect()
    };
    let refused = run(&scratch, &mut log, &init(&[]), &handed.administered);
    assert_eq!(
        refused.outcome,
        Outcome::Refused(HANDOVER_REFUSED.into()),
        "{}",
        refused.stderr
    );
    assert!(
        [
            "managed.toml",
            "`ah repo init --dry-run`",
            "`ah claude`",
            "--template"
        ]
        .iter()
        .all(|part| refused.stderr.contains(part)),
        "ah repo init names the ways that work: {}",
        refused.stderr
    );
    let printed = run(
        &scratch,
        &mut log,
        &init(&["--dry-run"]),
        &handed.administered,
    );
    assert!(
        printed.stdout.contains("prepare git"),
        "the prompt is printed: {:?}",
        printed.outcome
    );
}

/// The stand-in agent: the limits of the cgroup it runs in, into the
/// workspace.
#[cfg(target_os = "linux")]
const AGENT: &str = "#!/bin/sh\n\
     if [ \"$1\" = \"--version\" ]; then echo '1.2.3 (Claude Code)'; exit 0; fi\n\
     group=$(sed -n 's/^0:://p' /proc/self/cgroup)\n\
     cat \"/sys/fs/cgroup$group/pids.max\" > pids.max.seen 2>pids.max.err \
       || cat /sys/fs/cgroup/pids.max > pids.max.seen 2>>pids.max.err\n\
     touch started\n";

/// A task launch resolves the spec (`ah task create --print-sandbox-spec`);
/// `ah-core` builds the agent's command from it (as the local task manager
/// does for every task agent), handing the spec over as a file; the user
/// configuration is then changed; the agent process started from that command
/// runs under the parent's spec — its sandbox's `pids.max` is the parent's
/// value — and the session record's digest equals the parent's.
#[cfg(target_os = "linux")]
#[test]
fn e2e_child_agent_runs_the_parent_resolved_spec() {
    let mut log = Log::new("e2e_child_agent_runs_the_parent_resolved_spec");
    let scratch = Scratch::new();
    scratch.write_user_config("[sandbox.limits]\npids-max = 77\n");
    let none = BTreeMap::new();

    // The parent resolves.
    let parent = run(&scratch, &mut log, &argv("task create", &[]), &none);
    let Outcome::Spec(parent_digest) = parent.outcome.clone() else {
        panic!("the task resolves a spec: {:?}", parent.outcome);
    };
    let parent_spec = SandboxSpec::from_json_str(parent.stdout.trim()).expect("parent spec");
    assert_eq!(parent_spec.limits.pids_max(), Some(77));

    // The agent's command, built by ah-core from the parent's spec. The spec
    // file lands in the session directory under this scratch `AH_HOME`.
    // SAFETY: set before any thread of this test starts; nextest runs each
    // test in a process of its own.
    unsafe {
        std::env::set_var("AH_HOME", &scratch.ah_home);
        std::env::set_var("AH_BIN", AH);
    }
    let session_id = format!("sbp-m3-{}", std::process::id());
    let params = ah_core::TaskLaunchParams::builder()
        .repository(scratch.repo.to_string_lossy().into_owned())
        .branch("main".to_string())
        .working_copy_mode(ah_domain_types::WorkingCopyMode::InPlace)
        .description("hi".to_string())
        .agents(vec![ah_domain_types::AgentChoice {
            agent: ah_domain_types::AgentSoftwareBuild {
                software: ah_domain_types::AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: String::new(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }])
        .agent_type(ah_domain_types::AgentSoftware::Claude)
        .task_id(session_id.clone())
        .record(true)
        .sandbox_spec(parent_spec.clone())
        .build()
        .expect("launch params");
    let executor = ah_core::AgentExecutor::new(ah_core::AgentExecutionConfig {
        config_file: None,
        mcp_config_path: None,
        recording_disabled: false,
    });
    let full = executor
        .get_agent_command_with_options(
            &params,
            &params.models()[0].clone(),
            ah_core::agent_executor::AgentCommandContext {
                session_id: &session_id,
                cwd: Some(&scratch.repo),
                snapshot_id: None,
                task_manager_socket_path: None,
                session_socket_path: None,
            },
        )
        .expect("agent command");
    log.note(format!("agent command: {full:?}"));
    // The recorder runs the launcher after `--`; that inner command is the
    // agent process this test starts.
    let inner: Vec<String> = full
        .iter()
        .position(|arg| arg == "--")
        .map(|at| full[at + 1..].to_vec())
        .expect("a recorded launch wraps the launcher");
    assert!(inner[0].ends_with("/ah") || inner[0] == AH, "{inner:?}");
    let mut child_args: Vec<String> = inner[1..].to_vec();
    let at = child_args
        .iter()
        .position(|arg| arg == "--resolved-sandbox-spec")
        .expect("the spec is handed over");
    let spec_file = PathBuf::from(&child_args[at + 1]);
    for flag in [
        "--no-sandbox",
        "--sandbox",
        "--sandbox-profile",
        "--sandbox-type",
        "--pids-max",
    ] {
        assert!(
            !child_args.iter().any(|arg| arg == flag),
            "no second description ({flag}): {child_args:?}"
        );
    }
    let handed = SandboxSpec::from_json_str(&std::fs::read_to_string(&spec_file).expect("file"))
        .expect("the file is a spec");
    assert_eq!(
        handed.digest().as_str(),
        parent_digest,
        "the file is the parent's spec"
    );
    assert!(
        spec_file.starts_with(scratch.ah_home.join("recordings").join(&session_id)),
        "in the session directory: {}",
        spec_file.display()
    );

    // The configuration changes before the agent process starts.
    scratch.write_user_config("[sandbox.limits]\npids-max = 88\n");

    // Negative control: the same command resolving for itself now gets the
    // changed configuration, so an equal digest below is the hand-over.
    let mut resolving = child_args.clone();
    resolving.drain(at..at + 2);
    resolving.push("--print-sandbox-spec".into());
    let fresh = run(&scratch, &mut log, &resolving, &none);
    assert!(
        matches!(&fresh.outcome, Outcome::Spec(d) if *d != parent_digest),
        "re-resolving sees the changed configuration: {:?}",
        fresh.outcome
    );
    let mut printing = child_args.clone();
    printing.push("--print-sandbox-spec".into());
    let inherited = run(&scratch, &mut log, &printing, &none);
    assert_eq!(
        inherited.outcome,
        Outcome::Spec(parent_digest.clone()),
        "the child does not re-resolve"
    );

    // A session row for the agent to record its spec on, as the recorder's
    // registration leaves one.
    let db_path = scratch.ah_home.join("daemon.sqlite");
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let db = ah_local_db::Database::open_sqlite_path(&db_path, &Default::default())
            .await
            .expect("daemon db");
        ah_local_db::SessionStore::new(db.pool(), &ah_local_db::TenantContext::default())
            .insert(&session_row(&session_id))
            .await
            .expect("session row");
    });

    // The agent process, for real, with the stand-in agent.
    let bin = scratch.home.join("bin");
    std::fs::create_dir_all(&bin).expect("bin");
    let agent = bin.join("claude");
    std::fs::write(&agent, AGENT).expect("stand-in");
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    child_args.push("--non-interactive".into());
    let env = BTreeMap::from([
        (
            "AH_CLAUDE_BINARY".to_string(),
            agent.to_string_lossy().into_owned(),
        ),
        (
            "ANTHROPIC_API_KEY".to_string(),
            "sk-ant-not-a-real-key".to_string(),
        ),
        ("AH_SESSION_ID".to_string(), session_id.clone()),
        (
            "PATH".to_string(),
            format!(
                "{}:{}",
                bin.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        ),
    ]);
    let started = run(&scratch, &mut log, &child_args, &env);
    log.note(format!("agent process: {:?}", started.outcome));
    let seen = |name: &str| {
        std::fs::read_to_string(scratch.repo.join(name))
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    // Vacuity guard: the stand-in ran inside the sandbox and read a value.
    assert!(
        scratch.repo.join("started").exists(),
        "the stand-in agent ran (see the log)"
    );
    assert_eq!(
        seen("pids.max.seen"),
        "77",
        "the agent's sandbox has the parent's pids.max, not the changed 88 ({})",
        seen("pids.max.err")
    );

    // The session record stores the spec and its digest.
    let recorded = runtime.block_on(async {
        let db = ah_local_db::Database::open_sqlite_path(&db_path, &Default::default())
            .await
            .expect("daemon db");
        ah_local_db::SessionStore::new(db.pool(), &ah_local_db::TenantContext::default())
            .get(&session_id)
            .await
            .expect("read")
            .expect("row")
    });
    let config: serde_json::Value =
        serde_json::from_str(recorded.runtime_config.as_deref().unwrap_or("{}")).expect("json");
    log.note(format!("recorded runtime config: {config}"));
    assert_eq!(
        config["sandboxSpecDigest"].as_str(),
        Some(parent_digest.as_str()),
        "the session record's digest is the parent's"
    );
    let stored = SandboxSpec::from_json_value(&config["sandboxSpec"]).expect("a stored spec");
    assert_eq!(stored.digest().as_str(), parent_digest);
}

#[cfg(target_os = "linux")]
fn session_row(id: &str) -> ah_local_db::SessionRecord {
    ah_local_db::SessionRecord {
        id: id.to_string(),
        task_id: None,
        role: None,
        project_id: None,
        repo_id: None,
        workspace_id: None,
        agent_id: None,
        runtime_id: None,
        multiplexer_kind: None,
        mux_session: None,
        mux_window: None,
        pane_left: None,
        pane_right: None,
        pid_agent: None,
        status: "running".to_string(),
        log_path: None,
        workspace_path: None,
        started_at: "2026-11-29T00:00:00Z".to_string(),
        ended_at: None,
        agent_config: None,
        runtime_config: Some("{\"unit\":\"task\"}".to_string()),
        parent_session_ids: None,
        continues_from: None,
        forked_from_session_id: None,
        forked_from_moment_id: None,
        forked_from_snapshot_id: None,
        agentharborfs_branch_id: None,
        base_snapshot_id: None,
        head_snapshot_id: None,
        starting_point_selection_kind: None,
        starting_point_artifact_identity: None,
        starting_point_fallback_reason: None,
        associated_account: None,
        associated_provider: None,
        account_lineage: Vec::new(),
        effective_allowed_providers: None,
        effective_allowed_accounts: None,
        history_exposed_repositories: Vec::new(),
        priority: Default::default(),
        origin_front_end: Default::default(),
        workspace_facts: None,
        governing_data_sources: Vec::new(),
    }
}

/// The refusal where nothing confines a command names the command and the
/// platform. The platform is a parameter, so every platform runs this.
#[test]
fn a_command_no_platform_sandbox_confines_is_refused_by_name() {
    let refused = ah_cli::sandbox_selection::platform_sandbox_unavailable(
        "a command in an AgentHarborFS branch",
        "freebsd",
    );
    assert_eq!(refused.ids(), ["sandbox_field_not_enforced"]);
    let text = refused.to_string();
    assert!(
        text.contains("AgentHarborFS branch cannot be confined on freebsd yet"),
        "{text}"
    );
}
