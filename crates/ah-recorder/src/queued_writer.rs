// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A writer that never blocks its caller and never drops what it accepted.
//!
//! The live recorder relays between two parties that can each stop reading:
//! the agent (its PTY's input queue fills) and the outer terminal (a stalled
//! terminal client stops draining the recorder's stdout). Writing to either
//! directly from the recorder's event loop either fails (`EAGAIN` on the
//! non-blocking PTY master, which used to drop the keystrokes) or blocks the
//! loop (a blocking stdout, which used to stop output, input and recording
//! together). See `specs/ah-agent-record.md` § "Relay guarantees".
//!
//! [`QueuedWriter`] decouples the two: [`Write::write`] appends the whole
//! buffer to a bounded in-memory queue and returns at once, and a dedicated
//! thread delivers the queue, in order, as fast as the destination accepts
//! it. On a non-blocking destination the thread waits for writability with
//! `poll(2)` on a descriptor of the same file; on a blocking one it simply
//! blocks in `write(2)`, off the caller's thread. Each accepted byte count is
//! final, so the destination must not buffer.
//!
//! Each `write` call is one *segment*. Segments are never merged or split
//! when they are accepted, and the thread writes one segment per destination
//! write, so a writer that commits whole units (a terminal frame, a key's
//! escape sequence) never has another writer of the same destination
//! interleave inside it — as long as that other writer also takes the
//! destination's lock (`std::io::Stdout` does, per call).
//!
//! The queue is bounded ([`QueuedWriter::spawn`]'s `limit`). A write that
//! does not fit is refused whole with [`std::io::ErrorKind::WouldBlock`] and
//! counted; nothing already accepted is ever dropped while the destination
//! lives. [`QueuedWriterStatus`] reports how much is held, for how long no
//! progress was made, and how much was refused, so a UI can say so.

use std::collections::VecDeque;
use std::io::{self, Write};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};
use tracing::{debug, warn};

/// How long the delivery thread waits for writability before it re-checks
/// whether its writer was closed.
#[cfg(unix)]
const WRITABLE_WAIT: Duration = Duration::from_millis(250);
/// The wait between attempts on a non-blocking destination that has no
/// descriptor to poll.
const RETRY_WITHOUT_POLL: Duration = Duration::from_millis(10);

/// A snapshot of a [`QueuedWriter`]'s queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct QueuedWriterSnapshot {
    /// Bytes accepted and not yet delivered.
    pub held_bytes: usize,
    /// How long the held bytes have waited without the destination accepting
    /// any of them: since the queue last went from empty to non-empty or last
    /// made progress. `None` while nothing is held.
    pub stalled_for: Option<Duration>,
    /// Bytes refused because the queue was full, since the queue was last
    /// empty.
    pub refused_bytes: u64,
}

struct State {
    segments: VecDeque<Vec<u8>>,
    /// Bytes of the front segment already delivered.
    front_offset: usize,
    held_bytes: usize,
    /// Since when the held bytes have waited without progress.
    waiting_since: Option<Instant>,
    refused_bytes: u64,
    /// The writer end was dropped: deliver what is held, then stop.
    closed: bool,
    /// The destination failed for good (e.g. the agent's PTY closed).
    failed: Option<String>,
}

struct Shared {
    name: &'static str,
    limit: usize,
    state: Mutex<State>,
    /// Wakes the delivery thread when a segment arrives or the writer closes.
    wake: Condvar,
    /// Notified whenever the queue becomes empty.
    drained: Arc<tokio::sync::Notify>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        // A panic while holding the lock leaves plain data behind; keep going.
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// The accepting end. Dropping it lets the delivery thread finish what it
/// can deliver without waiting and then exit.
pub struct QueuedWriter {
    shared: Arc<Shared>,
}

/// A cheap, cloneable view of a [`QueuedWriter`]'s queue.
#[derive(Clone)]
pub struct QueuedWriterStatus {
    shared: Arc<Shared>,
}

/// How the delivery thread waits for a destination that reported
/// [`io::ErrorKind::WouldBlock`].
pub enum WritableWait {
    /// `poll(2)` this descriptor for `POLLOUT`: any descriptor of the same
    /// open file as the destination (the PTY master, for its input queue).
    #[cfg(unix)]
    Poll(std::os::fd::OwnedFd),
    /// Retry after a short sleep.
    Retry,
}

impl QueuedWriter {
    /// Start delivering to `destination` on a thread named `name`. `limit` is
    /// the most bytes held at once.
    ///
    /// `destination` must not buffer (a file descriptor, not
    /// `std::io::Stdout`): a byte count it returns is taken as delivered, so a
    /// buffered writer failing its later flush would have bytes repeated.
    pub fn spawn(
        name: &'static str,
        destination: Box<dyn Write + Send>,
        wait: WritableWait,
        limit: usize,
    ) -> Self {
        let shared = Arc::new(Shared {
            name,
            limit,
            state: Mutex::new(State {
                segments: VecDeque::new(),
                front_offset: 0,
                held_bytes: 0,
                waiting_since: None,
                refused_bytes: 0,
                closed: false,
                failed: None,
            }),
            wake: Condvar::new(),
            drained: Arc::new(tokio::sync::Notify::new()),
        });
        let thread_shared = Arc::clone(&shared);
        let spawned = thread::Builder::new()
            .name(name.to_string())
            .spawn(move || deliver(&thread_shared, destination, &wait));
        if let Err(error) = spawned {
            // Without a thread nothing would ever be delivered: fail every
            // write instead of accepting it.
            warn!(name, %error, "could not start a queued writer's delivery thread");
            shared.lock().failed = Some(format!("no delivery thread: {error}"));
        }
        Self { shared }
    }

    /// A view of this writer's queue.
    pub fn status(&self) -> QueuedWriterStatus {
        QueuedWriterStatus {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl Write for QueuedWriter {
    /// Accept all of `buf` as one segment, or none of it.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let shared = &self.shared;
        let mut state = shared.lock();
        if let Some(failure) = &state.failed {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                format!("{}: {failure}", shared.name),
            ));
        }
        if state.held_bytes.saturating_add(buf.len()) > shared.limit {
            if state.refused_bytes == 0 {
                warn!(
                    name = shared.name,
                    held = state.held_bytes,
                    limit = shared.limit,
                    "queue full: refusing writes until the destination reads"
                );
            }
            state.refused_bytes = state.refused_bytes.saturating_add(buf.len() as u64);
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!(
                    "{}: {} bytes are already waiting for the destination to read",
                    shared.name, state.held_bytes
                ),
            ));
        }
        if state.held_bytes == 0 {
            state.waiting_since = Some(Instant::now());
        }
        state.held_bytes += buf.len();
        state.segments.push_back(buf.to_vec());
        drop(state);
        shared.wake.notify_one();
        Ok(buf.len())
    }

    /// Never waits: delivery is the thread's.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for QueuedWriter {
    fn drop(&mut self) {
        self.shared.lock().closed = true;
        self.shared.wake.notify_one();
    }
}

impl QueuedWriterStatus {
    /// The queue as it is now.
    pub fn snapshot(&self) -> QueuedWriterSnapshot {
        let state = self.shared.lock();
        QueuedWriterSnapshot {
            held_bytes: state.held_bytes,
            stalled_for: state.waiting_since.map(|since| since.elapsed()),
            refused_bytes: state.refused_bytes,
        }
    }

    /// Whether nothing is waiting to be delivered.
    pub fn is_idle(&self) -> bool {
        self.shared.lock().held_bytes == 0
    }

    /// Notified each time the queue becomes empty (one stored permit, so a
    /// drain that happens before anyone waits is not missed).
    pub fn drained(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.shared.drained)
    }

    /// Wait, at most `timeout`, until nothing is held. Returns whether the
    /// queue drained. For teardown, where the caller must not write to the
    /// destination directly before what was queued has landed.
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while !self.is_idle() {
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(5));
        }
        true
    }

    /// Give up on what is held: drop it and refuse every further write. A
    /// destination write the delivery thread already started still
    /// completes. For teardown, when the destination did not take the queue
    /// in time and the caller is about to write to it directly: anything
    /// delivered after that would land out of order (a frame painted after
    /// the terminal was restored).
    pub fn abandon(&self, reason: &str) {
        fail(&self.shared, reason.to_string());
    }
}

/// The delivery thread: write the front segment until the queue is empty,
/// waiting for writability whenever the destination is full.
fn deliver(shared: &Shared, mut destination: Box<dyn Write + Send>, wait: &WritableWait) {
    loop {
        // The rest of the front segment, copied out so the lock is not held
        // while writing.
        let pending = {
            let mut state = shared.lock();
            loop {
                if state.failed.is_some() {
                    return;
                }
                if let Some(front) = state.segments.front() {
                    break front[state.front_offset..].to_vec();
                }
                if state.closed {
                    return;
                }
                state = shared.wake.wait(state).unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        };
        // The destination is unbuffered (see `spawn`): what it accepted is
        // delivered, and a retry never repeats it.
        match destination.write(&pending) {
            Ok(0) => fail(shared, "the destination accepts no more bytes".to_string()),
            Ok(written) => advance(shared, written),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if shared.lock().closed {
                    // Nobody will write again and the destination is not
                    // reading: stop rather than wait forever.
                    debug!(name = shared.name, "closed with input still held; stopping");
                    return;
                }
                wait_writable(wait);
            }
            Err(error) => fail(shared, error.to_string()),
        }
        if shared.lock().failed.is_some() {
            return;
        }
    }
}

/// Record that `written` bytes of the front segment were delivered.
fn advance(shared: &Shared, written: usize) {
    let mut state = shared.lock();
    if state.failed.is_some() {
        // Abandoned while this write was in progress: nothing is held.
        return;
    }
    state.front_offset += written;
    state.held_bytes = state.held_bytes.saturating_sub(written);
    if state.segments.front().is_some_and(|front| state.front_offset >= front.len()) {
        state.segments.pop_front();
        state.front_offset = 0;
    }
    if state.held_bytes == 0 {
        state.waiting_since = None;
        state.refused_bytes = 0;
        drop(state);
        shared.drained.notify_one();
    } else {
        state.waiting_since = Some(Instant::now());
    }
}

/// The destination is gone (or the queue was abandoned): drop what is held
/// and refuse further writes.
fn fail(shared: &Shared, reason: String) {
    let mut state = shared.lock();
    if state.held_bytes > 0 {
        debug!(
            name = shared.name,
            held = state.held_bytes,
            %reason,
            "destination failed; discarding what it can no longer receive"
        );
    }
    state.segments.clear();
    state.front_offset = 0;
    state.held_bytes = 0;
    state.waiting_since = None;
    state.failed = Some(reason);
    drop(state);
    shared.wake.notify_one();
    shared.drained.notify_one();
}

fn wait_writable(wait: &WritableWait) {
    match wait {
        #[cfg(unix)]
        WritableWait::Poll(fd) => {
            use std::os::fd::AsRawFd;
            let mut pollfd = libc::pollfd {
                fd: fd.as_raw_fd(),
                events: libc::POLLOUT,
                revents: 0,
            };
            let timeout_ms = WRITABLE_WAIT.as_millis() as libc::c_int;
            // SAFETY: `pollfd` is a valid, initialized array of one entry
            // that outlives the call. https://man7.org/linux/man-pages/man2/poll.2.html
            let ready = unsafe { libc::poll(&mut pollfd, 1, timeout_ms) };
            // A hung-up or failed descriptor reports at once; the next write
            // then returns the real error. Errors from poll itself (EINTR)
            // only mean "try again".
            if ready < 0 {
                thread::sleep(RETRY_WITHOUT_POLL);
            }
        }
        WritableWait::Retry => thread::sleep(RETRY_WITHOUT_POLL),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// A destination that accepts nothing (`WouldBlock`) until opened, then
    /// records everything, at most `chunk` bytes per write.
    #[derive(Clone)]
    struct Gate {
        open: Arc<AtomicBool>,
        received: Arc<Mutex<Vec<u8>>>,
        chunk: usize,
    }

    impl Write for Gate {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if !self.open.load(Ordering::SeqCst) {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            let n = buf.len().min(self.chunk);
            self.received.lock().unwrap().extend_from_slice(&buf[..n]);
            Ok(n)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn gate(chunk: usize) -> Gate {
        Gate {
            open: Arc::new(AtomicBool::new(false)),
            received: Arc::new(Mutex::new(Vec::new())),
            chunk,
        }
    }

    fn wait_until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn holds_what_the_destination_refuses_and_delivers_it_in_order() {
        let destination = gate(7);
        let mut writer = QueuedWriter::spawn(
            "test-queue",
            Box::new(destination.clone()),
            WritableWait::Retry,
            1024,
        );
        let status = writer.status();
        let mut sent = Vec::new();
        for piece in 0..20u8 {
            let bytes = vec![b'a' + piece; 13];
            writer.write_all(&bytes).expect("accepted");
            sent.extend_from_slice(&bytes);
        }
        let held = status.snapshot();
        assert_eq!(held.held_bytes, sent.len());
        assert_eq!(held.refused_bytes, 0);
        wait_until("a stall to be measured", || {
            status.snapshot().stalled_for.is_some_and(|d| d >= Duration::from_millis(20))
        });

        destination.open.store(true, Ordering::SeqCst);
        wait_until("delivery", || status.is_idle());
        assert_eq!(*destination.received.lock().unwrap(), sent);
        assert_eq!(status.snapshot(), QueuedWriterSnapshot::default());
    }

    #[test]
    fn a_full_queue_refuses_whole_writes_and_says_so_until_it_drains() {
        let destination = gate(64);
        let mut writer = QueuedWriter::spawn(
            "test-queue",
            Box::new(destination.clone()),
            WritableWait::Retry,
            32,
        );
        let status = writer.status();
        writer.write_all(&[b'x'; 30]).expect("fits");
        let refused = writer.write(&[b'y'; 5]).expect_err("does not fit");
        assert_eq!(refused.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(status.snapshot().refused_bytes, 5);
        writer.write_all(&[b'z'; 2]).expect("still fits");

        destination.open.store(true, Ordering::SeqCst);
        wait_until("delivery", || status.is_idle());
        let mut expected = vec![b'x'; 30];
        expected.extend_from_slice(&[b'z'; 2]);
        assert_eq!(*destination.received.lock().unwrap(), expected);
        assert_eq!(
            status.snapshot().refused_bytes,
            0,
            "a drained queue clears the count"
        );
    }

    #[test]
    fn a_failed_destination_refuses_further_writes() {
        struct Closed;
        impl Write for Closed {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::from_raw_os_error(libc::EIO))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut writer =
            QueuedWriter::spawn("test-queue", Box::new(Closed), WritableWait::Retry, 64);
        let status = writer.status();
        writer.write_all(b"lost with the agent").expect("accepted before the failure");
        wait_until("the failure", || status.is_idle());
        let error = writer.write(b"more").expect_err("the destination is gone");
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn an_abandoned_queue_drops_what_it_holds_and_refuses_more() {
        let destination = gate(64);
        let mut writer = QueuedWriter::spawn(
            "test-queue",
            Box::new(destination.clone()),
            WritableWait::Retry,
            1024,
        );
        let status = writer.status();
        writer.write_all(b"never delivered").expect("accepted");
        status.abandon("teardown");
        assert!(status.is_idle());
        let error = writer.write(b"more").expect_err("abandoned");
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        destination.open.store(true, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(50));
        assert!(
            destination.received.lock().unwrap().is_empty(),
            "nothing held at the abandon is delivered later"
        );
    }

    #[cfg(unix)]
    #[test]
    fn waits_for_a_full_pipe_with_poll_and_delivers_once_it_is_read() {
        use std::io::Read;
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

        let mut fds = [0; 2];
        // SAFETY: `fds` has room for the two descriptors pipe(2) returns.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: pipe(2) just returned these descriptors; each is owned once.
        let (read_end, write_end) =
            unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        // SAFETY: plain fcntl on a descriptor this test owns.
        unsafe {
            let flags = libc::fcntl(write_end.as_raw_fd(), libc::F_GETFL);
            libc::fcntl(
                write_end.as_raw_fd(),
                libc::F_SETFL,
                flags | libc::O_NONBLOCK,
            );
        }
        let poll_fd = write_end.try_clone().expect("dup");
        let mut writer = QueuedWriter::spawn(
            "test-queue",
            Box::new(std::fs::File::from(write_end)),
            WritableWait::Poll(poll_fd),
            1 << 20,
        );
        let status = writer.status();
        // More than a pipe buffers (64 KiB on Linux).
        let sent: Vec<u8> = (0..256 * 1024).map(|i: usize| (i % 251) as u8).collect();
        for piece in sent.chunks(100) {
            writer.write_all(piece).expect("accepted");
        }
        thread::sleep(Duration::from_millis(100));
        assert!(status.snapshot().held_bytes > 0, "the pipe filled up");

        let mut reader = std::fs::File::from(read_end);
        let mut received = vec![0u8; sent.len()];
        reader.read_exact(&mut received).expect("everything arrives");
        assert_eq!(received, sent);
        wait_until("the queue to drain", || status.is_idle());
    }
}
