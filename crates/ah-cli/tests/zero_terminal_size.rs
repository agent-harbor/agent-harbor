// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process-level regression coverage for successful Unix `0x0` terminal-size
//! detection. Each real `ah` process owns a deterministic controlling PTY whose
//! kernel winsize is zero; no ambient terminal or `script(1)` behavior is used.

#[cfg(unix)]
mod unix {
    use std::fs::{self, File, OpenOptions};
    use std::io::{self, Read, Write};
    use std::os::fd::FromRawFd;
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, ExitStatus, Stdio};
    use std::thread;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    struct TestLog {
        file: File,
        path: PathBuf,
    }

    impl TestLog {
        fn create(test_name: &str) -> Self {
            let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .and_then(Path::parent)
                .expect("ah-cli manifest lives under workspace/crates/ah-cli");
            let dir = workspace
                .join("target")
                .join("test-logs")
                .join("ah-cli")
                .join("zero-terminal-size");
            fs::create_dir_all(&dir).expect("create zero-terminal-size test log directory");
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock after epoch")
                .as_nanos();
            let path = dir.join(format!("{test_name}-{}-{unique}.log", std::process::id()));
            let file = OpenOptions::new().create_new(true).write(true).open(&path).unwrap_or_else(
                |error| panic!("create unique process test log {}: {error}", path.display()),
            );
            Self { file, path }
        }

        fn record(&mut self, case: &str, args: &[&str], output: &PtyProcessOutput) {
            writeln!(self.file, "\n=== {case} ===").expect("write process case header");
            writeln!(self.file, "binary={}", env!("CARGO_BIN_EXE_ah"))
                .expect("write ah binary path");
            writeln!(self.file, "args={args:?}").expect("write process arguments");
            writeln!(self.file, "status={}", output.status).expect("write process status");
            writeln!(self.file, "timed_out={}", output.timed_out).expect("write timeout state");
            writeln!(self.file, "pty_output_bytes={}", output.bytes.len())
                .expect("write process output size");
            self.file.write_all(b"--- full PTY output ---\n").expect("write output header");
            self.file.write_all(&output.bytes).expect("write full PTY output");
            self.file.write_all(b"\n--- end PTY output ---\n").expect("write output footer");
            self.file.flush().expect("flush process test log");
        }

        fn context(&self) -> String {
            let size = fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
            format!("log={} size={} bytes", self.path.display(), size)
        }

        fn fail(&mut self, message: &str) -> ! {
            writeln!(self.file, "\nFAILURE: {message}").expect("write failure reason");
            self.file.flush().expect("flush failure log");
            panic!("{message}; {}", self.context());
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let _ = self.file.flush();
                let mut stderr = std::io::stderr().lock();
                let _ = writeln!(
                    stderr,
                    "zero-terminal-size process test failure: {}",
                    self.context()
                );
            }
        }
    }

    struct PtyProcessOutput {
        status: ExitStatus,
        bytes: Vec<u8>,
        timed_out: bool,
    }

    fn open_zero_sized_pty() -> io::Result<(File, File)> {
        let mut master = -1;
        let mut slave = -1;
        // `openpty`'s `winp` is `*const` on glibc, musl, and several other
        // Unix ABIs, but their libc bindings use `*mut` on the targets listed
        // below. Match each signature directly instead of relying on a mutable
        // reference coercion that Clippy correctly rejects on const targets.
        #[cfg(any(
            target_vendor = "apple",
            target_env = "uclibc",
            target_os = "dragonfly",
            target_os = "freebsd",
            target_os = "haiku",
            target_os = "netbsd",
            target_os = "nto",
            target_os = "solaris",
        ))]
        let mut winsize = libc::winsize {
            ws_row: 0,
            ws_col: 0,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        #[cfg(not(any(
            target_vendor = "apple",
            target_env = "uclibc",
            target_os = "dragonfly",
            target_os = "freebsd",
            target_os = "haiku",
            target_os = "netbsd",
            target_os = "nto",
            target_os = "solaris",
        )))]
        let winsize = libc::winsize {
            ws_row: 0,
            ws_col: 0,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: all output pointers are valid, and the returned descriptors
        // are immediately wrapped in owned `File` values on success.
        let result = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                #[cfg(any(
                    target_vendor = "apple",
                    target_env = "uclibc",
                    target_os = "dragonfly",
                    target_os = "freebsd",
                    target_os = "haiku",
                    target_os = "netbsd",
                    target_os = "nto",
                    target_os = "solaris",
                ))]
                &mut winsize,
                #[cfg(not(any(
                    target_vendor = "apple",
                    target_env = "uclibc",
                    target_os = "dragonfly",
                    target_os = "freebsd",
                    target_os = "haiku",
                    target_os = "netbsd",
                    target_os = "nto",
                    target_os = "solaris",
                )))]
                &winsize,
            )
        };
        if result == -1 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: successful `openpty` returned two new owned descriptors.
        Ok(unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) })
    }

    fn run_ah_in_zero_sized_pty(
        args: &[&str],
        ah_home: &Path,
        timeout: Duration,
    ) -> io::Result<PtyProcessOutput> {
        let (mut master, slave) = open_zero_sized_pty()?;
        let stdin = slave.try_clone()?;
        let stdout = slave.try_clone()?;

        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        command
            .args(args)
            .env("AH_HOME", ah_home)
            .env("AH_DEV_MODE", "0")
            .env("NO_COLOR", "1")
            .env("RUST_BACKTRACE", "1")
            .stdin(Stdio::from(stdin))
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(slave));
        // SAFETY: after fork this closure only invokes libc session/ioctl calls
        // before exec. Standard input already refers to the PTY slave.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                if libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as _, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }

        let mut child = command.spawn()?;
        drop(command);
        let reader = thread::spawn(move || {
            let mut bytes = Vec::new();
            let mut buffer = [0u8; 8192];
            loop {
                match master.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => bytes.extend_from_slice(&buffer[..count]),
                    Err(error) if error.raw_os_error() == Some(libc::EIO) => break,
                    Err(error) => return Err(error),
                }
            }
            Ok::<_, io::Error>(bytes)
        });

        let deadline = Instant::now() + timeout;
        let (status, timed_out) = loop {
            if let Some(status) = child.try_wait()? {
                break (status, false);
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                break (child.wait()?, true);
            }
            thread::sleep(Duration::from_millis(20));
        };
        let bytes = reader.join().map_err(|_| io::Error::other("PTY output reader panicked"))??;
        Ok(PtyProcessOutput {
            status,
            bytes,
            timed_out,
        })
    }

    fn run_case(log: &mut TestLog, case: &str, args: &[&str], ah_home: &Path) -> PtyProcessOutput {
        let output = run_ah_in_zero_sized_pty(args, ah_home, Duration::from_secs(30))
            .unwrap_or_else(|error| log.fail(&format!("run {case}: {error}")));
        log.record(case, args, &output);
        if output.timed_out {
            log.fail(&format!("{case} timed out"));
        }
        if !output.status.success() {
            log.fail(&format!("{case} exited unsuccessfully"));
        }
        let rendered = String::from_utf8_lossy(&output.bytes);
        if rendered.contains("panicked at")
            || rendered.contains("attempt to subtract with overflow")
        {
            log.fail(&format!("{case} emitted a Rust panic"));
        }
        output
    }

    #[test]
    fn real_ah_uses_fallbacks_under_zero_sized_controlling_pty() {
        let mut log = TestLog::create("real_ah_uses_fallbacks_under_zero_sized_controlling_pty");
        let temp = tempfile::tempdir()
            .unwrap_or_else(|error| log.fail(&format!("create isolated AH_HOME: {error}")));
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("ah-cli manifest lives under workspace/crates/ah-cli");

        let table = run_case(
            &mut log,
            "table",
            &[
                "repo",
                "branch",
                "-C",
                workspace.to_str().expect("workspace path is UTF-8"),
                "list",
                "--compact",
            ],
            temp.path(),
        );
        let table_output = String::from_utf8_lossy(&table.bytes);
        if !table_output.contains("Branch")
            || !table_output.contains("State")
            || !table_output.contains("Total:")
        {
            log.fail("table output omitted headers or branch data under a 0x0 PTY");
        }

        let native = run_case(
            &mut log,
            "native headless record",
            &[
                "agent",
                "record",
                "--headless",
                "--no-monitoring",
                "--",
                "sh",
                "-c",
                "test \"$(stty size)\" = \"40 120\" && printf 'native-record-ok\\n'",
            ],
            temp.path(),
        );
        if !String::from_utf8_lossy(&native.bytes).contains("native-record-ok") {
            log.fail("native headless recorder did not run at the 120x40 fallback size");
        }

        let session_socket = temp.path().join("passthrough.sock");
        run_case(
            &mut log,
            "passthrough headless record",
            &[
                "agent",
                "record",
                "--headless",
                "--passthrough",
                "--no-monitoring",
                "--session-socket",
                session_socket.to_str().expect("session socket path is UTF-8"),
                "--",
                "sh",
                "-c",
                "test \"$(stty size)\" = \"40 120\"",
            ],
            temp.path(),
        );
    }
}
