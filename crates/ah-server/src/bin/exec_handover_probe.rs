// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test helper of `tests/exec_handover.rs`: a minimal daemon built on
//! `ah_server::exec_handover`, the mechanism of the daemon's in-place
//! hand-over (`specs/Daemon-Hot-Upgrades.md` § "In-place hand-over (macOS)").
//!
//! `exec_handover_probe serve <dir>` runs the way the real daemon's image
//! does: [`startup`] first (adopting passed sockets, or running the previous
//! build after a failed hand-over), then a control socket (`<dir>/probe.sock`)
//! and a loopback TCP listener (port in `<dir>/port`), the PID file
//! (`<dir>/server.pid`), [`mark_ready`], and a loop that answers each
//! connection's line with `pong <pid> <start mode>` and execs in place when
//! signalled with a request. A connection whose line is `ahbin` is answered
//! with `ahbin ok <path>` when `$AH_BIN --version` (the program the daemon's
//! sessions run; its own executable when `AH_BIN` is unset) runs, else
//! `ahbin fail <path> <error>`. Before an exec it opens descriptors that are
//! deliberately inheritable, which the exec must not pass. Each image writes
//! `<dir>/report-<n>.json`: its pid, start mode and the descriptors it
//! inherited, listed before it opened any.
//!
//! With `AH_TEST_PROBE_TASK_MANAGER=both` the probe also serves the two
//! task-manager sockets of an `AH_HOME` daemon (`specs/Auto-Daemonization.md`
//! AD-AREQ10): `<dir>/tm.sock` (the transition path) and `<dir>/run/tm.sock`,
//! registered in that order as the daemon registers them. `<dir>/run/` stands
//! for the socket's private leaf directory: an image that binds `run/tm.sock`
//! afresh creates it owner-only first, and refuses one that is not a `0700`
//! directory of this user's: it then serves `<dir>/tm.sock` alone and writes
//! the reason to `<dir>/task-manager-problem`. Each answers a
//! connection at once with `pong <pid> <start mode>`, before reading
//! anything, so a client's probe (`task_manager_socket_answers`) sees it
//! accepted. Each image takes a passed task-manager socket only at the path
//! it is bound to, and binds afresh the one not passed.
//!
//! `AH_TEST_PROBE_PRE_MOVE_WHEN=<start mode>[,<start mode>…]` (`fresh`,
//! `exec-target`, `fallback`) makes the image started in those modes behave
//! as a build that
//! predates `run/`: it takes the FIRST passed task-manager socket by role
//! alone, as such a build's `take_listener(role)` did, and serves it as its
//! one task-manager socket, binding `<dir>/tm.sock` when none was passed. It
//! stands in for an older build, which the test cannot build; the role-only
//! take is the behaviour that matters across the exec.
//!
//! `exec_handover_probe --version` succeeds (the target check runs it).

#[cfg(unix)]
fn main() {
    probe::main();
}

#[cfg(not(unix))]
fn main() {}

#[cfg(unix)]
mod probe {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::os::fd::AsFd as _;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use ah_server::exec_handover::{self as eh, ListenerRole};

    static SIGNALLED: AtomicBool = AtomicBool::new(false);

    extern "C" fn on_signal(_: libc::c_int) {
        SIGNALLED.store(true, Ordering::SeqCst);
    }

    pub fn main() {
        let args: Vec<String> = std::env::args().collect();
        if args.get(1).map(String::as_str) == Some("--version") {
            let _ = writeln!(std::io::stdout(), "exec_handover_probe 1");
            return;
        }
        let Some(dir) = args.get(2).filter(|_| args.get(1).map(String::as_str) == Some("serve"))
        else {
            let _ = writeln!(
                std::io::stderr(),
                "usage: exec_handover_probe serve <dir> | --version"
            );
            std::process::exit(2);
        };
        let dir = PathBuf::from(dir);
        let pid_file = dir.join("server.pid");
        // First, before anything opens a descriptor.
        let report = eh::startup(&pid_file);
        write_report(&dir, &report);
        if let Err(error) = eh::test_fault_before_ready() {
            let _ = writeln!(std::io::stderr(), "probe: {error:#}");
            let failed = eh::fall_back_now(&format!("{error:#}"));
            let _ = writeln!(std::io::stderr(), "probe: fallback failed: {failed}");
            std::process::exit(1);
        }
        let socket_path = dir.join("probe.sock");
        let unix = match eh::take_listener(ListenerRole::Control, Some(&socket_path)) {
            Some(fd) => std::os::unix::net::UnixListener::from(fd),
            None => bind_fresh(&socket_path),
        };
        let tcp = match eh::take_listener(ListenerRole::Rest, None) {
            Some(fd) => std::net::TcpListener::from(fd),
            None => std::net::TcpListener::bind("127.0.0.1:0").expect("bind tcp"),
        };
        eh::register_listener(ListenerRole::Control, unix.as_fd()).expect("register unix");
        eh::register_listener(ListenerRole::Rest, tcp.as_fd()).expect("register tcp");
        unix.set_nonblocking(true).expect("nonblocking");
        tcp.set_nonblocking(true).expect("nonblocking");
        let task_managers = task_manager_listeners(&dir, report.mode);
        for listener in &task_managers {
            eh::register_listener(ListenerRole::TaskManager, listener.as_fd())
                .expect("register a task-manager socket");
            listener.set_nonblocking(true).expect("nonblocking");
        }
        write_served(&dir, &task_managers);
        let port = tcp.local_addr().expect("addr").port();
        std::fs::write(dir.join("port"), port.to_string()).expect("port file");
        let pid_contents = ah_server::pidfile::DaemonPidFile {
            pid: std::process::id(),
            version: "probe".into(),
            started_at: chrono::Utc::now().to_rfc3339(),
            control_sock: socket_path.clone(),
            rest: None,
            fleet: None,
            acp_sock: None,
            task_manager_sock: None,
            commit: None,
            log_file: None,
            database: None,
            build: None,
            ..Default::default()
        };
        ah_server::pidfile::write_pid_file_atomic(&pid_file, &pid_contents).expect("pid file");
        eh::mark_ready();
        // SAFETY: installs a handler that only stores to an atomic.
        unsafe {
            libc::signal(
                eh::EXEC_REQUEST_SIGNAL,
                on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t,
            );
        }
        let mode = format!("{:?}", report.mode);
        loop {
            serve_pending(&unix, &tcp, &mode);
            for listener in &task_managers {
                while let Ok((mut stream, _)) = listener.accept() {
                    let _ = writeln!(stream, "pong {} {mode}", std::process::id());
                }
            }
            if SIGNALLED.swap(false, Ordering::SeqCst) {
                if let Some(request) = eh::take_exec_request(&pid_file) {
                    if let Ok(accepted) = eh::accept_or_refuse(&pid_file, &request) {
                        let _noise = inheritable_noise(&dir);
                        let error = eh::exec_into(&pid_file, &accepted);
                        let _ = writeln!(std::io::stderr(), "probe: exec failed for good: {error}");
                        std::process::exit(1);
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn bind_fresh(path: &Path) -> std::os::unix::net::UnixListener {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("socket directory");
        }
        let _ = std::fs::remove_file(path);
        std::os::unix::net::UnixListener::bind(path).expect("bind a probe socket")
    }

    /// The task-manager sockets of this image (see the module comment): none
    /// unless `AH_TEST_PROBE_TASK_MANAGER=both`.
    fn task_manager_listeners(
        dir: &Path,
        mode: eh::StartMode,
    ) -> Vec<std::os::unix::net::UnixListener> {
        if std::env::var("AH_TEST_PROBE_TASK_MANAGER").as_deref() != Ok("both") {
            return Vec::new();
        }
        let legacy = dir.join("tm.sock");
        let run = dir.join("run").join("tm.sock");
        let mode_name = serde_json::to_value(mode)
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_default();
        let pre_move = std::env::var("AH_TEST_PROBE_PRE_MOVE_WHEN")
            .is_ok_and(|modes| modes.split(',').any(|when| when == mode_name));
        if pre_move {
            // The first passed task-manager socket, by role alone.
            let first = eh::adopted_listeners()
                .into_iter()
                .find(|(role, _)| *role == ListenerRole::TaskManager);
            let taken = first.and_then(|(_, path)| {
                eh::take_listener(ListenerRole::TaskManager, path.as_deref())
            });
            return vec![match taken {
                Some(fd) => std::os::unix::net::UnixListener::from(fd),
                None => bind_fresh(&legacy),
            }];
        }
        let mut listeners = Vec::new();
        for path in [&legacy, &run] {
            if let Some(fd) = eh::take_listener(ListenerRole::TaskManager, Some(path)) {
                listeners.push(std::os::unix::net::UnixListener::from(fd));
                continue;
            }
            // The `run/` socket's leaf is created owner-only, or refused,
            // before it is bound, as the daemon does
            // (`ah_core::task_manager_wire::ensure_private_socket_dir`). A
            // refusal does not fail this image's start (the manager's ruling
            // of 2026-11-25): it binds nothing there, serves the transition
            // path alone, and reports the reason, in `<dir>/task-manager-problem`
            // and on standard error.
            if path == &run {
                if let Err(error) = ah_core::task_manager_wire::ensure_private_socket_dir(
                    run.parent().expect("run/"),
                ) {
                    let _ = writeln!(std::io::stderr(), "probe: {error}");
                    let _ = std::fs::write(dir.join("task-manager-problem"), error.to_string());
                    continue;
                }
            }
            listeners.push(bind_fresh(path));
        }
        listeners
    }

    /// `<dir>/served-<pid>-<n>.json`: the paths this image's task-manager
    /// sockets are bound to, as the sockets say.
    fn write_served(dir: &Path, listeners: &[std::os::unix::net::UnixListener]) {
        let served: Vec<Option<PathBuf>> = listeners
            .iter()
            .map(|listener| {
                listener
                    .local_addr()
                    .ok()
                    .and_then(|address| address.as_pathname().map(Path::to_path_buf))
            })
            .collect();
        let mut n = 0;
        let path = loop {
            let candidate = dir.join(format!("served-{n}.json"));
            if !candidate.exists() {
                break candidate;
            }
            n += 1;
        };
        let _ = std::fs::write(path, serde_json::to_vec(&served).unwrap_or_default());
    }

    fn serve_pending(
        unix: &std::os::unix::net::UnixListener,
        tcp: &std::net::TcpListener,
        mode: &str,
    ) {
        while let Ok((stream, _)) = unix.accept() {
            answer(stream, mode);
        }
        while let Ok((stream, _)) = tcp.accept() {
            answer(stream, mode);
        }
    }

    fn answer<S: std::io::Read + std::io::Write + std::os::fd::AsRawFd>(stream: S, mode: &str) {
        // Accepted sockets may inherit non-blocking mode; answer blocking.
        // SAFETY: clears O_NONBLOCK on a descriptor this function holds.
        unsafe {
            let fd = stream.as_raw_fd();
            let flags = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK);
        }
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        if reader.read_line(&mut line).is_ok() {
            let mut stream = reader.into_inner();
            if line.trim() == "ahbin" {
                let _ = writeln!(stream, "{}", run_ah_bin());
            } else {
                let _ = writeln!(stream, "pong {} {mode}", std::process::id());
            }
        }
    }

    /// What a session started through `AH_BIN` would find: whether that
    /// program runs.
    fn run_ah_bin() -> String {
        let program = std::env::var_os("AH_BIN")
            .map(PathBuf::from)
            .or_else(|| std::env::current_exe().ok())
            .unwrap_or_default();
        match std::process::Command::new(&program)
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
        {
            Ok(status) if status.success() => format!("ahbin ok {}", program.display()),
            Ok(status) => format!("ahbin fail {} {status}", program.display()),
            Err(error) => format!("ahbin fail {} {error}", program.display()),
        }
    }

    /// Descriptors opened without close-on-exec, as a library that forgets
    /// the flag leaves them: the exec must close them all.
    fn inheritable_noise(dir: &Path) -> Vec<libc::c_int> {
        let mut fds = Vec::new();
        let file = std::fs::File::create(dir.join("noise")).expect("noise file");
        fds.push(std::os::fd::IntoRawFd::into_raw_fd(file));
        let mut pipe = [0; 2];
        // SAFETY: pipe(2) writes two descriptors into the array.
        if unsafe { libc::pipe(pipe.as_mut_ptr()) } == 0 {
            fds.extend(pipe);
        }
        let (a, b) = std::os::unix::net::UnixStream::pair().expect("pair");
        fds.push(std::os::fd::IntoRawFd::into_raw_fd(a));
        fds.push(std::os::fd::IntoRawFd::into_raw_fd(b));
        for fd in &fds {
            // SAFETY: clears FD_CLOEXEC on a descriptor this probe owns.
            unsafe {
                let flags = libc::fcntl(*fd, libc::F_GETFD);
                libc::fcntl(*fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC);
            }
        }
        let _ = std::fs::write(
            dir.join("noise-fds"),
            serde_json::to_vec(&fds).expect("encode"),
        );
        // Leaked on purpose: they stay open until the exec.
        fds
    }

    fn write_report(dir: &Path, report: &eh::StartupReport) {
        let mut n = 0;
        let path = loop {
            let candidate = dir.join(format!("report-{n}.json"));
            if !candidate.exists() {
                break candidate;
            }
            n += 1;
        };
        let body = serde_json::json!({
            "pid": std::process::id(),
            "mode": report.mode,
            "substitute": report.substitute,
            "inherited_fds": report.inherited_fds,
            "adopted": report.adopted,
            "notes": report.notes,
            "exe": std::env::current_exe().ok(),
        });
        let mut file = std::fs::File::create(path).expect("report");
        let _ = file.write_all(body.to_string().as_bytes());
    }
}
