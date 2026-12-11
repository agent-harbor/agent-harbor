// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Wait channel (wchan) to blocked category classification.
//!
//! This module provides mappings from Linux kernel wait channel names to
//! [`BlockedCategory`] classifications. The wait channel (`/proc/[pid]/wchan`)
//! indicates which kernel function a sleeping process is waiting in.
//!
//! # Classification Strategy
//!
//! Wchan names are matched using substring patterns since kernel function names
//! can vary between kernel versions and configurations. The patterns are
//! organized by category:
//!
//! | Pattern                    | Category                 | Notes                           |
//! |----------------------------|--------------------------|--------------------------------|
//! | `futex_wait*`, `rwsem*`    | `DeadlockOrContention`   | Lock/mutex waiting             |
//! | `sk_wait_data`, `inet_*`   | `Network`                | Socket I/O                     |
//! | `pipe_wait`, `do_epoll*`   | `WaitingForEvent`        | Event/pipe waiting             |
//! | `wait_for_partner`         | `FileIO`                 | Named pipe open, no partner    |
//! | `wait_woken` (with TTY)    | `Interactive`            | TTY input waiting              |
//! | `hrtimer_nanosleep`        | `WaitingForEvent`        | Normal timed sleep             |
//! | `do_semtimedop`            | `ResourceWait`           | System V semaphore             |
//!
//! # Context-Dependent Classification
//!
//! Some wchan values require additional context for accurate classification.
//! For example, `wait_woken` is used for various types of waits, but when
//! combined with a TTY file descriptor, it indicates interactive input.
//!
//! # Kernel Version Variations
//!
//! Wchan names can vary between kernel versions. This module uses substring
//! matching to handle common variations, but may need updates for specific
//! kernel versions.
//!
//! # References
//!
//! - proc(5) man page: <https://man7.org/linux/man-pages/man5/proc.5.html>
//! - Linux kernel source (wait channel functions)

use crate::category::BlockedCategory;
use ah_proc_inspect::FdType;

/// Context for wchan classification, providing additional information.
#[derive(Debug, Clone, Default)]
pub struct WchanContext {
    /// Whether the process has a TTY as stdin (fd 0).
    pub has_tty_stdin: bool,

    /// The type of stdin file descriptor, if known.
    pub stdin_fd_type: Option<FdType>,

    /// The current syscall name, if known (helps disambiguate wchan meanings).
    pub syscall_name: Option<String>,
}

impl WchanContext {
    /// Creates an empty context with no additional information.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Creates a context indicating the process has TTY stdin.
    pub fn with_tty_stdin() -> Self {
        Self {
            has_tty_stdin: true,
            stdin_fd_type: Some(FdType::Tty),
            syscall_name: None,
        }
    }

    /// Creates a context with the given stdin type.
    pub fn with_stdin_type(fd_type: FdType) -> Self {
        Self {
            has_tty_stdin: fd_type == FdType::Tty,
            stdin_fd_type: Some(fd_type),
            syscall_name: None,
        }
    }

    /// Sets the syscall name and returns self for builder-style construction.
    pub fn with_syscall(mut self, syscall: impl Into<String>) -> Self {
        self.syscall_name = Some(syscall.into());
        self
    }
}

/// Result of wchan classification.
#[derive(Debug, Clone)]
pub struct WchanClassification {
    /// The blocked category determined from the wchan.
    pub category: BlockedCategory,

    /// Confidence level (0.0 to 1.0) based on pattern match quality.
    pub confidence: f32,

    /// Human-readable explanation of the classification.
    pub reason: String,
}

impl WchanClassification {
    /// Creates a new classification with the given category and confidence.
    fn new(category: BlockedCategory, confidence: f32, reason: impl Into<String>) -> Self {
        Self {
            category,
            confidence,
            reason: reason.into(),
        }
    }
}

/// Classifies a wchan string without additional context.
///
/// This function provides a best-effort classification based only on the
/// wchan name. For wchan values that are context-dependent (like `wait_woken`),
/// use [`classify_wchan_with_context`] for more accurate results.
///
/// # Arguments
///
/// * `wchan` - The wait channel name from `/proc/[pid]/wchan`
///
/// # Returns
///
/// A classification with category, confidence, and reasoning.
///
/// # Example
///
/// ```ignore
/// use ah_hang_diag::linux::wchan_map::classify_wchan;
///
/// let result = classify_wchan("futex_wait_queue_me");
/// assert_eq!(result.category, BlockedCategory::DeadlockOrContention);
/// ```
pub fn classify_wchan(wchan: &str) -> WchanClassification {
    classify_wchan_with_context(wchan, &WchanContext::empty())
}

/// Classifies a wchan string with additional context.
///
/// This function provides more accurate classification when additional
/// context is available, such as whether the process has a TTY stdin.
///
/// # Arguments
///
/// * `wchan` - The wait channel name from `/proc/[pid]/wchan`
/// * `context` - Additional context including FD information
///
/// # Returns
///
/// A classification with category, confidence, and reasoning.
///
/// # Example
///
/// ```ignore
/// use ah_hang_diag::linux::wchan_map::{classify_wchan_with_context, WchanContext};
///
/// // wait_woken with TTY stdin is interactive
/// let ctx = WchanContext::with_tty_stdin();
/// let result = classify_wchan_with_context("wait_woken", &ctx);
/// assert_eq!(result.category, BlockedCategory::Interactive);
/// ```
pub fn classify_wchan_with_context(wchan: &str, context: &WchanContext) -> WchanClassification {
    // Check for "running" or empty wchan (not actually waiting)
    if wchan.is_empty() || wchan == "0" || wchan == "running" {
        return WchanClassification::new(
            BlockedCategory::Unknown,
            0.50,
            "Process is running (not in wait channel)",
        );
    }

    // TTY-specific patterns (check BEFORE file I/O to avoid "read" matching generic patterns)
    // NOTE: Order matters! TTY patterns like "n_tty_read" contain "read" which would
    // match file I/O patterns, so we check TTY first.
    if is_tty_wait(wchan) {
        // If we know it's TTY, it's interactive
        if context.has_tty_stdin || context.stdin_fd_type == Some(FdType::Tty) {
            return WchanClassification::new(
                BlockedCategory::Interactive,
                0.90,
                format!("Waiting on TTY input: {}", wchan),
            );
        }
        // Even without context, tty_* wchan is likely interactive
        return WchanClassification::new(
            BlockedCategory::Interactive,
            0.75,
            format!("Waiting on TTY (assumed interactive): {}", wchan),
        );
    }

    // Deadlock/contention patterns (lock waiting)
    if is_lock_wait(wchan) {
        return WchanClassification::new(
            BlockedCategory::DeadlockOrContention,
            0.85,
            format!("Waiting on lock/synchronization primitive: {}", wchan),
        );
    }

    // Network patterns
    if is_network_wait(wchan) {
        return WchanClassification::new(
            BlockedCategory::Network,
            0.85,
            format!("Waiting for network I/O: {}", wchan),
        );
    }

    // System V IPC / resource wait patterns
    if is_resource_wait(wchan) {
        return WchanClassification::new(
            BlockedCategory::ResourceWait,
            0.85,
            format!("Waiting for system resource (IPC): {}", wchan),
        );
    }

    // Event/poll waiting patterns
    if is_event_wait(wchan) {
        return WchanClassification::new(
            BlockedCategory::WaitingForEvent,
            0.80,
            format!("Waiting for event/poll: {}", wchan),
        );
    }

    // A named pipe's `open(2)` with no partner yet: `fifo_open` parks in
    // `wait_for_partner` (`fs/pipe.c`), which is the wchan a blocked FIFO
    // open actually shows (measured on 6.18; `fifo_open` is the older
    // spelling). That is **file** I/O on a path the command named, not an
    // event wait — the command is blocked opening a file, and the
    // remediation is about the file's other end rather than about an event
    // loop — so it is classified before the generic pipe branch below.
    if is_fifo_open_wait(wchan) {
        return WchanClassification::new(
            BlockedCategory::FileIO,
            0.85,
            format!("Opening a named pipe with no writer: {}", wchan),
        );
    }

    // Pipe waiting patterns
    if is_pipe_wait(wchan) {
        return WchanClassification::new(
            BlockedCategory::WaitingForEvent,
            0.80,
            format!("Waiting on pipe I/O: {}", wchan),
        );
    }

    // Timer/sleep patterns
    if is_timer_wait(wchan) {
        return WchanClassification::new(
            BlockedCategory::WaitingForEvent,
            0.90,
            format!("In timed sleep: {}", wchan),
        );
    }

    // File I/O patterns (check AFTER TTY to avoid false positives)
    if is_file_io_wait(wchan) {
        return WchanClassification::new(
            BlockedCategory::FileIO,
            0.75,
            format!("Waiting for file I/O: {}", wchan),
        );
    }

    // Context-dependent: wait_woken can be interactive if TTY stdin
    // NOTE: tty_read is already handled by is_tty_wait() above, so we only need
    // to check wait_woken here.
    if wchan.contains("wait_woken") {
        if context.has_tty_stdin {
            return WchanClassification::new(
                BlockedCategory::Interactive,
                0.90,
                "Waiting on TTY read (interactive input)",
            );
        }

        // Check if syscall is read and we're on a TTY
        if context.syscall_name.as_deref() == Some("read")
            && context.stdin_fd_type == Some(FdType::Tty)
        {
            return WchanClassification::new(
                BlockedCategory::Interactive,
                0.85,
                "TTY read syscall with wait_woken (likely interactive)",
            );
        }

        // Generic wait_woken without TTY context
        return WchanClassification::new(
            BlockedCategory::WaitingForEvent,
            0.60,
            format!("Generic wait: {} (context needed for specifics)", wchan),
        );
    }

    // Child process wait
    if wchan.contains("do_wait") || wchan.contains("wait_consider_task") {
        return WchanClassification::new(
            BlockedCategory::WaitingForEvent,
            0.80,
            "Waiting for child process state change",
        );
    }

    // Unknown wchan - return low confidence Unknown category
    WchanClassification::new(
        BlockedCategory::Unknown,
        0.40,
        format!("Unrecognized wait channel: {}", wchan),
    )
}

/// Checks if wchan indicates lock/mutex waiting.
fn is_lock_wait(wchan: &str) -> bool {
    wchan.contains("futex") // futex_wait_queue_me, do_futex, etc.
        || wchan.contains("mutex")     // mutex_lock, mutex_lock_interruptible
        || wchan.contains("rwsem")     // rwsem_down_read_slowpath, rwsem_down_write
        || wchan.contains("semaphore") // down_interruptible, etc.
        || wchan.contains("__lock")    // Various kernel lock functions
        || wchan.contains("rw_semaphore")
        || wchan.contains("down_read")
        || wchan.contains("down_write")
}

/// Checks if wchan indicates network I/O waiting.
fn is_network_wait(wchan: &str) -> bool {
    wchan.contains("sk_wait_data")      // Generic socket data wait
        || wchan.contains("inet_csk")   // TCP connection state
        || wchan.contains("inet_wait")  // inet_wait_for_connect
        || wchan.contains("tcp_recvmsg")// TCP receive
        || wchan.contains("tcp_sendmsg")// TCP send (rare blocking)
        || wchan.contains("udp_recvmsg")// UDP receive
        || wchan.contains("sock_")      // Various sock_* functions
        || wchan.contains("sk_stream")  // sk_stream_wait_*
        || wchan.contains("netlink")    // Netlink sockets
        || wchan.contains("socket")     // Generic socket functions
        || wchan.contains("inet_stream")// TCP stream functions
        || wchan.contains("accept_queue") // Accept queue wait
}

/// Checks if wchan indicates System V IPC / resource waiting.
fn is_resource_wait(wchan: &str) -> bool {
    wchan.contains("do_semtimedop") // System V semaphore
        || wchan.contains("semaphore_timeout") // Kernel semaphore with timeout
        || wchan.contains("do_msgrcv")         // System V message queue receive
        || wchan.contains("do_msgsnd")         // System V message queue send
        || wchan.contains("ipc_")              // Various IPC functions
        || wchan.contains("shmem")             // Shared memory
        || wchan.contains("mqueue") // POSIX message queue
}

/// Checks if wchan indicates event/poll waiting.
fn is_event_wait(wchan: &str) -> bool {
    wchan.contains("poll_schedule_timeout") // poll/select
        || wchan.contains("do_poll")        // poll
        || wchan.contains("do_select")      // select
        || wchan.contains("ep_poll")        // epoll
        || wchan.contains("do_epoll")       // epoll
        || wchan.contains("epoll_wait")     // epoll_wait
        || wchan.contains("schedule_timeout") // Generic timed wait
        || wchan.contains("eventfd")        // eventfd
        || wchan.contains("inotify")        // inotify
        || wchan.contains("signalfd") // signalfd
}

/// Checks if wchan indicates a named pipe's `open(2)` waiting for the other
/// end to arrive — classified as [`BlockedCategory::FileIO`], see the call
/// site.
fn is_fifo_open_wait(wchan: &str) -> bool {
    wchan.contains("wait_for_partner") // fs/pipe.c, what 6.x shows
        || wchan.contains("fifo_open") // the older spelling
}

/// Checks if wchan indicates pipe I/O waiting.
///
/// A named pipe's blocking *open* is [`is_fifo_open_wait`] and is matched
/// before this.
fn is_pipe_wait(wchan: &str) -> bool {
    wchan.contains("pipe_read") || wchan.contains("pipe_write") || wchan.contains("pipe_wait")
}

/// Checks if wchan indicates timer/sleep waiting.
fn is_timer_wait(wchan: &str) -> bool {
    wchan.contains("hrtimer_nanosleep") // High-resolution timer sleep
        || wchan.contains("do_nanosleep") // nanosleep
        || wchan.contains("clock_nanosleep") // clock_nanosleep
        || wchan.contains("schedule_hrtimeout") // Timer-based schedule
}

/// Checks if wchan indicates file I/O waiting.
fn is_file_io_wait(wchan: &str) -> bool {
    wchan.contains("generic_file_read") // File read
        || wchan.contains("generic_file_write") // File write
        || wchan.contains("vfs_read")   // VFS layer read
        || wchan.contains("vfs_write")  // VFS layer write
        || wchan.contains("nfs_")       // NFS operations
        || wchan.contains("ext4_")      // ext4 operations
        || wchan.contains("xfs_")       // XFS operations
        || wchan.contains("io_schedule") // Generic I/O scheduling
}

/// Checks if wchan indicates TTY-specific waiting.
fn is_tty_wait(wchan: &str) -> bool {
    wchan.contains("tty_read")
        || wchan.contains("tty_write")
        || wchan.contains("n_tty_read")
        || wchan.contains("pty_")
        || wchan.contains("console_")
}

/// Convenience function to check if wchan suggests interactive input.
///
/// This is a quick check without full classification - useful for filtering.
pub fn is_likely_interactive(wchan: &str, has_tty_stdin: bool) -> bool {
    if is_tty_wait(wchan) {
        return true;
    }

    // wait_woken with TTY stdin is interactive
    if has_tty_stdin && (wchan.contains("wait_woken") || wchan.contains("schedule")) {
        return true;
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_classify_futex() {
        let result = classify_wchan("futex_wait_queue_me");
        assert_eq!(result.category, BlockedCategory::DeadlockOrContention);
        assert!(result.confidence >= 0.8);

        let result = classify_wchan("do_futex");
        assert_eq!(result.category, BlockedCategory::DeadlockOrContention);
    }

    #[test]
    fn test_classify_rwsem() {
        let result = classify_wchan("rwsem_down_read_slowpath");
        assert_eq!(result.category, BlockedCategory::DeadlockOrContention);

        let result = classify_wchan("rwsem_down_write_slowpath");
        assert_eq!(result.category, BlockedCategory::DeadlockOrContention);
    }

    #[test]
    fn test_classify_network() {
        let result = classify_wchan("sk_wait_data");
        assert_eq!(result.category, BlockedCategory::Network);

        let result = classify_wchan("inet_wait_for_connect");
        assert_eq!(result.category, BlockedCategory::Network);

        let result = classify_wchan("tcp_recvmsg");
        assert_eq!(result.category, BlockedCategory::Network);
    }

    #[test]
    fn test_classify_poll() {
        let result = classify_wchan("poll_schedule_timeout");
        assert_eq!(result.category, BlockedCategory::WaitingForEvent);

        let result = classify_wchan("do_epoll_wait");
        assert_eq!(result.category, BlockedCategory::WaitingForEvent);

        let result = classify_wchan("ep_poll");
        assert_eq!(result.category, BlockedCategory::WaitingForEvent);
    }

    #[test]
    fn test_classify_semop() {
        let result = classify_wchan("do_semtimedop");
        assert_eq!(result.category, BlockedCategory::ResourceWait);
    }

    #[test]
    fn test_classify_sleep() {
        let result = classify_wchan("hrtimer_nanosleep");
        assert_eq!(result.category, BlockedCategory::WaitingForEvent);
        assert!(result.confidence >= 0.9);
    }

    /// A named pipe's `open(2)` with no writer is a **file** the command
    /// is blocked on, not an event it is waiting for. The wchan a blocked
    /// FIFO open shows is `wait_for_partner` (`fs/pipe.c`), measured on
    /// Linux 6.18 — which is what the `file_io_hang` stuck-command
    /// scenario reaches the ladder with.
    #[test]
    fn a_fifo_open_with_no_partner_is_file_io() {
        for wchan in ["wait_for_partner", "fifo_open"] {
            let result = classify_wchan(wchan);
            assert_eq!(
                result.category,
                BlockedCategory::FileIO,
                "{wchan}: {result:?}"
            );
            assert!(result.confidence >= 0.8, "{wchan}: {result:?}");
        }
    }

    #[test]
    fn test_classify_pipe() {
        let result = classify_wchan("pipe_wait");
        assert_eq!(result.category, BlockedCategory::WaitingForEvent);

        let result = classify_wchan("pipe_read");
        assert_eq!(result.category, BlockedCategory::WaitingForEvent);
    }

    #[test]
    fn test_classify_wait_woken_with_tty() {
        let ctx = WchanContext::with_tty_stdin();
        let result = classify_wchan_with_context("wait_woken", &ctx);
        assert_eq!(result.category, BlockedCategory::Interactive);
        assert!(result.confidence >= 0.85);
    }

    #[test]
    fn test_classify_wait_woken_without_context() {
        let result = classify_wchan("wait_woken");
        assert_eq!(result.category, BlockedCategory::WaitingForEvent);
        // Lower confidence without context
        assert!(result.confidence < 0.7);
    }

    #[test]
    fn test_classify_tty_read() {
        let result = classify_wchan("n_tty_read");
        assert_eq!(result.category, BlockedCategory::Interactive);
    }

    #[test]
    fn test_classify_running() {
        let result = classify_wchan("running");
        assert_eq!(result.category, BlockedCategory::Unknown);

        let result = classify_wchan("0");
        assert_eq!(result.category, BlockedCategory::Unknown);

        let result = classify_wchan("");
        assert_eq!(result.category, BlockedCategory::Unknown);
    }

    #[test]
    fn test_classify_file_io() {
        let result = classify_wchan("generic_file_read_iter");
        assert_eq!(result.category, BlockedCategory::FileIO);

        let result = classify_wchan("vfs_read");
        assert_eq!(result.category, BlockedCategory::FileIO);
    }

    #[test]
    fn test_classify_unknown() {
        let result = classify_wchan("some_unknown_function");
        assert_eq!(result.category, BlockedCategory::Unknown);
        assert!(result.confidence < 0.5);
    }

    #[test]
    fn test_is_likely_interactive() {
        // TTY wchan is always interactive
        assert!(is_likely_interactive("n_tty_read", false));
        assert!(is_likely_interactive("tty_read", false));

        // wait_woken with TTY stdin is interactive
        assert!(is_likely_interactive("wait_woken", true));
        assert!(!is_likely_interactive("wait_woken", false));

        // Non-TTY wchan without TTY stdin is not interactive
        assert!(!is_likely_interactive("do_epoll_wait", false));
    }

    #[test]
    fn test_wchan_context_empty() {
        let ctx = WchanContext::empty();
        assert!(!ctx.has_tty_stdin);
        assert!(ctx.stdin_fd_type.is_none());
        assert!(ctx.syscall_name.is_none());
    }

    #[test]
    fn test_wchan_context_with_tty() {
        let ctx = WchanContext::with_tty_stdin();
        assert!(ctx.has_tty_stdin);
        assert_eq!(ctx.stdin_fd_type, Some(FdType::Tty));
    }

    #[test]
    fn test_wchan_context_builder() {
        let ctx = WchanContext::with_stdin_type(FdType::Tty).with_syscall("read");
        assert!(ctx.has_tty_stdin);
        assert_eq!(ctx.syscall_name, Some("read".to_string()));
    }

    /// Wait channels are matched by substring, "since kernel function names
    /// can vary between kernel versions and configurations" (module
    /// documentation): a wait channel containing any one of a family's
    /// patterns is classified as that family, whichever of its patterns it
    /// is. The table holds kernel functions of the lock, network, IPC, event,
    /// timer and file I/O families, most of which contain just one of their
    /// family's patterns.
    #[test]
    fn each_wait_channel_pattern_classifies_on_its_own() {
        let table = [
            ("futex_wait_queue", BlockedCategory::DeadlockOrContention),
            ("mutex_lock_killable", BlockedCategory::DeadlockOrContention),
            ("down_read_killable", BlockedCategory::DeadlockOrContention),
            ("down_write_killable", BlockedCategory::DeadlockOrContention),
            ("sk_wait_data", BlockedCategory::Network),
            ("inet_csk_accept", BlockedCategory::Network),
            ("inet_wait_for_connect", BlockedCategory::Network),
            ("tcp_recvmsg", BlockedCategory::Network),
            ("tcp_sendmsg", BlockedCategory::Network),
            ("udp_recvmsg", BlockedCategory::Network),
            ("sock_alloc_send_pskb", BlockedCategory::Network),
            ("sk_stream_wait_memory", BlockedCategory::Network),
            ("netlink_recvmsg", BlockedCategory::Network),
            ("inet_stream_connect", BlockedCategory::Network),
            ("do_semtimedop", BlockedCategory::ResourceWait),
            ("do_msgrcv", BlockedCategory::ResourceWait),
            ("do_msgsnd", BlockedCategory::ResourceWait),
            ("poll_schedule_timeout", BlockedCategory::WaitingForEvent),
            ("do_poll", BlockedCategory::WaitingForEvent),
            ("do_select", BlockedCategory::WaitingForEvent),
            ("ep_poll", BlockedCategory::WaitingForEvent),
            ("do_epoll_wait", BlockedCategory::WaitingForEvent),
            ("schedule_timeout", BlockedCategory::WaitingForEvent),
            ("eventfd_read", BlockedCategory::WaitingForEvent),
            ("inotify_read", BlockedCategory::WaitingForEvent),
            ("signalfd_dequeue", BlockedCategory::WaitingForEvent),
            ("hrtimer_nanosleep", BlockedCategory::WaitingForEvent),
            ("do_nanosleep", BlockedCategory::WaitingForEvent),
            ("clock_nanosleep", BlockedCategory::WaitingForEvent),
            ("schedule_hrtimeout_range", BlockedCategory::WaitingForEvent),
            ("generic_file_read_iter", BlockedCategory::FileIO),
            ("generic_file_write_iter", BlockedCategory::FileIO),
            ("vfs_read", BlockedCategory::FileIO),
            ("vfs_write", BlockedCategory::FileIO),
            ("nfs_wait_bit_killable", BlockedCategory::FileIO),
            ("ext4_file_write_iter", BlockedCategory::FileIO),
            ("xfs_file_fsync", BlockedCategory::FileIO),
            ("io_schedule", BlockedCategory::FileIO),
        ];
        for (wchan, category) in table {
            let result = classify_wchan(wchan);
            assert_eq!(result.category, category, "{wchan}: {result:?}");
        }
    }

    /// A wait channel of `0` (what the kernel prints for a task that is not
    /// sleeping) or of nothing is the "running" reading, the same as an
    /// explicit `running`, not an unrecognized wait channel called `0`
    /// (`classify_wchan_with_context`'s first check;
    /// `ah_proc_inspect::linux::procfs::wchan::parse_wchan_content` reads the
    /// three the same way).
    #[test]
    fn a_zero_or_empty_wchan_reads_as_running_not_as_an_unknown_wait() {
        let running = classify_wchan("running");
        assert_eq!(running.category, BlockedCategory::Unknown, "{running:?}");
        assert!(running.reason.contains("running"), "{running:?}");
        for wchan in ["0", ""] {
            let result = classify_wchan(wchan);
            assert_eq!(result.category, running.category, "{wchan:?}: {result:?}");
            assert_eq!(result.reason, running.reason, "{wchan:?}: {result:?}");
            assert!(
                (result.confidence - running.confidence).abs() < f32::EPSILON,
                "{wchan:?}: {result:?}"
            );
        }
    }

    /// `wait_woken` is a generic sleep, and the syscall name is what "helps
    /// disambiguate wchan meanings" (`WchanContext::syscall_name`): for a
    /// context that knows only that stdin is a TTY and which syscall the
    /// thread is in, a `read` makes it an interactive read, while a `write`
    /// on the same TTY stays a generic wait.
    #[test]
    fn the_syscall_name_tells_a_tty_read_from_a_generic_wait_woken() {
        let read = WchanContext {
            stdin_fd_type: Some(FdType::Tty),
            syscall_name: Some("read".to_string()),
            ..WchanContext::empty()
        };
        let result = classify_wchan_with_context("wait_woken", &read);
        assert_eq!(result.category, BlockedCategory::Interactive, "{result:?}");

        let write = WchanContext {
            stdin_fd_type: Some(FdType::Tty),
            syscall_name: Some("write".to_string()),
            ..WchanContext::empty()
        };
        let result = classify_wchan_with_context("wait_woken", &write);
        assert_eq!(
            result.category,
            BlockedCategory::WaitingForEvent,
            "{result:?}"
        );
    }
}
