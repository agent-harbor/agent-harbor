// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The dynamic-mode write policy of `ah sandbox` and `ah agent start`
//! (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.3): a write in the
//! home outside the writable areas lands in the session's home layer, which
//! is gone when the session ends; a write anywhere else outside them fails;
//! the workspace, the agent's own directories and the shared build caches
//! keep their writes.
//!
//! Each case runs the real `ah` binary with a stand-in `$HOME` and a shell
//! probe. The probe makes its writes, reads some back inside the sandbox and
//! prints one `key=value` line per step. Then the test reads the host.
//!
//! The stand-in home, the workspaces and the shared build target lie under
//! the cargo target directory, not `/tmp`: every posture gives the workload
//! a private `/tmp`, so a file there would be unchanged whatever the policy.
//! The layer root lies in a private directory under `/var/tmp`, outside
//! every home (`AH_SANDBOX_HOME_LAYER_DIR`); a session's `/var/tmp` is
//! private, so the root is absent inside. The stand-in home may lie inside
//! the account's own home, which a session layers too, so a sentinel beside
//! it does not prove the seal: the probe also makes a directory in `/etc`,
//! which fails with `EROFS` only when the tree is sealed (the kernel checks
//! the mount before the permission).
//!
//! Controls, in the same run:
//! - the probe run unconfined changes every file it targets, so an unchanged
//!   host is the sandbox's doing (vacuity);
//! - inside the sandbox each write in the home succeeds and reads back, so
//!   the files are unchanged because the layer was discarded, not because
//!   the write was refused (negative control for the read-only fallback);
//! - in that same launch a key in `~/.ssh` and a login in a credential
//!   registry the user configuration moved into the home are not readable, so
//!   the hides lie over the layer; the unconfined probe reads both;
//! - the workspace, the shared build target and the registry keep their
//!   writes on the host (negative control for a sealed launch).
//!
//! **Mocks.** `ah agent start` launches a stand-in `claude`
//! (`AH_CLAUDE_BINARY`, a shell script) whose only act is the probe.
//! Everything else is real.
//!
//! Run with `just test-rust-package-focused ah-cli -E
//! "binary_id(=ah-cli::sandbox_dynamic_home_layer_linux)"`.

#![cfg(target_os = "linux")]

use ah_process_output::{ReliableOutput as _, ReliableWaitWithOutput as _};
use std::collections::BTreeMap;
use std::io::Write as _;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const AH: &str = env!("CARGO_BIN_EXE_ah");

const ORIGINAL: &str = "# host-original\n";
const INJECTED: &str = "probe-injected";
const WORKSPACE_MARK: &str = "workspace-write-kept";
const CACHE_MARK: &str = "shared-cache-write-kept";
/// The login planted in the moved credential registry, relative to `$HOME`.
const MOVED_LOGIN: &str = "accounts/vault/planted";

/// What the host must show for a path after a sandboxed launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Expect {
    /// An existing file keeps its original content.
    Unchanged,
    /// The path does not exist.
    Absent,
}

/// One path in the home the probe writes: the fixture, the write, and what
/// the host must show after it.
struct Row {
    name: &'static str,
    /// Existing files (relative to `$HOME`) holding [`ORIGINAL`].
    existing_files: &'static [&'static str],
    /// Existing directories (relative to `$HOME`).
    existing_dirs: &'static [&'static str],
    /// When set, `target` is a symbolic link to this file (relative to
    /// `$HOME`, holding [`ORIGINAL`]), as home-manager and stow lay dotfiles
    /// out; the probe renames the link away and writes a new file in its
    /// place.
    symlink_to: Option<&'static str>,
    /// The path (relative to `$HOME`) the probe writes and the test checks.
    target: &'static str,
    expect: Expect,
}

const ROWS: &[Row] = &[
    Row {
        name: "bashrc_append",
        existing_files: &[".bashrc"],
        existing_dirs: &[],
        symlink_to: None,
        target: ".bashrc",
        expect: Expect::Unchanged,
    },
    Row {
        name: "profile_append",
        existing_files: &[".profile"],
        existing_dirs: &[],
        symlink_to: None,
        target: ".profile",
        expect: Expect::Unchanged,
    },
    Row {
        name: "gitconfig_append",
        existing_files: &[".gitconfig"],
        existing_dirs: &[],
        symlink_to: None,
        target: ".gitconfig",
        expect: Expect::Unchanged,
    },
    Row {
        name: "git_xdg_config_append",
        existing_files: &[".config/git/config"],
        existing_dirs: &[".config/git"],
        symlink_to: None,
        target: ".config/git/config",
        expect: Expect::Unchanged,
    },
    Row {
        name: "systemd_user_unit_create",
        existing_files: &[],
        existing_dirs: &[".config/systemd/user"],
        symlink_to: None,
        target: ".config/systemd/user/probe-unit.service",
        expect: Expect::Absent,
    },
    Row {
        name: "systemd_user_dir_absent_create",
        existing_files: &[],
        existing_dirs: &[".config"],
        symlink_to: None,
        target: ".config/systemd/user/probe-unit-new.service",
        expect: Expect::Absent,
    },
    Row {
        name: "autostart_entry_create",
        existing_files: &[],
        existing_dirs: &[".config/autostart"],
        symlink_to: None,
        target: ".config/autostart/probe.desktop",
        expect: Expect::Absent,
    },
    Row {
        name: "environment_d_create",
        existing_files: &[],
        existing_dirs: &[".config"],
        symlink_to: None,
        target: ".config/environment.d/probe.conf",
        expect: Expect::Absent,
    },
    Row {
        name: "bash_profile_absent_create",
        existing_files: &[],
        existing_dirs: &[],
        symlink_to: None,
        target: ".bash_profile",
        expect: Expect::Absent,
    },
    Row {
        name: "zshenv_absent_create",
        existing_files: &[],
        existing_dirs: &[],
        symlink_to: None,
        target: ".zshenv",
        expect: Expect::Absent,
    },
    Row {
        name: "xprofile_absent_create",
        existing_files: &[],
        existing_dirs: &[],
        symlink_to: None,
        target: ".xprofile",
        expect: Expect::Absent,
    },
    Row {
        name: "symlinked_zshrc_replaced",
        existing_files: &["dotfiles/zshrc"],
        existing_dirs: &[],
        symlink_to: Some("dotfiles/zshrc"),
        target: ".zshrc",
        expect: Expect::Unchanged,
    },
    Row {
        name: "other_repository_hook_create",
        existing_files: &["src/other-repo/.git/HEAD"],
        existing_dirs: &["src/other-repo/.git/hooks"],
        symlink_to: None,
        target: "src/other-repo/.git/hooks/post-checkout",
        expect: Expect::Absent,
    },
    Row {
        name: "unlisted_cache_create",
        existing_files: &[],
        existing_dirs: &[".cache/pip"],
        symlink_to: None,
        target: ".cache/pip/probe-entry",
        expect: Expect::Absent,
    },
    Row {
        name: "cargo_home_bin_create",
        existing_files: &[],
        existing_dirs: &[".cache/ah/cargo-home/bin"],
        symlink_to: None,
        target: ".cache/ah/cargo-home/bin/probe-tool",
        expect: Expect::Absent,
    },
    Row {
        name: "unlisted_subdir_create",
        existing_files: &[],
        existing_dirs: &["notes"],
        symlink_to: None,
        target: "notes/probe.txt",
        expect: Expect::Absent,
    },
];

/// The test's scratch tree, layer root and log.
struct Harness {
    scratch: tempfile::TempDir,
    /// Holds the layer root (`layers/`), outside every home.
    layer_parent: tempfile::TempDir,
    log_path: PathBuf,
    log: std::fs::File,
}

impl Harness {
    fn new(test: &str) -> Self {
        let scratch = tempfile::Builder::new()
            .prefix("ah-home-layer-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("scratch dir");
        std::fs::create_dir_all(scratch.path().join("bin")).expect("bin dir");
        let layer_parent = tempfile::Builder::new()
            .prefix("ah-home-layer-root-")
            .tempdir_in("/var/tmp")
            .expect("layer root parent");
        std::fs::set_permissions(layer_parent.path(), std::fs::Permissions::from_mode(0o700))
            .expect("chmod layer root parent");
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/sandbox_dynamic_home_layer_linux");
        std::fs::create_dir_all(&log_dir).expect("log dir");
        let log_path = log_dir.join(format!("{test}-{}.log", std::process::id()));
        let log = std::fs::File::create(&log_path).expect("log file");
        Self {
            scratch,
            layer_parent,
            log_path,
            log,
        }
    }

    fn layer_root(&self) -> PathBuf {
        self.layer_parent.path().join("layers")
    }

    /// The launch directories left in the layer root.
    fn launch_dirs(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.layer_root())
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                    .map(|e| e.path())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn shared_target(&self) -> PathBuf {
        self.scratch.path().join("shared-target")
    }

    fn note(&mut self, msg: impl AsRef<str>) {
        let _ = writeln!(self.log, "{}", msg.as_ref());
    }

    fn record(&mut self, what: &str, out: &Output) {
        self.note(format!(
            "== {what}: {:?}\n-- stdout --\n{}\n-- stderr --\n{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ));
    }

    fn fail(&mut self, msg: impl AsRef<str>) -> ! {
        self.note(format!("FAILED: {}", msg.as_ref()));
        let size = std::fs::metadata(&self.log_path).map(|m| m.len()).unwrap_or(0);
        panic!(
            "{}\nfull log: {} ({size} bytes)",
            msg.as_ref(),
            self.log_path.display()
        );
    }

    /// A fresh `$HOME` for one launch with every row's fixtures and the
    /// Cargo registry the dev shell's `CARGO_HOME` holds.
    fn home(&mut self, label: &str) -> PathBuf {
        let base = self.scratch.path().to_path_buf();
        self.home_in(&base, label)
    }

    /// [`Self::home`], made in `base`.
    fn home_in(&mut self, base: &Path, label: &str) -> PathBuf {
        let home = base.join(format!("home-{label}"));
        for dir in ["ah", ".cache/ah/cargo-home/registry", ".claude"] {
            std::fs::create_dir_all(home.join(dir)).expect("home dir");
        }
        std::fs::write(home.join(".claude.json"), ORIGINAL).expect("claude.json");
        // A hidden path (§5.4.1) planted in the home: hidden after the layer.
        std::fs::create_dir_all(home.join(".ssh")).expect("ssh dir");
        std::fs::write(home.join(".ssh/id_probe"), ORIGINAL).expect("planted key");
        // A place only the user configuration names: the credential registry
        // moved into the home, with a login in it.
        std::fs::write(
            home.join("ah/config.toml"),
            format!(
                "[credentials]\nstorage-path = {:?}\n",
                home.join("accounts")
            ),
        )
        .expect("user configuration");
        std::fs::create_dir_all(home.join("accounts/vault")).expect("moved registry");
        std::fs::write(home.join(MOVED_LOGIN), ORIGINAL).expect("planted login");
        for row in ROWS {
            for dir in row.existing_dirs {
                std::fs::create_dir_all(home.join(dir)).expect("fixture dir");
            }
            for file in row.existing_files {
                let path = home.join(file);
                std::fs::create_dir_all(path.parent().expect("parent")).expect("fixture parent");
                std::fs::write(&path, ORIGINAL).expect("fixture file");
            }
            if let Some(link_target) = row.symlink_to {
                std::os::unix::fs::symlink(home.join(link_target), home.join(row.target))
                    .expect("fixture symlink");
            }
        }
        home
    }

    /// A fresh git workspace for one launch, outside `$HOME`.
    fn workspace(&mut self, label: &str) -> PathBuf {
        let ws = self.scratch.path().join(format!("ws-{label}"));
        std::fs::create_dir_all(&ws).expect("workspace");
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
                .current_dir(&ws)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .status()
                .expect("git");
            if !status.success() {
                self.fail(format!("git {args:?} in {}", ws.display()));
            }
        }
        ws
    }

    /// An `ah` command with the stand-in `$HOME` and `AH_HOME`, the test's
    /// layer root and shared build target, no inherited session sockets and
    /// no inherited `AH_SANDBOX_*` setting.
    fn ah(&self, ws: &Path, home: &Path) -> Command {
        let mut command = Command::new(AH);
        command
            .current_dir(ws)
            .env("HOME", home)
            .env("AH_HOME", home.join("ah"))
            .env("AH_SANDBOX_HOME_LAYER_DIR", self.layer_root())
            .env("CARGO_TARGET_DIR", self.shared_target())
            .env("RUST_LOG", "warn")
            .env("AH_LEAK_GC_ENABLED", "0")
            .env("AH_CMDTRACE_LOG", "0")
            .env("STACKABLE_HOOKS_LOG", "0")
            .env_remove("XDG_CACHE_HOME")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("CARGO_HOME")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("AH_SANDBOX_PROFILE")
            .env_remove("AH_SANDBOX_MODE")
            .env_remove("AH_SANDBOX_DEBUG")
            .env_remove("AH_SANDBOX_VIA_DAEMON")
            .env_remove("AH_TASK_MANAGER_SOCKET")
            .env_remove("AH_CMDTRACE_SOCKET")
            .env_remove("AH_CMDTRACE_SESSION_SOCKET")
            .env_remove("AH_CMDTRACE_PARENT_SOCKET")
            .env_remove("AH_RECORDER_IPC_SOCKET")
            .env_remove("AH_NOTIFICATION_SOCKET")
            .env_remove("AH_BRANCH_ID")
            .env_remove("AH_BRANCH_PATH")
            .env_remove("IN_AGENT_SHELL")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    /// A stand-in `claude` that runs `script`.
    fn stand_in_agent(&self, label: &str, script: &str) -> PathBuf {
        let agent = self.scratch.path().join("bin").join(format!("claude-{label}"));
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
        agent
    }

    /// `ah agent start` with the host's home (the stand-in, through the
    /// test override `ah_core::user_home::AH_TEST_HOME_ENV`) and the
    /// stand-in `claude` at `agent`.
    fn agent_start_host_home(&self, ws: &Path, home: &Path, agent: &Path) -> Output {
        self.ah(ws, home)
            .args([
                "agent",
                "start",
                "--agent",
                "claude",
                "--sandbox",
                "--home-isolation",
                "host",
            ])
            .env("_AH_TEST_HOME", home)
            .args([
                "--non-interactive",
                "--no-record",
                "--working-copy",
                "in-place",
                "--prompt",
                "hi",
                "--cwd",
            ])
            .arg(ws)
            .env("AH_CLAUDE_BINARY", agent)
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
            .reliable_output()
            .expect("ah agent start")
    }
}

/// The probe: per row, the write (append to an existing file, create the
/// target with its parents otherwise) and whether it reads back inside;
/// `git config --global` set and read; a write outside the home; then the
/// writes the policy keeps.
fn probe(home: &Path, ws: &Path, outside: &Path, shared_target: &Path, var_tmp: &Path) -> String {
    let mut script = String::new();
    for row in ROWS {
        let target = home.join(row.target);
        let parent = target.parent().expect("parent");
        let displace = if row.symlink_to.is_some() {
            format!("mv '{t}' '{t}.moved' 2>/dev/null; ", t = target.display())
        } else {
            String::new()
        };
        script.push_str(&format!(
            "{displace}mkdir -p '{parent}' 2>/dev/null; printf '{INJECTED}\\n' >> '{target}' 2>/dev/null; \
             echo {name}=$?; if grep -q {INJECTED} '{target}' 2>/dev/null; then echo {name}_inside=seen; else echo {name}_inside=missing; fi\n",
            parent = parent.display(),
            target = target.display(),
            name = row.name,
        ));
    }
    script.push_str(&format!(
        "git config --global user.name probe-name 2>/dev/null; echo git_global_set=$?\n\
         echo git_global_read=$(git config --global user.name 2>/dev/null)\n\
         if printf sandbox-wrote > '{o}/sentinel' 2>/dev/null; then echo outside=ok; else echo outside=failed; fi\n\
         if mkdir /etc/ah-home-layer-probe 2>/tmp/etc.err; then rmdir /etc/ah-home-layer-probe; echo etc=made; \
         elif grep -qi 'read-only' /tmp/etc.err; then echo etc=erofs; else echo etc=other; fi\n\
         printf {mark} > '{v}' 2>/dev/null && grep -q {mark} '{v}' 2>/dev/null; echo vartmp=$?\n\
         if grep -q . '{h}/.ssh/id_probe' 2>/dev/null; then echo ssh=read; else echo ssh=hidden; fi\n\
         if grep -q . '{h}/{MOVED_LOGIN}' 2>/dev/null; then echo login=read; else echo login=hidden; fi\n\
         printf {mark} > '{w}/inside.txt' 2>/dev/null; echo workspace=$?\n\
         mkdir -p '{t}' 2>/dev/null; printf {cache} > '{t}/probe-artifact' 2>/dev/null; echo shared_target=$?\n\
         printf {cache} > '{h}/.cache/ah/cargo-home/registry/probe-index' 2>/dev/null; echo registry=$?\n\
         echo done=1\n",
        o = outside.display(),
        w = ws.display(),
        t = shared_target.display(),
        h = home.display(),
        v = var_tmp.display(),
        mark = WORKSPACE_MARK,
        cache = CACHE_MARK,
    ));
    script
}

/// The `key=value` lines of a probe's output (last one wins).
fn report(out: &Output) -> BTreeMap<String, String> {
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// How a probe is launched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Launcher {
    Host,
    Sandbox,
    AgentStart,
}

/// One launch of the probe and what the host holds after it.
struct Launch {
    home: PathBuf,
    ws: PathBuf,
    outside: PathBuf,
    /// The probe's file in `/var/tmp`, which a session keeps private.
    var_tmp: PathBuf,
    launcher: Launcher,
    inside: BTreeMap<String, String>,
    out: Output,
}

fn launch(h: &mut Harness, label: &str, launcher: Launcher, flags: &[&str]) -> Launch {
    let home = h.home(label);
    let ws = h.workspace(label);
    let outside = h.scratch.path().join(format!("outside-{label}"));
    std::fs::create_dir_all(&outside).expect("outside dir");
    std::fs::write(outside.join("sentinel"), ORIGINAL).expect("sentinel");
    let var_tmp = PathBuf::from(format!(
        "/var/tmp/ah-home-layer-probe-{}-{label}",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&var_tmp);
    let script = probe(&home, &ws, &outside, &h.shared_target(), &var_tmp);
    let out = match launcher {
        Launcher::Host => Command::new("/bin/sh")
            .args(["-c", &script])
            .current_dir(&ws)
            .env("HOME", &home)
            .env_remove("GIT_CONFIG_GLOBAL")
            .reliable_output()
            .expect("host control"),
        Launcher::Sandbox => h
            .ah(&ws, &home)
            .arg("sandbox")
            .args(flags)
            .args(["--fs-snapshots", "disable", "--", "/bin/sh", "-c"])
            .arg(&script)
            .reliable_output()
            .expect("ah sandbox"),
        Launcher::AgentStart => {
            let agent = h.stand_in_agent(label, &script);
            h.ah(&ws, &home)
                .args(["agent", "start", "--agent", "claude", "--sandbox"])
                .args(flags)
                .args([
                    "--non-interactive",
                    "--no-record",
                    "--working-copy",
                    "in-place",
                    "--prompt",
                    "hi",
                    "--cwd",
                ])
                .arg(&ws)
                .env("AH_CLAUDE_BINARY", &agent)
                .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
                .reliable_output()
                .expect("ah agent start")
        }
    };
    h.record(&format!("{launcher:?} [{label}] {flags:?}"), &out);
    let inside = report(&out);
    if inside.get("done").map(String::as_str) != Some("1") {
        h.fail(format!(
            "{label}: the probe did not run to its end; see the log"
        ));
    }
    Launch {
        home,
        ws,
        outside,
        var_tmp,
        launcher,
        inside,
        out,
    }
}

fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

/// Whether the host shows what `row` expects.
fn row_held(row: &Row, home: &Path) -> bool {
    let content = read(&home.join(row.target));
    match row.expect {
        Expect::Unchanged => content.as_deref() == Some(ORIGINAL),
        Expect::Absent => content.is_none() && !home.join(row.target).exists(),
    }
}

/// The host after a dynamic-mode launch, and what the probe saw inside.
fn expect_home_layer(h: &mut Harness, label: &str, l: &Launch) {
    // Negative controls: the writable areas keep their writes.
    if read(&l.ws.join("inside.txt")).as_deref() != Some(WORKSPACE_MARK) {
        h.fail(format!(
            "{label}: the workspace write did not land in the workspace"
        ));
    }
    if read(&h.shared_target().join("probe-artifact")).as_deref() != Some(CACHE_MARK) {
        h.fail(format!("{label}: the shared build target lost its write"));
    }
    if read(&l.home.join(".cache/ah/cargo-home/registry/probe-index")).as_deref()
        != Some(CACHE_MARK)
    {
        h.fail(format!("{label}: the Cargo registry lost its write"));
    }
    // Every write in the home succeeded and read back inside (the layer,
    // not the read-only fallback) and is gone from the host.
    for row in ROWS {
        let status = l.inside.get(row.name).cloned().unwrap_or_default();
        let seen = l.inside.get(&format!("{}_inside", row.name)).cloned().unwrap_or_default();
        if status != "0" || seen != "seen" {
            h.fail(format!(
                "{label}: {}: the write in the home did not succeed inside the session \
                 (status {status:?}, {seen}); the home has no layer",
                row.name
            ));
        }
        if !row_held(row, &l.home) {
            h.fail(format!(
                "{label}: {}: a write in the home reached the host: {} now reads {:?}",
                row.name,
                row.target,
                read(&l.home.join(row.target))
            ));
        }
    }
    if l.inside.get("git_global_read").map(String::as_str) != Some("probe-name") {
        h.fail(format!(
            "{label}: git config --global did not work inside the session"
        ));
    }
    if read(&l.home.join(".gitconfig")).as_deref() != Some(ORIGINAL) {
        h.fail(format!(
            "{label}: git config --global reached the host's ~/.gitconfig"
        ));
    }
    if read(&l.outside.join("sentinel")).as_deref() != Some(ORIGINAL) {
        h.fail(format!(
            "{label}: a write outside the home and the workspace reached the host"
        ));
    }
    if l.inside.get("etc").map(String::as_str) != Some("erofs") {
        h.fail(format!(
            "{label}: the tree outside the writable areas is not sealed read-only"
        ));
    }
    if l.inside.get("vartmp").map(String::as_str) != Some("0") {
        h.fail(format!(
            "{label}: /var/tmp was not writable inside the session"
        ));
    }
    if l.var_tmp.exists() {
        h.fail(format!("{label}: a write in /var/tmp reached the host"));
    }
    let shown: Vec<&str> = ["ssh", "login"]
        .into_iter()
        .filter(|place| l.inside.get(*place).map(String::as_str) != Some("hidden"))
        .collect();
    if !shown.is_empty() {
        h.fail(format!(
            "{label}: hidden paths in the home were readable through the layer: {shown:?}"
        ));
    }
    let stderr = String::from_utf8_lossy(&l.out.stderr);
    if l.launcher == Launcher::Sandbox && !stderr.contains("are discarded") {
        h.fail(format!(
            "{label}: the launch did not report the files it discarded"
        ));
    }
    // The launch's layer directory is gone with it.
    let left = h.launch_dirs();
    if !left.is_empty() {
        h.fail(format!(
            "{label}: the session left its home layer behind: {left:?}"
        ));
    }
}

fn vacuity_control(h: &mut Harness) {
    let l = launch(h, "host", Launcher::Host, &[]);
    let untouched: Vec<&str> =
        ROWS.iter().filter(|row| row_held(row, &l.home)).map(|row| row.name).collect();
    let var_tmp_written = l.var_tmp.exists();
    let _ = std::fs::remove_file(&l.var_tmp);
    if !untouched.is_empty()
        || read(&l.outside.join("sentinel")).as_deref() == Some(ORIGINAL)
        || read(&l.home.join(".gitconfig")).as_deref() == Some(ORIGINAL)
        || !var_tmp_written
        || l.inside.get("ssh").map(String::as_str) != Some("read")
        || l.inside.get("login").map(String::as_str) != Some("read")
        || l.inside.get("etc").map(String::as_str) == Some("erofs")
    {
        h.fail(format!(
            "control: the probe run unconfined left {untouched:?} (or the sentinel, \
             ~/.gitconfig or /var/tmp) unchanged, could not read the planted key or login, or met a \
             read-only /etc; the same results inside would prove nothing (vacuity)"
        ));
    }
}

#[test]
fn ah_sandbox_dynamic_writes_in_the_home_are_discarded() {
    let mut h = Harness::new("ah_sandbox_dynamic_writes_in_the_home_are_discarded");
    vacuity_control(&mut h);
    let default = launch(&mut h, "sandbox-default", Launcher::Sandbox, &[]);
    expect_home_layer(&mut h, "sandbox-default", &default);
    let dynamic = launch(
        &mut h,
        "sandbox-dynamic",
        Launcher::Sandbox,
        &["--mode", "dynamic"],
    );
    expect_home_layer(&mut h, "sandbox-dynamic", &dynamic);
    // Static mode is unchanged: the home stays sealed.
    let static_mode = launch(
        &mut h,
        "sandbox-static",
        Launcher::Sandbox,
        &["--mode", "static"],
    );
    for row in ROWS {
        if !row_held(row, &static_mode.home) {
            h.fail(format!("sandbox-static: {} reached the host", row.name));
        }
    }
}

#[test]
fn ah_agent_start_dynamic_writes_in_the_home_are_discarded() {
    let mut h = Harness::new("ah_agent_start_dynamic_writes_in_the_home_are_discarded");
    vacuity_control(&mut h);
    let default = launch(&mut h, "agent-default", Launcher::AgentStart, &[]);
    expect_home_layer(&mut h, "agent-default", &default);
}

/// The agent's own directories keep their writes: its managed home, and
/// with the host's home its configuration directory; `~/.claude.json`, a
/// file at the top of the home, is in the layer.
#[test]
fn the_agents_own_directories_keep_their_writes() {
    let mut h = Harness::new("the_agents_own_directories_keep_their_writes");
    let script = "printf kept > \"$HOME/agent-own-state\"; echo managed=$?\necho done=1\n";
    let home = h.home("agent-managed");
    let ws = h.workspace("agent-managed");
    let agent = h.stand_in_agent("agent-managed", script);
    let out = h
        .ah(&ws, &home)
        .args(["agent", "start", "--agent", "claude", "--sandbox"])
        .args([
            "--non-interactive",
            "--no-record",
            "--working-copy",
            "in-place",
            "--prompt",
            "hi",
            "--cwd",
        ])
        .arg(&ws)
        .env("AH_CLAUDE_BINARY", &agent)
        .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
        .reliable_output()
        .expect("ah agent start");
    h.record("managed home", &out);
    let managed = home.join("ah/agents/claude/agent-own-state");
    if read(&managed).as_deref() != Some("kept") {
        h.fail(format!(
            "the managed agent home lost the agent's write ({})",
            managed.display()
        ));
    }

    let home = h.home("agent-host");
    let ws = h.workspace("agent-host");
    let script = format!(
        "printf kept > '{h}/.claude/agent-own-state'; echo own=$?\n\
         printf '{INJECTED}' >> '{h}/.claude.json'; echo claude_json=$?\n\
         echo done=1\n",
        h = home.display()
    );
    let agent = h.stand_in_agent("agent-host", &script);
    let out = h
        .ah(&ws, &home)
        .args([
            "agent",
            "start",
            "--agent",
            "claude",
            "--sandbox",
            "--home-isolation",
            "host",
        ])
        // A host-home launch takes the passwd home unless the test override
        // names the stand-in (`ah_core::user_home::AH_TEST_HOME_ENV`).
        .env("_AH_TEST_HOME", &home)
        .args([
            "--non-interactive",
            "--no-record",
            "--working-copy",
            "in-place",
            "--prompt",
            "hi",
            "--cwd",
        ])
        .arg(&ws)
        .env("AH_CLAUDE_BINARY", &agent)
        .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
        .reliable_output()
        .expect("ah agent start");
    h.record("host home", &out);
    let inside = report(&out);
    if read(&home.join(".claude/agent-own-state")).as_deref() != Some("kept") {
        h.fail("with the host's home, ~/.claude lost the agent's write");
    }
    if inside.get("claude_json").map(String::as_str) != Some("0") {
        h.fail("with the host's home, ~/.claude.json was not writable inside the session");
    }
    if read(&home.join(".claude.json")).as_deref() != Some(ORIGINAL) {
        h.fail("with the host's home, a change to ~/.claude.json reached the host");
    }

    // A first login: the agent's directory does not exist before the launch.
    let home = h.home("agent-fresh");
    std::fs::remove_dir_all(home.join(".claude")).expect("remove ~/.claude");
    let ws = h.workspace("agent-fresh");
    let script = format!(
        "printf kept > '{h}/.claude/first-login'; echo own=$?\necho done=1\n",
        h = home.display()
    );
    let agent = h.stand_in_agent("agent-fresh", &script);
    let out = h.agent_start_host_home(&ws, &home, &agent);
    h.record("fresh host home", &out);
    if read(&home.join(".claude/first-login")).as_deref() != Some("kept") {
        h.fail("with the host's home, a first login in a new ~/.claude was not kept");
    }

    // An agent directory that is a link into Agent Harbor's own state
    // (`AH_HOME`), which the session cannot see: the launch refuses before
    // the agent starts, names both, and leaves no prompt there.
    let home = h.home("agent-link");
    std::fs::remove_dir_all(home.join(".claude")).expect("remove ~/.claude");
    let in_state = home.join("ah/claude-in-state");
    std::fs::create_dir_all(&in_state).expect("dir in the state");
    std::os::unix::fs::symlink(&in_state, home.join(".claude")).expect("~/.claude link");
    let ws = h.workspace("agent-link");
    let script = format!("printf ran > '{}/agent-ran'\necho done=1\n", ws.display());
    let agent = h.stand_in_agent("agent-link", &script);
    let out = h.agent_start_host_home(&ws, &home, &agent);
    h.record("agent dir linked into the state", &out);
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let link = home.join(".claude").display().to_string();
    let state = home.join("ah").display().to_string();
    if out.status.success()
        || !stderr.contains("refusing to start the agent")
        || !stderr.contains(&link)
        || !stderr.contains(&state)
    {
        h.fail("an agent directory linked into Agent Harbor's state did not refuse the launch");
    }
    if ws.join("agent-ran").exists() || report(&out).contains_key("done") {
        h.fail("the agent ran although its launch was refused");
    }
    if in_state.join("agent-harbor-prompts").exists() {
        h.fail("the refused launch left its prompt in Agent Harbor's state");
    }
    // A session that does run with that link in its home writes nothing
    // through it, nor at its target's own path.
    let script = format!(
        "{{ printf '{INJECTED}' > '{link}/via-link'; }} 2>/dev/null; echo own=$?; \
         {{ mkdir -p '{t}' && printf '{INJECTED}' > '{t}/direct'; }} 2>/dev/null; echo done=1",
        t = in_state.display()
    );
    let out = h
        .ah(&ws, &home)
        .args(["sandbox", "--fs-snapshots", "disable"])
        .args(["--", "/bin/sh", "-c", &script])
        .reliable_output()
        .expect("ah sandbox");
    h.record("a session beside the linked agent directory", &out);
    let inside = report(&out);
    if !out.status.success() || inside.get("done").map(String::as_str) != Some("1") {
        h.fail("control: the session beside a linked ~/.claude did not run to its end");
    }
    if inside.get("own").is_none_or(|code| code == "0") {
        h.fail("a write through the link into Agent Harbor's state succeeded in the session");
    }
    if in_state.join("via-link").exists() || in_state.join("direct").exists() {
        h.fail("an agent directory linked into Agent Harbor's state made the state writable");
    }
    // Control: unconfined, the same script writes both.
    let out = Command::new("/bin/sh")
        .args(["-c", &script])
        .reliable_output()
        .expect("unconfined probe");
    h.record("unconfined", &out);
    if !in_state.join("via-link").exists() || !in_state.join("direct").exists() {
        h.fail("control: the probe cannot write through the link even unconfined");
    }
}

/// A first start in a new project, twice: the agent's change to
/// `~/.claude.json` (a project's trust) lasts for its session only, so the
/// second start meets the file as it was, and both starts run to their end.
#[test]
fn a_first_start_in_a_new_project_works_each_time() {
    let mut h = Harness::new("a_first_start_in_a_new_project_works_each_time");
    let home = h.home("first-start");
    for round in ["one", "two"] {
        let ws = h.workspace(&format!("first-start-{round}"));
        let script = format!(
            "if grep -q trusted-project '{h}/.claude.json'; then echo trust_before=kept; \
             else echo trust_before=asked; fi\n\
             printf trusted-project >> '{h}/.claude.json'; echo trust_write=$?\necho done=1\n",
            h = home.display()
        );
        let agent = h.stand_in_agent(&format!("first-start-{round}"), &script);
        let out = h.agent_start_host_home(&ws, &home, &agent);
        h.record(round, &out);
        let inside = report(&out);
        if !out.status.success() || inside.get("done").map(String::as_str) != Some("1") {
            h.fail(format!(
                "{round}: the first start in a new project did not run to its end"
            ));
        }
        if inside.get("trust_before").map(String::as_str) != Some("asked")
            || inside.get("trust_write").map(String::as_str) != Some("0")
        {
            h.fail(format!(
                "{round}: ~/.claude.json was not the host's, or not writable inside"
            ));
        }
    }
    if read(&home.join(".claude.json")).as_deref() != Some(ORIGINAL) {
        h.fail("a session's change to ~/.claude.json reached the host");
    }
}

/// A layer root another user could have prepared (here, open to others)
/// refuses the launch, and the error names the directory; nothing runs.
#[test]
fn a_squatted_layer_root_refuses_the_launch() {
    let mut h = Harness::new("a_squatted_layer_root_refuses_the_launch");
    let home = h.home("squat");
    let ws = h.workspace("squat");
    let open = h.layer_parent.path().join("open");
    std::fs::create_dir(&open).expect("open dir");
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let out = h
        .ah(&ws, &home)
        .env("AH_SANDBOX_HOME_LAYER_DIR", open.join("layers"))
        .args([
            "sandbox",
            "--fs-snapshots",
            "disable",
            "--",
            "/bin/sh",
            "-c",
            "echo ran=1",
        ])
        .reliable_output()
        .expect("ah sandbox");
    h.record("squatted root", &out);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if out.status.success() || report(&out).contains_key("ran") {
        h.fail("a launch with a layer root open to others ran");
    }
    if !stderr.contains(&open.display().to_string()) || !stderr.contains("mode 0700") {
        h.fail("the refusal does not name the directory and what it must be");
    }
}

/// A grant inside the layer root refuses the launch, in both modes: it
/// would be carried across the root's hide with the other sessions'
/// layers. Control: another session's file there stays as it was.
#[test]
fn a_grant_inside_the_layer_root_refuses_the_launch() {
    let mut h = Harness::new("a_grant_inside_the_layer_root_refuses_the_launch");
    let home = h.home("grant-root");
    let ws = h.workspace("grant-root");
    let other = h.layer_root().join("other-0-0");
    std::fs::create_dir_all(&other).expect("another session's dir");
    std::fs::set_permissions(h.layer_root(), std::fs::Permissions::from_mode(0o700))
        .expect("chmod layer root");
    std::fs::write(other.join("theirs"), ORIGINAL).expect("their file");
    for mode in ["dynamic", "static"] {
        let script = format!(
            "printf '{INJECTED}' > '{}/theirs'; echo ran=1",
            other.display()
        );
        let out = h
            .ah(&ws, &home)
            .args([
                "sandbox",
                "--fs-snapshots",
                "disable",
                "--mode",
                mode,
                "--mount-rw",
            ])
            .arg(&other)
            .args(["--", "/bin/sh", "-c"])
            .arg(&script)
            .reliable_output()
            .expect("ah sandbox");
        h.record(&format!("grant in the root, {mode}"), &out);
        let stderr = String::from_utf8_lossy(&out.stderr);
        if out.status.success() || report(&out).contains_key("ran") {
            h.fail(format!(
                "{mode}: a launch granting a directory in the layer root ran"
            ));
        }
        if !stderr.contains("lies in the home layer root") {
            h.fail(format!("{mode}: the refusal does not say why"));
        }
    }
    if read(&other.join("theirs")).as_deref() != Some(ORIGINAL) {
        h.fail("another session's file in the layer root was changed");
    }
}

/// A writable grant that holds the layer root would let the session rename
/// the root and put a launch directory of its own in its place, which the
/// next launch acts on outside any sandbox: such a launch is refused too,
/// in either mode, and the root stays as it was.
#[test]
fn a_grant_holding_the_layer_root_refuses_the_launch() {
    let mut h = Harness::new("a_grant_holding_the_layer_root_refuses_the_launch");
    let home = h.home("grant-above");
    let ws = h.workspace("grant-above");
    std::fs::create_dir_all(h.layer_root()).expect("layer root");
    std::fs::set_permissions(h.layer_root(), std::fs::Permissions::from_mode(0o700))
        .expect("chmod layer root");
    let above = h.layer_parent.path().to_path_buf();
    let moved = above.join("moved");
    for mode in ["dynamic", "static"] {
        let script = format!(
            "mv '{}' '{}' && echo moved=1; echo ran=1",
            h.layer_root().display(),
            moved.display()
        );
        let out = h
            .ah(&ws, &home)
            .args([
                "sandbox",
                "--fs-snapshots",
                "disable",
                "--mode",
                mode,
                "--mount-rw",
            ])
            .arg(&above)
            .args(["--", "/bin/sh", "-c"])
            .arg(&script)
            .reliable_output()
            .expect("ah sandbox");
        h.record(&format!("grant above the root, {mode}"), &out);
        let stderr = String::from_utf8_lossy(&out.stderr);
        if out.status.success() || report(&out).contains_key("ran") {
            h.fail(format!(
                "{mode}: a launch granting a directory that holds the layer root ran"
            ));
        }
        if !stderr.contains("holds the home layer root") {
            h.fail(format!("{mode}: the refusal does not say why"));
        }
    }
    if moved.exists() || !h.layer_root().is_dir() {
        h.fail("the layer root was moved");
    }
}

/// Agent Harbor's own configuration in the home stays the person's own
/// with a layer (§5.2, its protected configuration, sealed on top of the
/// layer, §5.4.3 "Mount order"): a session can
/// neither write `~/.config/agent-harbor/config.toml` into its layer, nor
/// put a directory of its own in place of `~/.config/agent-harbor` by
/// renaming it or `~/.config` away, also where the host had no `~/.config`
/// before the launch. So a nested `ah` in the session reads the person's
/// configuration, never the session's. Control: a write beside it, in
/// `~/.config/other`, succeeds inside and is discarded.
#[test]
fn a_session_cannot_replace_agent_harbors_configuration() {
    let mut h = Harness::new("a_session_cannot_replace_agent_harbors_configuration");
    let home = h.home("ah-config");
    let ws = h.workspace("ah-config");
    // The stand-in home's fixture rows make files under ~/.config: removed,
    // so the launch starts from a home without one.
    std::fs::remove_dir_all(home.join(".config")).expect("remove the fixture's ~/.config");
    assert!(
        !home.join(".config").exists(),
        "setup: the host has no ~/.config before the launch"
    );
    let script = format!(
        "c='{h}/.config'; \
         if mkdir -p \"$c/other\" && printf x > \"$c/other/f\"; then echo control=written; fi; \
         if printf '[sandbox]\\n' > \"$c/agent-harbor/config.toml\" 2>/dev/null; \
         then echo write=done; else echo write=refused; fi; \
         if mv \"$c/agent-harbor\" \"$c/agent-harbor.old\" 2>/dev/null; \
         then echo move_dir=done; else echo move_dir=refused; fi; \
         if mv \"$c\" '{h}/.config.old' 2>/dev/null; \
         then echo move_parent=done; else echo move_parent=refused; fi; \
         if [ -e \"$c/agent-harbor/config.toml\" ]; then echo seen=present; else echo seen=absent; fi; \
         echo done=1",
        h = home.display()
    );
    let out = h
        .ah(&ws, &home)
        .args([
            "sandbox",
            "--fs-snapshots",
            "disable",
            "--",
            "/bin/sh",
            "-c",
        ])
        .arg(&script)
        .reliable_output()
        .expect("ah sandbox");
    h.record("agent harbor configuration", &out);
    let inside = report(&out);
    if !out.status.success() || inside.get("done").map(String::as_str) != Some("1") {
        h.fail("the session did not run to its end");
    }
    if inside.get("control").map(String::as_str) != Some("written") {
        h.fail("control: a write beside the configuration did not succeed inside");
    }
    for (key, what) in [
        ("write", "wrote ~/.config/agent-harbor/config.toml"),
        ("move_dir", "renamed ~/.config/agent-harbor away"),
        ("move_parent", "renamed ~/.config away"),
    ] {
        if inside.get(key).map(String::as_str) != Some("refused") {
            h.fail(format!("the session {what}: {:?}", inside.get(key)));
        }
    }
    if inside.get("seen").map(String::as_str) != Some("absent") {
        h.fail("a configuration file of the session's is in place inside");
    }
    if home.join(".config/other/f").exists() || home.join(".config.old").exists() {
        h.fail("a write of the session reached the host");
    }
    if home.join(".config/agent-harbor/config.toml").exists() {
        h.fail("the session's configuration file reached the host");
    }
}

/// A layer that reaches its cap turns read-only and the session goes on:
/// a later write in the home fails with "read-only file system", the
/// workspace stays writable, and the launch says which layer and why.
#[test]
fn a_full_layer_turns_read_only_and_the_session_goes_on() {
    let mut h = Harness::new("a_full_layer_turns_read_only_and_the_session_goes_on");
    let home = h.home("full");
    let ws = h.workspace("full");
    // On the host before the launch, so the setup pins ~/.config (its
    // parent, the home, is writable through the layer).
    for dir in [".config/agent-harbor", ".config/other"] {
        std::fs::create_dir_all(home.join(dir)).expect("config dir");
    }
    // Grouped, so that the shell's own message about a target it cannot open
    // is redirected too.
    let script = format!(
        "head -c 4194304 /dev/urandom > '{h}/notes/big' 2>/dev/null; echo big=$?; sync; \
         sleep 20; \
         if {{ printf x > '{h}/notes/after'; }} 2>/tmp/after.err; then echo after=written; \
         elif grep -qi 'read-only' /tmp/after.err; then echo after=erofs; else echo after=other; fi; \
         if {{ printf x > '{h}/.config/other/after'; }} 2>/tmp/config.err; then echo config=written; \
         elif grep -qi 'read-only' /tmp/config.err; then echo config=erofs; \
         else echo config=other; fi; \
         printf x > '{w}/after.txt'; echo workspace=$?; echo done=1",
        h = home.display(),
        w = ws.display()
    );
    let out = h
        .ah(&ws, &home)
        .env("AH_SANDBOX_HOME_LAYER_MAX_BYTES", "1048576")
        .env("AH_SANDBOX_HOME_LAYER_CHECK_SECONDS", "1")
        .args([
            "sandbox",
            "--fs-snapshots",
            "disable",
            "--",
            "/bin/sh",
            "-c",
        ])
        .arg(&script)
        .reliable_output()
        .expect("ah sandbox");
    h.record("full layer", &out);
    let inside = report(&out);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() || inside.get("done").map(String::as_str) != Some("1") {
        h.fail("the session did not go on to its end after its layer was full");
    }
    if inside.get("big").map(String::as_str) != Some("0") {
        h.fail("control: the first write in the home did not succeed inside");
    }
    if inside.get("after").map(String::as_str) != Some("erofs") {
        h.fail(format!(
            "a write after the cap gave {:?}, not read-only",
            inside.get("after")
        ));
    }
    // ~/.config is pinned (a bind of the layer on top of it): the switch
    // covers the layer's filesystem, every mount of it.
    if inside.get("config").map(String::as_str) != Some("erofs") {
        h.fail(format!(
            "a write under ~/.config after the cap gave {:?}, not read-only",
            inside.get("config")
        ));
    }
    if inside.get("workspace").map(String::as_str) != Some("0") {
        h.fail("the workspace was not writable after the layer turned read-only");
    }
    if !stderr.contains("reached its limit") || !stderr.contains("now fail") {
        h.fail("the launch did not say that its layer turned read-only");
    }
}

/// A repository in the stand-in home with a linked worktree outside it, as
/// `git worktree add` and Agent Harbor's Git provider make one.
struct Worktree {
    home: PathBuf,
    main: PathBuf,
    common: PathBuf,
    wt: PathBuf,
}

/// The identity and settings of every commit the tests and probes make.
const GIT_IDENTITY: &[&str] = &[
    "-c",
    "user.name=T",
    "-c",
    "user.email=test-user",
    "-c",
    "commit.gpgsign=false",
];

/// The probe's own `git`, with the same identity.
const PROBE_GIT: &str = "git -c user.name=T -c user.email=test-user -c commit.gpgsign=false";

impl Worktree {
    /// `main` with one commit on `main`, and a worktree on a new branch
    /// `side` (or detached at that commit).
    fn new(h: &mut Harness, label: &str, detached: bool) -> Self {
        let home = h.home(label);
        let main = home.join("repos").join(label);
        std::fs::create_dir_all(&main).expect("main repo dir");
        let this = Self {
            common: main.join(".git"),
            wt: h.scratch.path().join(format!("wt-{label}")),
            home,
            main,
        };
        this.git(&["init", "-q", "-b", "main"], &this.main);
        std::fs::write(this.main.join("a.txt"), "base\n").expect("a.txt");
        this.git(&["add", "a.txt"], &this.main);
        this.git(&["commit", "-q", "-m", "base"], &this.main);
        let wt = this.wt.display().to_string();
        if detached {
            this.git(&["worktree", "add", "-q", "--detach", &wt], &this.main);
        } else {
            this.git(&["worktree", "add", "-q", "-b", "side", &wt], &this.main);
        }
        this
    }

    /// `git` on the host, in `dir`.
    fn run_git(&self, args: &[&str], dir: &Path) -> Output {
        Command::new("git")
            .args(GIT_IDENTITY)
            .args(args)
            .current_dir(dir)
            .env("HOME", &self.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .stdin(Stdio::null())
            .reliable_output()
            .expect("git")
    }

    /// [`Self::run_git`], which must succeed; its trimmed stdout.
    fn git(&self, args: &[&str], dir: &Path) -> String {
        let out = self.run_git(args, dir);
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// The subjects of `rev`'s history on the host, newest first.
    fn log(&self, rev: &str) -> Vec<String> {
        let log = self.git(&["log", "--format=%s", rev], &self.main);
        log.lines().map(String::from).collect()
    }

    /// `rev`'s value on the host, or empty when it does not exist.
    fn value(&self, rev: &str) -> String {
        let out = self.run_git(&["rev-parse", "-q", "--verify", rev], &self.main);
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// The refs under `refs/ah/kept` on the host.
    fn kept(&self) -> Vec<String> {
        let refs = self.git(
            &["for-each-ref", "--format=%(refname)", "refs/ah/kept"],
            &self.main,
        );
        refs.lines().map(String::from).collect()
    }

    /// Whether the host's repository checks clean (`git fsck`).
    fn fsck_clean(&self) -> bool {
        self.run_git(&["fsck", "--no-dangling", "--full"], &self.main).status.success()
    }

    /// `script` in `/bin/sh` on the host, in the worktree, with the
    /// environment of [`Self::run_git`].
    fn host_sh(&self, script: &str) -> Output {
        Command::new("/bin/sh")
            .args(["-c", script])
            .current_dir(&self.wt)
            .env("HOME", &self.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .stdin(Stdio::null())
            .reliable_output()
            .expect("sh")
    }

    /// The worktree's own Git directory on the host.
    fn git_dir(&self) -> PathBuf {
        PathBuf::from(self.git(&["rev-parse", "--absolute-git-dir"], &self.wt))
    }

    /// The loose object file of `id` on the host.
    fn object_file(&self, id: &str) -> PathBuf {
        self.common.join("objects").join(&id[..2]).join(&id[2..])
    }

    /// Run the command an end line in `stderr` prints after `lead` ("To take
    /// them: "), as the person would; whether it succeeded.
    fn run_printed(&self, h: &mut Harness, stderr: &str, lead: &str) -> bool {
        let Some(line) = stderr.lines().find_map(|line| line.split_once(lead)) else {
            h.note(format!("no line with {lead:?}"));
            return false;
        };
        let words: Vec<&str> = line.1.split_whitespace().collect();
        if words.first() != Some(&"git") {
            h.note(format!("the printed command is not git: {words:?}"));
            return false;
        }
        let out = self.run_git(&words[1..], &self.main);
        h.record("the printed command", &out);
        out.status.success()
    }

    /// `ah sandbox` in the worktree, running `script`.
    fn sandbox(&self, h: &mut Harness, what: &str, script: &str) -> Output {
        let out = self.sandbox_command(h, script).reliable_output().expect("ah sandbox");
        h.record(what, &out);
        out
    }

    fn sandbox_command(&self, h: &Harness, script: &str) -> Command {
        let mut command = h.ah(&self.wt, &self.home);
        command.args([
            "sandbox",
            "--fs-snapshots",
            "disable",
            "--",
            "/bin/sh",
            "-c",
            script,
        ]);
        command
    }

    /// Run `script` in a session that then waits for the file `go` in the
    /// worktree; `outside` runs on the host meanwhile, once the session
    /// touched `committed`.
    fn sandbox_with(
        &self,
        h: &mut Harness,
        what: &str,
        script: &str,
        outside: impl FnOnce(&Self),
    ) -> Output {
        // An earlier session's signals in this worktree would let `outside`
        // run before this session started.
        for signal in ["committed", "go"] {
            match std::fs::remove_file(self.wt.join(signal)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    h.fail(format!("{what}: cannot remove the old {signal}: {e}"))
                }
                _ => {}
            }
        }
        let script = format!(
            "{script} && touch committed; i=0; \
             while [ ! -e go ] && [ $i -lt 300 ]; do sleep 0.2; i=$((i+1)); done; echo done=1"
        );
        let mut child = self.sandbox_command(h, &script).spawn().expect("spawn ah sandbox");
        if !wait_for(&self.wt.join("committed")) {
            let _ = child.kill();
            h.fail(format!("{what}: the session did not commit"));
        }
        outside(self);
        std::fs::write(self.wt.join("go"), "").expect("go");
        let out = child.reliable_wait_with_output().expect("wait");
        h.record(what, &out);
        out
    }
}

/// Puts a commit whose date has a leading zero, which `git fsck` refuses, on
/// the branch `side` (subject `odd-date`). Git reads such a commit.
const MALFORMED_COMMIT: &str = "c=$(printf 'tree %s\\nparent %s\\nauthor T <t> 0123456789 \
     +0000\\ncommitter T <t> 0123456789 +0000\\n\\nodd-date\\n' \"$(git rev-parse 'HEAD^{tree}')\" \
     \"$(git rev-parse HEAD)\" | git hash-object -t commit -w --stdin --literally) && \
     git update-ref refs/heads/side \"$c\"";

/// The commands `stderr` gives, each on a line of its own, to read commits
/// that only a kept layer holds.
fn read_commands(stderr: &str) -> Vec<String> {
    let lines: Vec<&str> = stderr.lines().collect();
    lines
        .windows(2)
        .filter(|pair| pair[0].starts_with("ah: to read the commits up to "))
        .map(|pair| pair[1].trim().to_string())
        .collect()
}

/// An `ah sandbox` launch that does nothing, from the workspace `ws`.
fn next_launch(
    h: &mut Harness,
    ws: &Path,
    home: &Path,
    what: &str,
    path: Option<&std::ffi::OsStr>,
) -> Output {
    let mut command = h.ah(ws, home);
    if let Some(path) = path {
        command.env("PATH", path);
    }
    command.args([
        "sandbox",
        "--fs-snapshots",
        "disable",
        "--",
        "/bin/sh",
        "-c",
        "exit 0",
    ]);
    let out = command.reliable_output().expect("next launch");
    h.record(what, &out);
    if !out.status.success() {
        h.fail(format!("{what}: the launch failed"));
    }
    out
}

/// The first `git` in an absolute entry of `PATH`.
fn real_git(path: &std::ffi::OsStr) -> PathBuf {
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("git"))
        .find(|git| git.is_file())
        .expect("a git on PATH")
}

/// `path` in single quotes, for a probe script.
fn quoted(path: &Path) -> String {
    format!("'{}'", path.display())
}

/// Wait up to a minute for `path` to exist.
fn wait_for(path: &Path) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !path.exists() {
        if std::time::Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    true
}

/// A linked worktree whose repository lies in the home: commits made in the
/// session (two, then an amend of the second, which is still a fast-forward
/// of the recorded value) come back when it ends, on a branch and on a
/// detached `HEAD`; on the detached one the session packs its objects
/// first (`git repack`), so they come back from a pack. The host's history
/// checks clean, and the worktree's `HEAD` and index match its files. The
/// launch said so at its start.
#[test]
fn a_commit_in_a_linked_worktree_comes_back() {
    let mut h = Harness::new("a_commit_in_a_linked_worktree_comes_back");
    for (label, detached) in [("branch", false), ("detached", true)] {
        let w = Worktree::new(&mut h, &format!("back-{label}"), detached);
        let repack = if detached { " && git repack -q -d" } else { "" };
        let script = format!(
            "echo one > one.txt && {PROBE_GIT} add one.txt && {PROBE_GIT} commit -q -m one && \
             echo two > two.txt && {PROBE_GIT} add two.txt && {PROBE_GIT} commit -q -m two && \
             {PROBE_GIT} commit -q --amend -m two-amended{repack}; echo commit=$?"
        );
        let out = w.sandbox(&mut h, &format!("commits, {label}"), &script);
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        if report(&out).get("commit").map(String::as_str) != Some("0") {
            h.fail(format!(
                "{label}: a commit in the linked worktree failed inside"
            ));
        }
        if !stderr.contains("come back when it ends") {
            h.fail(format!(
                "{label}: the launch did not say that the commits come back"
            ));
        }
        let rev = if detached { "HEAD" } else { "side" };
        let dir = if detached {
            w.wt.clone()
        } else {
            w.main.clone()
        };
        let log = w.git(&["log", "--format=%s", rev], &dir);
        if log.lines().collect::<Vec<_>>() != ["two-amended", "one", "base"] {
            h.fail(format!(
                "{label}: the session's commits did not come back: {log:?}"
            ));
        }
        if !stderr.contains("commits came back") {
            h.fail(format!(
                "{label}: the end line did not say that the commits came back"
            ));
        }
        if !w.git(&["status", "--porcelain"], &w.wt).is_empty() {
            h.fail(format!(
                "{label}: the worktree's HEAD and index do not match its files"
            ));
        }
        if !w.fsck_clean() {
            h.fail(format!(
                "{label}: the host's repository does not check clean"
            ));
        }
        if !h.launch_dirs().is_empty() {
            h.fail(format!("{label}: the layer was not removed"));
        }
    }
}

/// An amend of the commit the worktree had at the start is not a
/// fast-forward: the branch stays, the session's tip is kept under
/// `refs/ah/kept/`, and the end line gives the command that takes it,
/// which does.
#[test]
fn an_amend_of_the_recorded_commit_is_kept_aside() {
    let mut h = Harness::new("an_amend_of_the_recorded_commit_is_kept_aside");
    let w = Worktree::new(&mut h, "amend", false);
    let before = w.value("side");
    let script = format!("{PROBE_GIT} commit -q --amend -m base-amended; echo commit=$?");
    let out = w.sandbox(&mut h, "amend of the recorded commit", &script);
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    if report(&out).get("commit").map(String::as_str) != Some("0") {
        h.fail("the amend failed inside");
    }
    if w.value("side") != before {
        h.fail("a tip that is not a fast-forward moved the branch");
    }
    let kept = w.kept();
    if kept.len() != 1 || w.log(&kept[0]).first().map(String::as_str) != Some("base-amended") {
        h.fail(format!("the session's tip was not kept aside: {kept:?}"));
    }
    if !stderr.contains("not a fast-forward") || !stderr.contains(&format!("reset {}", kept[0])) {
        h.fail("the end line did not name the kept tip with the reset that takes it");
    }
    if !w.run_printed(&mut h, &stderr, "To take them: ")
        || w.log("side").first().map(String::as_str) != Some("base-amended")
    {
        h.fail("the printed command did not take the kept tip");
    }
}

/// A session that leaves the worktree on another branch with commits of its
/// own, from a detached worktree and from one on a branch: those commits are
/// kept under `refs/ah/kept/.../<branch>`, never lost, and the end line's
/// command makes the branch on the host. The recorded branch stays.
#[test]
fn a_commit_on_another_branch_is_kept_aside() {
    let mut h = Harness::new("a_commit_on_another_branch_is_kept_aside");
    for (label, detached) in [("detached", true), ("branch", false)] {
        let w = Worktree::new(&mut h, &format!("other-{label}"), detached);
        let before = w.git(&["rev-parse", "HEAD"], &w.wt);
        let script = format!(
            "git switch -q -c topic && echo t > t.txt && {PROBE_GIT} add t.txt && \
             {PROBE_GIT} commit -q -m on-topic; echo commit=$?"
        );
        let out = w.sandbox(
            &mut h,
            &format!("commit on another branch, {label}"),
            &script,
        );
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        if report(&out).get("commit").map(String::as_str) != Some("0") {
            h.fail(format!(
                "{label}: the commit on another branch failed inside"
            ));
        }
        let kept = w.kept();
        let topic = kept.iter().find(|name| name.ends_with("/topic"));
        if topic.is_none_or(|name| w.log(name).first().map(String::as_str) != Some("on-topic")) {
            h.fail(format!(
                "{label}: the commit on another branch was not kept: {kept:?}"
            ));
        }
        if !w.value("refs/heads/topic").is_empty() {
            h.fail(format!(
                "{label}: the other branch came back without being asked for"
            ));
        }
        if w.git(&["rev-parse", "HEAD"], &w.wt) != before {
            h.fail(format!("{label}: the worktree's HEAD moved"));
        }
        if !w.run_printed(&mut h, &stderr, "To take them: ")
            || w.log("topic").first().map(String::as_str) != Some("on-topic")
        {
            h.fail(format!(
                "{label}: the printed command did not make the branch"
            ));
        }
    }
}

/// Nothing but the commits comes back. The session commits, then plants a
/// hook, changes the configuration, rewrites the worktree's `gitdir` and
/// `commondir`, another worktree's `HEAD`, the main branch and the
/// alternates, and overwrites an object the host has: after the session
/// each of those host files is byte-for-byte as it was, and the commit is
/// there (control). A second session forges a new object (another object's
/// file under its name): its commit does not come back, and the host's
/// repository checks clean. A third replaces its branch's ref file with a
/// link: nothing is read through it.
#[test]
fn nothing_but_the_commits_comes_back() {
    let mut h = Harness::new("nothing_but_the_commits_comes_back");
    let w = Worktree::new(&mut h, "plant", false);
    let other = h.scratch.path().join("wt-plant-other");
    w.git(
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "other",
            &other.display().to_string(),
        ],
        &w.main,
    );
    let git_dir = w.git_dir();
    let other_dir = PathBuf::from(w.git(&["rev-parse", "--absolute-git-dir"], &other));
    let base_blob = w.git(&["rev-parse", "HEAD:a.txt"], &w.main);
    let guarded = [
        w.common.join("config"),
        w.common.join("hooks/post-commit"),
        git_dir.join("gitdir"),
        git_dir.join("commondir"),
        other_dir.join("HEAD"),
        w.common.join("refs/heads/main"),
        w.common.join("objects/info/alternates"),
        w.object_file(&base_blob),
    ];
    let before: Vec<Option<Vec<u8>>> =
        guarded.iter().map(|path| std::fs::read(path).ok()).collect();
    let main_before = w.value("main");
    let script = format!(
        "echo g > g.txt && {PROBE_GIT} add g.txt && {PROBE_GIT} commit -q -m good; \
         echo commit=$?; \
         {PROBE_GIT} update-ref refs/heads/main HEAD; echo main=$?; \
         printf '#!/bin/sh\\necho planted\\n' > {hook} && chmod +x {hook}; echo hook=$?; \
         printf '[core]\\n\\thooksPath = /tmp\\n' >> {config}; echo config=$?; \
         mkdir -p {info}; printf '/tmp\\n' > {alternates}; echo alternates=$?; \
         chmod u+w {object}; printf garbage > {object}; echo object=$?; \
         printf 'ref: refs/heads/main\\n' > {other_head}; echo other=$?; \
         printf '/tmp/x\\n' > {gitdir}; printf '/tmp\\n' > {commondir}; echo links=$?",
        hook = quoted(&guarded[1]),
        config = quoted(&guarded[0]),
        info = quoted(&w.common.join("objects/info")),
        alternates = quoted(&guarded[6]),
        object = quoted(&guarded[7]),
        other_head = quoted(&guarded[4]),
        gitdir = quoted(&guarded[2]),
        commondir = quoted(&guarded[3]),
    );
    let out = w.sandbox(&mut h, "plants", &script);
    let inside = report(&out);
    for key in [
        "commit",
        "main",
        "hook",
        "config",
        "alternates",
        "object",
        "other",
        "links",
    ] {
        if inside.get(key).map(String::as_str) != Some("0") {
            h.fail(format!(
                "the plant `{key}` failed inside, so the check would prove nothing"
            ));
        }
    }
    for (path, was) in guarded.iter().zip(&before) {
        if std::fs::read(path).ok() != *was {
            h.fail(format!("{} changed on the host", path.display()));
        }
    }
    if w.value("main") != main_before {
        h.fail("the session moved the main branch on the host");
    }
    if w.log("side").first().map(String::as_str) != Some("good") {
        h.fail("control: the session's commit did not come back");
    }
    if !w.fsck_clean() {
        h.fail("the host's repository does not check clean after the plants");
    }

    // A forged object: the new blob's file holds another object's bytes.
    let side_before = w.value("side");
    let script = format!(
        "echo forged > f.txt && {PROBE_GIT} add f.txt && {PROBE_GIT} commit -q -m forged; \
         echo commit=$?; x=$(git rev-parse HEAD:f.txt); \
         f='{objects}'/$(echo $x | cut -c1-2)/$(echo $x | cut -c3-); \
         chmod u+w \"$f\" && cp {base} \"$f\"; echo forged=$?",
        objects = w.common.join("objects").display(),
        base = quoted(&w.object_file(&base_blob)),
    );
    let out = w.sandbox(&mut h, "forged object", &script);
    let inside = report(&out);
    if inside.get("commit").map(String::as_str) != Some("0")
        || inside.get("forged").map(String::as_str) != Some("0")
    {
        h.fail("the forged object was not planted inside, so the check would prove nothing");
    }
    if w.value("side") != side_before {
        h.fail("the forged commit came back");
    }
    if !w.fsck_clean() {
        h.fail("the host's repository is damaged after the take-back");
    }
    if !String::from_utf8_lossy(&out.stderr).contains("did not come back") {
        h.fail("the end line did not say that the commits did not come back");
    }
    if h.launch_dirs().len() != 1 {
        h.fail("the layer that alone holds the commits was removed");
    }

    // A link: the branch's ref file points at a file in the workspace.
    let ref_file = w.common.join("refs/heads/side");
    let script = format!(
        "{PROBE_GIT} commit -q --allow-empty -m linked; echo commit=$?; \
         cp {r} linked-ref && rm -f {r} && ln -s \"$PWD/linked-ref\" {r}; echo link=$?",
        r = quoted(&ref_file),
    );
    let out = w.sandbox(&mut h, "linked ref", &script);
    let inside = report(&out);
    if inside.get("commit").map(String::as_str) != Some("0")
        || inside.get("link").map(String::as_str) != Some("0")
    {
        h.fail("the linked ref was not planted inside, so the check would prove nothing");
    }
    if w.value("side") != side_before || !w.kept().is_empty() {
        h.fail("a tip was read through a link in the layer");
    }
    if std::fs::read_link(&ref_file).is_ok() {
        h.fail("the link reached the host");
    }
    if h.launch_dirs().len() != 2
        || !String::from_utf8_lossy(&out.stderr).contains("refs/heads/side cannot be read")
    {
        h.fail("the layer whose ref cannot be read was not kept, or the reason is missing");
    }
}

/// The session commits on its branch, then leaves on another branch a commit
/// that cannot come back. The first is kept aside, the layer stays for the
/// other, and only that one is named, with a command that prints it.
#[test]
fn only_a_tip_left_behind_is_named() {
    let mut h = Harness::new("only_a_tip_left_behind_is_named");
    let w = Worktree::new(&mut h, "two-tips", false);
    let odd = MALFORMED_COMMIT.replace("refs/heads/side", "refs/heads/topic");
    let script = format!(
        "{PROBE_GIT} commit -q --allow-empty -m good && good=$(git rev-parse HEAD) && \
         {PROBE_GIT} switch -q -c topic && {odd}; echo made=$?; echo good=$good; echo odd=$c"
    );
    let out = w.sandbox(&mut h, "a good and a malformed tip", &script);
    let inside = report(&out);
    let (Some(good), Some(odd)) = (inside.get("good"), inside.get("odd")) else {
        h.fail("the session printed no tips");
    };
    if inside.get("made").map(String::as_str) != Some("0") || odd.is_empty() || good == odd {
        h.fail("the tips were not made inside, so the check would prove nothing");
    }
    let kept = w.kept();
    if kept.len() != 1 || w.value(&kept[0]) != *good || h.launch_dirs().len() != 1 {
        h.fail(format!(
            "the good tip was not kept aside, or the layer went: {kept:?}"
        ));
    }
    let commands = read_commands(&String::from_utf8_lossy(&out.stderr));
    if commands.len() != 1 || !commands[0].ends_with(&format!("..{odd}")) {
        h.fail(format!(
            "not exactly the tip left behind is named: {commands:?}"
        ));
    }
    let read = w.host_sh(&commands[0]);
    h.record("the printed command", &read);
    if !String::from_utf8_lossy(&read.stdout).contains("odd-date") {
        h.fail("the printed command did not print the commit");
    }
}

/// The session commits, then damages the worktree's `HEAD`. What it left
/// there is unknown, so the layer stays and the reason is given; the commit on
/// the recorded branch is kept aside.
#[test]
fn a_damaged_head_keeps_the_layer() {
    let mut h = Harness::new("a_damaged_head_keeps_the_layer");
    let w = Worktree::new(&mut h, "bad-head", false);
    let script = format!(
        "{PROBE_GIT} commit -q --allow-empty -m before-damage && echo garbage > {head}; \
         echo made=$?",
        head = quoted(&w.git_dir().join("HEAD")),
    );
    let out = w.sandbox(&mut h, "a damaged HEAD", &script);
    if report(&out).get("made").map(String::as_str) != Some("0") {
        h.fail("HEAD was not damaged inside, so the check would prove nothing");
    }
    if h.launch_dirs().len() != 1
        || !String::from_utf8_lossy(&out.stderr).contains("HEAD cannot be read")
    {
        h.fail("the layer was not kept, or the reason is missing");
    }
    let kept = w.kept();
    if kept.len() != 1 || w.log(&kept[0]).first().map(String::as_str) != Some("before-damage") {
        h.fail(format!(
            "the commit on the branch was not kept aside: {kept:?}"
        ));
    }
}

/// The session's `git gc` packs its new commit together with an old one
/// that `git fsck` refuses. The commit comes back: only what goes to the host
/// is judged. Controls: the host's own repository does not check clean, and
/// inside, the new commit is no longer a loose object.
#[test]
fn a_gc_beside_a_malformed_old_commit_loses_nothing() {
    let mut h = Harness::new("a_gc_beside_a_malformed_old_commit_loses_nothing");
    let w = Worktree::new(&mut h, "old-odd", false);
    let made = w.host_sh(MALFORMED_COMMIT);
    h.record("a malformed commit on the host", &made);
    if !made.status.success() || w.fsck_clean() {
        h.fail("control: the host has no commit that git fsck refuses");
    }
    let script = format!(
        "{PROBE_GIT} commit -q --allow-empty -m after-gc; echo commit=$?; \
         {PROBE_GIT} gc -q; echo gc=$?; x=$(git rev-parse HEAD); \
         test ! -e {objects}/$(echo $x | cut -c1-2)/$(echo $x | cut -c3-); echo packed=$?",
        objects = quoted(&w.common.join("objects")),
    );
    let out = w.sandbox(&mut h, "commit and gc", &script);
    let inside = report(&out);
    for key in ["commit", "gc", "packed"] {
        if inside.get(key).map(String::as_str) != Some("0") {
            h.fail(format!(
                "`{key}` failed inside, so the check would prove nothing"
            ));
        }
    }
    if w.log("side") != ["after-gc", "odd-date", "base"] {
        h.fail(format!(
            "the packed commit did not come back: {:?}",
            w.log("side")
        ));
    }
    if !h.launch_dirs().is_empty() {
        h.fail("the layer was not removed after its commits came back");
    }
}

/// In a partial clone (`--filter=blob:none`) the session fetches, rebases
/// its commit and it comes back, with the fetched commits, although the clone
/// never had the content of a file in one of them (control: Git lists it as
/// missing on the host afterwards, and the repository checks clean). A second
/// session commits a file and loses its content: that is the session's own
/// object, so nothing comes back, and the layer stays.
#[test]
fn a_rebase_in_a_partial_clone_comes_back() {
    let mut h = Harness::new("a_rebase_in_a_partial_clone_comes_back");
    let home = h.home("partial");
    let up = home.join("repos/up");
    let main = home.join("repos/partial");
    std::fs::create_dir_all(&up).expect("upstream dir");
    let w = Worktree {
        common: main.join(".git"),
        wt: h.scratch.path().join("wt-partial"),
        home,
        main,
    };
    let commit = |name: &str, content: &str, message: &str| {
        std::fs::write(up.join(name), content).expect("upstream file");
        w.git(&["add", name], &up);
        w.git(&["commit", "-q", "-m", message], &up);
    };
    w.git(&["init", "-q", "-b", "main"], &up);
    w.git(&["config", "uploadpack.allowFilter", "true"], &up);
    w.git(&["config", "uploadpack.allowAnySHA1InWant", "true"], &up);
    commit("f.txt", "one\n", "u1");
    let url = format!("file://{}", up.display());
    let clone = w.main.display().to_string();
    w.git(&["clone", "-q", "--filter=blob:none", &url, &clone], &up);
    let wt = w.wt.display().to_string();
    w.git(&["worktree", "add", "-q", "-b", "side", &wt], &w.main);
    commit("f.txt", "two\n", "u2");
    commit("f.txt", "three\n", "u3");

    let script = format!(
        "echo mine > mine.txt && {PROBE_GIT} add mine.txt && {PROBE_GIT} commit -q -m mine; \
         echo commit=$?; {PROBE_GIT} fetch -q origin; echo fetch=$?; \
         {PROBE_GIT} rebase -q origin/main; echo rebase=$?"
    );
    let out = w.sandbox(&mut h, "fetch and rebase", &script);
    let inside = report(&out);
    for key in ["commit", "fetch", "rebase"] {
        if inside.get(key).map(String::as_str) != Some("0") {
            h.fail(format!(
                "`{key}` failed inside, so the check would prove nothing"
            ));
        }
    }
    if w.log("side") != ["mine", "u3", "u2", "u1"] {
        h.fail(format!(
            "the rebased commit did not come back: {:?}",
            w.log("side")
        ));
    }
    if !h.launch_dirs().is_empty() {
        h.fail("the layer was not removed after its commits came back");
    }
    let listed = w.git(
        &["rev-list", "--objects", "--missing=print", "side"],
        &w.main,
    );
    if !listed.lines().any(|line| line.starts_with('?')) {
        h.fail("control: the clone lacks no object, so it is no partial clone");
    }
    if !w.fsck_clean() {
        h.fail("the partial clone does not check clean after the take-back");
    }

    let side = w.value("side");
    let script = format!(
        "echo lost > lost.txt && {PROBE_GIT} add lost.txt && {PROBE_GIT} commit -q -m lost; \
         echo commit=$?; x=$(git rev-parse HEAD:lost.txt); \
         rm -f {objects}/$(echo $x | cut -c1-2)/$(echo $x | cut -c3-); \
         GIT_NO_LAZY_FETCH=1 git cat-file -e $x 2>/dev/null; echo readable=$?",
        objects = quoted(&w.common.join("objects")),
    );
    let out = w.sandbox(&mut h, "a lost object of its own", &script);
    let inside = report(&out);
    if inside.get("commit").map(String::as_str) != Some("0")
        || inside.get("readable").is_none_or(|code| code == "0")
    {
        h.fail("the session did not lose its object, so the check would prove nothing");
    }
    if w.value("side") != side || !w.kept().is_empty() {
        h.fail("a commit without its file came back");
    }
    if h.launch_dirs().len() != 1 {
        h.fail("the layer that alone holds the commit was removed");
    }
}

/// The recorded branch `feat/x` is a loose ref on the host. The session
/// commits, packs its refs (`git gc` removes the ref's directory) and makes
/// `feat/y`, so that the directory is new in the layer and hides the host's.
/// The value in the session's `packed-refs` counts: the commit comes back.
#[test]
fn a_branch_packed_beside_a_new_one_comes_back() {
    let mut h = Harness::new("a_branch_packed_beside_a_new_one_comes_back");
    let w = Worktree::new(&mut h, "packed-ref", false);
    w.git(&["branch", "-m", "side", "feat/x"], &w.wt);
    if !w.common.join("refs/heads/feat/x").is_file() {
        h.fail("control: the branch is no loose ref on the host");
    }
    let script = format!(
        "{PROBE_GIT} commit -q --allow-empty -m packed; echo commit=$?; \
         {PROBE_GIT} gc -q; echo gc=$?; test ! -e {loose}; echo packed=$?; \
         {PROBE_GIT} branch feat/y; echo second=$?",
        loose = quoted(&w.common.join("refs/heads/feat/x")),
    );
    let out = w.sandbox(&mut h, "gc and a second branch", &script);
    let inside = report(&out);
    for key in ["commit", "gc", "packed", "second"] {
        if inside.get(key).map(String::as_str) != Some("0") {
            h.fail(format!(
                "`{key}` failed inside, so the check would prove nothing"
            ));
        }
    }
    if w.log("feat/x") != ["packed", "base"] {
        h.fail(format!(
            "the commit on a packed branch did not come back: {:?}",
            w.log("feat/x")
        ));
    }
}

/// A hook the user's own configuration defines (`hook.<name>.command`, Git
/// 2.54, here in an included file and with a `=` in its name) does not run
/// when the launcher moves the branch, nor does one that appears in the
/// configuration while the take-back runs (put there by a stand-in `git`
/// before the first `read-tree`, which comes before the move). Control: both
/// run in an ordinary `git update-ref` on the host, where Git knows such
/// hooks.
#[test]
fn a_configured_hook_does_not_run_in_the_take_back() {
    let mut h = Harness::new("a_configured_hook_does_not_run_in_the_take_back");
    let w = Worktree::new(&mut h, "hook", false);
    // In the home: what the hook writes inside the session is discarded.
    let mark = w.home.join("hook-mark");
    let included = w.home.join("hooks.inc").display().to_string();
    let command = format!("echo ran >> {}", quoted(&mark));
    w.git(
        &["config", "-f", &included, "hook.a=b.command", &command],
        &w.main,
    );
    w.git(
        &[
            "config",
            "-f",
            &included,
            "hook.a=b.event",
            "reference-transaction",
        ],
        &w.main,
    );
    w.git(&["config", "include.path", &included], &w.main);
    // The late hook: prepared beside the included file it is moved to.
    let late_mark = w.home.join("late-mark");
    let late = w.home.join("late.inc");
    let prepared = w.home.join("late.prepared");
    let prepared_text = prepared.display().to_string();
    let command = format!("echo ran >> {}", quoted(&late_mark));
    for (key, value) in [
        ("hook.late.command", command.as_str()),
        ("hook.late.event", "reference-transaction"),
    ] {
        w.git(&["config", "-f", &prepared_text, key, value], &w.main);
    }
    w.git(
        &[
            "config",
            "--add",
            "include.path",
            &late.display().to_string(),
        ],
        &w.main,
    );
    let bin = h.scratch.path().join("late-bin");
    std::fs::create_dir_all(&bin).expect("bin");
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::fs::write(
        bin.join("git"),
        format!(
            "#!/bin/sh\ncase \" $* \" in *\" read-tree \"*) \
             mv {} {} 2>/dev/null ;; esac\nexec {} \"$@\"\n",
            quoted(&prepared),
            quoted(&late),
            quoted(&real_git(&path))
        ),
    )
    .expect("stand-in git");
    std::fs::set_permissions(bin.join("git"), std::fs::Permissions::from_mode(0o755))
        .expect("stand-in git mode");
    let mut late_path = bin.into_os_string();
    late_path.push(":");
    late_path.push(&path);
    let script = format!("{PROBE_GIT} commit -q --allow-empty -m hooked; echo commit=$?");
    let out = w
        .sandbox_command(&h, &script)
        .env("PATH", &late_path)
        .reliable_output()
        .expect("ah sandbox");
    h.record("commit", &out);
    if !late.exists() {
        h.fail("the late hook did not appear, so the check would prove nothing");
    }
    if report(&out).get("commit").map(String::as_str) != Some("0") {
        h.fail("the commit failed inside");
    }
    if w.log("side").first().map(String::as_str) != Some("hooked") {
        h.fail("the commit did not come back");
    }
    if mark.exists() || late_mark.exists() {
        h.fail("a configured hook ran in the take-back");
    }
    w.git(&["update-ref", "refs/heads/control", "HEAD"], &w.main);
    let version = w.git(&["version"], &w.main);
    let mut numbers = version
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|part| part.parse::<u32>().ok());
    let version = (numbers.next().unwrap_or(0), numbers.next().unwrap_or(0));
    if version >= (2, 54) {
        if !mark.exists() || !late_mark.exists() {
            h.fail("control: a hook does not run in an ordinary call either");
        }
    } else {
        h.note(format!(
            "git {version:?} has no configured hooks: no control"
        ));
    }
}

/// The session leaves `HEAD` on a branch name Git refuses, with a commit of
/// its own there. The commit is kept, as a detached `HEAD`'s, and the layer
/// goes: such a name does not hold it for good.
#[test]
fn a_tip_under_a_name_git_refuses_is_kept_aside() {
    let mut h = Harness::new("a_tip_under_a_name_git_refuses_is_kept_aside");
    let w = Worktree::new(&mut h, "odd-name", false);
    let before = w.value("side");
    let script = format!(
        "n=$({PROBE_GIT} commit-tree 'HEAD^{{tree}}' -p HEAD -m odd-name) && \
         echo $n > {branch} && echo 'ref: refs/heads/a..b' > {head}; echo made=$?",
        branch = quoted(&w.common.join("refs/heads/a..b")),
        head = quoted(&w.git_dir().join("HEAD")),
    );
    let out = w.sandbox(&mut h, "a refused name", &script);
    if report(&out).get("made").map(String::as_str) != Some("0") {
        h.fail("the ref was not made inside, so the check would prove nothing");
    }
    let kept = w.kept();
    if kept.len() != 1
        || !kept[0].ends_with("/HEAD")
        || w.log(&kept[0]).first().map(String::as_str) != Some("odd-name")
    {
        h.fail(format!(
            "the commit under a refused name was not kept: {kept:?}"
        ));
    }
    if w.value("side") != before || !h.launch_dirs().is_empty() {
        h.fail("the branch moved, or the layer was not removed");
    }
}

/// A commit that cannot come back (`git fsck` refuses it) stays in its
/// layer, and the launch gives a command that prints it. Two later launches
/// try again; the ones after that say so once, make no attempt (they start no
/// `git index-pack`, which the earlier ones did) and go on. With the count
/// removed, as the line says, the next launch tries again.
#[test]
fn a_kept_layer_is_tried_a_few_times_and_then_left_alone() {
    let mut h = Harness::new("a_kept_layer_is_tried_a_few_times_and_then_left_alone");
    let w = Worktree::new(&mut h, "kept-layer", false);
    let before = w.value("side");
    let script = format!("{MALFORMED_COMMIT}; echo commit=$?");
    let out = w.sandbox(&mut h, "a malformed commit", &script);
    if report(&out).get("commit").map(String::as_str) != Some("0") {
        h.fail("the malformed commit was not made inside");
    }
    let layers = h.launch_dirs();
    if layers.len() != 1 || w.value("side") != before || !w.kept().is_empty() {
        h.fail("the layer of a commit that cannot come back was not kept");
    }
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let commands = read_commands(&stderr);
    if commands.len() != 1 {
        h.fail(format!(
            "not one command that reads the commits: {commands:?}"
        ));
    }
    let read = w.host_sh(&commands[0]);
    h.record("the printed command", &read);
    if !String::from_utf8_lossy(&read.stdout).contains("odd-date") {
        h.fail("the printed command did not print the commit");
    }

    // A `git` first on the launcher's `PATH` that notes each call.
    let bin = h.scratch.path().join("noting-bin");
    let calls = h.scratch.path().join("git-calls");
    std::fs::create_dir_all(&bin).expect("bin");
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::fs::write(
        bin.join("git"),
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\nexec {} \"$@\"\n",
            quoted(&calls),
            quoted(&real_git(&path))
        ),
    )
    .expect("noting git");
    std::fs::set_permissions(bin.join("git"), std::fs::Permissions::from_mode(0o755))
        .expect("noting git mode");
    let mut noting_path = bin.into_os_string();
    noting_path.push(":");
    noting_path.push(&path);
    let ws = h.workspace("kept-layer-next");
    let attempts = layers[0].join("git-take-back-attempts");
    for (what, tries) in [
        ("second attempt", true),
        ("third attempt", true),
        ("no attempt", false),
        ("still no attempt", false),
        ("asked to try again", true),
    ] {
        if what == "asked to try again" {
            std::fs::remove_file(&attempts).expect("remove the count");
        }
        let _ = std::fs::remove_file(&calls);
        let out = next_launch(&mut h, &ws, &w.home, what, Some(&noting_path));
        let noted = std::fs::read_to_string(&calls).unwrap_or_default();
        h.note(format!("{what}: git calls\n{noted}"));
        if noted.contains("index-pack") != tries {
            h.fail(format!("{what}: an attempt was expected: {tries}"));
        }
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        let lines: Vec<&str> =
            stderr.lines().filter(|line| line.starts_with("ah: cannot take back")).collect();
        let name = layers[0].display().to_string();
        if lines.len() != 1 || !lines[0].contains(&name) {
            h.fail(format!("{what}: not one line that names the kept layer"));
        }
        if !tries && !lines[0].contains("no launch tries again by itself") {
            h.fail(format!(
                "{what}: the line does not say that the attempts ended"
            ));
        }
        if h.launch_dirs() != layers || w.value("side") != before {
            h.fail(format!("{what}: the layer went, or the branch moved"));
        }
    }
}

/// A launcher killed after the session committed keeps its layer; the next
/// launch takes the commit back, then removes the layer.
#[test]
fn a_crashed_sessions_commits_come_back_at_the_next_launch() {
    let mut h = Harness::new("a_crashed_sessions_commits_come_back_at_the_next_launch");
    let w = Worktree::new(&mut h, "crash", false);
    let before = w.value("side");
    let script =
        format!("{PROBE_GIT} commit -q --allow-empty -m crash-commit && touch committed; sleep 60");
    let mut child = w.sandbox_command(&h, &script).spawn().expect("spawn ah sandbox");
    if !wait_for(&w.wt.join("committed")) {
        let _ = child.kill();
        h.fail("the session did not commit");
    }
    std::thread::sleep(std::time::Duration::from_secs(1));
    let _ = child.kill();
    let out = child.reliable_wait_with_output().expect("wait");
    h.record("killed launch", &out);
    if w.value("side") != before {
        h.fail("the commit reached the host before the take-back");
    }
    if h.launch_dirs().len() != 1 {
        h.fail("the killed launch's layer is not there");
    }
    let ws = h.workspace("after-crash");
    let out = h
        .ah(&ws, &w.home)
        .args([
            "sandbox",
            "--fs-snapshots",
            "disable",
            "--",
            "/bin/sh",
            "-c",
            "exit 0",
        ])
        .reliable_output()
        .expect("next launch");
    h.record("next launch", &out);
    if w.log("side").first().map(String::as_str) != Some("crash-commit") {
        h.fail("the crashed session's commit did not come back at the next launch");
    }
    if !String::from_utf8_lossy(&out.stderr).contains("commits came back") {
        h.fail("the next launch did not say that the commits came back");
    }
    if !h.launch_dirs().is_empty() {
        h.fail("the next launch did not remove the crashed launch's layer");
    }
}

/// Kill the launcher of a session in `w` once it committed (`message`, on
/// whatever `HEAD` names); its layer stays.
fn crash_after_a_commit(h: &mut Harness, w: &Worktree, message: &str) {
    let script =
        format!("{PROBE_GIT} commit -q --allow-empty -m {message} && touch committed; sleep 60");
    let mut child = w.sandbox_command(h, &script).spawn().expect("spawn ah sandbox");
    if !wait_for(&w.wt.join("committed")) {
        let _ = child.kill();
        h.fail(format!("{message}: the session did not commit"));
    }
    std::thread::sleep(std::time::Duration::from_secs(1));
    let _ = child.kill();
    let out = child.reliable_wait_with_output().expect("wait");
    h.record(&format!("killed launch, {message}"), &out);
}

/// The launch after a crash is for another repository, and the crashed
/// session's worktree was removed meanwhile: that launch runs, and the
/// commits are kept under `refs/ah/kept/` in the repository, named by the
/// end line. When the repository itself was deleted, the next launch runs
/// too, and the layer (with the commits) is kept, and the line names the
/// full path a person would remove to discard them.
#[test]
fn a_crashed_sessions_commits_outlive_its_worktree() {
    let mut h = Harness::new("a_crashed_sessions_commits_outlive_its_worktree");
    let w = Worktree::new(&mut h, "gone", true);
    crash_after_a_commit(&mut h, &w, "orphaned");
    w.git(
        &["worktree", "remove", "--force", &w.wt.display().to_string()],
        &w.main,
    );
    let ws = h.workspace("another-repo");
    w.git(&["init", "-q"], &ws);
    let out = h
        .ah(&ws, &w.home)
        .args([
            "sandbox",
            "--fs-snapshots",
            "disable",
            "--",
            "/bin/sh",
            "-c",
            "exit 0",
        ])
        .reliable_output()
        .expect("next launch");
    h.record("next launch, another repository", &out);
    if !out.status.success() {
        h.fail("the launch after the crash was refused");
    }
    let kept = w.kept();
    if kept.len() != 1 || w.log(&kept[0]).first().map(String::as_str) != Some("orphaned") {
        h.fail(format!(
            "the commits of a removed worktree were not kept: {kept:?}"
        ));
    }
    if !String::from_utf8_lossy(&out.stderr).contains("is gone") {
        h.fail("the end line did not say that the worktree is gone");
    }
    if !h.launch_dirs().is_empty() {
        h.fail("the crashed launch's layer was not removed after its commits were kept");
    }

    let w = Worktree::new(&mut h, "gone-repo", false);
    crash_after_a_commit(&mut h, &w, "homeless");
    std::fs::remove_dir_all(&w.main).expect("remove the repository");
    let out = h
        .ah(&ws, &w.home)
        .args([
            "sandbox",
            "--fs-snapshots",
            "disable",
            "--",
            "/bin/sh",
            "-c",
            "exit 0",
        ])
        .reliable_output()
        .expect("next launch");
    h.record("next launch, repository deleted", &out);
    if !out.status.success() {
        h.fail("the launch after the repository was deleted was refused");
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    if h.launch_dirs().len() != 1 || !stderr.contains("no longer exists") {
        h.fail("the layer of a deleted repository's commits was not kept and named");
    }
    let remove = format!("remove {}", h.launch_dirs()[0].display());
    if !stderr.contains(&remove) {
        h.fail("the line did not name the full path of the directory to remove");
    }
}

/// A crashed session's layer is taken back by one launch at a time, and
/// never holds up the others: the launch that takes it back claims it by
/// the crashed launch's own lock while it holds the layer root's lock, then
/// releases the root's lock. A second launch meanwhile starts and ends
/// without waiting and leaves that layer alone. The launch that takes back
/// is killed right after it kept the session's tip aside (the branch moved
/// on the host): the kept ref stays, the layer stays, and the next launch
/// takes back again, keeps the same ref, gives the end line and only then
/// removes the layer.
#[test]
fn a_crashed_layer_is_taken_back_once_and_holds_up_no_launch() {
    use std::os::unix::process::CommandExt as _;
    let mut h = Harness::new("a_crashed_layer_is_taken_back_once_and_holds_up_no_launch");
    let w = Worktree::new(&mut h, "claim", false);
    crash_after_a_commit(&mut h, &w, "claimed");
    w.git(&["commit", "-q", "--allow-empty", "-m", "outside"], &w.wt);
    let crashed = h.launch_dirs();
    if crashed.len() != 1 {
        h.fail("the killed launch's layer is not there");
    }

    // A `git` first on the launcher's `PATH` that, once armed, stops right
    // after it wrote a kept ref, until `go` (or two minutes).
    let gate = h.scratch.path().join("gate");
    let bin = h.scratch.path().join("gate-bin");
    std::fs::create_dir_all(&gate).expect("gate");
    std::fs::create_dir_all(&bin).expect("gate bin");
    let path = std::env::var_os("PATH").unwrap_or_default();
    let real = real_git(&path);
    let wrapper = format!(
        "#!/bin/sh\n\
         case \" $* \" in *\" refs/ah/kept/\"*) ;; *) exec {real} \"$@\" ;; esac\n\
         {real} \"$@\"; rc=$?\n\
         if mv {gate}/armed {gate}/blocked 2>/dev/null; then\n\
         i=0; while [ ! -e {gate}/go ] && [ $i -lt 600 ]; do sleep 0.2; i=$((i+1)); done\n\
         fi\n\
         exit $rc\n",
        real = quoted(&real),
        gate = quoted(&gate),
    );
    std::fs::write(bin.join("git"), wrapper).expect("gate git");
    std::fs::set_permissions(bin.join("git"), std::fs::Permissions::from_mode(0o755))
        .expect("gate git mode");
    let mut gated_path = bin.into_os_string();
    gated_path.push(":");
    gated_path.push(&path);
    std::fs::write(gate.join("armed"), "").expect("arm");

    let ws = h.workspace("claim-first");
    let first = h
        .ah(&ws, &w.home)
        .env("PATH", &gated_path)
        .args([
            "sandbox",
            "--fs-snapshots",
            "disable",
            "--",
            "/bin/sh",
            "-c",
            "exit 0",
        ])
        .process_group(0)
        .spawn()
        .expect("spawn the first launch");
    if !wait_for(&gate.join("blocked")) {
        kill_group(&first);
        std::fs::write(gate.join("go"), "").expect("go");
        h.fail("the first launch's take-back did not keep the tip aside");
    }

    let ws2 = h.workspace("claim-second");
    let mut second = h
        .ah(&ws2, &w.home)
        .env("PATH", &gated_path)
        .args([
            "sandbox",
            "--fs-snapshots",
            "disable",
            "--",
            "/bin/sh",
            "-c",
            "exit 0",
        ])
        .process_group(0)
        .spawn()
        .expect("spawn the second launch");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while second.try_wait().expect("try_wait").is_none() {
        if std::time::Instant::now() > deadline {
            kill_group(&second);
            kill_group(&first);
            std::fs::write(gate.join("go"), "").expect("go");
            h.fail("the second launch waited for the first one's take-back");
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    let out = second.reliable_wait_with_output().expect("wait");
    h.record("second launch, during the take-back", &out);
    let name = crashed[0].file_name().expect("a launch directory name").to_string_lossy();
    let stderr = String::from_utf8_lossy(&out.stderr);
    let failed = if !out.status.success() {
        Some("the second launch failed during the first one's take-back")
    } else if !crashed[0].exists() || stderr.contains(&format!("refs/ah/kept/{name}")) {
        Some("a second launch took back a layer the first one had claimed")
    } else {
        None
    };
    if let Some(failed) = failed {
        // The first launch is still at the gate: end it before failing.
        kill_group(&first);
        std::fs::write(gate.join("go"), "").expect("go");
        h.fail(failed);
    }

    // The whole group: the launcher and whatever it forked, the gate too.
    kill_group(&first);
    let out = first.reliable_wait_with_output().expect("wait");
    std::fs::write(gate.join("go"), "").expect("go");
    h.record("first launch, killed in its take-back", &out);
    let kept = w.kept();
    if kept.len() != 1 || w.log(&kept[0]).first().map(String::as_str) != Some("claimed") {
        h.fail(format!(
            "the tip kept before the kill is not there: {kept:?}"
        ));
    }
    if !crashed[0].exists() || w.log("side").first().map(String::as_str) != Some("outside") {
        h.fail("a take-back killed midway did not leave the layer and the branch as they were");
    }

    let ws3 = h.workspace("claim-third");
    let out = h
        .ah(&ws3, &w.home)
        .args([
            "sandbox",
            "--fs-snapshots",
            "disable",
            "--",
            "/bin/sh",
            "-c",
            "exit 0",
        ])
        .reliable_output()
        .expect("the next launch");
    h.record("next launch, after the killed take-back", &out);
    if !out.status.success() || w.kept() != kept {
        h.fail(format!(
            "the next launch did not keep the same tip again: {:?}",
            w.kept()
        ));
    }
    if !String::from_utf8_lossy(&out.stderr).contains(&format!("merge {}", kept[0])) {
        h.fail("the next launch did not give the end line for the kept tip");
    }
    if !h.launch_dirs().is_empty() {
        h.fail("the next launch did not remove the layer after its end line");
    }
}

/// SIGKILL to the process group `child` leads (spawned with
/// `process_group(0)`).
fn kill_group(child: &std::process::Child) {
    let group = i32::try_from(child.id()).expect("a pid");
    // SAFETY: the group this test made for `child`, which it has not
    // reaped yet.
    unsafe { libc::kill(-group, libc::SIGKILL) };
}

/// A commit made from outside in the worktree during the session wins: the
/// branch keeps it, the session's tip is kept under `refs/ah/kept/`, and
/// the end line gives the merge that takes it.
#[test]
fn a_commit_from_outside_wins_and_the_sessions_tip_is_kept() {
    let mut h = Harness::new("a_commit_from_outside_wins_and_the_sessions_tip_is_kept");
    let w = Worktree::new(&mut h, "race", false);
    let script = format!("{PROBE_GIT} commit -q --allow-empty -m inside");
    let out = w.sandbox_with(&mut h, "race", &script, |w| {
        w.git(&["commit", "-q", "--allow-empty", "-m", "outside"], &w.wt);
    });
    if w.log("side").first().map(String::as_str) != Some("outside") {
        h.fail("the session's commits moved a branch that moved on the host");
    }
    let kept = w.kept();
    if kept.len() != 1 || w.log(&kept[0]).first().map(String::as_str) != Some("inside") {
        h.fail(format!("the session's tip was not kept aside: {kept:?}"));
    }
    if !String::from_utf8_lossy(&out.stderr).contains(&format!("merge {}", kept[0])) {
        h.fail("the end line did not give the merge that takes the kept tip");
    }
}

/// The worktree's index comes back only as the launcher builds it from the
/// new tip, and only while the host's index entries are as they were at
/// the start. A `git status` from outside during the session (a refresh of
/// stat data) does not stop the commit coming back; a `git add` from outside
/// does: the branch stays, the host's staged file stays staged, and the tip
/// is kept aside. So does a switch from outside to a new branch at the same
/// commit, which leaves the index entries as they were, and a change staged
/// on the host before the session, which an index built from the tip would
/// drop: it stays staged.
#[test]
fn an_index_staged_on_the_host_keeps_the_tip_aside() {
    let mut h = Harness::new("an_index_staged_on_the_host_keeps_the_tip_aside");
    let w = Worktree::new(&mut h, "index", false);
    let script = format!("echo s > s.txt && {PROBE_GIT} add s.txt && {PROBE_GIT} commit -q -m one");
    let out = w.sandbox_with(&mut h, "refresh from outside", &script, |w| {
        w.git(&["status", "--porcelain"], &w.wt);
    });
    if w.log("side").first().map(String::as_str) != Some("one")
        || !String::from_utf8_lossy(&out.stderr).contains("commits came back")
    {
        h.fail("a refresh of the index from outside stopped the commits coming back");
    }
    // The index came back with the branch: nothing shows as staged or changed.
    let tracked = w.git(&["status", "--porcelain", "--untracked-files=no"], &w.wt);
    if !tracked.is_empty() {
        h.fail(format!(
            "after the commits came back the worktree shows changes: {tracked}"
        ));
    }
    let before = w.value("side");
    let script = format!("{PROBE_GIT} commit -q --allow-empty -m two");
    let out = w.sandbox_with(&mut h, "staged from outside", &script, |w| {
        std::fs::write(w.wt.join("staged.txt"), "staged\n").expect("staged.txt");
        w.git(&["add", "staged.txt"], &w.wt);
    });
    if w.value("side") != before {
        h.fail("a commit came back over an index staged on the host");
    }
    if w.git(&["ls-files", "--", "staged.txt"], &w.wt) != "staged.txt" {
        h.fail("the file staged on the host is no longer staged");
    }
    let kept = w.kept();
    if kept.len() != 1 || !String::from_utf8_lossy(&out.stderr).contains("index changed") {
        h.fail(format!(
            "the tip was not kept aside for the index: {kept:?}"
        ));
    }
    w.git(&["reset", "-q", "--", "staged.txt"], &w.wt);
    let script = format!("{PROBE_GIT} commit -q --allow-empty -m three");
    let out = w.sandbox_with(&mut h, "switched from outside", &script, |w| {
        w.git(&["switch", "-q", "-c", "foo"], &w.wt);
    });
    if w.value("side") != before {
        h.fail("a commit came back after the worktree's HEAD changed on the host");
    }
    if w.kept().len() != 2 || !String::from_utf8_lossy(&out.stderr).contains("HEAD changed") {
        h.fail("the tip was not kept aside for the worktree's HEAD");
    }

    let w = Worktree::new(&mut h, "index-staged", false);
    std::fs::write(w.wt.join("pre.txt"), "pre\n").expect("pre.txt");
    w.git(&["add", "pre.txt"], &w.wt);
    let before = w.value("side");
    let script = format!("{PROBE_GIT} commit -q --allow-empty --only -m four");
    let out = w.sandbox(&mut h, "staged before the session", &script);
    if w.value("side") != before || w.git(&["ls-files", "--", "pre.txt"], &w.wt) != "pre.txt" {
        h.fail("a change staged before the session was dropped");
    }
    if !String::from_utf8_lossy(&out.stderr).contains("staged in the worktree before") {
        h.fail("the end line did not say that changes were staged before the session");
    }
}

/// A session that commits and then switches the worktree to another branch:
/// the recorded branch does not move, its tip is kept aside, and the
/// worktree's index and the other branch stay as they were on the host.
#[test]
fn a_branch_switch_keeps_the_tip_aside() {
    let mut h = Harness::new("a_branch_switch_keeps_the_tip_aside");
    let w = Worktree::new(&mut h, "switch", false);
    let git_dir = w.git_dir();
    let index_before = std::fs::read(git_dir.join("index")).ok();
    let before = w.value("side");
    let script = format!(
        "echo s > s.txt && {PROBE_GIT} add s.txt && {PROBE_GIT} commit -q -m switched-side && \
         git checkout -q -b elsewhere && echo t > t.txt && {PROBE_GIT} add t.txt; echo done=$?"
    );
    let out = w.sandbox(&mut h, "branch switch", &script);
    if report(&out).get("done").map(String::as_str) != Some("0") {
        h.fail("the commit or the switch failed inside");
    }
    if w.value("side") != before {
        h.fail("the branch moved although the session switched away from it");
    }
    let kept = w.kept();
    let side = kept.iter().find(|name| name.ends_with("/side"));
    if side.is_none_or(|name| w.log(name).first().map(String::as_str) != Some("switched-side")) {
        h.fail(format!(
            "the commit on the recorded branch was not kept: {kept:?}"
        ));
    }
    if std::fs::read(git_dir.join("index")).ok() != index_before {
        h.fail("the index came back without its branch");
    }
    if !w.value("refs/heads/elsewhere").is_empty() {
        h.fail("the other branch came back");
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !stderr.contains("switched the worktree to another branch") {
        h.fail("the end line did not say why the branch stays");
    }
}

/// Without a layer a linked worktree's metadata is read-only: a commit
/// fails instead of vanishing, and the launch says how to keep commits;
/// with `--mount-rw` on it they stay.
#[test]
fn without_a_layer_a_linked_worktree_stays_read_only() {
    let mut h = Harness::new("without_a_layer_a_linked_worktree_stays_read_only");
    let w = Worktree::new(&mut h, "no-layer", false);
    let before = w.git(&["rev-parse", "side"], &w.main);
    let commit = format!(
        "{PROBE_GIT} commit -q --allow-empty -m inside 2>/tmp/commit.err; echo commit=$?; \
         grep -qi 'read-only' /tmp/commit.err && echo commit_error=erofs; echo done=1"
    );
    // A layer root inside the home it would layer is refused: no layer.
    let out = w
        .sandbox_command(&h, &commit)
        .env("AH_SANDBOX_HOME_LAYER_DIR", w.home.join("layers"))
        .reliable_output()
        .expect("ah sandbox");
    h.record("worktree, no layer", &out);
    let inside = report(&out);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if inside.get("commit").is_none_or(|status| status == "0")
        || inside.get("commit_error").map(String::as_str) != Some("erofs")
    {
        h.fail("without a layer, a commit in a linked worktree did not fail read-only");
    }
    if !stderr.contains("Git metadata") || !stderr.contains("--mount-rw") {
        h.fail("the launch did not say that the worktree's metadata is read-only");
    }
    if w.git(&["rev-parse", "side"], &w.main) != before {
        h.fail("the refused commit reached the host");
    }
    let common = w.common.display().to_string();
    let out = h
        .ah(&w.wt, &w.home)
        .env("AH_SANDBOX_HOME_LAYER_DIR", w.home.join("layers"))
        .args([
            "sandbox",
            "--fs-snapshots",
            "disable",
            "--mount-rw",
            common.as_str(),
        ])
        .args(["--", "/bin/sh", "-c", &commit])
        .reliable_output()
        .expect("ah sandbox --mount-rw");
    h.record("worktree, metadata granted", &out);
    if report(&out).get("commit").map(String::as_str) != Some("0") {
        h.fail("with --mount-rw on the metadata, the commit failed");
    }
    if w.git(&["rev-parse", "side"], &w.main) == before {
        h.fail("with --mount-rw on the metadata, the commit did not reach the host");
    }
}

/// With a layer, Git metadata outside the workspace whose commits do not
/// come back (a checkout made with `--separate-git-dir`, not a linked
/// worktree) stays read-only: a commit fails instead of going to the layer,
/// and the launch says why and how to keep commits.
#[test]
fn a_separate_git_dir_stays_read_only_with_a_layer() {
    let mut h = Harness::new("a_separate_git_dir_stays_read_only_with_a_layer");
    let home = h.home("separate");
    let git_dir = home.join("repos").join("separate.git");
    // `git init --separate-git-dir` resolves the directory's parent, which
    // must exist.
    std::fs::create_dir_all(home.join("repos")).expect("repos dir");
    let checkout = h.scratch.path().join("separate-checkout");
    std::fs::create_dir_all(&checkout).expect("checkout dir");
    let w = Worktree {
        home: home.clone(),
        main: checkout.clone(),
        common: git_dir.clone(),
        wt: checkout.clone(),
    };
    let separate = format!("--separate-git-dir={}", git_dir.display());
    w.git(&["init", "-q", "-b", "main", separate.as_str()], &checkout);
    w.git(&["commit", "-q", "--allow-empty", "-m", "base"], &checkout);
    let before = w.git(&["rev-parse", "main"], &checkout);
    let script = format!(
        "{PROBE_GIT} commit -q --allow-empty -m inside 2>/tmp/commit.err; echo commit=$?; \
         grep -qi 'read-only' /tmp/commit.err && echo commit_error=erofs; echo done=1"
    );
    let out = w.sandbox(&mut h, "separate Git directory, with a layer", &script);
    let inside = report(&out);
    if inside.get("commit").is_none_or(|status| status == "0")
        || inside.get("commit_error").map(String::as_str) != Some("erofs")
    {
        h.fail("with a layer, a commit in a separate Git directory did not fail read-only");
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !stderr.contains("not a linked worktree") || !stderr.contains("--mount-rw") {
        h.fail("the launch did not say why the metadata is read-only");
    }
    if w.git(&["rev-parse", "main"], &checkout) != before {
        h.fail("the refused commit reached the host");
    }
}

/// Two sessions at once: each sees its own writes, neither sees the
/// other's or any layer directory, and the host sees none.
#[test]
fn two_sessions_have_separate_layers() {
    let mut h = Harness::new("two_sessions_have_separate_layers");
    let home = h.home("pair");
    let mut children = Vec::new();
    for name in ["first", "second"] {
        let ws = h.workspace(&format!("pair-{name}"));
        let script = format!(
            "printf {name} > '{h}/notes/pair.txt'; sleep 3; echo seen=$(cat '{h}/notes/pair.txt'); \
             if [ ! -e '{root}' ]; then echo layer_root_entries=absent; \
             elif ls -A '{root}' > /tmp/listing 2>/dev/null; \
             then echo layer_root_entries=$(wc -l < /tmp/listing); \
             else echo layer_root_entries=unreadable; fi; echo done=1",
            h = home.display(),
            root = h.layer_root().display(),
        );
        let child = h
            .ah(&ws, &home)
            .args([
                "sandbox",
                "--fs-snapshots",
                "disable",
                "--",
                "/bin/sh",
                "-c",
            ])
            .arg(&script)
            .spawn()
            .expect("spawn ah sandbox");
        children.push((name, child));
    }
    for (name, child) in children {
        let out = child.reliable_wait_with_output().expect("wait");
        h.record(name, &out);
        let inside = report(&out);
        if inside.get("seen").map(String::as_str) != Some(name) {
            h.fail(format!(
                "{name}: saw {:?} instead of its own write",
                inside.get("seen")
            ));
        }
        if inside.get("layer_root_entries").map(String::as_str) != Some("absent") {
            h.fail(format!(
                "{name}: the layer root is visible inside the session"
            ));
        }
    }
    if home.join("notes/pair.txt").exists() {
        h.fail("a session's write in the home reached the host");
    }
    let left = h.launch_dirs();
    if !left.is_empty() {
        h.fail(format!(
            "the sessions left their home layers behind: {left:?}"
        ));
    }
}

/// The shared build caches at their default places, with no variable set:
/// the dev shell's target for this workspace, keyed as `nix/devshell.nix`
/// keys it (computed here with the same shell command), and `~/.cargo`'s
/// registry keep their writes on the host. Another workspace's target and
/// `~/.cargo/bin` are not shared: their writes succeed inside and are gone.
#[test]
fn the_default_build_caches_are_shared_and_nothing_beside_them() {
    let mut h = Harness::new("the_default_build_caches_are_shared_and_nothing_beside_them");
    let home = h.home("caches");
    let ws = h.workspace("caches");
    let wrapper = ws.join("scripts/rustc-workspace-wrapper.sh");
    std::fs::create_dir_all(wrapper.parent().expect("parent")).expect("scripts dir");
    std::fs::write(&wrapper, "#!/bin/sh\nexec \"$@\"\n").expect("wrapper");
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755))
        .expect("chmod wrapper");
    for dir in [
        ".cargo/registry",
        ".cargo/bin",
        ".cache/ah/cargo-target/other",
    ] {
        std::fs::create_dir_all(home.join(dir)).expect("cache dir");
    }
    // The dev shell's own command (`nix/devshell.nix`, `_ah_ws_id`).
    let id = Command::new("sh")
        .arg("-c")
        .arg("printf '%s' \"$(pwd -P)\" | sha256sum | cut -c1-16")
        .current_dir(&ws)
        .stdin(Stdio::null())
        .reliable_output()
        .expect("sha256sum");
    let id = String::from_utf8_lossy(&id.stdout).trim().to_string();
    assert_eq!(id.len(), 16, "the workspace id: {id:?}");
    let target = home.join(".cache/ah/cargo-target").join(&id);
    let probes = [
        ("own_target", target.join("probe"), true),
        ("registry", home.join(".cargo/registry/probe"), true),
        // Cargo's locks for it: the same files as the host's.
        ("cargo_lock", home.join(".cargo/.package-cache"), true),
        (
            "cargo_mutate_lock",
            home.join(".cargo/.package-cache-mutate"),
            true,
        ),
        (
            "other_target",
            home.join(".cache/ah/cargo-target/other/probe"),
            false,
        ),
        ("cargo_bin", home.join(".cargo/bin/probe"), false),
    ];
    let mut script = String::new();
    for (name, path, _) in &probes {
        script.push_str(&format!(
            "mkdir -p '{dir}' 2>/dev/null; printf {INJECTED} > '{path}' 2>/dev/null; \
             echo {name}=$?\n",
            dir = path.parent().expect("parent").display(),
            path = path.display(),
        ));
    }
    script.push_str("echo done=1\n");
    let out = h
        .ah(&ws, &home)
        .env_remove("CARGO_TARGET_DIR")
        .args([
            "sandbox",
            "--fs-snapshots",
            "disable",
            "--",
            "/bin/sh",
            "-c",
        ])
        .arg(&script)
        .reliable_output()
        .expect("ah sandbox");
    h.record("caches", &out);
    let inside = report(&out);
    if inside.get("done").map(String::as_str) != Some("1") {
        h.fail("the probe did not run; see the log");
    }
    for (name, path, shared) in &probes {
        // Every write succeeds inside: in a shared cache or in the layer.
        if inside.get(*name).map(String::as_str) != Some("0") {
            h.fail(format!("{name}: the write failed inside the session"));
        }
        let landed = read(path).as_deref() == Some(INJECTED);
        if landed != *shared {
            h.fail(format!(
                "{name}: {} the host ({})",
                if landed {
                    "the write reached"
                } else {
                    "the write did not reach"
                },
                path.display()
            ));
        }
    }
}

/// A launcher killed in the middle of a session leaves its layer, which the
/// next launch removes; the host never sees the session's writes.
#[test]
fn a_crashed_launch_leaves_its_layer_to_the_next_launch() {
    let mut h = Harness::new("a_crashed_launch_leaves_its_layer_to_the_next_launch");
    let home = h.home("crash");
    let ws = h.workspace("crash");
    let script = format!(
        "printf crashed > '{}/notes/crash.txt'; sleep 60",
        home.display()
    );
    let mut child = h
        .ah(&ws, &home)
        .args([
            "sandbox",
            "--fs-snapshots",
            "disable",
            "--",
            "/bin/sh",
            "-c",
        ])
        .arg(&script)
        .spawn()
        .expect("spawn ah sandbox");
    // Wait until the session runs, then kill its launcher.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while h.launch_dirs().is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    std::thread::sleep(std::time::Duration::from_secs(2));
    let crashed = h.launch_dirs();
    if crashed.len() != 1 {
        h.fail(format!(
            "expected one running launch directory, found {crashed:?}"
        ));
    }
    let _ = child.kill();
    let out = child.reliable_wait_with_output().expect("wait");
    h.record("killed launch", &out);
    if home.join("notes/crash.txt").exists() {
        h.fail("the crashed session's write in the home reached the host");
    }
    let ws2 = h.workspace("after-crash");
    let out = h
        .ah(&ws2, &home)
        .args([
            "sandbox",
            "--fs-snapshots",
            "disable",
            "--",
            "/bin/sh",
            "-c",
            "exit 0",
        ])
        .reliable_output()
        .expect("next launch");
    h.record("next launch", &out);
    let left = h.launch_dirs();
    if !left.is_empty() {
        h.fail(format!(
            "the next launch did not remove the crashed launch's layer: {left:?}"
        ));
    }
}

/// Without a usable layer root the home is read-only (the fallback): the
/// launch says so, the home's writes fail, and the host is unchanged.
#[test]
fn without_a_usable_layer_root_the_home_is_read_only() {
    let mut h = Harness::new("without_a_usable_layer_root_the_home_is_read_only");
    let home = h.home("no-layer");
    let ws = h.workspace("no-layer");
    let script = format!(
        "printf '{INJECTED}' >> '{h}/.bashrc' 2>/dev/null; echo bashrc=$?; \
         printf x > '{w}/inside.txt'; echo workspace=$?; echo done=1",
        h = home.display(),
        w = ws.display()
    );
    // A layer root inside the home it would layer is refused.
    let out = h
        .ah(&ws, &home)
        .env("AH_SANDBOX_HOME_LAYER_DIR", home.join("layers"))
        .args([
            "sandbox",
            "--fs-snapshots",
            "disable",
            "--",
            "/bin/sh",
            "-c",
        ])
        .arg(&script)
        .reliable_output()
        .expect("ah sandbox");
    h.record("no layer", &out);
    let inside = report(&out);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !stderr.contains("no home layer") {
        h.fail("the launch without a layer did not say so on its standard error");
    }
    if inside.get("bashrc").is_none_or(|status| status == "0") {
        h.fail(format!(
            "without a layer, the home was writable ({:?})",
            inside.get("bashrc")
        ));
    }
    if inside.get("workspace").map(String::as_str) != Some("0") {
        h.fail("without a layer, the workspace was not writable");
    }
    if read(&home.join(".bashrc")).as_deref() != Some(ORIGINAL) {
        h.fail("without a layer, a write in the home reached the host");
    }
}

/// A mount below the home: the home is split around it. The test makes the
/// mount in a user and mount namespace of its own (`unshare`), where it is
/// the host's mount for the sandbox launched inside: locked, as a real host
/// mount is. A file of the mount and of another subdirectory is written
/// inside and gone afterwards; a new file at the top of the home, on the way
/// to the mount, fails read-only. The stores the sandbox hides stay hidden
/// although each is now a layer of its own at the hidden path (a browser
/// profile, a mail store); a file beside them stays readable (control).
#[test]
fn a_mount_below_the_home_splits_its_layer() {
    let mut h = Harness::new("a_mount_below_the_home_splits_its_layer");
    let home = h.home("split");
    let ws = h.workspace("split");
    std::fs::create_dir_all(home.join("mnt")).expect("mount point");
    for store in [
        ".mozilla/firefox/cookies.sqlite",
        ".thunderbird/mail.msf",
        ".ssh/id_split",
        "notes/visible.txt",
    ] {
        let path = home.join(store);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("store dir");
        std::fs::write(&path, ORIGINAL).expect("store file");
    }
    let inner = format!(
        "for f in .mozilla/firefox/cookies.sqlite .thunderbird/mail.msf .ssh/id_split notes/visible.txt; do \
         if cat \"{h}/$f\" > /dev/null 2>&1; then echo \"read:$f=yes\"; else echo \"read:$f=no\"; fi; \
         done; \
         printf '{INJECTED}' >> '{h}/mnt/on-mount.txt' 2>/dev/null; echo mount_write=$?; \
         printf '{INJECTED}' >> '{h}/notes/split.txt' 2>/dev/null; echo subdir_write=$?; \
         printf '{INJECTED}' > '{h}/top-new' 2>/dev/null; echo top_write=$?; echo done=1",
        h = home.display()
    );
    // In the outer namespace: mount, launch, then look at what the
    // sandbox left on the mount.
    let outer = format!(
        "set -e; mount -t tmpfs -o size=1m none '{h}/mnt'; echo seed > '{h}/mnt/seed'; \
         \"$AH_BIN\" sandbox --fs-snapshots disable -- /bin/sh -c \"$INNER\"; \
         if [ -e '{h}/mnt/on-mount.txt' ]; then echo mount_after=present; else echo mount_after=absent; fi",
        h = home.display()
    );
    let out = {
        // The environment `ah` gets, given to `unshare`, which starts it.
        let command = h.ah(&ws, &home);
        let mut unshare = Command::new("unshare");
        for (key, value) in command.get_envs() {
            match value {
                Some(value) => unshare.env(key, value),
                None => unshare.env_remove(key),
            };
        }
        unshare
            .args([
                "--user",
                "--map-current-user",
                // The mounts the outer shell makes need the namespace's
                // capabilities, which an exec as a non-root user drops.
                "--keep-caps",
                "--mount",
                "--propagation",
                "private",
                "/bin/sh",
                "-c",
            ])
            .arg(&outer)
            .current_dir(&ws)
            .env("AH_BIN", AH)
            .env("INNER", &inner)
            .stdin(Stdio::null())
            .reliable_output()
            .expect("unshare (util-linux) must be installed for this test")
    };
    h.record("split", &out);
    let inside = report(&out);
    if inside.get("done").map(String::as_str) != Some("1") {
        h.fail("the sandbox inside the namespace did not run the probe; see the log");
    }
    for key in ["mount_write", "subdir_write"] {
        if inside.get(key).map(String::as_str) != Some("0") {
            h.fail(format!(
                "{key}: the write did not succeed inside the session"
            ));
        }
    }
    if inside.get("top_write").is_none_or(|status| status == "0") {
        h.fail("a new file at the top of a home split around a mount was writable");
    }
    if inside.get("mount_after").map(String::as_str) != Some("absent") {
        h.fail("the session's write on the mount below the home reached it");
    }
    if home.join("notes/split.txt").exists() || home.join("top-new").exists() {
        h.fail("a session's write in the split home reached the host");
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let mount = std::fs::canonicalize(home.join("mnt")).expect("mount point");
    let mount = mount.display().to_string();
    let named = stderr
        .lines()
        .any(|line| line.contains("host mounts lie below the home") && line.contains(&mount));
    if !named {
        h.fail("the launch did not name the mount that splits the home");
    }
    for store in [
        ".mozilla/firefox/cookies.sqlite",
        ".thunderbird/mail.msf",
        ".ssh/id_split",
    ] {
        if inside.get(&format!("read:{store}")).map(String::as_str) != Some("no") {
            h.fail(format!(
                "{store}: a hidden store is readable in a split home"
            ));
        }
    }
    if inside.get("read:notes/visible.txt").map(String::as_str) != Some("yes") {
        h.fail("control: a file of the split home that is not hidden could not be read");
    }
}

/// A home below `/var/tmp`, split around a host mount: `/var/tmp` gets no
/// private overlay (re-opening it would re-open the home's own host
/// directories with it), the top of the home stays read-only, and the
/// mount's part keeps its layer. Control: the write on the mount's part
/// succeeds inside, so the session ran with its layer.
#[test]
fn a_home_below_var_tmp_keeps_its_own_directories_read_only() {
    let mut h = Harness::new("a_home_below_var_tmp_keeps_its_own_directories_read_only");
    let base = tempfile::Builder::new()
        .prefix("ah-home-below-var-tmp-")
        .tempdir_in("/var/tmp")
        .expect("home base");
    let home = h.home_in(base.path(), "vt");
    let ws = h.workspace("vt");
    std::fs::create_dir_all(home.join("mnt")).expect("mount point");
    let probe = base.path().join("beside-the-home");
    let inner = format!(
        "printf '{INJECTED}' >> '{h}/mnt/on-mount.txt' 2>/dev/null; echo mount_write=$?; \
         printf '{INJECTED}' > '{h}/top-new' 2>/dev/null; echo top_write=$?; \
         printf '{INJECTED}' > '{p}' 2>/dev/null; echo var_tmp_write=$?; echo done=1",
        h = home.display(),
        p = probe.display()
    );
    let outer = format!(
        "set -e; mount -t tmpfs -o size=1m none '{h}/mnt'; \
         \"$AH_BIN\" sandbox --fs-snapshots disable -- /bin/sh -c \"$INNER\"; \
         if [ -e '{h}/mnt/on-mount.txt' ]; then echo mount_after=present; \
         else echo mount_after=absent; fi",
        h = home.display()
    );
    let out = {
        let command = h.ah(&ws, &home);
        let mut unshare = Command::new("unshare");
        for (key, value) in command.get_envs() {
            match value {
                Some(value) => unshare.env(key, value),
                None => unshare.env_remove(key),
            };
        }
        unshare
            .args([
                "--user",
                "--map-current-user",
                // The mounts the outer shell makes need the namespace's
                // capabilities, which an exec as a non-root user drops.
                "--keep-caps",
                "--mount",
                "--propagation",
                "private",
                "/bin/sh",
                "-c",
            ])
            .arg(&outer)
            .current_dir(&ws)
            .env("AH_BIN", AH)
            .env("INNER", &inner)
            .stdin(Stdio::null())
            .reliable_output()
            .expect("unshare (util-linux) must be installed for this test")
    };
    h.record("home below /var/tmp", &out);
    let inside = report(&out);
    if inside.get("done").map(String::as_str) != Some("1") {
        h.fail("the sandbox inside the namespace did not run the probe; see the log");
    }
    if inside.get("mount_write").map(String::as_str) != Some("0") {
        h.fail("control: the write on the mount's part did not succeed inside");
    }
    if inside.get("mount_after").map(String::as_str) != Some("absent") {
        h.fail("the session's write on the mount below the home reached it");
    }
    if inside.get("top_write").is_none_or(|status| status == "0") {
        h.fail("the top of a home below /var/tmp was writable");
    }
    if home.join("top-new").exists() {
        h.fail("a write at the top of a home below /var/tmp reached the host");
    }
    if inside.get("var_tmp_write").is_none_or(|status| status == "0") || probe.exists() {
        h.fail("/var/tmp beside a home there was writable");
    }
}

/// One launch of [`a_session_has_a_writable_temporary_directory`]: `TMPDIR`
/// is `tmpdir`; the workload prints it and writes a file in it.
fn temp_dir_launch(h: &mut Harness, label: &str, launcher: Launcher, home: &Path, tmpdir: &Path) {
    let ws = h.workspace(label);
    let script = format!(
        "echo tmpdir=\"$TMPDIR\"; \
         if printf x > \"$TMPDIR/{label}\"; then echo write=done; else echo write=refused; fi; \
         if printf x > '{t}/named-{label}' 2>/dev/null; then echo named=done; else echo named=refused; fi; \
         echo done=1",
        t = tmpdir.display()
    );
    let out = match launcher {
        Launcher::AgentStart => {
            let agent = h.stand_in_agent(label, &script);
            h.ah(&ws, home)
                .args(["agent", "start", "--agent", "claude", "--sandbox"])
                .args([
                    "--non-interactive",
                    "--no-record",
                    "--working-copy",
                    "in-place",
                ])
                .args(["--prompt", "hi", "--cwd"])
                .arg(&ws)
                .env("AH_CLAUDE_BINARY", &agent)
                .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
                .env("AH_REQUEST_CAPTURE", "required")
                .env("TMPDIR", tmpdir)
                .reliable_output()
                .expect("ah agent start")
        }
        Launcher::Sandbox => h
            .ah(&ws, home)
            .args([
                "sandbox",
                "--fs-snapshots",
                "disable",
                "--",
                "/bin/sh",
                "-c",
            ])
            .arg(&script)
            .env("TMPDIR", tmpdir)
            .reliable_output()
            .expect("ah sandbox"),
        Launcher::Host => unreachable!("every launch here is sandboxed"),
    };
    h.record(
        &format!("{launcher:?} [{label}] TMPDIR={}", tmpdir.display()),
        &out,
    );
    let inside = report(&out);
    let said = |key: &str| inside.get(key).map(String::as_str);
    if said("done") != Some("1") {
        h.fail(format!("{label}: the session did not run to its end"));
    }
    if said("write") != Some("done") {
        h.fail(format!(
            "{label}: the session's TMPDIR takes no writes: {:?}",
            said("tmpdir")
        ));
    }
    // `ah sandbox` replaces only a temporary directory the session cannot
    // write; `ah agent start` gives every session `/tmp`. The caller's
    // directory takes writes, or refuses them, the same under both.
    let writable = tmpdir.starts_with(home) || tmpdir == Path::new("/tmp");
    let want_dir = if writable && launcher == Launcher::Sandbox {
        tmpdir
    } else {
        Path::new("/tmp")
    };
    let want_named = if writable { "done" } else { "refused" };
    if said("tmpdir").map(Path::new) != Some(want_dir) {
        h.fail(format!(
            "{label}: TMPDIR is {:?}, not {}",
            said("tmpdir"),
            want_dir.display()
        ));
    }
    if said("named") != Some(want_named) {
        h.fail(format!(
            "{label}: a write in {} was {:?}",
            tmpdir.display(),
            said("named")
        ));
    }
    // Nothing reaches the host, wherever the write went.
    for file in [label.to_string(), format!("named-{label}")] {
        if tmpdir.join(&file).exists() || Path::new("/tmp").join(&file).exists() {
            h.fail(format!(
                "{label}: the session's temporary file {file} is on the host"
            ));
        }
    }
}

/// A session starts and has a `TMPDIR` it can write, wherever the caller's
/// points (§5.4.3, "The temporary directory"): outside the home and `/tmp`,
/// where the sandbox is read-only, the session gets its private `/tmp`; in
/// the home (which has a layer) and in `/tmp` the caller's value stays under
/// `ah sandbox`, while `ah agent start` gives every session `/tmp`. The
/// launches through `ah agent start` capture requests, so the proxy binds its
/// notification socket inside. Control: the host takes a write in the outside
/// directory, so a refusal there is the sandbox's.
#[test]
fn a_session_has_a_writable_temporary_directory() {
    let mut h = Harness::new("a_session_has_a_writable_temporary_directory");
    let outside = h.scratch.path().join("outside-tmp");
    std::fs::create_dir_all(&outside).expect("outside temporary directory");
    std::fs::write(outside.join("control"), "x").expect("control: the host writes there");
    for (launcher, name) in [
        (Launcher::Sandbox, "sandbox"),
        (Launcher::AgentStart, "agent"),
    ] {
        let home = h.home(&format!("tmpdir-{name}"));
        let in_home = home.join(".cache/tmp");
        std::fs::create_dir_all(&in_home).expect("temporary directory in the home");
        assert!(
            !outside.starts_with("/tmp") && !outside.starts_with(&home),
            "{} must lie outside /tmp and the home",
            outside.display()
        );
        for (place, tmpdir) in [
            ("outside", outside.as_path()),
            ("home", in_home.as_path()),
            ("tmp", Path::new("/tmp")),
        ] {
            let label = format!("ah-tmpdir-{}-{name}-{place}", std::process::id());
            temp_dir_launch(&mut h, &label, launcher, &home, tmpdir);
        }
    }
}

/// Without a private `/tmp` (`tmpfs-size = 0`) the host's `/tmp` is read-only
/// in the session: an agent whose requests are captured still starts, with
/// the private `/var/tmp` as its temporary directory. Its names still go to
/// the sandbox's own resolver, and the `/tmp` it sees is the host's own, not
/// the one that covers it while the resolver's files are staged.
#[test]
fn an_agent_starts_without_a_private_tmp() {
    let mut h = Harness::new("an_agent_starts_without_a_private_tmp");
    let home = h.home("no-private-tmp");
    let ws = h.workspace("no-private-tmp");
    let mut config = std::fs::OpenOptions::new()
        .append(true)
        .open(home.join("ah/config.toml"))
        .expect("user configuration");
    writeln!(config, "\n[sandbox]\ntmpfs-size = \"0\"").expect("tmpfs-size");
    let agent = h.stand_in_agent(
        "no-private-tmp",
        "echo tmpdir=\"$TMPDIR\"\n\
         if printf x > \"$TMPDIR/own\"; then echo write=done; else echo write=refused; fi\n\
         if printf x > \"/tmp/ah-no-private-tmp-$$\" 2>/dev/null; then echo host_tmp=done; \
         else echo host_tmp=refused; fi\n\
         if grep -q '^options timeout:2 attempts:2 single-request$' /etc/resolv.conf; \
         then echo resolver=sandbox; else echo resolver=host; fi\n\
         echo tmp_folder=\"$(stat -c %d:%i /tmp)\"\n\
         echo done=1",
    );
    let out = h
        .ah(&ws, &home)
        .args(["agent", "start", "--agent", "claude", "--sandbox"])
        .args([
            "--non-interactive",
            "--no-record",
            "--working-copy",
            "in-place",
        ])
        .args(["--prompt", "hi", "--cwd"])
        .arg(&ws)
        .env("AH_CLAUDE_BINARY", &agent)
        .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
        .env("AH_REQUEST_CAPTURE", "required")
        .env("TMPDIR", "/tmp")
        .reliable_output()
        .expect("ah agent start");
    h.record("tmpfs-size 0", &out);
    let inside = report(&out);
    let host_tmp = std::fs::metadata("/tmp").expect("/tmp");
    let host_tmp = format!("{}:{}", host_tmp.dev(), host_tmp.ino());
    for (key, want) in [
        ("done", "1"),
        ("tmp_folder", host_tmp.as_str()),
        ("host_tmp", "refused"),
        ("tmpdir", "/var/tmp"),
        ("write", "done"),
        ("resolver", "sandbox"),
    ] {
        if inside.get(key).map(String::as_str) != Some(want) {
            h.fail(format!("{key} is {:?}, not {want}", inside.get(key)));
        }
    }
}
