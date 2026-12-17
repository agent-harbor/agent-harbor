// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A program in a pseudo-terminal, read as screen text and typed into
//! (the transport of every Antigravity call: agy's remote agents have no
//! headless mode, `screen` module docs).
//!
//! Blocking: run it on a blocking thread. The child is killed when the
//! [`Pty`] is dropped, so no agy outlives the call that started it.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use super::screen::strip_ansi;

/// The pty's size. Wide enough that agy's footer (project, model, effort,
/// tasks) is one line; Track G drove it at 200 × 50.
pub const PTY_COLS: u16 = 200;
/// The pty's rows.
pub const PTY_ROWS: u16 = 50;

/// How a wait ended without its condition.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PtyError {
    /// The pty or the program could not be started or written.
    #[error("{0}")]
    Io(String),
    /// The condition did not hold in time.
    #[error("timed out after {seconds} s waiting for {what}; the screen ended: {tail}")]
    Timeout {
        /// What was waited for.
        what: String,
        /// The wait's length.
        seconds: u64,
        /// The end of the screen, for the error message.
        tail: String,
    },
    /// The program exited first.
    #[error("the program exited ({code:?}) while waiting for {what}; the screen ended: {tail}")]
    Exited {
        /// What was waited for.
        what: String,
        /// Its exit code.
        code: Option<u32>,
        /// The end of the screen.
        tail: String,
    },
}

/// A running program in a pty.
pub struct Pty {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    master: Option<Box<dyn portable_pty::MasterPty + Send>>,
    writer: Box<dyn std::io::Write + Send>,
    rx: Receiver<Vec<u8>>,
    raw: Vec<u8>,
    mark: usize,
    exit: Option<u32>,
    transcript: Option<std::fs::File>,
}

impl std::fmt::Debug for Pty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pty").field("bytes", &self.raw.len()).finish_non_exhaustive()
    }
}

/// What to start.
#[derive(Clone, Debug, Default)]
pub struct Spawn {
    /// The program.
    pub program: PathBuf,
    /// Its arguments.
    pub args: Vec<String>,
    /// Variables set for it (on top of this process's environment).
    pub env: Vec<(String, String)>,
    /// Its working directory.
    pub cwd: Option<PathBuf>,
    /// Where every byte it writes is appended, when given.
    pub transcript: Option<PathBuf>,
}

impl Pty {
    /// Start `spawn` in a new pty of [`PTY_COLS`] × [`PTY_ROWS`].
    pub fn spawn(spawn: &Spawn) -> Result<Self, PtyError> {
        use portable_pty::{CommandBuilder, PtySize, native_pty_system};
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: PTY_ROWS,
                cols: PTY_COLS,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| PtyError::Io(format!("open a pty: {e}")))?;
        let mut builder = CommandBuilder::new(&spawn.program);
        builder.args(&spawn.args);
        builder.env("TERM", "xterm-256color");
        for (k, v) in &spawn.env {
            builder.env(k, v);
        }
        if let Some(cwd) = &spawn.cwd {
            builder.cwd(cwd);
        }
        let child = pair
            .slave
            .spawn_command(builder)
            .map_err(|e| PtyError::Io(format!("start {}: {e}", spawn.program.display())))?;
        drop(pair.slave);
        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| PtyError::Io(format!("read the pty: {e}")))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| PtyError::Io(format!("write the pty: {e}")))?;
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        // The reader ends when the pty closes (the master is dropped or the
        // child's side is gone); it is never joined.
        std::thread::spawn(move || {
            let mut buffer = [0u8; 8192];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.send(buffer[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        let transcript = match &spawn.transcript {
            Some(path) => Some(open_transcript(path)?),
            None => None,
        };
        Ok(Self {
            child,
            master: Some(pair.master),
            writer,
            rx,
            raw: Vec::new(),
            mark: 0,
            exit: None,
            transcript,
        })
    }

    /// Take what the program wrote so far; note whether it exited.
    fn pump(&mut self, wait: Duration) {
        let got = |bytes: Vec<u8>, this: &mut Self| {
            if let Some(file) = &mut this.transcript {
                // The transcript is a record, not a control path: a failed
                // write does not fail the call.
                let _ = file.write_all(&bytes);
            }
            this.raw.extend_from_slice(&bytes);
        };
        match self.rx.recv_timeout(wait) {
            Ok(bytes) => got(bytes, self),
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {}
        }
        while let Ok(bytes) = self.rx.try_recv() {
            got(bytes, self);
        }
        if self.exit.is_none() {
            if let Ok(Some(status)) = self.child.try_wait() {
                self.exit = Some(status.exit_code());
            }
        }
    }

    /// The whole screen text so far (ANSI removed).
    pub fn screen(&self) -> String {
        strip_ansi(&String::from_utf8_lossy(&self.raw))
    }

    /// The screen text since the last [`Pty::mark`].
    pub fn since_mark(&self) -> String {
        strip_ansi(&String::from_utf8_lossy(
            &self.raw[self.mark.min(self.raw.len())..],
        ))
    }

    /// Start [`Pty::since_mark`] here.
    pub fn mark(&mut self) {
        self.pump(Duration::ZERO);
        self.mark = self.raw.len();
    }

    /// Type `keys`.
    pub fn send(&mut self, keys: &str) -> Result<(), PtyError> {
        self.writer
            .write_all(keys.as_bytes())
            .and_then(|()| self.writer.flush())
            .map_err(|e| PtyError::Io(format!("type into the pty: {e}")))
    }

    /// Wait until `check` answers for the text since the mark, for at most
    /// `timeout`. `what` names the condition in the error.
    pub fn wait_for<T>(
        &mut self,
        what: &str,
        timeout: Duration,
        mut check: impl FnMut(&str) -> Option<T>,
    ) -> Result<T, PtyError> {
        let deadline = Instant::now() + timeout;
        loop {
            self.pump(Duration::from_millis(50));
            let seen = self.since_mark();
            if let Some(found) = check(&seen) {
                return Ok(found);
            }
            if let Some(code) = self.exit {
                // What was still buffered is read before giving up.
                self.pump(Duration::from_millis(200));
                let seen = self.since_mark();
                if let Some(found) = check(&seen) {
                    return Ok(found);
                }
                return Err(PtyError::Exited {
                    what: what.into(),
                    code: Some(code),
                    tail: tail(&seen),
                });
            }
            if Instant::now() >= deadline {
                return Err(PtyError::Timeout {
                    what: what.into(),
                    seconds: timeout.as_secs(),
                    tail: tail(&seen),
                });
            }
        }
    }

    /// Read until nothing new arrived for `quiet`, or `max` passed, or the
    /// program exited; answer the text since the mark.
    pub fn settle(&mut self, quiet: Duration, max: Duration) -> String {
        let deadline = Instant::now() + max;
        let mut last_len = self.raw.len();
        let mut last_change = Instant::now();
        while Instant::now() < deadline && self.exit.is_none() {
            self.pump(Duration::from_millis(50));
            if self.raw.len() != last_len {
                last_len = self.raw.len();
                last_change = Instant::now();
            } else if last_change.elapsed() >= quiet {
                break;
            }
        }
        self.since_mark()
    }

    /// Whether the program exited (and its code).
    pub fn exited(&mut self) -> Option<u32> {
        self.pump(Duration::ZERO);
        self.exit
    }

    /// Type `exit_keys`, give the program `grace` to leave, then kill it.
    pub fn close(mut self, exit_keys: &str, grace: Duration) {
        let _ = self.send(exit_keys);
        let deadline = Instant::now() + grace;
        while Instant::now() < deadline && self.exited().is_none() {
            std::thread::sleep(Duration::from_millis(50));
        }
        // Drop kills what is still running.
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        if self.exit.is_none() && !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        // Closing the master hangs up the pty, which ends the reader and
        // every process left in the pty's session.
        self.master.take();
    }
}

fn open_transcript(path: &Path) -> Result<std::fs::File, PtyError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| PtyError::Io(format!("create {}: {e}", parent.display())))?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| PtyError::Io(format!("open the transcript {}: {e}", path.display())))
}

/// The last few non-empty lines of `screen`, on one line.
pub fn tail(screen: &str) -> String {
    let lines: Vec<&str> = screen.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let start = lines.len().saturating_sub(4);
    let mut text = lines[start..].join(" | ");
    if text.len() > 400 {
        let mut cut = text.len() - 400;
        while !text.is_char_boundary(cut) {
            cut += 1;
        }
        text = format!("…{}", &text[cut..]);
    }
    text
}
