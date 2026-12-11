// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Delivery of the setup helper's `tracing` events to the supervisor.
//!
//! The sandbox is set up in a freshly executed helper process (see
//! [`super::setup_helper`]), which has no `tracing` subscriber of its own:
//! the supervisor's subscriber lives in the supervisor's address space. A
//! warning raised during setup (an ephemeral overlay that could not be
//! mounted, a path left out of the plan) would therefore be lost, and for a
//! security boundary a silent setup diagnostic is not acceptable.
//!
//! The supervisor opens a pipe per launch. The helper installs
//! [`HelperSubscriber`] as its global subscriber, which encodes every event
//! as one line on the pipe's write end. A forwarder thread in the supervisor
//! ([`SetupLogForwarder`]) reads the lines and re-emits each one through the
//! dispatcher that was current where the sandbox was launched, under the
//! target [`FORWARDED_TARGET`], at the event's original level, with the
//! helper's own target in the `origin` field and the sandbox's PID in
//! `sandbox_pid`.
//!
//! The write end is close-on-exec in the helper, so the workload never
//! inherits it, and the pipe reaches end-of-file as soon as every setup
//! process (the first child, the PID-namespace init, the filtering resolver
//! forked from it) has either executed the workload or exited. Each line is
//! at most `PIPE_BUF` bytes, so lines written concurrently by those processes
//! never interleave (see <https://man7.org/linux/man-pages/man7/pipe.7.html>).

use std::fmt::Write as _;
use std::io::BufRead as _;
use std::os::fd::{OwnedFd, RawFd};
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

use nix::libc;
use tracing::field::{Field, Visit};
use tracing::level_filters::LevelFilter;
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};

/// The target under which the supervisor re-emits the helper's events, so
/// they can be filtered as one group (`sandbox_core::setup=debug`).
pub(super) const FORWARDED_TARGET: &str = "sandbox_core::setup";

/// The longest line the helper writes: `PIPE_BUF`, the largest write the
/// kernel performs atomically on a pipe.
const MAX_LINE: usize = libc::PIPE_BUF;

/// The helper's end of the log pipe, or -1 once detached (or before the
/// helper installed it). An atomic rather than a field of the subscriber,
/// so [`detach_in_helper`] can reach it after the subscriber became the global one.
static HELPER_SINK: AtomicI32 = AtomicI32::new(-1);

/// Make the calling setup helper deliver its `tracing` events, up to
/// `max_level`, to the supervisor through `fd` (the write end of the launch's
/// log pipe, already close-on-exec). Called once, before the setup starts.
pub(super) fn install_in_helper(fd: RawFd, max_level: LevelFilter) {
    HELPER_SINK.store(fd, Ordering::SeqCst);
    // The helper is a fresh image with no subscriber, so this cannot fail
    // unless something already installed one before `main`; then that one
    // keeps the events and this pipe merely stays silent.
    let _ = tracing::subscriber::set_global_default(HelperSubscriber { max_level });
}

/// Stop delivering events from this process and close its end of the pipe.
///
/// The sandbox's first child calls this once it has forked the PID-namespace
/// init and only waits for it: it would otherwise keep the pipe open for the
/// sandbox's whole lifetime, and the supervisor's forwarder with it.
pub(super) fn detach_in_helper() {
    let fd = HELPER_SINK.swap(-1, Ordering::SeqCst);
    if fd >= 0 {
        // SAFETY: the descriptor was handed to this process for the sink
        // only, and nothing else uses it once it left `HELPER_SINK`.
        unsafe {
            libc::close(fd);
        }
    }
}

/// The helper's subscriber: one encoded line per event, spans ignored.
struct HelperSubscriber {
    max_level: LevelFilter,
}

impl Subscriber for HelperSubscriber {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        *metadata.level() <= self.max_level
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        Some(self.max_level)
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let fd = HELPER_SINK.load(Ordering::SeqCst);
        if fd < 0 {
            return;
        }
        let mut text = MessageText::default();
        event.record(&mut text);
        let metadata = event.metadata();
        write_line(
            fd,
            &encode_line(*metadata.level(), metadata.target(), &text.0),
        );
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

/// An event's message followed by its other fields as ` name=value`.
#[derive(Default)]
struct MessageText(String);

impl Visit for MessageText {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            let rest = std::mem::take(&mut self.0);
            let _ = write!(self.0, "{value:?}{rest}");
        } else {
            let _ = write!(self.0, " {}={value:?}", field.name());
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.0.insert_str(0, value);
        } else {
            let _ = write!(self.0, " {}={value}", field.name());
        }
    }
}

/// Write `line` with one `write(2)`, retrying `EINTR`. Best effort: a
/// supervisor that stopped reading must not fail the setup.
fn write_line(fd: RawFd, line: &[u8]) {
    loop {
        // SAFETY: `line` is a live buffer of `line.len()` bytes.
        let written = unsafe { libc::write(fd, line.as_ptr().cast(), line.len()) };
        if written >= 0 || nix::errno::Errno::last() != nix::errno::Errno::EINTR {
            return;
        }
    }
}

/// `LEVEL\tTARGET\tTEXT\n`, with control characters in the target and text
/// replaced by `?` (so one event is exactly one line), cut at a character
/// boundary to fit in [`MAX_LINE`] bytes.
fn encode_line(level: Level, target: &str, text: &str) -> Vec<u8> {
    let mut line = String::with_capacity(MAX_LINE);
    line.push_str(level.as_str());
    line.push('\t');
    let clean = |c: char| if c.is_control() { '?' } else { c };
    line.extend(target.chars().map(clean));
    line.push('\t');
    // Room for the newline and a possible ellipsis.
    let limit = MAX_LINE - 1 - "...".len();
    for c in text.chars().map(clean) {
        if line.len() + c.len_utf8() > limit {
            line.push_str("...");
            break;
        }
        line.push(c);
    }
    line.push('\n');
    line.into_bytes()
}

/// One decoded line: level, the helper's target, the text.
fn decode_line(line: &str) -> Option<(Level, &str, &str)> {
    let mut parts = line.splitn(3, '\t');
    let level = parts.next()?.parse().ok()?;
    let target = parts.next()?;
    let text = parts.next()?;
    Some((level, target, text))
}

/// Re-emit one helper event through the current dispatcher.
fn forward_line(line: &str, sandbox_pid: i32) {
    let Some((level, origin, text)) = decode_line(line) else {
        // Only the helper writes this pipe, in the same build; a line it
        // did not encode is reported rather than dropped.
        tracing::warn!(
            target: FORWARDED_TARGET,
            sandbox_pid,
            "unrecognised setup log line: {line}"
        );
        return;
    };
    // `tracing`'s macros need the level as a constant.
    match level {
        Level::ERROR => tracing::error!(target: FORWARDED_TARGET, sandbox_pid, origin, "{text}"),
        Level::WARN => tracing::warn!(target: FORWARDED_TARGET, sandbox_pid, origin, "{text}"),
        Level::INFO => tracing::info!(target: FORWARDED_TARGET, sandbox_pid, origin, "{text}"),
        Level::DEBUG => tracing::debug!(target: FORWARDED_TARGET, sandbox_pid, origin, "{text}"),
        Level::TRACE => tracing::trace!(target: FORWARDED_TARGET, sandbox_pid, origin, "{text}"),
    }
}

/// The supervisor's side of one launch's log pipe: a thread re-emitting the
/// helper's events until the pipe reaches end-of-file.
pub(super) struct SetupLogForwarder {
    done: std::sync::mpsc::Receiver<()>,
}

impl SetupLogForwarder {
    /// Start forwarding what the helper of the sandbox `sandbox_pid` writes
    /// to the pipe whose read end is `read`, through the dispatcher current
    /// on the calling thread (the launching thread's subscriber).
    pub(super) fn start(
        read: OwnedFd,
        sandbox_pid: i32,
        observer: Option<super::workload_observation::WorkloadObserver>,
    ) -> std::io::Result<Self> {
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let (done_tx, done) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("ah-sandbox-setup-log".to_string())
            .spawn(move || {
                tracing::dispatcher::with_default(&dispatch, || {
                    let reader = std::io::BufReader::new(std::fs::File::from(read));
                    // `split` rather than `lines`: a line that is not UTF-8
                    // (cannot happen with this encoder) must not end the loop.
                    for line in reader.split(b'\n') {
                        let Ok(line) = line else { break };
                        let line = String::from_utf8_lossy(&line);
                        if let Some(event) = line.strip_prefix("WORKLOAD\t") {
                            if let (Some(observer), Ok(event)) =
                                (&observer, serde_json::from_str(event))
                            {
                                observer(event);
                            }
                        } else {
                            forward_line(&line, sandbox_pid);
                        }
                    }
                });
                let _ = done_tx.send(());
            })?;
        Ok(Self { done })
    }

    /// Wait until every setup event has been forwarded, i.e. until all the
    /// setup processes executed the workload or exited, for at most
    /// `bound`. Called after the sandbox's first child was reaped, so the
    /// bound only matters if a process unexpectedly still holds the pipe; the
    /// thread then keeps forwarding on its own.
    pub(super) fn finish(self, bound: Duration) {
        let _ = self.done.recv_timeout(bound);
    }
}

/// Emit a bounded lifecycle frame independently of the logging level. Only
/// setup helpers hold this pipe; it is closed on the workload's exec.
pub(super) fn write_observation(event: &super::workload_observation::WorkloadObservation) {
    let fd = HELPER_SINK.load(Ordering::SeqCst);
    if fd < 0 {
        return;
    }
    if let Ok(json) = serde_json::to_string(event) {
        let line = format!("WORKLOAD\t{json}\n");
        if line.len() <= MAX_LINE {
            write_line(fd, line.as_bytes());
        }
    }
}

/// Mark `fd` close-on-exec. Used by the helper on every descriptor it was
/// handed (the payload memfd excepted, which it closes), so that none of
/// them reaches the workload: they crossed the helper's `execve` only
/// because the forked child cleared the flag.
pub(super) fn set_cloexec(fd: RawFd) -> std::io::Result<()> {
    // SAFETY: fcntl(F_SETFD) only changes this process's descriptor flags.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// A close-on-exec pipe for one launch's setup log: `(read, write)`.
pub(super) fn log_pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let (read, write) = nix::unistd::pipe2(nix::fcntl::OFlag::O_CLOEXEC)?;
    // SAFETY: both descriptors are fresh and owned by nothing else.
    Ok(unsafe {
        use std::os::fd::FromRawFd as _;
        (OwnedFd::from_raw_fd(read), OwnedFd::from_raw_fd(write))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_round_trips_level_target_and_text() {
        let line = encode_line(
            Level::WARN,
            "sandbox_core::process",
            "overlay skipped path=/a",
        );
        let line = std::str::from_utf8(&line).expect("UTF-8");
        assert_eq!(
            line,
            "WARN\tsandbox_core::process\toverlay skipped path=/a\n"
        );
        assert_eq!(
            decode_line(line.trim_end_matches('\n')),
            Some((
                Level::WARN,
                "sandbox_core::process",
                "overlay skipped path=/a"
            ))
        );
    }

    /// A newline or tab in a message (a path, say) cannot split the event
    /// or shift its fields.
    #[test]
    fn control_characters_stay_inside_one_line() {
        let line = encode_line(Level::ERROR, "t\tx", "a\nb\tc");
        assert_eq!(line, b"ERROR\tt?x\ta?b?c\n");
    }

    /// An oversized event is cut to an atomic pipe write, on a character
    /// boundary, and marked.
    #[test]
    fn a_long_event_is_cut_to_one_atomic_write() {
        let text = "é".repeat(MAX_LINE);
        let line = encode_line(Level::INFO, "t", &text);
        assert!(line.len() <= MAX_LINE, "{} bytes", line.len());
        let line = std::str::from_utf8(&line).expect("cut on a character boundary");
        assert!(line.ends_with("...\n"));
    }

    #[test]
    fn malformed_lines_are_not_decoded() {
        assert_eq!(decode_line("LOUD\tt\tx"), None);
        assert_eq!(decode_line("WARN only"), None);
    }

    /// The message comes first, the other fields follow it in order.
    #[test]
    fn fields_follow_the_message() {
        #[derive(Clone, Default)]
        struct Capture(std::sync::Arc<std::sync::Mutex<String>>);
        impl Subscriber for Capture {
            fn enabled(&self, _: &Metadata<'_>) -> bool {
                true
            }
            fn new_span(&self, _: &Attributes<'_>) -> Id {
                Id::from_u64(1)
            }
            fn record(&self, _: &Id, _: &Record<'_>) {}
            fn record_follows_from(&self, _: &Id, _: &Id) {}
            fn event(&self, event: &Event<'_>) {
                let mut text = MessageText::default();
                event.record(&mut text);
                *self.0.lock().expect("capture") = text.0;
            }
            fn enter(&self, _: &Id) {}
            fn exit(&self, _: &Id) {}
        }
        let capture = Capture::default();
        tracing::subscriber::with_default(capture.clone(), || {
            tracing::warn!(path = "/a", error = %"EPERM", "could not seal read-only");
        });
        assert_eq!(
            *capture.0.lock().expect("capture"),
            "could not seal read-only path=/a error=EPERM"
        );
    }

    /// An event whose line fits exactly is written whole, without the
    /// ellipsis: only text that does not fit is cut.
    #[test]
    fn an_event_that_fits_exactly_is_not_cut() {
        let fixed = "INFO\tt\t".len();
        let text = "x".repeat(MAX_LINE - 1 - "...".len() - fixed);
        let line = encode_line(Level::INFO, "t", &text);
        let line = std::str::from_utf8(&line).expect("UTF-8");
        assert_eq!(
            decode_line(line.trim_end_matches('\n')),
            Some((Level::INFO, "t", text.as_str()))
        );
        let over = encode_line(Level::INFO, "t", &format!("{text}y"));
        assert!(over.ends_with(b"x...\n"));
    }

    /// A successful write is final: the line is written once, whatever
    /// `errno` still holds from an earlier, unrelated failure (it is only
    /// meaningful after a failed call). A repeated write would duplicate the
    /// event, and on a full blocking pipe hang the setup.
    #[test]
    fn a_line_is_written_once_whatever_errno_held_before() {
        use std::io::Read as _;
        use std::os::fd::AsRawFd as _;
        let (read, write) = log_pipe().expect("pipe");
        // A full pipe answers EAGAIN instead of blocking the test.
        nix::fcntl::fcntl(
            write.as_raw_fd(),
            nix::fcntl::FcntlArg::F_SETFL(nix::fcntl::OFlag::O_NONBLOCK),
        )
        .expect("O_NONBLOCK");
        // SAFETY: `__errno_location` points at this thread's errno.
        unsafe { *libc::__errno_location() = libc::EINTR };
        write_line(write.as_raw_fd(), b"INFO\tt\tonce\n");
        drop(write);
        let mut written = String::new();
        std::fs::File::from(read).read_to_string(&mut written).expect("read the pipe");
        assert_eq!(written, "INFO\tt\tonce\n");
    }
}
