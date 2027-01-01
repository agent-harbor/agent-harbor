// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a Linux `local` sandbox hides of the logins Agent Harbor keeps on the
//! host (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.2): the homes it
//! manages for agents, and the credential registry where the host's
//! configuration puts it. And the launches it refuses because they name a
//! credential folder or `/`, or copy a workspace that holds a hidden place.
//!
//! Each case runs the real `ah` binary, `ah sandbox` and `ah agent start`, on
//! a planted login. A small shell script reads the login and reports yes or
//! no. It runs outside the sandbox first and must find the login there, so a
//! login it does not find inside is hidden, not missing. The logins are made
//! up, and no case prints one.
//!
//! **Mocks, and why.** `ah agent start` launches a stand-in `claude`
//! (`AH_CLAUDE_BINARY`, a shell script) whose only act is that script: the
//! question is what the sandbox around an agent shows, not what the agent
//! does. Everything else is real: the `ah` binary, its configuration, the
//! folders and the sandbox.
//!
//! **What the host must have.** Unprivileged user namespaces, a user systemd
//! manager that delegates a cgroup to a scope (as for every `local` sandbox),
//! `git` and `sh`. Everything the tests write is below their own temporary
//! folder, which is the home of every command they start.
//!
//! Run with `just test-rust-package-focused ah-cli -E
//! "binary_id(=ah-cli::sandbox_hidden_logins_linux)"`.

#![cfg(target_os = "linux")]

use std::io::{BufRead as _, Write as _};
use std::os::fd::{AsRawFd as _, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use ah_process_output::ReliableOutput as _;

const AH: &str = env!("CARGO_BIN_EXE_ah");

/// What every planted file holds, behind a comment sign so that a file Agent
/// Harbor itself reads stays a valid one.
const PLANTED: &str = "# not-a-real-key\n";

/// How long one side of a running sandbox waits for the other, which can take
/// long on a busy host. The wait ends as soon as the sign is there.
const PATIENCE: Duration = Duration::from_secs(600);

/// How a sandbox is started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Launcher {
    Sandbox,
    AgentStart,
}

const BOTH: [Launcher; 2] = [Launcher::Sandbox, Launcher::AgentStart];

/// One test's temporary home and log.
struct Harness {
    scratch: tempfile::TempDir,
    /// Whether the commands run with `AH_HOME`, a folder outside the XDG ones.
    with_ah_home: bool,
    launches: std::cell::Cell<u32>,
    log_path: PathBuf,
    log: std::cell::RefCell<std::fs::File>,
}

impl Harness {
    fn new(test: &str, with_ah_home: bool) -> Self {
        let scratch = tempfile::Builder::new()
            .prefix("ah-hidden-logins-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("scratch folder");
        for dir in ["home", "ah", "bin"] {
            std::fs::create_dir_all(scratch.path().join(dir)).expect("scratch subfolder");
        }
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/sandbox_hidden_logins_linux");
        std::fs::create_dir_all(&log_dir).expect("log folder");
        let log_path = log_dir.join(format!("{test}-{}.log", std::process::id()));
        let log = std::fs::File::create(&log_path).expect("log file");
        Self {
            scratch,
            with_ah_home,
            launches: std::cell::Cell::new(0),
            log_path,
            log: std::cell::RefCell::new(log),
        }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.scratch.path().join(relative)
    }

    /// The state root the commands use.
    fn state_root(&self) -> PathBuf {
        if self.with_ah_home {
            self.path("ah")
        } else {
            self.path("home/.agent-harbor")
        }
    }

    /// The configuration folder the commands use.
    fn config_folder(&self) -> PathBuf {
        if self.with_ah_home {
            self.path("ah")
        } else {
            self.path("home/.config/agent-harbor")
        }
    }

    /// Have the user configuration put the registry in `storage_path`.
    fn configure_registry(&self, storage_path: &str) {
        self.configure(&format!("[credentials]\nstorage-path = {storage_path:?}\n"));
    }

    /// Write the user configuration.
    fn configure(&self, text: &str) {
        let folder = self.config_folder();
        std::fs::create_dir_all(&folder).expect("configuration folder");
        std::fs::write(folder.join("config.toml"), text).expect("user configuration");
    }

    fn note(&self, text: impl AsRef<str>) {
        let _ = writeln!(self.log.borrow_mut(), "{}", text.as_ref());
    }

    fn fail(&self, message: impl AsRef<str>) -> ! {
        self.note(format!("FAILED: {}", message.as_ref()));
        let size = std::fs::metadata(&self.log_path).map(|meta| meta.len()).unwrap_or(0);
        panic!(
            "{}\nfull log: {} ({size} bytes)",
            message.as_ref(),
            self.log_path.display()
        );
    }

    /// A fresh git workspace for one launch.
    fn workspace(&self) -> PathBuf {
        let number = self.launches.get() + 1;
        self.launches.set(number);
        let workspace = self.path(&format!("workspace-{number}"));
        self.make_repository(&workspace);
        workspace
    }

    /// Make `workspace` a git repository with one commit.
    fn make_repository(&self, workspace: &Path) {
        std::fs::create_dir_all(workspace).expect("workspace");
        let commit = [
            "-c",
            "user.name=T",
            "-c",
            "user.email=test-user",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "x",
        ];
        for args in [&["init", "-q"][..], &commit[..]] {
            let status = Command::new("git")
                .args(args)
                .current_dir(workspace)
                .env("HOME", self.path("home"))
                .status()
                .expect("git");
            if !status.success() {
                self.fail(format!("git {args:?} in {}", workspace.display()));
            }
        }
    }

    /// Have every Git worktree of `workspace` leave a mark when it is made, at
    /// the path returned. The mark stays when the worktree is removed again.
    fn mark_copies(&self, workspace: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;

        let number = self.launches.get() + 1;
        self.launches.set(number);
        let mark = self.path(&format!("copied-{number}"));
        let hooks = workspace.join(".git/hooks");
        std::fs::create_dir_all(&hooks).expect("folder of hooks");
        let hook = hooks.join("post-checkout");
        std::fs::write(&hook, format!("#!/bin/sh\n: > {}\n", quoted(&mark))).expect("hook");
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        mark
    }

    /// [`Self::launch_with`], on a Git worktree that the launch makes of
    /// `workspace`.
    fn launch_on_a_copy(
        &self,
        launcher: Launcher,
        workspace: &Path,
        script: &str,
        prepare: &dyn Fn(&mut Command),
    ) -> Output {
        let mut command = match launcher {
            Launcher::Sandbox => {
                let mut command = self.ah(workspace);
                command.args(["sandbox", "--fs-snapshots", "git", "--", "/bin/sh", "-c"]);
                command.arg(script);
                command
            }
            Launcher::AgentStart => {
                let copy = ["worktree", "--fs-snapshots", "git"];
                self.agent_start_on(workspace, &copy, &[], script)
            }
        };
        // The worktrees lie in the test's folder, and no daemon is started.
        command.env("AH_CACHE_HOME", self.path("cache")).env("AH_DAEMON_INPROC", "1");
        prepare(&mut command);
        let output = command.reliable_output().expect("ah");
        self.note(format!(
            "== {launcher:?} on a copy of {}: {:?}\n{}",
            workspace.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
        output
    }

    /// A launch on a copy of `workspace` that must be refused, saying
    /// `reason`, before the copy is made.
    fn refused_before_the_copy(
        &self,
        launcher: Launcher,
        workspace: &Path,
        reason: &str,
        prepare: &dyn Fn(&mut Command),
    ) {
        let copied = self.mark_copies(workspace);
        let ran = copied.with_extension("ran");
        let script = format!(": > {}", quoted(&ran));
        let output = self.launch_on_a_copy(launcher, workspace, &script, prepare);
        self.check_refusal(launcher, &[], &ran, &output, reason);
        if copied.exists() {
            self.fail(format!(
                "{launcher:?}: {} was copied before the refusal",
                workspace.display()
            ));
        }
    }

    /// An `ah` command in the temporary home, without the caller's session,
    /// folders and sandbox settings.
    fn ah(&self, workspace: &Path) -> Command {
        let mut command = Command::new(AH);
        command
            .current_dir(workspace)
            .env("HOME", self.path("home"))
            .env("_AH_TEST_HOME", self.path("home"))
            .env("RUST_LOG", "warn")
            .env("AH_LEAK_GC_ENABLED", "0")
            .env("AH_CMDTRACE_LOG", "0")
            .env("STACKABLE_HOOKS_LOG", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for name in [
            "AH_HOME",
            "AH_DAEMON_DB_PATH",
            "AH_USER_CONFIG_LOCATION",
            "AH_MANAGED_CONFIG",
            "XDG_CACHE_HOME",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "CARGO_HOME",
            "GOPATH",
            "RUSTUP_HOME",
            "AH_SANDBOX_PROFILE",
            "AH_SANDBOX_DEBUG",
            "AH_SANDBOX_VIA_DAEMON",
            "AH_TASK_MANAGER_SOCKET",
            "AH_CMDTRACE_SOCKET",
            "AH_CMDTRACE_SESSION_SOCKET",
            "AH_CMDTRACE_PARENT_SOCKET",
            "AH_RECORDER_IPC_SOCKET",
            "AH_SESSION_ID",
            "AH_NOTIFICATION_SOCKET",
            "AH_BRANCH_ID",
            "AH_BRANCH_PATH",
            "AH_BRANCH_EXEC_PATH",
            "AH_BRANCH_BINDING",
            "IN_AGENT_SHELL",
        ] {
            command.env_remove(name);
        }
        if self.with_ah_home {
            command.env("AH_HOME", self.path("ah"));
        }
        command
    }

    /// Run `script` with `/bin/sh` in a sandbox of `launcher`, with `flags`.
    fn launch(&self, launcher: Launcher, workspace: &Path, flags: &[&str], script: &str) -> Output {
        self.launch_with(launcher, workspace, flags, script, &|_| ())
    }

    /// [`Self::launch`], with the command changed by `prepare`.
    fn launch_with(
        &self,
        launcher: Launcher,
        workspace: &Path,
        flags: &[&str],
        script: &str,
        prepare: &dyn Fn(&mut Command),
    ) -> Output {
        let mut command = match launcher {
            Launcher::Sandbox => {
                let mut command = self.ah(workspace);
                command
                    .arg("sandbox")
                    .args(flags)
                    .args(["--fs-snapshots", "disable", "--", "/bin/sh", "-c"])
                    .arg(script);
                command
            }
            Launcher::AgentStart => self.agent_start(workspace, flags, script),
        };
        prepare(&mut command);
        let output = command.reliable_output().expect("ah");
        self.note(format!(
            "== {launcher:?} {flags:?} in {}: {:?}\n-- stdout --\n{}\n-- stderr --\n{}",
            workspace.display(),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        output
    }

    /// A launch that must be refused: its command does not run, and the error
    /// says `reason`.
    fn refused(
        &self,
        launcher: Launcher,
        flags: &[&str],
        reason: &str,
        prepare: &dyn Fn(&mut Command),
    ) {
        self.refused_in(launcher, &self.workspace(), flags, reason, prepare);
    }

    /// [`Self::refused`], in `workspace`.
    fn refused_in(
        &self,
        launcher: Launcher,
        workspace: &Path,
        flags: &[&str],
        reason: &str,
        prepare: &dyn Fn(&mut Command),
    ) {
        let ran = workspace.join("ran");
        let script = format!(": > {}", quoted(&ran));
        let output = self.launch_with(launcher, workspace, flags, &script, prepare);
        self.check_refusal(launcher, flags, &ran, &output, reason);
    }

    /// The command that would have left `ran` did not run, and the error says
    /// `reason`.
    fn check_refusal(
        &self,
        launcher: Launcher,
        flags: &[&str],
        ran: &Path,
        output: &Output,
        reason: &str,
    ) {
        if ran.exists() || output.status.success() {
            self.fail(format!("{launcher:?} {flags:?}: the sandbox started"));
        }
        let errors = String::from_utf8_lossy(&output.stderr).into_owned();
        if !errors.contains(reason) {
            self.fail(format!(
                "{launcher:?} {flags:?}: the refusal does not say {reason:?}: {errors}"
            ));
        }
    }

    /// `ah agent start` of a stand-in `claude` whose only act is `script`.
    fn agent_start(&self, workspace: &Path, flags: &[&str], script: &str) -> Command {
        self.agent_start_on(workspace, &["in-place"], flags, script)
    }

    /// [`Self::agent_start`], with `working_copy` after `--working-copy`.
    fn agent_start_on(
        &self,
        workspace: &Path,
        working_copy: &[&str],
        flags: &[&str],
        script: &str,
    ) -> Command {
        use std::os::unix::fs::PermissionsExt as _;

        let agent = self.path(&format!("bin/claude-{}", self.launches.get()));
        std::fs::write(
            &agent,
            format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = \"--version\" ]; then echo '1.2.3 (Claude Code)'; exit 0; fi\n\
                 {script}\n"
            ),
        )
        .expect("stand-in agent");
        std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let mut command = self.ah(workspace);
        command
            .args(["agent", "start", "--agent", "claude", "--sandbox"])
            .args(flags)
            .args(["--non-interactive", "--no-record", "--working-copy"])
            .args(working_copy)
            .args(["--prompt", "hi", "--cwd"])
            .arg(workspace)
            // Without the wrapper that records the agent's requests: its
            // program lies outside the narrow host view.
            .env("AH_REQUEST_CAPTURE", "0")
            .env("AH_CLAUDE_BINARY", &agent)
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key");
        command
    }

    /// Run `probes` outside every sandbox, then in one of each of
    /// `launchers`, and compare the reports: outside each must say
    /// [`Probe::outside`], inside [`Probe::inside`].
    fn check(&self, launchers: &[Launcher], flags: &[&str], probes: &[Probe]) {
        self.check_with(launchers, flags, probes, &|_| ());
    }

    /// [`Self::check`], with each command, the one outside too, changed by
    /// `prepare`.
    fn check_with(
        &self,
        launchers: &[Launcher],
        flags: &[&str],
        probes: &[Probe],
        prepare: &dyn Fn(&mut Command),
    ) {
        self.check_outside(probes, prepare);
        for launcher in launchers {
            let workspace = self.workspace();
            let report = workspace.join("report");
            let script = script(probes, &report);
            let output = self.launch_with(*launcher, &workspace, flags, &script, prepare);
            self.compare(*launcher, &output, &report, probes);
        }
    }

    /// [`Self::check_with`] with the profile `narrow` ([`NARROW`]), with both
    /// launchers. The configuration must hold it.
    fn check_narrow(&self, probes: &[Probe], prepare: &dyn Fn(&mut Command)) {
        // The stand-in agent lies outside that view, so the launch is given it.
        let agents = self.path("bin");
        let given = [
            "--sandbox-profile",
            "narrow",
            "--mount-ro",
            agents.to_str().expect("a UTF-8 path"),
        ];
        self.check_with(&[Launcher::Sandbox], &given[..2], probes, prepare);
        self.check_with(&[Launcher::AgentStart], &given, probes, prepare);
    }

    /// The control: the script itself finds what `probes` plant.
    fn check_outside(&self, probes: &[Probe], prepare: &dyn Fn(&mut Command)) {
        let report = self.path(&format!("outside-{}", self.launches.get()));
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(script(probes, &report));
        prepare(&mut command);
        let status = command.status().expect("sh");
        let text = std::fs::read_to_string(&report).unwrap_or_default();
        self.note(format!("== outside: {status:?}\n{text}"));
        for probe in probes {
            let expected = format!("{}={}", probe.label, probe.outside);
            if !text.lines().any(|line| line == expected) {
                self.fail(format!(
                    "outside the sandbox the report must say {expected}, or the case proves \
                     nothing: {text}"
                ));
            }
        }
    }

    /// Every line the sandboxed script reported must be the expected one.
    fn compare(&self, launcher: Launcher, output: &Output, report: &Path, probes: &[Probe]) {
        let text = std::fs::read_to_string(report).unwrap_or_default();
        self.note(format!("== {launcher:?} reports\n{text}"));
        for probe in probes {
            let prefix = format!("{}=", probe.label);
            let found: Vec<&str> =
                text.lines().filter_map(|line| line.strip_prefix(&prefix)).collect();
            if found.is_empty() {
                self.fail(format!(
                    "{launcher:?}: the command did not report on {} (exit {:?})",
                    probe.label, output.status
                ));
            }
            if found.iter().any(|answer| *answer != probe.inside) {
                self.fail(format!(
                    "{launcher:?}: {} must be {} in the sandbox, reported {found:?}",
                    probe.label, probe.inside
                ));
            }
        }
    }
}

/// One question the script answers with a line `<label>=<answer>`.
struct Probe {
    label: String,
    question: Question,
    outside: &'static str,
    inside: &'static str,
}

enum Question {
    /// Whether the planted login can be read at this path.
    Read(PathBuf),
    /// Whether there is anything at this path.
    Exists(PathBuf),
}

impl Probe {
    /// `path` is readable outside and not inside.
    fn hidden(label: &str, path: &Path) -> Self {
        Self {
            label: label.to_string(),
            question: Question::Read(path.to_path_buf()),
            outside: "readable",
            inside: "not-readable",
        }
    }

    /// `path` is readable outside and inside.
    fn open(label: &str, path: &Path) -> Self {
        Self {
            inside: "readable",
            ..Self::hidden(label, path)
        }
    }

    /// There is something at `path` outside and inside.
    fn present(label: &str, path: &Path) -> Self {
        Self {
            inside: "there",
            ..Self::absent(label, path)
        }
    }

    /// There is something at `path` outside, and nothing inside.
    fn absent(label: &str, path: &Path) -> Self {
        Self {
            label: label.to_string(),
            question: Question::Exists(path.to_path_buf()),
            outside: "there",
            inside: "not-there",
        }
    }
}

/// The shell script that answers `probes` in `report`. It appends, so a
/// second run of the stand-in agent cannot replace what the first one saw.
fn script(probes: &[Probe], report: &Path) -> String {
    let report = quoted(report);
    let mut script = String::new();
    for probe in probes {
        let label = &probe.label;
        script.push_str(&match &probe.question {
            // Shell builtins alone, so a missing tool is no answer.
            Question::Read(path) => format!(
                "line=; {{ IFS= read -r line < {}; }} 2>/dev/null\n\
                 case \"$line\" in\n\
                 *not-a-real-key*) echo '{label}=readable' ;;\n\
                 *) echo '{label}=not-readable' ;;\n\
                 esac >> {report}\n",
                quoted(path)
            ),
            Question::Exists(path) => format!(
                "if [ -e {} ]; then echo '{label}=there'; else echo '{label}=not-there'; fi \
                 >> {report}\n",
                quoted(path)
            ),
        });
    }
    script
}

/// `path` as one word of a shell script.
fn quoted(path: &Path) -> String {
    let text = path.to_str().expect("a UTF-8 path");
    assert!(!text.contains('\''), "a path without quotes: {text}");
    format!("'{text}'")
}

/// Write a made-up login to `path`: a list of accounts without any, where the
/// name asks for one.
fn plant(path: &Path) {
    let mut text = PLANTED.to_string();
    if path.ends_with("accounts.toml") {
        text.push_str("accounts = []\n");
    }
    std::fs::create_dir_all(path.parent().expect("a file in a folder")).expect("folder");
    std::fs::write(path, text).expect("planted login");
}

/// Replace `path` as most programs write a login: a new file, renamed over the
/// old one.
fn replace(path: &Path) {
    let new = path.with_extension("new");
    plant(&new);
    if path.ends_with("accounts.toml") {
        std::fs::write(&new, format!("{PLANTED}accounts = []\n")).expect("new list of accounts");
    }
    std::fs::rename(&new, path).expect("rename over the old file");
}

/// Plant `relative` in the state root, with and without `AH_HOME`, and check
/// that no sandbox shows it.
fn hidden_in_the_state_root(test: &str, relative: &str) {
    for with_ah_home in [true, false] {
        let harness = Harness::new(&format!("{test}-{with_ah_home}"), with_ah_home);
        let login = harness.state_root().join(relative);
        plant(&login);
        harness.check(&BOTH, &[], &[Probe::hidden("login", &login)]);
    }
}

/// The same for the configuration folder.
fn hidden_in_the_config_folder(test: &str, relative: &str) {
    for with_ah_home in [true, false] {
        let harness = Harness::new(&format!("{test}-{with_ah_home}"), with_ah_home);
        let login = harness.config_folder().join(relative);
        plant(&login);
        harness.check(&BOTH, &[], &[Probe::hidden("login", &login)]);
    }
}

/// The same for the registry in a folder the user configuration names.
fn hidden_in_the_configured_registry(test: &str, relative: &str) {
    for with_ah_home in [true, false] {
        let harness = Harness::new(&format!("{test}-{with_ah_home}"), with_ah_home);
        let registry = harness.path("home/accounts");
        harness.configure_registry(registry.to_str().expect("a UTF-8 path"));
        let login = registry.join(relative);
        plant(&login);
        harness.check(&BOTH, &[], &[Probe::hidden("login", &login)]);
    }
}

#[test]
fn another_agents_managed_home_is_hidden() {
    hidden_in_the_state_root("managed-home", "agents/codex/.codex/auth.json");
}

#[test]
fn another_accounts_projection_home_is_hidden() {
    hidden_in_the_state_root(
        "projection-home",
        "host-home-credentials/codex-someone-0123/.codex/auth.json",
    );
}

/// With `AH_HOME` set, the homes in the default state root are hidden too.
#[test]
fn managed_homes_in_the_default_state_root_are_hidden_beside_ah_home() {
    let harness = Harness::new("default-state-root", true);
    let login = harness.path("home/.agent-harbor/agents/codex/.codex/auth.json");
    plant(&login);
    harness.check(&BOTH, &[], &[Probe::hidden("login", &login)]);
}

/// The launched agent reads its own home; the home beside it is hidden.
#[test]
fn the_launched_agent_reads_its_own_home_alone() {
    for with_ah_home in [true, false] {
        let harness = Harness::new(&format!("own-home-{with_ah_home}"), with_ah_home);
        let agents = harness.state_root().join("agents");
        let own = agents.join("claude").join("own-login");
        let other = agents.join("codex").join("other-login");
        plant(&own);
        plant(&other);
        harness.check(
            &[Launcher::AgentStart],
            &[],
            &[Probe::open("own", &own), Probe::hidden("other", &other)],
        );
        harness.check(&[Launcher::Sandbox], &[], &[Probe::hidden("own", &own)]);
    }
}

/// The folder of the homes can be a link: what it leads to is hidden. An
/// agent's launch takes a folder of its own alone, so it is refused.
#[test]
fn managed_homes_behind_a_link_are_hidden() {
    let harness = Harness::new("linked-homes", true);
    let real = harness.path("home/real-homes");
    std::fs::create_dir_all(&real).expect("folder of the homes");
    std::os::unix::fs::symlink(&real, harness.path("ah/agents")).expect("link");
    let other = real.join("codex").join("other-login");
    plant(&other);
    let named = harness.path("ah/agents/codex/other-login");
    harness.check(
        &[Launcher::Sandbox],
        &[],
        &[
            Probe::hidden("other", &other),
            Probe::hidden("other-by-name", &named),
        ],
    );
    harness.refused(
        Launcher::AgentStart,
        &[],
        "must be a directory of its own",
        &|_| (),
    );
}

/// A launch that is given the whole state root to write to still does not
/// show the logins in it.
#[test]
fn logins_in_a_state_root_the_launch_may_write_are_hidden() {
    let harness = Harness::new("granted-root", true);
    let home = harness.path("ah/agents/codex/.codex/auth.json");
    let key = harness.path("ah/credentials/keys/someone.json");
    plant(&home);
    plant(&key);
    let root = harness.path("ah");
    harness.check(
        &BOTH,
        &["--mount-rw", root.to_str().expect("a UTF-8 path")],
        &[Probe::hidden("home", &home), Probe::hidden("key", &key)],
    );
}

#[test]
fn the_default_registrys_vault_is_hidden() {
    hidden_in_the_config_folder("default-vault", "credentials/vault/planted");
}

#[test]
fn the_default_registrys_keys_are_hidden() {
    hidden_in_the_config_folder("default-keys", "credentials/keys/someone.json");
}

#[test]
fn the_default_registrys_unfinished_logins_are_hidden() {
    hidden_in_the_config_folder("default-temp", "credentials/temp/login/auth.json");
}

#[test]
fn the_default_registrys_list_of_accounts_is_hidden() {
    hidden_in_the_config_folder("default-accounts", "credentials/accounts.toml");
}

#[test]
fn the_stored_server_keys_are_hidden() {
    hidden_in_the_config_folder("server-keys", "keys/someone.apikey");
}

#[test]
fn the_stored_setup_token_is_hidden() {
    hidden_in_the_config_folder("setup-token", "claude/setup-token");
}

#[test]
fn the_publishers_signing_seed_is_hidden() {
    hidden_in_the_config_folder("publisher-seed", "extensions/publisher.seed");
}

#[test]
fn the_configured_registrys_vault_is_hidden() {
    hidden_in_the_configured_registry("configured-vault", "vault/planted");
}

#[test]
fn the_configured_registrys_keys_are_hidden() {
    hidden_in_the_configured_registry("configured-keys", "keys/someone.json");
}

#[test]
fn the_configured_registrys_unfinished_logins_are_hidden() {
    hidden_in_the_configured_registry("configured-temp", "temp/login/auth.json");
}

#[test]
fn the_configured_registrys_list_of_accounts_is_hidden() {
    hidden_in_the_configured_registry("configured-accounts", "accounts.toml");
}

/// The registry beside a user configuration file in another place is hidden:
/// where the launch takes its accounts from it, and where `storage-path` or
/// `AH_HOME` names another registry.
#[test]
fn the_registry_beside_a_moved_user_configuration_is_hidden() {
    for (case, with_ah_home, elsewhere) in [
        ("used", false, false),
        ("storage-path", false, true),
        ("ah-home", true, false),
    ] {
        let harness = Harness::new(&format!("moved-config-{case}"), with_ah_home);
        let folder = harness.path("home/moved");
        let registry = folder.join("credentials");
        let logins = [
            ("vault", registry.join("vault/planted")),
            ("keys", registry.join("keys/someone.json")),
            ("temp", registry.join("temp/login/auth.json")),
            ("accounts", registry.join("accounts.toml")),
        ];
        for (_, login) in &logins {
            plant(login);
        }
        // The folder itself is shown.
        let file = folder.join("file");
        plant(&file);
        let text = if elsewhere {
            let storage_path = harness.path("home/accounts");
            format!("[credentials]\nstorage-path = {storage_path:?}\n")
        } else {
            String::new()
        };
        let config = folder.join("config.toml");
        std::fs::write(&config, text).expect("user configuration");
        let mut probes = vec![Probe::open("file", &file)];
        probes.extend(logins.iter().map(|(label, login)| Probe::hidden(label, login)));
        harness.check_with(&BOTH, &[], &probes, &|command| {
            command.env("AH_USER_CONFIG_LOCATION", &config);
        });
    }
}

/// `storage-path` can be a link: the place it leads to is hidden, under both
/// names.
#[test]
fn a_configured_registry_behind_a_link_is_hidden() {
    let harness = Harness::new("linked-registry", true);
    let real = harness.path("home/real-registry");
    let named = harness.path("home/accounts");
    let login = real.join("keys").join("someone.json");
    plant(&login);
    std::os::unix::fs::symlink(&real, &named).expect("link");
    harness.configure_registry(named.to_str().expect("a UTF-8 path"));
    harness.check(
        &BOTH,
        &[],
        &[
            Probe::hidden("real", &login),
            Probe::hidden("named", &named.join("keys").join("someone.json")),
        ],
    );
}

/// A registry whose place is not known refuses the sandbox: its command does
/// not run.
#[test]
fn a_registry_that_cannot_be_found_refuses_the_sandbox() {
    let harness = Harness::new("unknown-registry", true);
    let nowhere = harness.path("home/nowhere");
    std::os::unix::fs::symlink(harness.path("home/missing"), &nowhere).expect("link");
    let nowhere = nowhere.to_str().expect("a UTF-8 path").to_string();
    let known = harness.path("home/accounts");
    let cases = [
        (known.to_str().expect("a UTF-8 path"), None),
        ("accounts", Some("must be an absolute path")),
        (nowhere.as_str(), Some("cannot be resolved")),
    ];
    for (storage_path, refusal) in cases {
        harness.configure_registry(storage_path);
        for launcher in BOTH {
            if let Some(refusal) = refusal {
                harness.refused(launcher, &[], refusal, &|_| ());
                continue;
            }
            // The control: with a known place the command runs.
            let workspace = harness.workspace();
            let ran = workspace.join("ran");
            harness.launch(launcher, &workspace, &[], &format!(": > {}", quoted(&ran)));
            if !ran.exists() {
                harness.fail(format!("{launcher:?}: the command must run"));
            }
        }
    }
}

/// A `storage-path` of another kind in the user's configuration fails the
/// schema, so the configuration drops the whole file and reads the key as
/// unset: the registry's place is not known, and the sandbox is refused,
/// naming the file and the key; its command does not run.
#[test]
fn a_registry_path_of_another_kind_refuses_the_sandbox() {
    let harness = Harness::new("registry-path-kind", true);
    harness.configure("[credentials]\nstorage-path = 5\n");
    let file = harness.config_folder().join("config.toml");
    let refusal = format!(
        "the credential registry is not known: configuration_layer_invalid: the User-scope \
         configuration layer at {} is not a valid configuration layer, so it contributed \
         nothing to the resolved configuration — credentials.storage-path: ",
        file.display()
    );
    for launcher in BOTH {
        harness.refused(launcher, &[], &refusal, &|_| ());
    }
}

/// A file whose value of another kind at a protected table is ignored, the
/// rest of it applying, and that mentions `storage-path`: the registry's
/// place may have been in what was ignored, so the sandbox is refused, naming
/// the file and the ignored key. The same ignored value in a file that does
/// not mention the registry stops no launch.
///
/// The key's own value cannot be ignored this way from a host file: the
/// schema refuses a `[credentials]` table or `storage-path` of another kind
/// first, and the whole file is dropped
/// ([`a_registry_path_of_another_kind_refuses_the_sandbox`]).
#[test]
fn an_ignored_value_in_a_file_naming_the_registry_refuses_the_sandbox() {
    let harness = Harness::new("registry-value-ignored", true);
    let registry = harness.path("registry");
    harness.configure("network = []\n");
    for launcher in BOTH {
        let workspace = harness.workspace();
        let ran = workspace.join("ran");
        harness.launch(launcher, &workspace, &[], &format!(": > {}", quoted(&ran)));
        if !ran.exists() {
            harness.fail(format!(
                "{launcher:?}: the command must run when the file does not mention the registry"
            ));
        }
    }
    harness.configure(&format!(
        "network = []\n\n[credentials]\nstorage-path = {registry:?}\n"
    ));
    let file = harness.config_folder().join("config.toml");
    let refusal = format!(
        "the credential registry is not known: configuration_value_ignored: the User-scope \
         configuration layer at {} has a value of another kind at or above a protected key, \
         so that value is ignored and the rest of the layer applies — network: ",
        file.display()
    );
    for launcher in BOTH {
        harness.refused(launcher, &[], &refusal, &|_| ());
    }
}

/// Start a sandbox, have `act` change the host once its command runs, and only
/// then let the command answer `probes`.
fn check_after(harness: &Harness, launcher: Launcher, probes: &[Probe], act: impl Fn() + Sync) {
    let workspace = harness.workspace();
    let [ready, go, report] = ["ready", "go", "report"].map(|name| workspace.join(name));
    let script = format!(
        ": > {}\n\
         n=0\n\
         while [ ! -e {} ] && [ $n -lt {} ]; do sleep 1; n=$((n+1)); done\n\
         [ -e {} ] || exit 1\n\
         {}",
        quoted(&ready),
        quoted(&go),
        PATIENCE.as_secs(),
        quoted(&go),
        script(probes, &report)
    );
    let output = std::thread::scope(|scope| {
        // The other half of the exchange, beside the launch it waits for.
        let (ready, go, act) = (&ready, &go, &act);
        let acting = scope.spawn(move || {
            let started = Instant::now();
            while !ready.exists() {
                if started.elapsed() > PATIENCE {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            act();
            std::fs::write(go, "").expect("tell the sandbox to go on");
            true
        });
        let output = harness.launch(launcher, &workspace, &[], &script);
        if !acting.join().expect("the acting thread") {
            harness.fail(format!("{launcher:?}: the command did not start"));
        }
        output
    });
    harness.check_outside(probes, &|_| ());
    harness.compare(launcher, &output, &report, probes);
}

/// Logins written while the sandbox runs, into folders that did not exist
/// before it started, are hidden from it.
#[test]
fn logins_written_while_the_sandbox_runs_are_hidden() {
    for launcher in BOTH {
        let harness = Harness::new(&format!("later-{launcher:?}"), true);
        let registry = harness.path("home/accounts");
        harness.configure_registry(registry.to_str().expect("a UTF-8 path"));
        let logins = [
            ("home", harness.path("ah/agents/codex/.codex/auth.json")),
            (
                "projection",
                harness.path("ah/host-home-credentials/someone/auth.json"),
            ),
            ("registry", registry.join("keys/someone.json")),
            ("accounts", registry.join("accounts.toml")),
            (
                "default-registry",
                harness.path("ah/credentials/keys/someone.json"),
            ),
            ("server-key", harness.path("ah/keys/someone.apikey")),
            ("setup-token", harness.path("ah/claude/setup-token")),
            // The default configuration folder beside `AH_HOME`, which an
            // `ah` run without `AH_HOME` writes to.
            (
                "default-folder-registry",
                harness.path("home/.config/agent-harbor/credentials/keys/someone.json"),
            ),
            (
                "default-folder-server-key",
                harness.path("home/.config/agent-harbor/keys/someone.apikey"),
            ),
            (
                "default-folder-setup-token",
                harness.path("home/.config/agent-harbor/claude/setup-token"),
            ),
        ];
        let probes = logins.each_ref().map(|(label, path)| Probe::hidden(label, path));
        check_after(&harness, launcher, &probes, || {
            for (_, path) in &logins {
                plant(path);
            }
        });
    }
}

/// A login that the host replaces by a rename while the sandbox runs stays
/// hidden from it.
#[test]
fn logins_replaced_while_the_sandbox_runs_are_hidden() {
    for with_ah_home in [true, false] {
        for launcher in BOTH {
            let test = format!("replaced-{with_ah_home}-{launcher:?}");
            let harness = Harness::new(&test, with_ah_home);
            let registry = harness.path("home/accounts");
            harness.configure_registry(registry.to_str().expect("a UTF-8 path"));
            let config = harness.config_folder();
            let homes = harness.state_root().join("agents");
            let logins = [
                ("home", homes.join("codex/.codex/auth.json")),
                ("accounts", registry.join("accounts.toml")),
                ("default-accounts", config.join("credentials/accounts.toml")),
                ("server-key", config.join("keys/someone.apikey")),
                ("setup-token", config.join("claude/setup-token")),
            ];
            for (_, path) in &logins {
                plant(path);
            }
            let probes = logins.each_ref().map(|(label, path)| Probe::hidden(label, path));
            check_after(&harness, launcher, &probes, || {
                for (_, path) in &logins {
                    replace(path);
                }
            });
        }
    }
}

/// The user configuration is no login: a sandbox sees it, and when the host
/// replaces it by a rename, the new one. The sandbox shows its folder, not a
/// copy of the file. This is the default folder; one in `AH_HOME` lies in a
/// state root, which is hidden whole.
#[test]
fn a_replaced_user_configuration_is_seen() {
    for launcher in BOTH {
        let harness = Harness::new(&format!("config-{launcher:?}"), false);
        harness.configure("# the old one\n");
        let config = harness.config_folder().join("config.toml");
        // Readable means the new text: the old one has no planted word.
        let probes = [Probe::open("config", &config)];
        check_after(&harness, launcher, &probes, || replace(&config));
    }
}

/// Grant places that hold logins with `flag`, in every way that is refused.
fn refused_with_flag(test: &str, flag: &str, launchers: &[Launcher], more: &[&str]) {
    let harness = Harness::new(test, true);
    for launcher in launchers {
        let mut places = vec!["agents", "credentials/keys"];
        if *launcher == Launcher::AgentStart {
            // Another agent's home. A task's `rw-paths` and `ro-paths` reach
            // the launch as these flags too.
            places.push("agents/codex");
        }
        for place in places {
            let place = harness.path("ah").join(place);
            std::fs::create_dir_all(&place).expect("folder of logins");
            let mut flags = vec![flag, place.to_str().expect("a UTF-8 path")];
            flags.extend(more);
            harness.refused(*launcher, &flags, "holds credentials", &|_| ());
        }
    }
}

#[test]
fn a_writable_grant_of_logins_is_refused() {
    refused_with_flag("grant-rw", "--mount-rw", &BOTH, &[]);
}

#[test]
fn an_overlay_grant_of_logins_is_refused() {
    // Only the static mode takes an overlay at all.
    let more = ["--sandbox-mode", "static"];
    refused_with_flag("grant-overlay", "--overlay", &BOTH, &more);
}

/// `ah sandbox` has no read-only grants.
#[test]
fn a_read_only_grant_of_logins_is_refused() {
    refused_with_flag("grant-ro", "--mount-ro", &[Launcher::AgentStart], &[]);
}

#[test]
fn a_grant_of_logins_is_refused_in_static_mode() {
    refused_with_flag(
        "grant-static",
        "--mount-rw",
        &BOTH,
        &["--sandbox-mode", "static"],
    );
}

/// The command itself refuses, before it prepares anything. The launcher below
/// it would refuse with the second half of the sentence alone.
const WHOLE_TREE: &str = "the sandbox is not started: a sandbox cannot be given";

/// Give a link to `/` with `flag` to `ah agent start`, which refuses before it
/// asks for its cgroup.
fn link_to_the_whole_tree_refused(test: &str, flag: &str, more: &[&str]) {
    let harness = Harness::new(test, true);
    let root = harness.path("to-root");
    std::os::unix::fs::symlink("/", &root).expect("link");
    let mut flags = vec![flag, root.to_str().expect("a UTF-8 path")];
    flags.extend(more);
    harness.refused(Launcher::AgentStart, &flags, WHOLE_TREE, &|_| ());
}

#[test]
fn a_writable_link_to_the_whole_tree_is_refused() {
    link_to_the_whole_tree_refused("root-rw", "--mount-rw", &[]);
}

#[test]
fn an_overlay_link_to_the_whole_tree_is_refused() {
    // Only the static mode takes an overlay at all.
    link_to_the_whole_tree_refused("root-overlay", "--overlay", &STATIC);
}

#[test]
fn a_read_only_link_to_the_whole_tree_is_refused() {
    link_to_the_whole_tree_refused("root-ro", "--mount-ro", &[]);
}

/// `ah sandbox` asks for its cgroup first, so this needs a user systemd
/// manager. It has no read-only grants.
#[test]
fn ah_sandbox_refuses_a_link_to_the_whole_tree() {
    let harness = Harness::new("root-sandbox", true);
    let root = harness.path("to-root");
    std::os::unix::fs::symlink("/", &root).expect("link");
    let given = root.to_str().expect("a UTF-8 path");
    // Only the static mode takes an overlay at all.
    let overlay = ["--overlay", given, "--sandbox-mode", "static"];
    for flags in [&["--mount-rw", given][..], &overlay] {
        harness.refused(Launcher::Sandbox, flags, WHOLE_TREE, &|_| ());
    }
    for (key, mode) in [("rw-paths", "dynamic"), ("overlay-paths", "static")] {
        harness.configure(&format!("[sandbox]\nmode = {mode:?}\n{key} = [{root:?}]\n"));
        harness.refused(Launcher::Sandbox, &[], WHOLE_TREE, &|_| ());
    }
}

/// A link in `/tmp` to the home is no second view of it: what the sandbox
/// hides in the home is hidden under the link's name too, and the rest of the
/// home is there. A sandbox has a `/tmp` of its own, in which the link is made
/// again.
#[test]
fn a_link_in_tmp_to_the_home_shows_nothing_hidden() {
    let harness = Harness::new("tmp-link", true);
    let beside = tempfile::Builder::new()
        .prefix("ah-hidden-logins-")
        .tempdir_in("/tmp")
        .expect("folder in /tmp");
    let link = beside.path().join("to-home");
    std::os::unix::fs::symlink(harness.path("home"), &link).expect("link");
    let key = Path::new(".ssh/id_test");
    let file = Path::new("project/file");
    for planted in [key, file] {
        plant(&harness.path("home").join(planted));
    }
    let probes = [
        Probe::hidden("key", &harness.path("home").join(key)),
        Probe::hidden("key-by-link", &link.join(key)),
        Probe::open("file-by-link", &link.join(file)),
    ];
    let given = link.to_str().expect("a UTF-8 path");
    harness.check(&BOTH, &["--mount-rw", given], &probes);
}

/// The same where only a part of the home is given, so that in the default mode
/// the rest of it lies on the throwaway layer: a link in `/tmp` to `~/.config`
/// shows no login below it, by either name, and what is written by the link's
/// name arrives outside.
///
/// Falsifying mutation: attach a clone under the link's name instead of making
/// the link again (`kept_below`).
#[test]
fn a_link_in_tmp_to_a_part_of_the_home_shows_nothing_hidden() {
    let harness = Harness::new("tmp-link-part", true);
    let beside = tempfile::Builder::new()
        .prefix("ah-hidden-logins-")
        .tempdir_in("/tmp")
        .expect("folder in /tmp");
    let folder = harness.path("home/.config");
    let link = beside.path().join("to-config");
    std::os::unix::fs::symlink(&folder, &link).expect("link");
    let (key, file) = (Path::new("gcloud/key"), Path::new("tool/file"));
    for planted in [key, file] {
        plant(&folder.join(planted));
    }
    let probes = [
        Probe::hidden("key", &folder.join(key)),
        Probe::hidden("key-by-link", &link.join(key)),
        Probe::open("file-by-link", &link.join(file)),
    ];
    let given = link.to_str().expect("a UTF-8 path");
    for mode in [Vec::new(), STATIC.to_vec()] {
        let mut flags = vec!["--mount-rw", given];
        flags.extend(&mode);
        harness.check(&BOTH, &flags, &probes);
        for launcher in BOTH {
            let name = format!("tool/written-{launcher:?}-{}", mode.len());
            let script = format!("echo x > {}", quoted(&link.join(&name)));
            harness.launch(launcher, &harness.workspace(), &flags, &script);
            if !folder.join(&name).is_file() {
                harness.fail(format!("{launcher:?} {flags:?}: {name} did not arrive"));
            }
        }
    }
}

/// A folder given by a link in `/tmp` stays there when the sandbox hides the
/// folder around it: by `--blacklist`, and by the narrower host view.
#[test]
fn a_link_in_tmp_keeps_its_folder_below_a_hidden_one() {
    let harness = Harness::new("tmp-link-below-hidden", true);
    let beside = tempfile::Builder::new()
        .prefix("ah-hidden-logins-")
        .tempdir_in("/tmp")
        .expect("folder in /tmp");
    let link = beside.path().join("to-own");
    let around = harness.path("home/around");
    std::os::unix::fs::symlink(around.join("own"), &link).expect("link");
    let other = around.join("other/file");
    plant(&around.join("own/file"));
    plant(&other);
    let probes = [
        Probe::open("own-by-link", &link.join("file")),
        Probe::hidden("other", &other),
    ];
    let given = link.to_str().expect("a UTF-8 path");
    let hidden = around.canonicalize().expect("resolve the folder");
    let hidden = hidden.to_str().expect("a UTF-8 path");
    let flags = [
        STATIC[0],
        STATIC[1],
        "--blacklist",
        hidden,
        "--mount-rw",
        given,
    ];
    harness.check(&BOTH, &flags, &probes);
    harness.configure(NARROW);
    let narrow = ["--sandbox-profile", "narrow", "--mount-rw", given];
    harness.check(&[Launcher::Sandbox], &narrow, &probes);
}

/// A folder that the launch is given and also told to hide ends the start with
/// both launchers: named by its path, through a link, or by a link in it that
/// leads around it, by each flag and by the settings. Controls: a folder below
/// it is shown without the rest, and one around it with the hidden one covered.
#[test]
fn a_grant_of_a_blacklisted_folder_is_refused() {
    let harness = Harness::new("grant-blacklisted", true);
    let below = harness.path("srv/finance/open");
    plant(&below.join("file"));
    plant(&harness.path("srv/finance/secret"));
    plant(&harness.path("srv/file"));
    let srv = harness.path("srv").canonicalize().expect("resolve the folder");
    let hidden = srv.join("finance");
    let around = harness.path("to-srv");
    std::os::unix::fs::symlink(&srv, &around).expect("link");
    let to_hidden = harness.path("to-finance");
    std::os::unix::fs::symlink(&hidden, &to_hidden).expect("link");
    let up = hidden.join("up");
    std::os::unix::fs::symlink(&srv, &up).expect("link");
    let text = |path: &Path| path.to_str().expect("a UTF-8 path").to_string();
    let listed = text(&hidden);
    let flags = |flag: &str, path: &Path| -> Vec<String> {
        let mut flags = STATIC.map(String::from).to_vec();
        flags.extend(["--blacklist", &listed, flag, &text(path)].map(String::from));
        flags
    };
    let refused = "`--blacklist` or `blacklist-paths` hides it";
    for launcher in BOTH {
        for (flag, path) in [
            ("--mount-rw", &hidden),
            ("--mount-rw", &to_hidden),
            ("--mount-rw", &up),
            ("--overlay", &hidden),
        ] {
            let flags = flags(flag, path);
            let flags: Vec<&str> = flags.iter().map(String::as_str).collect();
            harness.refused(launcher, &flags, refused, &|_| ());
        }
        harness.configure(&format!(
            "[sandbox]\nmode = \"static\"\nblacklist-paths = [{listed:?}]\nrw-paths = [{listed:?}]\n"
        ));
        harness.refused(launcher, &[], refused, &|_| ());
        harness.configure("");
    }
    let read_only = flags("--mount-ro", &hidden);
    let read_only: Vec<&str> = read_only.iter().map(String::as_str).collect();
    harness.refused(Launcher::AgentStart, &read_only, refused, &|_| ());

    let secret = Probe::hidden("secret", &hidden.join("secret"));
    let given = flags("--mount-rw", &below);
    let given: Vec<&str> = given.iter().map(String::as_str).collect();
    harness.check(
        &BOTH,
        &given,
        &[Probe::open("below", &below.join("file")), secret],
    );
    let given = flags("--mount-rw", &around);
    let given: Vec<&str> = given.iter().map(String::as_str).collect();
    harness.check(
        &BOTH,
        &given,
        &[
            Probe::open("around", &around.join("file")),
            Probe::hidden("secret", &hidden.join("secret")),
            Probe::hidden("secret-by-link", &around.join("finance/secret")),
        ],
    );
}

/// So does a folder that is a data source the launch is not granted, and the
/// error names the source.
#[test]
fn a_grant_of_an_ungranted_data_source_is_refused() {
    let harness = Harness::new("grant-data-source", true);
    let source = harness.path("srv/finance");
    plant(&source.join("file"));
    let source = source.canonicalize().expect("resolve the folder");
    harness.configure(&format!(
        "[data-sources.\"directory:finance\"]\npath = {source:?}\n"
    ));
    let given = source.to_str().expect("a UTF-8 path");
    for launcher in BOTH {
        harness.refused(
            launcher,
            &["--mount-rw", given],
            "it is the data source directory:finance",
            &|_| (),
        );
    }
}

/// The refusal does not count what the launch adds itself: with the whole home
/// folder blacklisted the agent starts, and its own managed home in it is shown.
#[test]
fn an_agent_starts_with_its_managed_home_in_a_blacklisted_folder() {
    let harness = Harness::new("own-home-blacklisted", false);
    let home = harness.path("home");
    let own = home.join(".agent-harbor/agents/claude/own-login");
    let secret = home.join("private/file");
    plant(&own);
    plant(&secret);
    let hidden = home.canonicalize().expect("resolve the folder");
    let hidden = hidden.to_str().expect("a UTF-8 path");
    harness.check(
        &[Launcher::AgentStart],
        &[STATIC[0], STATIC[1], "--blacklist", hidden],
        &[Probe::open("own", &own), Probe::hidden("secret", &secret)],
    );
}

/// The control of the refusals above: an ordinary folder is given by the same
/// flags, through a link where the flag takes one, and the command runs.
#[test]
fn an_ordinary_folder_is_given_through_a_link() {
    let harness = Harness::new("ordinary-link", true);
    let folder = harness.path("ordinary");
    let seen = folder.join("file");
    plant(&seen);
    let link = harness.path("to-folder");
    std::os::unix::fs::symlink(&folder, &link).expect("link");
    let folder = folder.canonicalize().expect("resolve the folder");
    let probes = [Probe::open("seen", &seen)];
    let link = link.to_str().expect("a UTF-8 path");
    harness.check(&BOTH, &["--mount-rw", link], &probes);
    let overlay = ["--overlay", link, "--sandbox-mode", "static"];
    harness.check(&BOTH, &overlay, &probes);
    let folder = folder.to_str().expect("a UTF-8 path");
    harness.check(&[Launcher::AgentStart], &["--mount-ro", folder], &probes);
}

/// `rw-paths` and `overlay-paths` of a configuration are given like the flags.
#[test]
fn a_configured_link_to_the_whole_tree_is_refused() {
    let harness = Harness::new("root-configured", true);
    let root = harness.path("to-root");
    std::os::unix::fs::symlink("/", &root).expect("link");
    for (key, mode) in [("rw-paths", "dynamic"), ("overlay-paths", "static")] {
        harness.configure(&format!("[sandbox]\nmode = {mode:?}\n{key} = [{root:?}]\n"));
        harness.refused(Launcher::AgentStart, &[], WHOLE_TREE, &|_| ());
    }
}

/// `--cwd` is a grant too: the working directory is writable.
#[test]
fn a_working_directory_link_to_the_whole_tree_is_refused() {
    let harness = Harness::new("root-cwd", true);
    let root = harness.path("to-root");
    std::os::unix::fs::symlink("/", &root).expect("link");
    let ran = harness.path("ran");
    let script = format!(": > {}", quoted(&ran));
    let output = harness.agent_start(&root, &[], &script).reliable_output().expect("ah");
    harness.check_refusal(Launcher::AgentStart, &["--cwd"], &ran, &output, WHOLE_TREE);
}

/// The Cargo registry that the default mode shares with the host stays hidden in
/// a data source that the launch is not granted. The control: it is there when
/// no data source holds it.
///
/// Falsifying mutation: leave out the question to `tool_cache_is_hidden` where
/// the shared build caches are bound.
#[test]
fn a_shared_build_cache_in_an_ungranted_data_source_is_hidden() {
    let harness = Harness::new("shared-cache-data-source", true);
    let source = harness.path("srv/finance");
    plant(&source.join("registry/file"));
    let source = source.canonicalize().expect("resolve the folder");
    let file = source.join("registry/file");
    let check = |probe: Probe| {
        harness.check_with(&BOTH, &[], &[probe], &|command| {
            command.env("CARGO_HOME", &source);
        });
    };
    check(Probe::open("registry", &file));
    harness.configure(&format!(
        "[data-sources.\"directory:finance\"]\npath = {source:?}\n"
    ));
    check(Probe::hidden("registry", &file));
}

/// The same registry stays hidden in the default mode when a narrower host view
/// leaves its folder out. The controls: it is there with the whole host view,
/// and when the launch is given the folder.
///
/// Falsifying mutation: leave `args.host_view_hidden` out of the question to
/// `tool_cache_is_hidden` where the shared build caches are bound.
#[test]
fn a_shared_build_cache_outside_the_host_view_is_hidden() {
    let harness = Harness::new("shared-cache-narrow", true);
    let cargo = harness.path("srv/cargo");
    let file = cargo.join("registry/file");
    plant(&file);
    let name_cache = |command: &mut Command| {
        command.env("CARGO_HOME", &cargo);
    };
    let shown = [Probe::open("registry", &file)];
    harness.check_with(&BOTH, &[], &shown, &name_cache);

    harness.configure(&NARROW.replace("static", "dynamic"));
    harness.check_narrow(&[Probe::hidden("registry", &file)], &name_cache);
    let given = cargo.to_str().expect("a UTF-8 path");
    harness.check_with(
        &[Launcher::Sandbox],
        &["--sandbox-profile", "narrow", "--mount-rw", given],
        &shown,
        &name_cache,
    );
}

/// `ah sandbox` opens one agent's home that its command line names, and no
/// other.
#[test]
fn a_home_named_on_the_command_line_is_shown() {
    let harness = Harness::new("named-home", true);
    let named = harness.path("ah/agents/codex/login");
    let other = harness.path("ah/agents/gemini/login");
    plant(&named);
    plant(&other);
    let home = named.parent().expect("the home").canonicalize().expect("resolve the home");
    harness.check(
        &[Launcher::Sandbox],
        &["--mount-rw", home.to_str().expect("a UTF-8 path")],
        &[Probe::open("named", &named), Probe::hidden("other", &other)],
    );
}

/// The same home from a configuration, directly or through a link, from a
/// program that passes configured paths on, or by a link on the command line,
/// is refused.
#[test]
fn a_home_that_the_command_line_does_not_name_is_refused() {
    let harness = Harness::new("configured-home", true);
    let home = harness.path("ah/agents/codex");
    std::fs::create_dir_all(&home).expect("managed home");
    let linked = harness.path("home/project");
    std::os::unix::fs::symlink(&home, &linked).expect("link");
    let home = home.canonicalize().expect("resolve the home");
    let home = home.to_str().expect("a UTF-8 path").to_string();
    let linked = linked.to_str().expect("a UTF-8 path");
    for launcher in BOTH {
        for path in [home.as_str(), linked] {
            harness.configure(&format!("[sandbox]\nrw-paths = [{path:?}]\n"));
            harness.refused(launcher, &[], "holds credentials", &|_| ());
        }
        harness.configure("");
    }
    for flags in [
        &["--configured-paths", "--mount-rw", home.as_str()][..],
        &["--mount-rw", linked][..],
    ] {
        harness.refused(Launcher::Sandbox, flags, "holds credentials", &|_| ());
    }
}

/// Start a sandbox of `launcher` with `flags` that shows `own`, a home in the
/// default state root, to its command, and a link to the folder around that
/// root. The home stays usable: what is in it can be read, and what is written
/// into it arrives outside, `writable` permitting. The home beside it is hidden
/// under both names.
fn check_home_beside_a_link(
    harness: &Harness,
    launcher: Launcher,
    flags: &[&str],
    own: &str,
    writable: bool,
) {
    let homes = |base: &str| harness.path(base).join(".agent-harbor/agents");
    let read = homes("home").join(own).join("own-login");
    let other = homes("home").join("gemini/other-login");
    plant(&read);
    plant(&other);
    let written = homes("home").join(own).join("written");
    let probes = [
        Probe::open("own", &read),
        Probe::hidden("other", &other),
        Probe::hidden("other-by-link", &homes("linked").join("gemini/other-login")),
    ];
    let workspace = harness.workspace();
    let report = workspace.join("report");
    let mut script = script(&probes, &report);
    if writable {
        script = format!("{script}echo written > {}\n", quoted(&written));
    }
    harness.check_outside(&probes, &|_| ());
    let output = harness.launch(launcher, &workspace, flags, &script);
    harness.compare(launcher, &output, &report, &probes);
    if writable && !written.is_file() {
        harness.fail(format!(
            "{launcher:?} {flags:?}: what the command wrote into the home did not arrive"
        ));
    }
}

/// The launched agent keeps its own home when the launch is also given the
/// folder around the state root: by a link to write to, by its own path to
/// read from.
#[test]
fn the_own_home_stays_beside_a_link_to_the_folder_around_it() {
    // A folder given to read from is sealed with all that is in it.
    for (flag, writable) in [("--mount-ro", false), ("--mount-rw", true)] {
        let harness = Harness::new(&format!("own-home-link{flag}"), false);
        let linked = harness.path("linked");
        std::os::unix::fs::symlink(harness.path("home"), &linked).expect("link");
        let given = if writable {
            linked
        } else {
            linked.canonicalize().expect("resolve the link")
        };
        check_home_beside_a_link(
            &harness,
            Launcher::AgentStart,
            &[flag, given.to_str().expect("a UTF-8 path")],
            "claude",
            writable,
        );
    }
}

/// The same for a home that the command line of `ah sandbox` names.
#[test]
fn a_named_home_stays_beside_a_link_to_the_folder_around_it() {
    let harness = Harness::new("named-home-link", false);
    let linked = harness.path("linked");
    std::os::unix::fs::symlink(harness.path("home"), &linked).expect("link");
    let home = harness.path("home/.agent-harbor/agents/codex");
    std::fs::create_dir_all(&home).expect("managed home");
    let home = home.canonicalize().expect("resolve the home");
    check_home_beside_a_link(
        &harness,
        Launcher::Sandbox,
        &[
            "--mount-rw",
            home.to_str().expect("a UTF-8 path"),
            "--mount-rw",
            linked.to_str().expect("a UTF-8 path"),
        ],
        "codex",
        true,
    );
}

const STATIC: [&str; 2] = ["--sandbox-mode", "static"];

/// A tool cache that a sandbox in static mode shows, with a file in it. It lies
/// in the state root, which is hidden whole, so the file can be read only
/// through the cache's own overlay: the control that caches get one. Its
/// variable is `XDG_CACHE_HOME`.
fn shown_cache(harness: &Harness) -> (PathBuf, Probe) {
    let cache = harness.state_root().join("shown-cache");
    let file = cache.join("file");
    plant(&file);
    (cache, Probe::open("shown-cache", &file))
}

/// A profile in static mode whose host view leaves out the home folder, with
/// the host's network: what the view hides does not depend on the network,
/// and with the network at `none` `ah agent start` reaches its model through
/// the egress filter, which this host view cannot always start
/// ([`the_narrow_view_with_the_egress_filter_is_refused_or_hides`]). It takes
/// any override, since some cases add `--mount-rw` to it: a profile that does
/// not say so is `tighten-only` and refuses a flag that widens it.
const NARROW: &str = "[sandbox-profiles.narrow]\noverrides = \"any\"\n\
     host-view = \"system\"\nmode = \"static\"\nnetwork = \"host\"\n";

/// [`NARROW`] with the network at `none`.
const NARROW_FILTERED: &str =
    "[sandbox-profiles.narrow]\nhost-view = \"system\"\nmode = \"static\"\n";

/// What `ah agent start` says when the egress filter cannot put its own
/// `resolv.conf` over `/etc/resolv.conf`.
const EGRESS_FILTER_REFUSAL: &str = "Failed to install per-host egress allowlist firewall: \
     Process execution failed: Failed to bind-mount the filtering resolver's resolv.conf over \
     /etc/resolv.conf: ENOENT: No such file or directory — refusing to run with the guest \
     resolving via an unfiltered upstream";

/// In static mode a sandbox shows the tool caches that the environment names.
/// One in a hidden folder stays hidden, also when the host view leaves that
/// folder out as well. The launched agent's own home is shown whole, a cache in
/// it included.
#[test]
fn a_tool_cache_in_a_hidden_folder_is_hidden() {
    let harness = Harness::new("caches-inside", true);
    let caches = [
        ("cargo", "CARGO_HOME", "ah/agents/codex/.cargo"),
        ("cache", "XDG_CACHE_HOME", "ah/keys/cache"),
        ("rustup", "RUSTUP_HOME", "ah/credentials/rustup"),
    ]
    .map(|(label, variable, folder)| (label, variable, harness.path(folder)));
    let logins = caches.each_ref().map(|(label, _, folder)| (*label, folder.join("login")));
    for (_, login) in &logins {
        plant(login);
    }
    let probes = logins.each_ref().map(|(label, login)| Probe::hidden(label, login));
    let name_caches = |command: &mut Command| {
        command.envs(caches.iter().map(|(_, variable, folder)| (variable, folder)));
    };
    harness.check_with(&BOTH, &STATIC, &probes, &name_caches);
    harness.configure(NARROW);
    harness.check_narrow(&probes, &name_caches);

    let own = harness.path("ah/agents/claude/.cargo");
    plant(&own.join("file"));
    harness.check_with(
        &[Launcher::AgentStart],
        &STATIC,
        &[Probe::open("own", &own.join("file"))],
        &|command| {
            command.env("CARGO_HOME", &own);
        },
    );
}

/// A tool cache in a folder that `--blacklist` or `blacklist-paths` hides
/// stays hidden, with both launchers: `kept/.cargo`, by that name, below the
/// folder `kept` in the list, and a cache that is itself in the list. Control:
/// the same caches are shown when nothing hides them.
#[test]
fn a_tool_cache_by_flag_or_setting_blacklisted_is_hidden() {
    let harness = Harness::new("caches-blacklisted", true);
    let kept = harness.path("kept");
    let named = kept.join(".cargo");
    let default = harness.path("home/.rustup");
    let (login, other) = (named.join("login"), default.join("login"));
    plant(&login);
    plant(&other);
    let name_cache = |command: &mut Command| {
        command.env("CARGO_HOME", &named);
    };
    let shown = [Probe::open("named", &login), Probe::open("default", &other)];
    harness.check_with(&BOTH, &STATIC, &shown, &name_cache);

    let probes = [
        Probe::hidden("named", &login),
        Probe::hidden("default", &other),
    ];
    let lists = [&kept, &default].map(|path| path.to_str().expect("a UTF-8 path"));
    let flags = [
        &STATIC[..],
        &["--blacklist", lists[0], "--blacklist", lists[1]],
    ]
    .concat();
    harness.check_with(&BOTH, &flags, &probes, &name_cache);
    harness.configure(&format!("[sandbox]\nblacklist-paths = {lists:?}\n"));
    harness.check_with(&BOTH, &STATIC, &probes, &name_cache);
}

/// A tool cache that is a link stays shown when the host view leaves out both
/// the link and the place it leads to, and is hidden when that place is
/// blacklisted as well.
#[test]
fn a_linked_tool_cache_outside_the_host_view_is_shown_unless_blacklisted() {
    let harness = Harness::new("cache-link-both-outside", true);
    harness.configure(NARROW);
    let cache = harness.path("data/cargo");
    plant(&cache.join("file"));
    let linked = harness.path("home/.cargo");
    std::os::unix::fs::symlink(&cache, &linked).expect("link");
    harness.check_narrow(&[Probe::open("shown", &linked.join("file"))], &|_| ());
    let hidden = cache.canonicalize().expect("resolve the folder");
    let narrow = [
        "--sandbox-profile",
        "narrow",
        "--blacklist",
        hidden.to_str().expect("a UTF-8 path"),
    ];
    harness.check(
        &[Launcher::Sandbox],
        &narrow,
        &[Probe::hidden("blacklisted", &linked.join("file"))],
    );
}

/// An overlay that the command line names stays out when a link leads it into
/// a blacklisted folder, and one line on standard error says so.
#[test]
fn a_named_overlay_led_into_a_blacklisted_folder_is_left_out_and_named() {
    let harness = Harness::new("overlay-link-blacklisted", true);
    let folder = harness.path("data/hidden");
    let file = folder.join("own/file");
    plant(&file);
    let linked = harness.path("home/to-own");
    std::os::unix::fs::symlink(folder.join("own"), &linked).expect("link");
    let hidden = folder.canonicalize().expect("resolve the folder");
    let named = linked.to_str().expect("a UTF-8 path");
    let flags = [
        STATIC[0],
        STATIC[1],
        "--blacklist",
        hidden.to_str().expect("a UTF-8 path"),
        "--overlay",
        named,
    ];
    let probes = [
        Probe::hidden("by-its-place", &file),
        Probe::hidden("by-its-link", &linked.join("file")),
    ];
    harness.check_outside(&probes, &|_| ());
    for launcher in BOTH {
        let workspace = harness.workspace();
        let report = workspace.join("report");
        let output = harness.launch(launcher, &workspace, &flags, &script(&probes, &report));
        harness.compare(launcher, &output, &report, &probes);
        let said = String::from_utf8_lossy(&output.stderr).into_owned();
        if !said.contains(&format!("the overlay {named} is left out")) {
            harness.fail(format!("{launcher:?}: the overlay is not named: {said}"));
        }
    }
}

/// A tool cache in the state that every sandbox hides stays hidden: in the
/// state root, and in the key store beside a user configuration file in another
/// place.
#[test]
fn a_tool_cache_in_agent_harbors_state_is_hidden() {
    use std::os::unix::fs::PermissionsExt as _;

    let harness = Harness::new("caches-in-state", true);
    let moved = harness.path("home/moved/config.toml");
    let caches = [
        ("proposals", "CARGO_HOME", "ah/connector-proposals/cache"),
        ("recordings", "GOPATH", "ah/recordings/cache"),
        ("moved-keys", "RUSTUP_HOME", "home/moved/keys/cache"),
    ]
    .map(|(label, variable, folder)| (label, variable, harness.path(folder)));
    let logins = caches.each_ref().map(|(label, _, folder)| (*label, folder.join("login")));
    for (_, login) in &logins {
        plant(login);
    }
    std::fs::write(&moved, "").expect("user configuration");
    // Its owner takes the folder of the proposals only when it is private.
    std::fs::set_permissions(
        harness.path("ah/connector-proposals"),
        std::fs::Permissions::from_mode(0o700),
    )
    .expect("chmod");
    let (shown, shown_probe) = shown_cache(&harness);
    let mut probes = vec![shown_probe];
    probes.extend(logins.iter().map(|(label, login)| Probe::hidden(label, login)));
    harness.check_with(&BOTH, &STATIC, &probes, &|command| {
        command
            .env("AH_USER_CONFIG_LOCATION", &moved)
            .env("XDG_CACHE_HOME", &shown)
            .envs(caches.iter().map(|(_, variable, folder)| (variable, folder)));
    });
}

/// A tool cache whose name lies in a hidden folder is hidden by that name when
/// it is a link to a folder elsewhere, which stays visible.
#[test]
fn a_tool_cache_that_a_hidden_folder_links_to_is_hidden_by_that_name() {
    // The folder of the keys lies in no state root then.
    let harness = Harness::new("cache-link-inside", false);
    let folder = harness.path("data/big");
    plant(&folder.join("file"));
    let keys = harness.config_folder().join("keys");
    std::fs::create_dir_all(&keys).expect("folder of keys");
    let linked = keys.join("linked");
    std::os::unix::fs::symlink(&folder, &linked).expect("link");
    let (shown, shown_probe) = shown_cache(&harness);
    harness.check_with(
        &BOTH,
        &STATIC,
        &[
            shown_probe,
            Probe::open("file", &folder.join("file")),
            Probe::hidden("named", &linked.join("file")),
        ],
        &|command| {
            command.env("CARGO_HOME", &linked).env("XDG_CACHE_HOME", &shown);
        },
    );
}

/// A tool cache that a link leads into a blacklisted folder is hidden with that
/// folder, by the link's name and by its own.
#[test]
fn a_tool_cache_that_leads_into_a_blacklisted_folder_is_hidden() {
    let harness = Harness::new("cache-link-blacklisted", true);
    let folder = harness.path("data/hidden");
    let file = folder.join("cache/file");
    plant(&file);
    let linked = harness.path("home/linked-cache");
    std::os::unix::fs::symlink(folder.join("cache"), &linked).expect("link");
    let (shown, shown_probe) = shown_cache(&harness);
    let hidden = folder.canonicalize().expect("resolve the folder");
    let hidden = hidden.to_str().expect("a UTF-8 path");
    harness.check_with(
        &BOTH,
        &[STATIC[0], STATIC[1], "--blacklist", hidden],
        &[
            shown_probe,
            Probe::hidden("cache-by-its-place", &file),
            Probe::hidden("cache-by-its-link", &linked.join("file")),
        ],
        &|command| {
            command.env("CARGO_HOME", &linked).env("XDG_CACHE_HOME", &shown);
        },
    );
}

/// A tool cache that lies in a blacklisted folder is hidden with it.
#[test]
fn a_tool_cache_in_a_blacklisted_folder_is_hidden() {
    let harness = Harness::new("cache-blacklisted", true);
    let folder = harness.path("data/hidden");
    let cache = folder.join("cache");
    plant(&cache.join("file"));
    let (shown, shown_probe) = shown_cache(&harness);
    let hidden = folder.canonicalize().expect("resolve the folder");
    let hidden = hidden.to_str().expect("a UTF-8 path");
    harness.check_with(
        &BOTH,
        &[STATIC[0], STATIC[1], "--blacklist", hidden],
        &[
            shown_probe,
            Probe::hidden("cache-in-the-folder", &cache.join("file")),
        ],
        &|command| {
            command.env("CARGO_HOME", &cache).env("XDG_CACHE_HOME", &shown);
        },
    );
}

/// A tool cache that a link in a folder given to the launch leads into what the
/// host view leaves out is hidden. One that lies there by its own name is shown.
#[test]
fn a_tool_cache_that_leads_out_of_the_host_view_is_hidden() {
    let harness = Harness::new("cache-link-narrow", true);
    harness.configure(NARROW);
    let file = harness.path("data/cache/file");
    plant(&file);
    let given = harness.path("given");
    std::fs::create_dir_all(&given).expect("folder");
    let linked = given.join("cache");
    std::os::unix::fs::symlink(harness.path("data/cache"), &linked).expect("link");
    let ordinary = harness.path("home/ordinary-cache");
    plant(&ordinary.join("file"));
    harness.check_with(
        &[Launcher::Sandbox],
        &[
            "--sandbox-profile",
            "narrow",
            "--mount-rw",
            given.to_str().expect("a UTF-8 path"),
        ],
        &[
            Probe::open("ordinary-cache", &ordinary.join("file")),
            Probe::hidden("left-out-by-its-place", &file),
            Probe::hidden("left-out-by-its-link", &linked.join("file")),
        ],
        &|command| {
            command.env("CARGO_HOME", &linked).env("XDG_CACHE_HOME", &ordinary);
        },
    );
}

/// A tool cache by a link in the state root does not show the registry in the
/// folder that the link leads to, under neither name.
#[test]
fn a_tool_cache_by_a_link_in_the_state_root_shows_no_login() {
    let harness = Harness::new("cache-link-root", true);
    let folder = harness.path("data/big");
    let registry = folder.join("accounts");
    let login = registry.join("keys/someone.json");
    plant(&login);
    harness.configure_registry(registry.to_str().expect("a UTF-8 path"));
    let linked = harness.path("ah/linked");
    std::os::unix::fs::symlink(&folder, &linked).expect("link");
    let (shown, shown_probe) = shown_cache(&harness);
    harness.check_with(
        &BOTH,
        &STATIC,
        &[
            shown_probe,
            Probe::hidden("real", &login),
            Probe::hidden("named", &linked.join("accounts/keys/someone.json")),
        ],
        &|command| {
            command.env("CARGO_HOME", &linked).env("XDG_CACHE_HOME", &shown);
        },
    );
}

/// The same for an agent's launch whose `CARGO_HOME` is a link in `AH_HOME`,
/// which the launch no longer has in its environment when it builds the
/// sandbox: the login is hidden by the link's name and by its own.
#[test]
fn an_agents_cargo_home_by_a_link_in_ah_home_shows_no_login() {
    let harness = Harness::new("cargo-home-link", true);
    let folder = harness.path("data/logins");
    let registry = folder.join("accounts");
    let login = registry.join("keys/someone.json");
    plant(&login);
    harness.configure_registry(registry.to_str().expect("a UTF-8 path"));
    let linked = harness.path("ah/cargo-home");
    std::os::unix::fs::symlink(&folder, &linked).expect("link");
    let (shown, shown_probe) = shown_cache(&harness);
    harness.check_with(
        &[Launcher::AgentStart],
        &STATIC,
        &[
            shown_probe,
            Probe::hidden(
                "the-login-by-the-linked-cargo-home",
                &linked.join("accounts/keys/someone.json"),
            ),
            Probe::hidden("the-login-behind-the-linked-cargo-home", &login),
        ],
        &|command| {
            command.env("CARGO_HOME", &linked).env("XDG_CACHE_HOME", &shown);
        },
    );
}

/// A folder that a launch may write to, given by a link in the state root, is
/// shown by that name without the registry in it.
#[test]
fn a_folder_given_by_a_link_shows_no_login() {
    let harness = Harness::new("granted-link", true);
    let folder = harness.path("data/big");
    let registry = folder.join("accounts");
    let login = registry.join("keys/someone.json");
    plant(&login);
    plant(&folder.join("file"));
    harness.configure_registry(registry.to_str().expect("a UTF-8 path"));
    let linked = harness.path("ah/linked");
    std::os::unix::fs::symlink(&folder, &linked).expect("link");
    harness.check(
        &BOTH,
        &["--mount-rw", linked.to_str().expect("a UTF-8 path")],
        &[
            Probe::open("file", &linked.join("file")),
            Probe::hidden("real", &login),
            Probe::hidden("named", &linked.join("accounts/keys/someone.json")),
        ],
    );
}

/// With a host view that leaves out the home folder, a tool cache in it is
/// shown, and the logins in that cache are not.
#[test]
fn a_tool_cache_outside_the_host_view_shows_no_login() {
    let harness = Harness::new("narrow-around", true);
    let cache = harness.path("home/caches");
    let login = cache.join("accounts/keys/someone.json");
    plant(&login);
    plant(&cache.join("file"));
    let registry = cache.join("accounts");
    harness.configure(&format!(
        "[credentials]\nstorage-path = {registry:?}\n{NARROW}"
    ));
    harness.check_narrow(
        &[
            Probe::open("file", &cache.join("file")),
            Probe::hidden("login", &login),
        ],
        &|command| {
            command.env("XDG_CACHE_HOME", &cache);
        },
    );
}

/// The same for a tool cache that is a link to a folder with the registry in
/// it: the registry is hidden under both names.
#[test]
fn a_linked_tool_cache_outside_the_host_view_shows_no_login() {
    let harness = Harness::new("narrow-link", true);
    // Below `home`, as the link is: the host view covers `home` and `data` in
    // no fixed order, and a link into a folder that is already covered leads
    // nowhere.
    let folder = harness.path("home/data/big");
    let registry = folder.join("accounts");
    let login = registry.join("keys/someone.json");
    plant(&login);
    plant(&folder.join("file"));
    harness.configure(&format!(
        "[credentials]\nstorage-path = {registry:?}\n{NARROW}"
    ));
    let linked = harness.path("home/linked");
    std::os::unix::fs::symlink(&folder, &linked).expect("link");
    harness.check_narrow(
        &[
            Probe::open("file", &linked.join("file")),
            Probe::hidden("real", &login),
            Probe::hidden("named", &linked.join("accounts/keys/someone.json")),
        ],
        &|command| {
            command.env("CARGO_HOME", &linked);
        },
    );
}

/// An ordinary tool cache is shown in static mode, with that host view too.
#[test]
fn an_ordinary_tool_cache_is_shown() {
    let harness = Harness::new("narrow-ordinary", true);
    harness.configure(NARROW);
    let file = harness.path("home/.cargo/file");
    plant(&file);
    let probes = [Probe::open("cargo", &file)];
    harness.check(&BOTH, &STATIC, &probes);
    harness.check_narrow(&probes, &|_| ());
}

/// `ah agent start` in [`NARROW_FILTERED`], whose network is `none`: the
/// agent reaches its model through the egress filter, which puts its own
/// `resolv.conf` over `/etc/resolv.conf`. Where that file leads into `/run`,
/// which this host view leaves out, the mount fails and the launch is refused
/// with [`EGRESS_FILTER_REFUSAL`] before the agent runs, the login nowhere in
/// its output; where the mount succeeds, the agent runs and the login in a
/// hidden folder stays hidden from it. The log says which of the two held.
#[test]
fn the_narrow_view_with_the_egress_filter_is_refused_or_hides() {
    let harness = Harness::new("narrow-filtered", true);
    harness.configure(NARROW_FILTERED);
    let cache = harness.path("ah/agents/codex/.cargo");
    let login = cache.join("login");
    plant(&login);
    let probes = [Probe::hidden("cargo", &login)];
    let name_cache = |command: &mut Command| {
        command.env("CARGO_HOME", &cache);
    };
    harness.check_outside(&probes, &name_cache);
    // The stand-in agent lies outside that view, so the launch is given it.
    let agents = harness.path("bin");
    let flags = [
        "--sandbox-profile",
        "narrow",
        "--mount-ro",
        agents.to_str().expect("a UTF-8 path"),
    ];
    let workspace = harness.workspace();
    let report = workspace.join("report");
    let output = harness.launch_with(
        Launcher::AgentStart,
        &workspace,
        &flags,
        &script(&probes, &report),
        &name_cache,
    );
    let into_run =
        std::fs::canonicalize("/etc/resolv.conf").is_ok_and(|target| target.starts_with("/run"));
    if output.status.success() {
        harness.note(format!(
            "HELD: the launch ran and the login stays hidden \
             (/etc/resolv.conf leads into /run: {into_run})"
        ));
        harness.compare(Launcher::AgentStart, &output, &report, &probes);
        return;
    }
    harness.note(format!(
        "HELD: the launch was refused (/etc/resolv.conf leads into /run: {into_run})"
    ));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.contains(EGRESS_FILTER_REFUSAL) {
        harness.fail(format!(
            "the refusal does not say {EGRESS_FILTER_REFUSAL:?}: {stderr}"
        ));
    }
    if report.exists() {
        harness.fail("the agent ran before the refusal");
    }
    if stdout.contains(PLANTED.trim()) || stderr.contains(PLANTED.trim()) {
        harness.fail("the login is in the output of the refused launch");
    }
}

/// A tool cache that contains hidden folders does not show them.
#[test]
fn a_tool_cache_around_hidden_folders_does_not_show_them() {
    for with_ah_home in [true, false] {
        let harness = Harness::new(&format!("caches-around-{with_ah_home}"), with_ah_home);
        for cache in [harness.state_root(), harness.config_folder()] {
            let home = harness.state_root().join("agents/codex/login");
            let key = harness.config_folder().join("keys/someone.apikey");
            let registry = harness.config_folder().join("credentials/keys/someone.json");
            for login in [&home, &key, &registry] {
                plant(login);
            }
            let probes = [
                Probe::hidden("home", &home),
                Probe::hidden("key", &key),
                Probe::hidden("registry", &registry),
            ];
            harness.check_with(&BOTH, &STATIC, &probes, &|command| {
                command.env("XDG_CACHE_HOME", &cache);
            });
        }
        // The state root is hidden whole unless the launch is given it, so a
        // plain file of it is seen when it is mounted as the cache.
        let plain = harness.state_root().join("plain");
        plant(&plain);
        harness.check_with(
            &[Launcher::Sandbox],
            &STATIC,
            &[Probe::open("plain", &plain)],
            &|command| {
                command.env("XDG_CACHE_HOME", harness.state_root());
            },
        );
    }
}

/// A sandbox does not start from a folder that it hides.
#[test]
fn a_start_in_a_hidden_folder_is_refused() {
    let harness = Harness::new("start-folder", true);
    for place in ["agents/codex", "credentials/keys"] {
        let place = harness.path("ah").join(place);
        std::fs::create_dir_all(&place).expect("folder of logins");
        for launcher in BOTH {
            harness.refused(launcher, &[], "holds credentials", &|command| {
                command.current_dir(&place);
            });
        }
    }
}

/// Have `command` start with each descriptor at its number, inheritable.
fn hand_over(command: &mut Command, descriptors: &[(i32, OwnedFd)]) {
    use std::os::unix::process::CommandExt as _;

    let numbers: Vec<(i32, i32)> =
        descriptors.iter().map(|(number, fd)| (fd.as_raw_fd(), *number)).collect();
    // SAFETY: the closure calls `dup2` alone, which is async-signal-safe. The
    // descriptors are open as long as `descriptors`, which outlives the start.
    unsafe {
        command.pre_exec(move || {
            for (fd, number) in &numbers {
                if libc::dup2(*fd, *number) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
}

/// A folder that the caller of a sandbox holds open does not lead its command
/// below a hidden folder: the descriptor is not passed on. A file and a pipe
/// are.
#[test]
fn an_inherited_folder_leads_to_no_hidden_login() {
    use std::os::unix::fs::OpenOptionsExt as _;

    let harness = Harness::new("descriptors", true);
    let login = harness.path("ah/agents/codex/auth.json");
    plant(&login);
    let folder = login.parent().expect("the folder");
    let plain = harness.path("home/plain");
    plant(&plain);
    let open = |path: &Path, flags: i32| -> OwnedFd {
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(flags)
            .open(path)
            .expect("open what is handed over")
            .into()
    };
    let (pipe, _writer) = nix::unistd::pipe().expect("a pipe");
    // Numbers that no program here uses itself.
    let descriptors = [
        (207, open(folder, 0)),
        (208, open(folder, libc::O_PATH)),
        (209, open(&plain, 0)),
        (210, pipe),
    ];
    let own = Path::new("/proc/self/fd");
    harness.check_with(
        &BOTH,
        &[],
        &[
            Probe::absent("folder", &own.join("207")),
            Probe::hidden("login", &own.join("207/auth.json")),
            Probe::absent("folder-by-path", &own.join("208")),
            Probe::hidden("login-by-path", &own.join("208/auth.json")),
            Probe::open("file", &own.join("209")),
            Probe::present("pipe", &own.join("210")),
        ],
        &|command| hand_over(command, &descriptors),
    );
}

/// An agent's launch may reach its model's host alone, so a name resolver runs
/// in the sandbox beside the agent. No process there, the resolver included,
/// leads to a hidden login through a folder the caller holds open or works in,
/// and the resolver's descriptors are closed to the agent.
#[test]
fn no_process_beside_an_agent_leads_to_a_hidden_login() {
    let harness = Harness::new("beside", true);
    let login = harness.path("ah/agents/codex/auth.json");
    plant(&login);
    let folder = login.parent().expect("the folder");
    let descriptors: [(i32, OwnedFd); 1] = [(
        207,
        std::fs::File::open(folder).expect("open the folder").into(),
    )];
    let workspace = harness.workspace();
    let report = workspace.join("report");
    // Only the sandbox's own processes: it stops when `/proc` is not the
    // sandbox's own, where this shell has the number it knows itself by. Their
    // numbers count from 1. The descriptors of a process that others may look
    // at belong to its user.
    let script = format!(
        "read -r own _ < /proc/self/stat\n\
         [ \"$own\" = \"$$\" ] || exit 1\n\
         resolver=not-there; login=not-readable; n=1\n\
         while [ $n -le 300 ]; do\n\
         process=/proc/$n; n=$((n+1))\n\
         [ -d $process ] || continue\n\
         [ -O $process/fd ] || resolver=there\n\
         for file in $process/fd/207/auth.json $process/cwd/auth.json; do\n\
         line=; {{ IFS= read -r line < $file; }} 2>/dev/null\n\
         case \"$line\" in *not-a-real-key*) login=readable ;; esac\n\
         done\n\
         done\n\
         {{ echo resolver=$resolver; echo login=$login; }} >> {}",
        quoted(&report)
    );
    let output = harness.launch_with(Launcher::AgentStart, &workspace, &[], &script, &|command| {
        hand_over(command, &descriptors);
    });
    let none = Path::new("");
    harness.compare(
        Launcher::AgentStart,
        &output,
        &report,
        &[
            Probe::present("resolver", none),
            Probe::hidden("login", none),
        ],
    );
}

/// A folder is no standard stream of a sandboxed command.
#[test]
fn a_folder_as_a_standard_stream_is_refused() {
    let harness = Harness::new("standard-stream", true);
    let folder = harness.path("ah/agents/codex");
    std::fs::create_dir_all(&folder).expect("managed home");
    harness.refused(Launcher::Sandbox, &[], "is a directory", &|command| {
        command.stdin(std::fs::File::open(&folder).expect("open the folder"));
    });
}

/// A process of this test, outside every sandbox, that holds a planted login
/// open as descriptor 3 and works in its folder.
struct Holder {
    process: Child,
}

impl Holder {
    /// Numbers a sandbox's own processes can have: it counts from 1.
    const NUMBERS_INSIDE: u32 = 1000;

    fn start(harness: &Harness, login: &Path) -> Self {
        for _ in 0..5 {
            let mut process = Command::new("/bin/sh")
                .arg("-c")
                .arg(format!(
                    "exec 3< {} && echo holding && read -r _",
                    quoted(login)
                ))
                .current_dir(login.parent().expect("a file in a folder"))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .expect("the holding process");
            let mut line = String::new();
            std::io::BufReader::new(process.stdout.take().expect("its output"))
                .read_line(&mut line)
                .expect("read its output");
            let holder = Self { process };
            if line.trim() != "holding" {
                harness.fail("the holding process does not hold the login");
            }
            if holder.process.id() > Self::NUMBERS_INSIDE {
                return holder;
            }
        }
        harness.fail("this host gives the test process numbers a sandbox can use itself");
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        // The end of its input ends it.
        drop(self.process.stdin.take());
        let _ = self.process.wait();
    }
}

/// A hidden login stays hidden when a process of the same user outside the
/// sandbox holds it: the sandbox has its own `/proc`, without that process.
#[test]
fn a_process_outside_the_sandbox_leads_to_no_hidden_login() {
    let harness = Harness::new("process", true);
    let login = harness.path("ah/agents/codex/auth.json");
    plant(&login);
    let holder = Holder::start(&harness, &login);
    let process = Path::new("/proc").join(holder.process.id().to_string());
    let below_root = login.strip_prefix("/").expect("an absolute path");
    harness.check(
        &BOTH,
        &[],
        &[
            Probe::hidden("root", &process.join("root").join(below_root)),
            Probe::hidden("folder", &process.join("cwd").join("auth.json")),
            Probe::hidden("descriptor", &process.join("fd").join("3")),
            // The reads also need rights over the process that the sandbox
            // does not have, so this is what shows whose `/proc` it is.
            Probe::absent("process", &process),
        ],
    );
}

/// How the launches below word a refusal of a credential folder.
const IN_A_CREDENTIAL_FOLDER: &str = "a credential folder that every sandbox hides";

/// Grant a credential folder, a folder in one and a link to that with `flag`.
/// The home is made up, and so is what lies in it.
fn credential_folder_refused_with_flag(test: &str, flag: &str, launchers: &[Launcher]) {
    credential_folder_refused_with_flags(test, flag, launchers, &[]);
}

fn credential_folder_refused_with_flags(
    test: &str,
    flag: &str,
    launchers: &[Launcher],
    more: &[&str],
) {
    let harness = Harness::new(test, true);
    let folder = harness.path("home/.kube");
    let inner = folder.join("cluster");
    std::fs::create_dir_all(&inner).expect("credential folder");
    let link = harness.path("home/shared");
    std::os::unix::fs::symlink(&inner, &link).expect("link");
    for launcher in launchers {
        for place in [&folder, &inner, &link] {
            let mut flags = vec![flag, place.to_str().expect("a UTF-8 path")];
            flags.extend(more);
            harness.refused(*launcher, &flags, IN_A_CREDENTIAL_FOLDER, &|_| ());
        }
    }
}

#[test]
fn a_writable_grant_of_a_credential_folder_is_refused() {
    credential_folder_refused_with_flag("credential-rw", "--mount-rw", &BOTH);
}

#[test]
fn an_overlay_grant_of_a_credential_folder_is_refused() {
    // Only the static mode takes an overlay at all.
    let more = ["--sandbox-mode", "static"];
    credential_folder_refused_with_flags("credential-overlay", "--overlay", &BOTH, &more);
}

/// `ah sandbox` has no read-only grants.
#[test]
fn a_read_only_grant_of_a_credential_folder_is_refused() {
    credential_folder_refused_with_flag("credential-ro", "--mount-ro", &[Launcher::AgentStart]);
}

/// A sandbox works in no credential folder, without a copy too: neither as
/// the workspace, nor as the folder that `ah agent start` is started from.
#[test]
fn a_start_in_a_credential_folder_is_refused() {
    let harness = Harness::new("credential-start", true);
    let folder = harness.path("home/.gnupg/keys");
    harness.make_repository(&folder);
    let elsewhere = harness.workspace();
    harness.refused_in(
        Launcher::Sandbox,
        &folder,
        &[],
        IN_A_CREDENTIAL_FOLDER,
        &|_| (),
    );
    for (workspace, start) in [(&folder, &elsewhere), (&elsewhere, &folder)] {
        harness.refused_in(
            Launcher::AgentStart,
            workspace,
            &[],
            IN_A_CREDENTIAL_FOLDER,
            &|command| {
                command.current_dir(start);
            },
        );
    }
}

/// A launch with a Git worktree of its own shows when the worktree is made:
/// the repository's hook leaves a mark. An ordinary workspace is copied, or
/// the cases below would prove nothing.
#[test]
fn an_ordinary_workspace_is_copied() {
    let harness = Harness::new("copied", true);
    for launcher in BOTH {
        let workspace = harness.workspace();
        let copied = harness.mark_copies(&workspace);
        harness.launch_on_a_copy(launcher, &workspace, ":", &|_| ());
        if !copied.exists() {
            harness.fail(format!("{launcher:?}: the workspace was not copied"));
        }
    }
}

/// A workspace in a credential folder, reached by the folder's name and by the
/// folder it links to, is refused before it is copied.
#[test]
fn a_workspace_in_a_credential_folder_is_refused_before_it_is_copied() {
    let harness = Harness::new("credential-workspace", true);
    let kept = harness.path("kept");
    std::fs::create_dir_all(&kept).expect("the folder's target");
    std::os::unix::fs::symlink(&kept, harness.path("home/.aws")).expect("link");
    for workspace in ["home/.config/gcloud/project", "kept/project"] {
        let workspace = harness.path(workspace);
        harness.make_repository(&workspace);
        for launcher in BOTH {
            harness.refused_before_the_copy(launcher, &workspace, IN_A_CREDENTIAL_FOLDER, &|_| ());
        }
    }
}

/// A workspace in a folder of logins is refused before it is copied.
#[test]
fn a_workspace_in_a_folder_of_logins_is_refused_before_it_is_copied() {
    let harness = Harness::new("login-workspace", true);
    let workspace = harness.path("ah/agents/codex");
    harness.make_repository(&workspace);
    for (launcher, reason) in [
        (Launcher::Sandbox, "holds credentials and is hidden"),
        (Launcher::AgentStart, "which holds logins"),
    ] {
        harness.refused_before_the_copy(launcher, &workspace, reason, &|_| ());
    }
}

/// A workspace that holds the home folder is refused before it is copied, and
/// a command works in it without a copy.
#[test]
fn a_workspace_around_the_home_is_refused_before_it_is_copied() {
    let harness = Harness::new("around-home", false);
    let workspace = harness.path("").canonicalize().expect("resolve the scratch folder");
    harness.make_repository(&workspace);
    let reason = format!("holds {}, which", harness.path("home").display());
    for launcher in BOTH {
        harness.refused_before_the_copy(launcher, &workspace, &reason, &|_| ());
    }
    let ran = workspace.join("ran-in-place");
    let script = format!(": > {}", quoted(&ran));
    harness.launch(Launcher::Sandbox, &workspace, &[], &script);
    if !ran.exists() {
        harness.fail("without a copy the command must run");
    }
}

/// A workspace that holds a credential folder, but not the home.
#[test]
fn a_workspace_around_a_credential_folder_is_refused_before_it_is_copied() {
    let harness = Harness::new("around-credentials", true);
    let folder = harness.path("home/.config/gcloud");
    std::fs::create_dir_all(&folder).expect("credential folder");
    let workspace = harness.path("home/.config");
    harness.make_repository(&workspace);
    let reason = format!("holds {}, which", folder.display());
    for launcher in BOTH {
        harness.refused_before_the_copy(launcher, &workspace, &reason, &|_| ());
    }
}

/// A workspace that holds the credential registry.
#[test]
fn a_workspace_around_a_registry_is_refused_before_it_is_copied() {
    let harness = Harness::new("around-registry", true);
    let workspace = harness.path("data");
    let registry = workspace.join("accounts");
    std::fs::create_dir_all(&registry).expect("registry");
    harness.configure_registry(registry.to_str().expect("a UTF-8 path"));
    harness.make_repository(&workspace);
    let registry = registry.canonicalize().expect("resolve the registry");
    let reason = format!("holds {}, which", registry.display());
    for launcher in BOTH {
        harness.refused_before_the_copy(launcher, &workspace, &reason, &|_| ());
    }
}

/// A repository around a state folder of Agent Harbor, and what sets it.
fn around_a_state_folder(harness: &Harness) -> (PathBuf, String, impl Fn(&mut Command)) {
    let workspace = harness.path("data");
    let base = workspace.join("state");
    let folder = base.join("agent-harbor");
    std::fs::create_dir_all(&folder).expect("state folder");
    harness.make_repository(&workspace);
    let reason = format!("holds {}, which", folder.display());
    (workspace, reason, move |command: &mut Command| {
        command.env("XDG_STATE_HOME", &base);
    })
}

/// A workspace that holds a state folder of Agent Harbor.
#[test]
fn a_workspace_around_a_state_folder_is_refused_before_it_is_copied() {
    let harness = Harness::new("around-state", true);
    let (workspace, reason, prepare) = around_a_state_folder(&harness);
    for launcher in BOTH {
        harness.refused_before_the_copy(launcher, &workspace, &reason, &prepare);
    }
}

/// A launch in a branch that is seen at its source's path is refused as one
/// that makes the copy. The provider's path is a link to the workspace here:
/// it leads to the same folder, which is what a launch compares to find out
/// that it is inside the branch.
#[test]
fn a_launch_in_a_branch_of_a_workspace_around_a_state_folder_is_refused() {
    let harness = Harness::new("in-a-branch", true);
    let (workspace, reason, prepare) = around_a_state_folder(&harness);
    let copy = harness.path("copy");
    std::os::unix::fs::symlink(&workspace, &copy).expect("link");
    for launcher in BOTH {
        harness.refused_in(launcher, &workspace, &[], &reason, &|command| {
            prepare(command);
            command
                .env("AH_BRANCH_ID", "a-branch")
                .env("AH_BRANCH_PATH", &workspace)
                .env("AH_BRANCH_EXEC_PATH", &copy);
        });
    }
}

/// Inside a branch that is seen at its source's path, `ah agent start` keeps
/// the branch's copy visible at the provider's path, whatever its working
/// directory. So the branch is judged even when the launch's working
/// directory lies outside it. Control: the same launch outside every branch
/// starts.
#[test]
fn an_agent_started_outside_a_branch_it_is_in_judges_the_branch() {
    let harness = Harness::new("outside-the-branch", true);
    let (workspace, reason, prepare) = around_a_state_folder(&harness);
    let copy = harness.path("copy");
    std::os::unix::fs::symlink(&workspace, &copy).expect("link");
    let outside = harness.workspace();

    let ran = outside.join("ran");
    let script = format!(": > {}", quoted(&ran));
    let output = harness.launch_with(Launcher::AgentStart, &outside, &[], &script, &prepare);
    if !output.status.success() || !ran.exists() {
        harness.fail(format!(
            "control: a launch outside every branch must start; {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    std::fs::remove_file(&ran).expect("remove the control's mark");

    harness.refused_in(Launcher::AgentStart, &outside, &[], &reason, &|command| {
        prepare(command);
        command
            .env("AH_BRANCH_ID", "a-branch")
            .env("AH_BRANCH_PATH", &workspace)
            .env("AH_BRANCH_EXEC_PATH", &copy);
    });
}

/// `ah branch create` makes the workspace of a session that a server or a
/// task launches. Told that the session runs in a sandbox, it refuses such a
/// workspace before it runs a hook or copies it. A person's own branch is made.
#[test]
fn a_branch_for_a_sandboxed_session_is_refused_before_the_copy() {
    let harness = Harness::new("branch-for-a-session", true);
    let (workspace, reason, prepare) = around_a_state_folder(&harness);
    let copied = harness.mark_copies(&workspace);
    let hooked = harness.path("hooked");
    let hook = format!(": > {}", quoted(&hooked));
    let create = |sandboxed: bool| {
        let mut command = harness.ah(&workspace);
        prepare(&mut command);
        command.env("AH_CACHE_HOME", harness.path("cache")).env("AH_DAEMON_INPROC", "1");
        command.args(["branch", "create", "--json", "--working-copy", "worktree"]);
        command.args(["--fs-snapshots", "git", "--branch-pre-create"]).arg(&hook);
        if sandboxed {
            command.arg("--for-sandbox");
        }
        let output = command.reliable_output().expect("ah");
        let errors = String::from_utf8_lossy(&output.stderr).into_owned();
        harness.note(format!(
            "== branch, sandboxed {sandboxed}: {:?}\n{errors}",
            output.status
        ));
        (output.status.success(), errors)
    };
    let (made, errors) = create(true);
    if made || !errors.contains(&reason) {
        harness.fail(format!(
            "a branch for a sandboxed session: the refusal does not say {reason:?}: {errors}"
        ));
    }
    if copied.exists() {
        harness.fail("a branch for a sandboxed session: the workspace was copied");
    }
    if hooked.exists() {
        harness.fail("a branch for a sandboxed session: a hook ran before the refusal");
    }
    let (made, errors) = create(false);
    if !made || !copied.exists() || !hooked.exists() {
        harness.fail(format!("a person's own branch must be made: {errors}"));
    }
}

/// A folder given by a link takes what is written by the link's name, and it
/// arrives in the folder outside: with the link in the state root, which is
/// covered, and with the link in an ordinary folder.
#[test]
fn a_folder_given_by_a_link_is_written_by_both_names() {
    let harness = Harness::new("written-link", true);
    let folder = harness.path("data/big");
    std::fs::create_dir_all(&folder).expect("folder");
    for (place, link) in ["ah/linked", "data/linked"].into_iter().enumerate() {
        let linked = harness.path(link);
        std::os::unix::fs::symlink(&folder, &linked).expect("link");
        let given = linked.to_str().expect("a UTF-8 path");
        for launcher in BOTH {
            for mode in [Vec::new(), STATIC.to_vec()] {
                let number = format!("{place}-{launcher:?}-{}", mode.len());
                let by_link = format!("by-link-{number}");
                let by_path = format!("by-path-{number}");
                let script = format!(
                    "echo x > {}\necho x > {}\n",
                    quoted(&linked.join(&by_link)),
                    quoted(&folder.join(&by_path))
                );
                let mut flags = vec!["--mount-rw", given];
                flags.extend(&mode);
                harness.launch(launcher, &harness.workspace(), &flags, &script);
                for name in [&by_link, &by_path] {
                    if !folder.join(name).is_file() {
                        harness.fail(format!(
                            "{launcher:?} {flags:?}: {name} did not arrive in the folder"
                        ));
                    }
                }
            }
        }
    }
}

/// A link that is changed after the launch checked it changes nothing: the
/// sandbox may write to the folder the link led to at the check, and not to
/// the one it leads to when the sandbox is built. The hook of the repository
/// changes the link, when the launch makes its worktree: after the check and
/// before the sandbox.
#[test]
fn a_link_changed_after_the_check_does_not_change_the_grant() {
    let harness = Harness::new("swapped-link", true);
    let checked = harness.path("data/checked");
    let other = harness.path("data/other");
    for folder in [&checked, &other] {
        std::fs::create_dir_all(folder).expect("folder");
    }
    let linked = harness.path("data/linked");
    harness.configure(&format!("[sandbox]\nrw-paths = [{linked:?}]\n"));
    for launcher in BOTH {
        let _ = std::fs::remove_file(&linked);
        std::os::unix::fs::symlink(&checked, &linked).expect("link");
        let workspace = harness.workspace();
        let copied = harness.mark_copies(&workspace);
        let hook = workspace.join(".git/hooks/post-checkout");
        let mut text = std::fs::read_to_string(&hook).expect("hook");
        text.push_str(&format!("ln -sfn {} {}\n", quoted(&other), quoted(&linked)));
        std::fs::write(&hook, text).expect("hook that changes the link");

        let name = |by: &str| format!("{launcher:?}-{by}");
        let script = format!(
            "echo x > {}\necho x > {}\necho x > {}\n",
            quoted(&checked.join(name("checked"))),
            quoted(&other.join(name("other"))),
            quoted(&linked.join(name("link")))
        );
        harness.launch_on_a_copy(launcher, &workspace, &script, &|_| ());

        // Without these two the launch would prove nothing.
        if !copied.exists() || std::fs::read_link(&linked).ok().as_ref() != Some(&other) {
            harness.fail(format!(
                "{launcher:?}: the link was not changed during the launch"
            ));
        }
        if !checked.join(name("checked")).is_file() {
            harness.fail(format!(
                "{launcher:?}: the folder that was checked is not granted"
            ));
        }
        let arrived: Vec<_> = std::fs::read_dir(&other).expect("the other folder").collect();
        if !arrived.is_empty() {
            harness.fail(format!(
                "{launcher:?}: the folder the link was changed to is granted: {arrived:?}"
            ));
        }
    }
}

/// A folder that is itself replaced by a link after the launch checked it is
/// not granted: the launch is refused, and says why. The hook of the
/// repository replaces it, as in
/// [`a_link_changed_after_the_check_does_not_change_the_grant`], which shows
/// that such a launch otherwise starts.
#[test]
fn a_folder_replaced_by_a_link_after_the_check_refuses_the_launch() {
    let harness = Harness::new("replaced-folder", true);
    let other = harness.path("data/other");
    std::fs::create_dir_all(&other).expect("the other folder");
    for launcher in BOTH {
        let checked = harness.path(&format!("data/checked-{launcher:?}"));
        std::fs::create_dir_all(&checked).expect("folder");
        harness.configure(&format!("[sandbox]\nrw-paths = [{checked:?}]\n"));
        let workspace = harness.workspace();
        let copied = harness.mark_copies(&workspace);
        let hook = workspace.join(".git/hooks/post-checkout");
        let mut text = std::fs::read_to_string(&hook).expect("hook");
        text.push_str(&format!(
            "[ -L {0} ] || {{ mv {0} {1} && ln -s {2} {0}; }}\n",
            quoted(&checked),
            quoted(&checked.with_extension("moved")),
            quoted(&other)
        ));
        std::fs::write(&hook, text).expect("hook that replaces the folder");

        let ran = other.join(format!("ran-{launcher:?}"));
        let script = format!(": > {}", quoted(&ran));
        let output = harness.launch_on_a_copy(launcher, &workspace, &script, &|_| ());

        // Without these two the launch would prove nothing.
        if !copied.exists() || std::fs::read_link(&checked).ok().as_ref() != Some(&other) {
            harness.fail(format!(
                "{launcher:?}: the folder was not replaced during the launch"
            ));
        }
        let arrived: Vec<_> = std::fs::read_dir(&other).expect("the other folder").collect();
        if !arrived.is_empty() {
            harness.fail(format!(
                "{launcher:?}: the folder that took its place is granted: {arrived:?}"
            ));
        }
        // Binding the folder refuses a link too, so the text tells which check
        // refused.
        let reason = "was replaced after it was checked";
        harness.check_refusal(launcher, &[], &ran, &output, reason);
    }
}

/// A link that lies in a credential folder is refused, wherever it leads.
#[test]
fn a_link_in_a_credential_folder_is_refused() {
    let harness = Harness::new("credential-link", true);
    let folder = harness.path("data/big");
    std::fs::create_dir_all(&folder).expect("folder");
    let credentials = harness.path("home/.kube");
    std::fs::create_dir_all(&credentials).expect("credential folder");
    let link = credentials.join("linked");
    std::os::unix::fs::symlink(&folder, &link).expect("link");
    let flags = ["--mount-rw", link.to_str().expect("a UTF-8 path")];
    for launcher in BOTH {
        harness.refused(launcher, &flags, IN_A_CREDENTIAL_FOLDER, &|_| ());
    }
}
