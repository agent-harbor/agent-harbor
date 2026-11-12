// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The production shim, loaded into real processes, as the live Anti-Halting
//! Monitor (Agent Notification Channel M10) depends on it:
//!
//! * every message names the process it is about in its `command_id`
//!   (`ah_command_trace_proto::command_id_for_pid`) — a `CommandEnd` carries
//!   no pid, so without that id nothing can tell which command ended, and
//!   concurrent commands could not each be monitored;
//! * a traced process can run Apple's `arm64e` command-line tools that cannot
//!   load the `arm64` shim — those the kernel runs with pointer
//!   authentication enabled (`env`, `ls`, `git`): dyld kills a process whose
//!   inserted library it cannot load, so propagation must withhold the shim
//!   from those images (`exec_image_compat`) rather than abort them — while
//!   the system shells, which run with it disabled, keep it.
//!
//! The traced program is the development shell's `bash` from `PATH`. (With
//! System Integrity Protection disabled, `/bin/bash` and `/bin/zsh` load the
//! `arm64` shim too; with it enabled, dyld ignores `DYLD_*` for every Apple
//! platform binary, so a SIP-enabled Mac traces no system shell.)
//!
//! @tag anti-halting
//! @tag command-trace
//! @tag integration

#![cfg(unix)]

use std::path::PathBuf;

use ah_command_trace_e2e_tests::find_shim_path;
use ah_command_trace_proto::{Request, command_id_for_pid};
use ah_command_trace_server::test_utils::TestServer;
use ah_test_process_tree::ProcessTree;
use tempfile::TempDir;
use tokio::time::{Duration, sleep};

/// A `bash` from `PATH` the shim can load into.
fn loadable_bash() -> PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|dir| dir.join("bash"))
        .find(|candidate| {
            candidate.is_file()
                && !(cfg!(target_os = "macos")
                    && ["/bin", "/usr/bin", "/sbin", "/usr/sbin"]
                        .iter()
                        .any(|protected| candidate.starts_with(protected)))
        })
        .unwrap_or_else(|| {
            panic!("no bash the shim can be injected into is on PATH; run in the dev shell")
        })
}

/// Run `script` in a shimmed `bash -c`, returning its output and what the
/// shim sent. The shell is a root of a process tree that is torn down when
/// this returns, panics or is cancelled (a test's `timeout`), so nothing the
/// shell started outlives the test.
async fn traced(script: &str) -> (std::process::Output, Vec<Request>) {
    let tmp = TempDir::new().expect("tmpdir");
    // After `tmp`, so it is dropped first: the processes are torn down before
    // their directory is removed.
    let mut tree = ProcessTree::new("shim_process_identity");
    let socket_path = tmp.path().join("trace.sock");
    let server = TestServer::new(&socket_path);
    let requests = server.clone();
    let server_task = tokio::spawn(async move { server.run().await });
    sleep(Duration::from_millis(75)).await;

    // Not `inject_shim_and_run`: the development shell exports
    // `AH_SANDBOX_TOOLS_DIR`, under which propagation rewrites `/usr/bin`
    // tools to Nix-built (arm64) copies — a recorded agent's environment has
    // no such directory, and the system tools are what it runs.
    let mut command = tokio::process::Command::new(loadable_bash());
    command
        .args(["-c", script])
        .env("DYLD_INSERT_LIBRARIES", find_shim_path())
        .env("LD_PRELOAD", find_shim_path())
        .env("AH_CMDTRACE_SOCKET", &socket_path)
        .env("AH_CMDTRACE_LOG", "0")
        .env_remove("AH_SANDBOX_TOOLS_DIR")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    tree.tag(command.as_std_mut());
    let shell = command.spawn().expect("run the traced shell");
    if let Some(pid) = shell.id() {
        tree.adopt(pid);
    }
    let output = shell.wait_with_output().await.expect("run the traced shell");
    sleep(Duration::from_millis(200)).await;
    let requests = requests.get_requests().await;
    server_task.abort();
    (output, requests)
}

/// The shim names each process in its `command_id`: every start is named by
/// its process, the output a child writes by that child, and the shell's end
/// (reported by its exit hook, with its exit code) by the shell.
#[tokio::test]
async fn real_shim_names_each_process_in_its_command_id() {
    let helper = env!("CARGO_BIN_EXE_test_helper");
    let (output, requests) = traced(&format!(
        "'{helper}' write_stdout AH-PROCESS-MARKER; sleep 0.1; exit 3"
    ))
    .await;
    // The shell is the traced process this test started.
    let shell = requests.iter().find_map(|request| match request {
        Request::CommandStart(start) if start.ppid == std::process::id() => Some(start.pid),
        _ => None,
    });
    let Some(shell) = shell else {
        panic!("the traced shell reported its start: {requests:#?}");
    };
    assert_eq!(output.status.code(), Some(3), "{output:?}");

    for request in &requests {
        if let Request::CommandStart(start) = request {
            assert_eq!(
                start.command_id,
                command_id_for_pid(start.pid),
                "a start is named by its process: {start:?}"
            );
        }
    }
    let writer = requests.iter().find_map(|request| match request {
        Request::CommandStart(start)
            if String::from_utf8_lossy(&start.executable).ends_with("test_helper") =>
        {
            Some(start.pid)
        }
        _ => None,
    });
    let chunk = requests.iter().find_map(|request| match request {
        Request::CommandChunk(chunk)
            if String::from_utf8_lossy(&chunk.data).contains("AH-PROCESS-MARKER") =>
        {
            Some(chunk.command_id)
        }
        _ => None,
    });
    assert!(writer.is_some_and(|pid| pid != shell), "{requests:#?}");
    assert_eq!(
        chunk,
        writer.map(command_id_for_pid),
        "output is named by the process that wrote it: {requests:#?}"
    );
    let ends: Vec<_> = requests
        .iter()
        .filter_map(|request| match request {
            Request::CommandEnd(end) if end.command_id == command_id_for_pid(shell) => {
                Some(end.exit_code)
            }
            _ => None,
        })
        .collect();
    assert!(
        ends.contains(&3),
        "the shell's end names it, with its exit code: {requests:#?}"
    );
    let child = requests.iter().find_map(|request| match request {
        Request::CommandStart(start)
            if start.pid != shell && start.args.iter().any(|arg| arg.as_slice() == b"0.1") =>
        {
            Some((start.pid, start.command_id))
        }
        _ => None,
    });
    assert!(
        matches!(child, Some((pid, id)) if id == command_id_for_pid(pid)),
        "a child is named by its own pid: {child:?} in {requests:#?}"
    );
}

/// A traced process runs Apple's `arm64e` tools — `/usr/bin/env`, `/bin/ls`,
/// `/usr/bin/git` — instead of having them killed by dyld for the `arm64`
/// shim propagated into them, and the shell itself stays traced.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[tokio::test]
async fn traced_processes_can_run_arm64e_system_tools() {
    let (output, requests) = traced(
        "/usr/bin/env true && /bin/ls / >/dev/null && /usr/bin/git --version >/dev/null && \
         echo AH-ARM64E-MARKER",
    )
    .await;
    assert!(
        output.status.success(),
        "the system tools ran (an aborted one exits 134): {output:?}"
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("AH-ARM64E-MARKER"),
        "{output:?}"
    );
    assert!(
        requests.iter().any(|request| matches!(request, Request::CommandStart(_))),
        "the shell is still traced: {requests:#?}"
    );
}

/// A traced shell runs an Apple `arm64e` tool hundreds of times — each in a
/// child it forks, where the propagation hooks judge the tool — and finishes:
/// the judgement's suspended probe never blocks the child (its kill is
/// re-sent and its reaping bounded), and the observation is shared with the
/// shell and its later children, so the tool is observed once rather than in
/// every child (a lost kill in any of those probes used to park the child in
/// `waitpid` for good).
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[tokio::test]
async fn a_traced_shell_runs_an_arm64e_tool_hundreds_of_times() {
    let started = std::time::Instant::now();
    let (output, _requests) = tokio::time::timeout(
        Duration::from_secs(120),
        traced(
            "i=0; while [ $i -lt 400 ]; do /bin/date >/dev/null || exit 1; i=$((i+1)); done; \
             echo AH-LOOP-DONE",
        ),
    )
    .await
    .expect("the traced loop finished (no exec was left waiting on a probe)");
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("AH-LOOP-DONE"),
        "{output:?}"
    );
    eprintln!("400 traced execs of /bin/date took {:?}", started.elapsed());
}

/// A `#!/usr/bin/env NAME` script — how npm installs every Node.js tool, the
/// coding agents among them — run by a traced shell is traced: the
/// propagation hooks run it through `NAME` directly (as `env` would), because
/// `/usr/bin/env` cannot take the shim and would otherwise leave the script
/// and everything it starts untraced.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[tokio::test]
async fn an_env_shebang_script_run_by_a_traced_process_is_traced() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = TempDir::new().expect("tmpdir");
    let script = dir.path().join("agent-cli");
    std::fs::write(
        &script,
        "#!/usr/bin/env bash\necho \"AH-ENV-SCRIPT pid=$$\"\n",
    )
    .expect("write the script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let script_text = script.to_string_lossy().into_owned();
    // `bash` from the development shell's PATH comes first: an image that
    // loads the shim.
    let (output, requests) = traced(&format!("'{script_text}'; exit $?")).await;
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let pid: u32 = stdout
        .split("pid=")
        .nth(1)
        .and_then(|rest| rest.trim().parse().ok())
        .unwrap_or_else(|| panic!("the script ran: {output:?}"));
    let interpreter = requests.iter().find_map(|request| match request {
        Request::CommandStart(start) if start.pid == pid => {
            let args: Vec<String> =
                start.args.iter().map(|arg| String::from_utf8_lossy(arg).into_owned()).collect();
            (String::from_utf8_lossy(&start.executable).ends_with("/bash")
                && args == ["bash", script_text.as_str()])
            .then_some(args)
        }
        _ => None,
    });
    assert!(
        interpreter.is_some(),
        "the script's interpreter (bash, given [bash, script] as env would) reported itself \
         from the shim: {requests:#?}"
    );
}

/// `#!/usr/bin/env` scripts run by a traced process and by an untraced one,
/// compared: the propagation hooks run such a script through its interpreter
/// only when that is exactly what `env` would run, and otherwise leave the
/// exec alone — so apart from the shim reaching the interpreter, a traced
/// run behaves as an untraced one, failures included.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod env_scripts {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    use std::path::{Path, PathBuf};
    use std::process::Output;

    use ah_command_trace_e2e_tests::find_shim_path;
    use ah_test_process_tree::ProcessTree;
    use tempfile::TempDir;

    /// A directory of scripts whose interpreter `ah-showargs` (in `bin/`, the
    /// test helper under that name) prints the argument vector it received
    /// and whether the shim reached it.
    struct Scripts {
        dir: TempDir,
    }

    impl Scripts {
        fn new() -> Self {
            let dir = TempDir::new().expect("tmpdir");
            std::fs::create_dir(dir.path().join("bin")).expect("bin");
            std::os::unix::fs::symlink(
                env!("CARGO_BIN_EXE_test_helper"),
                dir.path().join("bin/ah-showargs"),
            )
            .expect("link the interpreter");
            Self { dir }
        }

        fn path(&self) -> &Path {
            self.dir.path()
        }

        /// The search path the scripts run with: `bin/` first.
        fn search_path(&self) -> String {
            format!(
                "{}:{}",
                self.path().join("bin").display(),
                std::env::var("PATH").unwrap_or_default()
            )
        }

        /// Write `name` with `content` and `mode` (in the caller's own
        /// group, so a set-group-ID bit is kept).
        fn script(&self, name: &str, content: &[u8], mode: u32) -> PathBuf {
            let path = self.path().join(name);
            std::fs::write(&path, content).expect("write the script");
            // SAFETY: plain getter.
            std::os::unix::fs::chown(&path, None, Some(unsafe { libc::getegid() })).expect("chgrp");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
            assert_eq!(
                std::fs::metadata(&path).expect("stat").mode() & 0o7777,
                mode,
                "{name}'s mode"
            );
            path
        }
    }

    /// Run `program args…` in `cwd` with `search_path`, with the shim
    /// (`traced`) or without, as a root of a process tree that is torn down
    /// when it returns.
    fn run(program: &Path, args: &[&str], cwd: &Path, search_path: &str, traced: bool) -> Output {
        let mut command = std::process::Command::new(program);
        command
            .args(args)
            .current_dir(cwd)
            .env("PATH", search_path)
            .env_remove("DYLD_INSERT_LIBRARIES")
            .env_remove("LD_PRELOAD")
            .env_remove("AH_CMDTRACE_SOCKET")
            .env_remove("AH_SANDBOX_TOOLS_DIR")
            .env("AH_CMDTRACE_LOG", "0")
            .env("STACKABLE_HOOKS_LOG", "0");
        if traced {
            // No trace server: the shim runs without one, which leaves the
            // propagation hooks — what is compared here — as they are.
            command
                .env("DYLD_INSERT_LIBRARIES", find_shim_path())
                .env("AH_CMDTRACE_SOCKET", cwd.join("no-server.sock"));
        }
        ProcessTree::new("env_scripts").output(&mut command).expect("run")
    }

    fn text(output: &Output) -> String {
        format!(
            "status={:?}\nstdout={}\nstderr={}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    }

    /// Run the shell snippet `script` with a shim-loading `bash`, traced and
    /// untraced, returning both outputs' text (stdout, stderr, status).
    fn shell(scripts: &Scripts, script: &str) -> (String, String) {
        let bash = super::loadable_bash();
        let search = scripts.search_path();
        let traced = run(&bash, &["-c", script], scripts.path(), &search, true);
        let untraced = run(&bash, &["-c", script], scripts.path(), &search, false);
        (text(&traced), text(&untraced))
    }

    /// A script `env` runs: traced, its interpreter gets the shim and exactly
    /// the argument vector `env` gives it (`argv[0]` the name in the `#!`
    /// line, then the script as executed, then its arguments).
    #[test]
    fn an_env_script_runs_through_its_interpreter_exactly_as_env_runs_it() {
        let scripts = Scripts::new();
        scripts.script("plain", b"#!/usr/bin/env ah-showargs\n", 0o755);
        // The kernel's 512-byte `#!` limit: an end of line at index 511 is
        // read.
        let mut boundary = b"#!/usr/bin/env ah-showargs".to_vec();
        boundary.resize(511, b' ');
        boundary.extend_from_slice(b"\nbody\n");
        scripts.script("boundary", &boundary, 0o755);
        for run in ["./plain one 'two words'", "./boundary x"] {
            let (traced, untraced) = shell(&scripts, run);
            assert!(
                traced.contains("traced=yes"),
                "{run}: the shim reached the interpreter: {traced}"
            );
            assert!(untraced.contains("traced=no"), "{run}: {untraced}");
            assert_eq!(
                traced.replace("traced=yes", "traced=?"),
                untraced.replace("traced=no", "traced=?"),
                "{run}: the same argument vector, output and status"
            );
        }
        let (traced, _) = shell(&scripts, "./plain one 'two words'");
        assert!(
            traced.contains("argc=4 [ah-showargs] [./plain] [one] [two words]"),
            "argv[0] is the name in the #! line: {traced}"
        );
    }

    /// Scripts the kernel or `env` would not run as the interpreter: left as
    /// they are, and so failing — or not — exactly as untraced: a script
    /// without an execute bit (Permission denied), one whose `#!` line has a
    /// `\r` (`env` looks up `NAME\r`: it fails when there is none, and runs
    /// it — untraced — when there is), one whose `#!` line is longer than the
    /// kernel reads (`ENOEXEC`: the shell runs it itself).
    #[test]
    fn scripts_env_would_not_run_fail_as_they_do_untraced() {
        let scripts = Scripts::new();
        scripts.script("noexec", b"#!/usr/bin/env ah-showargs\n", 0o644);
        // `env` looks up `NAME\r` for a CRLF script: here one exists, which
        // untraced `env` runs (without the shim) — and so must a traced run.
        std::os::unix::fs::symlink(
            env!("CARGO_BIN_EXE_test_helper"),
            scripts.path().join("bin/ah-showargs\r"),
        )
        .expect("link the CR interpreter");
        scripts.script(
            "crlf",
            b"#!/usr/bin/env ah-showargs\r\necho crlf-body\r\n",
            0o755,
        );
        scripts.script("crlf-missing", b"#!/usr/bin/env ah-nothing\r\n", 0o755);
        let mut oversize = b"#!/usr/bin/env ah-showargs".to_vec();
        oversize.resize(512, b' ');
        oversize.extend_from_slice(b"\necho oversize-fallback\n");
        scripts.script("oversize", &oversize, 0o755);
        for (run, expected) in [
            ("./noexec x", "Permission denied"),
            ("./crlf x", "[./crlf] [x] traced=no"),
            ("./crlf-missing x", "No such file or directory"),
            ("./oversize x", "oversize-fallback"),
        ] {
            let (traced, untraced) = shell(&scripts, run);
            assert!(untraced.contains(expected), "{run}: untraced: {untraced}");
            assert_eq!(traced, untraced, "{run}: traced as untraced");
            assert!(
                !traced.contains("traced=yes"),
                "{run}: no interpreter got the shim"
            );
        }
    }

    /// A set-user-ID script is not run through its interpreter (with
    /// `kern.sugid_scripts` the kernel would run it with changed
    /// credentials): it runs as it does untraced, `env` withheld from.
    #[test]
    fn a_setuid_script_is_left_as_it_is() {
        let scripts = Scripts::new();
        scripts.script("setuid", b"#!/usr/bin/env ah-showargs\n", 0o4755);
        let (traced, untraced) = shell(&scripts, "./setuid x");
        assert!(
            untraced.contains("argc=3 [ah-showargs] [./setuid] [x] traced=no"),
            "{untraced}"
        );
        assert_eq!(
            traced, untraced,
            "traced as untraced, the interpreter without the shim"
        );
    }

    /// `execvp` and `posix_spawnp` find a script as they do untraced: a
    /// non-executable script of the same name earlier in `PATH` is passed
    /// over, and the executable one runs (through its interpreter, traced).
    #[test]
    fn path_searches_find_the_script_they_find_untraced() {
        let scripts = Scripts::new();
        for dir in ["early", "late"] {
            std::fs::create_dir(scripts.path().join(dir)).expect("dir");
        }
        scripts.script("early/tool", b"#!/usr/bin/env ah-showargs\n", 0o644);
        scripts.script("late/tool", b"#!/usr/bin/env ah-showargs\n", 0o755);
        let search = format!(
            "{}:{}:{}",
            scripts.path().join("early").display(),
            scripts.path().join("late").display(),
            scripts.search_path()
        );
        let python = super::tool_outside_system_dirs("python3");
        for call in [
            "import os, sys; sys.stdout.flush(); os.execvp('tool', ['tool', 'x'])",
            "import os; pid = os.posix_spawnp('tool', ['tool', 'x'], os.environ); os.waitpid(pid, 0)",
        ] {
            let traced = text(&run(&python, &["-c", call], scripts.path(), &search, true));
            let untraced = text(&run(&python, &["-c", call], scripts.path(), &search, false));
            let late = scripts.path().join("late/tool");
            assert!(
                untraced.contains(&format!("[ah-showargs] [{}] [x] traced=no", late.display())),
                "{call}: untraced: {untraced}"
            );
            assert!(traced.contains("traced=yes"), "{call}: traced: {traced}");
            assert_eq!(
                traced.replace("traced=yes", "traced=?"),
                untraced.replace("traced=no", "traced=?"),
                "{call}: the same script, argument vector and status"
            );
        }
    }

    /// A disk image's APFS volume mounted `noexec` (by the calling user, no
    /// privileges needed: `hdiutil attach -nomount`, then `mount -t apfs -o
    /// noexec`), unmounted and detached on drop.
    struct NoexecVolume {
        mount_point: PathBuf,
        image_device: String,
    }

    impl NoexecVolume {
        fn mount(under: &Path) -> Self {
            use ah_process_output::ReliableOutput;
            let image = under.join("noexec.dmg");
            let mount_point = under.join("noexec-volume");
            std::fs::create_dir(&mount_point).expect("mount point");
            let create = std::process::Command::new("/usr/bin/hdiutil")
                .args(["create", "-quiet", "-size", "8m", "-fs", "APFS"])
                .args(["-volname", "ah-noexec", "-ov"])
                .arg(&image)
                .reliable_output()
                .expect("run hdiutil create");
            assert!(create.status.success(), "hdiutil create: {create:?}");
            let attach = std::process::Command::new("/usr/bin/hdiutil")
                .args(["attach", "-nomount", "-nobrowse", "-noverify"])
                .arg(&image)
                .reliable_output()
                .expect("run hdiutil attach");
            assert!(attach.status.success(), "hdiutil attach: {attach:?}");
            let listing = String::from_utf8_lossy(&attach.stdout).into_owned();
            let devices: Vec<&str> = listing
                .lines()
                .filter_map(|line| line.split_whitespace().next())
                .filter(|device| device.starts_with("/dev/disk"))
                .collect();
            // The image's own disk (detached on drop), and the APFS volume
            // of the container synthesized from it (the last one listed).
            let (Some(image_device), Some(volume)) = (devices.first(), devices.last()) else {
                panic!("no devices attached: {listing}");
            };
            let volume_mount = Self {
                mount_point: mount_point.clone(),
                image_device: (*image_device).to_string(),
            };
            let mount = std::process::Command::new("/sbin/mount")
                .args(["-t", "apfs", "-o", "noexec,nobrowse", volume])
                .arg(&mount_point)
                .reliable_output()
                .expect("run mount");
            assert!(
                mount.status.success(),
                "mount {volume} noexec: {mount:?} ({listing})"
            );
            volume_mount
        }

        fn path(&self) -> &Path {
            &self.mount_point
        }
    }

    impl Drop for NoexecVolume {
        fn drop(&mut self) {
            let _ = std::process::Command::new("/sbin/umount").arg(&self.mount_point).status();
            let _ = std::process::Command::new("/usr/bin/hdiutil")
                .args(["detach", "-quiet", "-force", &self.image_device])
                .status();
        }
    }

    /// A script on a file system mounted `noexec` is one the kernel refuses
    /// to run: it is left as it is, and fails — `/usr/bin/env: bad
    /// interpreter: Permission denied` — exactly as it does untraced, its
    /// interpreter never started.
    #[test]
    fn a_script_on_a_noexec_file_system_fails_as_it_does_untraced() {
        let scripts = Scripts::new();
        let volume = NoexecVolume::mount(scripts.path());
        let script = volume.path().join("tool");
        std::fs::write(&script, b"#!/usr/bin/env ah-showargs\n").expect("write the script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let run = format!("'{}' x", script.display());
        let (traced, untraced) = shell(&scripts, &run);
        assert!(
            untraced.contains("Permission denied") && !untraced.contains("argc="),
            "untraced, the kernel refuses the script: {untraced}"
        );
        assert_eq!(traced, untraced, "traced as untraced");
        assert!(
            !traced.contains("traced=yes"),
            "no interpreter got the shim: {traced}"
        );
        drop(volume);
    }
}

/// The first `name` on `PATH` outside the system directories (the
/// development shell's build, which loads the shim).
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn tool_outside_system_dirs(name: &str) -> PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| {
            candidate.is_file()
                && ![
                    "/bin",
                    "/usr/bin",
                    "/sbin",
                    "/usr/sbin",
                    "/System",
                    "/Library",
                    "/Applications",
                ]
                .iter()
                .any(|system| candidate.starts_with(system))
        })
        .unwrap_or_else(|| panic!("no {name} outside the system directories on PATH"))
}
