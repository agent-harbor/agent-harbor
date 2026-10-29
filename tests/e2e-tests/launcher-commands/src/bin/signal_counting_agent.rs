// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A stand-in agent binary that counts every stop signal it receives.
//!
//! `launcher_session_priority.rs` runs it as the `claude` CLI
//! (`AH_CLAUDE_BINARY`, through a wrapper script that adds the options below)
//! to see how many times a stop signal sent around `ah agent start` reaches
//! the agent the launch spawned. It stands in for the LLM-driven agent and
//! does nothing else; nothing in Agent Harbor is replaced by it.
//!
//! A shell `trap` cannot count: a shell runs a trap once for any number of
//! deliveries that arrive while it waits for a foreground command. Here a
//! `sigaction(2)` handler increments a counter on every delivery (the only
//! merging left is the kernel's, of a standard signal sent while the same one
//! is still pending, which lasts only until this process is next scheduled).
//!
//! ```text
//! signal-counting-agent [--dir <DIR> --version-sleep-ms N] --version
//! signal-counting-agent --dir <DIR> --on-signal <exit:CODE|die> [--linger-ms N] [agent args...]
//! ```
//!
//! `--version` prints a Claude Code version. With `--version-sleep-ms` it
//! first writes its pid to `<DIR>/version.pid` and sleeps that long, so a
//! test can signal the launch while it probes the agent's version, before the
//! agent itself is spawned.
//!
//! It writes its pid to `<DIR>/agent.pid`, and `<DIR>/signals` holds one
//! `NAME COUNT` line per counted signal (`TERM`, `HUP`, `INT`), rewritten
//! whenever a count changes. On the first signal it keeps counting for
//! `--linger-ms` (default 800 ms), so a second delivery is still seen, then
//! exits with `CODE`, or dies by that first signal (`die`). With no signal it
//! exits 0 after two minutes, so it never outlives a test by long.

#[cfg(unix)]
mod unix {
    use std::io::Write as _;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    /// The counted signals, in the order `<DIR>/signals` lists them.
    const COUNTED: [(libc::c_int, &str); 3] = [
        (libc::SIGTERM, "TERM"),
        (libc::SIGHUP, "HUP"),
        (libc::SIGINT, "INT"),
    ];

    static COUNTS: [AtomicU32; 3] = [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)];
    /// The first counted signal, 0 until one arrives.
    static FIRST: AtomicI32 = AtomicI32::new(0);

    /// Async-signal-safe: atomics only.
    extern "C" fn on_signal(signal: libc::c_int) {
        if let Some(index) = COUNTED.iter().position(|(counted, _)| *counted == signal) {
            COUNTS[index].fetch_add(1, Ordering::SeqCst);
        }
        let _ = FIRST.compare_exchange(0, signal, Ordering::SeqCst, Ordering::SeqCst);
    }

    enum OnSignal {
        Exit(i32),
        Die,
    }

    struct Options {
        dir: PathBuf,
        on_signal: OnSignal,
        linger: Duration,
    }

    fn parse(args: &[String]) -> Result<Options, String> {
        let mut dir = None;
        let mut on_signal = None;
        let mut linger = Duration::from_millis(800);
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--dir" => dir = args.next().map(PathBuf::from),
                "--on-signal" => {
                    on_signal = match args.next().map(String::as_str) {
                        Some("die") => Some(OnSignal::Die),
                        Some(value) => match value.strip_prefix("exit:").map(str::parse) {
                            Some(Ok(code)) => Some(OnSignal::Exit(code)),
                            _ => return Err(format!("bad --on-signal {value}")),
                        },
                        None => return Err("--on-signal needs a value".to_string()),
                    }
                }
                // Read by the `--version` probe only.
                "--version-sleep-ms" => {
                    args.next();
                }
                "--linger-ms" => {
                    let millis = args
                        .next()
                        .and_then(|value| value.parse().ok())
                        .ok_or("--linger-ms needs a number")?;
                    linger = Duration::from_millis(millis);
                }
                // The agent's own arguments (what the launch passes `claude`).
                _ => {}
            }
        }
        Ok(Options {
            dir: dir.ok_or("--dir is required")?,
            on_signal: on_signal.ok_or("--on-signal is required")?,
            linger,
        })
    }

    /// Write `contents` to `path` through a rename, so a reader never sees
    /// half of it.
    fn write_atomically(path: &Path, contents: &str) {
        let staged = path.with_extension("tmp");
        if std::fs::write(&staged, contents).is_ok() {
            let _ = std::fs::rename(&staged, path);
        }
    }

    fn counts() -> [u32; 3] {
        [0, 1, 2].map(|index| COUNTS[index].load(Ordering::SeqCst))
    }

    fn write_counts(dir: &Path, counts: [u32; 3]) {
        let lines: String = COUNTED
            .iter()
            .zip(counts)
            .map(|((_, name), count)| format!("{name} {count}\n"))
            .collect();
        write_atomically(&dir.join("signals"), &lines);
    }

    pub fn main() -> i32 {
        let args: Vec<String> = std::env::args().skip(1).collect();
        // Anywhere: the wrapper script puts its own options first.
        if args.iter().any(|arg| arg == "--version") {
            let value_of = |name: &str| {
                args.iter().position(|arg| arg == name).and_then(|at| args.get(at + 1))
            };
            let sleep = value_of("--version-sleep-ms").and_then(|value| value.parse().ok());
            if let (Some(millis), Some(dir)) = (sleep, value_of("--dir")) {
                write_atomically(
                    &Path::new(dir).join("version.pid"),
                    &format!("{}\n", std::process::id()),
                );
                std::thread::sleep(Duration::from_millis(millis));
            }
            // What the launch's agent catalog expects of `claude --version`.
            let _ = writeln!(std::io::stdout(), "1.2.3 (Claude Code)");
            return 0;
        }
        let options = match parse(&args) {
            Ok(options) => options,
            Err(error) => {
                let _ = writeln!(std::io::stderr(), "signal-counting-agent: {error}");
                return 64;
            }
        };
        for (signal, _) in COUNTED {
            // SAFETY: installs an async-signal-safe handler (atomics only).
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as usize;
                libc::sigemptyset(&mut action.sa_mask);
                action.sa_flags = libc::SA_RESTART;
                if libc::sigaction(signal, &action, std::ptr::null_mut()) != 0 {
                    let _ = writeln!(std::io::stderr(), "signal-counting-agent: sigaction failed");
                    return 70;
                }
            }
        }
        write_counts(&options.dir, counts());
        write_atomically(
            &options.dir.join("agent.pid"),
            &format!("{}\n", std::process::id()),
        );

        let started = Instant::now();
        let mut written = counts();
        let mut first_seen: Option<Instant> = None;
        loop {
            // Polling the counters the handler bumps; the sleep is interrupted
            // by a delivery but simply resumes.
            std::thread::sleep(Duration::from_millis(10));
            let now = counts();
            if now != written {
                write_counts(&options.dir, now);
                written = now;
            }
            let first = FIRST.load(Ordering::SeqCst);
            if first != 0 && first_seen.is_none() {
                first_seen = Some(Instant::now());
            }
            if let Some(seen) = first_seen {
                if seen.elapsed() >= options.linger {
                    write_counts(&options.dir, counts());
                    return match options.on_signal {
                        OnSignal::Exit(code) => code,
                        OnSignal::Die => {
                            // SAFETY: restores the default action and raises
                            // the signal, so this process dies by it.
                            unsafe {
                                libc::signal(first, libc::SIG_DFL);
                                libc::raise(first);
                            }
                            1
                        }
                    };
                }
            } else if started.elapsed() >= Duration::from_secs(120) {
                return 0;
            }
        }
    }
}

fn main() {
    #[cfg(unix)]
    std::process::exit(unix::main());
    #[cfg(not(unix))]
    {
        let _ = std::io::Write::write_all(
            &mut std::io::stderr(),
            b"signal-counting-agent runs on Unix only\n",
        );
        std::process::exit(64);
    }
}
