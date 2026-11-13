// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process-level regression coverage for Unix closed-pipe behavior.

#[cfg(unix)]
mod unix {
    use ah_process_output::ReliableWaitWithOutput;
    use std::ffi::{OsStr, OsString};
    use std::fs::{self, File, OpenOptions};
    use std::io::{self, Write};
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output, Stdio};

    struct TestLog {
        file: File,
        path: PathBuf,
    }

    impl TestLog {
        fn create(test_name: &str) -> Self {
            let path = create_log_path(test_name);
            let file = OpenOptions::new().create_new(true).write(true).open(&path).unwrap_or_else(
                |error| {
                    panic!(
                        "create unique broken-pipe test log {}: {error}",
                        path.display()
                    )
                },
            );
            Self { file, path }
        }

        fn record_output(&mut self, case: &str, args: &[OsString], output: &Output) {
            writeln!(self.file, "\n=== {case} ===").expect("write case header to test log");
            writeln!(self.file, "binary={}", env!("CARGO_BIN_EXE_ah"))
                .expect("write binary path to test log");
            writeln!(self.file, "args={args:?}").expect("write arguments to test log");
            writeln!(self.file, "status={}", output.status).expect("write status to test log");
            writeln!(self.file, "code={:?}", output.status.code()).expect("write code to test log");
            writeln!(self.file, "signal={:?}", output.status.signal())
                .expect("write signal to test log");
            writeln!(
                self.file,
                "stdout=closed OS pipe (no readable endpoint); captured_bytes={}",
                output.stdout.len()
            )
            .expect("write stdout state to test log");
            writeln!(self.file, "stderr_bytes={}", output.stderr.len())
                .expect("write stderr size to test log");
            self.file
                .write_all(b"--- stderr bytes ---\n")
                .expect("write stderr header to test log");
            self.file.write_all(&output.stderr).expect("write full stderr to test log");
            self.file
                .write_all(b"\n--- end stderr bytes ---\n")
                .expect("write stderr footer to test log");
        }

        fn flush(&mut self) {
            self.file.flush().expect("flush broken-pipe test log");
        }

        fn context(&self) -> String {
            format!(
                "log={} size={} bytes",
                self.path.display(),
                log_size(&self.path)
            )
        }

        fn fail(&mut self, action: &str, error: impl std::fmt::Display) -> ! {
            writeln!(self.file, "\nFAILURE: {action}: {error}")
                .expect("write failure to broken-pipe test log");
            self.flush();
            panic!("{action}: {error}; {}", self.context());
        }
    }

    fn create_log_path(test_name: &str) -> PathBuf {
        let dir = Path::new("target").join("test-logs").join("ah-cli").join("broken-pipe");
        fs::create_dir_all(&dir).expect("create broken-pipe test log directory");
        dir.join(format!(
            "{test_name}-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ))
    }

    fn log_size(path: &Path) -> u64 {
        fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0)
    }

    fn block_sigpipe_before_exec(command: &mut Command) {
        // SAFETY: `pre_exec` runs after fork in the child. The closure only
        // invokes async-signal-safe libc signal-mask operations and constructs
        // an `io::Error` if one fails.
        unsafe {
            command.pre_exec(|| {
                let mut signals = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
                if libc::sigemptyset(signals.as_mut_ptr()) != 0 {
                    return Err(io::Error::last_os_error());
                }
                let mut signals = signals.assume_init();
                if libc::sigaddset(&mut signals, libc::SIGPIPE) != 0 {
                    return Err(io::Error::last_os_error());
                }
                let result = libc::pthread_sigmask(
                    libc::SIG_BLOCK,
                    &signals,
                    std::ptr::null_mut::<libc::sigset_t>(),
                );
                if result != 0 {
                    return Err(io::Error::from_raw_os_error(result));
                }
                Ok(())
            });
        }
    }

    fn run_with_closed_stdout(
        log: &mut TestLog,
        case: &str,
        args: impl IntoIterator<Item = impl AsRef<OsStr>>,
    ) -> Output {
        let args = args.into_iter().map(|arg| arg.as_ref().to_owned()).collect::<Vec<_>>();
        let (reader, writer) =
            nix::unistd::pipe().unwrap_or_else(|error| log.fail("create stdout pipe", error));

        // Closing the reader before the child starts makes its first stdout
        // write deterministically return EPIPE. Blocking SIGPIPE before exec
        // verifies that `ah` actively unblocks the signal when terminating.
        drop(reader);
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        command
            .args(&args)
            .env("RUST_BACKTRACE", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::from(writer))
            .stderr(Stdio::piped());
        block_sigpipe_before_exec(&mut command);
        let child = command
            .spawn()
            .unwrap_or_else(|error| log.fail(&format!("spawn {case}"), error));
        let output = child
            .reliable_wait_with_output()
            .unwrap_or_else(|error| log.fail(&format!("wait for {case}"), error));
        log.record_output(case, &args, &output);
        output
    }

    fn assert_sigpipe_termination(case: &str, output: &Output, log: &TestLog) {
        assert_eq!(
            output.status.signal(),
            Some(libc::SIGPIPE),
            "{case} must terminate ah with SIGPIPE; {}",
            log.context()
        );
        assert_eq!(
            output.status.code(),
            None,
            "{case} SIGPIPE termination must not report a normal exit code; {}",
            log.context()
        );
        assert!(
            output.stderr.is_empty(),
            "{case} must not emit an error, panic, or backtrace; {}",
            log.context()
        );
    }

    #[test]
    fn closed_stdout_pipe_terminates_silently_with_sigpipe() {
        let mut log = TestLog::create("closed_stdout_pipe_terminates_silently_with_sigpipe");
        writeln!(
            log.file,
            "test=closed_stdout_pipe_terminates_silently_with_sigpipe"
        )
        .expect("write broken-pipe test log header");

        let panic_output =
            run_with_closed_stdout(&mut log, "infallible stdout panic", ["--self-digest"]);

        let completion_dir = tempfile::tempdir()
            .unwrap_or_else(|error| log.fail("create completion tempdir", error));
        let error_output = run_with_closed_stdout(
            &mut log,
            "propagated stdout error",
            [
                OsStr::new("shell-completion"),
                OsStr::new("install"),
                OsStr::new("--shell"),
                OsStr::new("bash"),
                OsStr::new("--dest"),
                completion_dir.path().as_os_str(),
                OsStr::new("--force"),
            ],
        );
        log.flush();

        assert_sigpipe_termination("infallible stdout panic", &panic_output, &log);
        assert_sigpipe_termination("propagated stdout error", &error_output, &log);
    }
}
