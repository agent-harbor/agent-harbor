// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Keeping an import from starving the agents running on the host
//! (`specs/Fleet-Session-Archive.md` §3, `[import]` in
//! `specs/Configuration.md`): an upload rate limit shared by every session the
//! run uploads at once, and a lowered IO and CPU priority for the process.

use std::time::{Duration, Instant};

use tokio::sync::Mutex;

/// A token bucket over bytes: `rate` bytes a second, holding at most
/// `capacity` (one second of `rate`, so a burst after an idle second is one
/// second's worth).
///
/// [`Self::reserve`] takes the bytes at once and answers how long to wait
/// before sending them. The bucket may go into debt, so a request larger than
/// the capacity waits for its whole excess, and a run that sends `B` bytes at
/// `rate` takes at least `(B - capacity) / rate` seconds whatever the batch
/// sizes. Pure arithmetic over the instants it is given, so it is tested
/// without a clock.
#[derive(Debug, Clone)]
pub(crate) struct TokenBucket {
    rate: f64,
    capacity: f64,
    tokens: f64,
    last: Instant,
}

impl TokenBucket {
    /// A full bucket of `rate` bytes a second, as of `now`.
    pub(crate) fn new(rate: u64, now: Instant) -> Self {
        let rate = rate.max(1) as f64;
        Self {
            rate,
            capacity: rate,
            tokens: rate,
            last: now,
        }
    }

    /// The bucket's capacity in bytes.
    #[cfg(test)]
    pub(crate) fn capacity(&self) -> u64 {
        self.capacity as u64
    }

    /// Take `bytes` at `now`; the answer is how long to wait before sending
    /// them (zero when the bucket holds them).
    pub(crate) fn reserve(&mut self, bytes: u64, now: Instant) -> Duration {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = self.last.max(now);
        self.tokens = (self.tokens + elapsed * self.rate).min(self.capacity);
        self.tokens -= bytes as f64;
        if self.tokens >= 0.0 {
            Duration::ZERO
        } else {
            Duration::from_secs_f64(-self.tokens / self.rate)
        }
    }
}

/// The run's upload rate limit: one [`TokenBucket`] that every concurrent
/// session upload reserves its request bodies from.
#[derive(Debug)]
pub(crate) struct RateLimiter {
    bucket: Mutex<TokenBucket>,
}

impl RateLimiter {
    pub(crate) fn new(bytes_per_second: u64) -> Self {
        Self {
            bucket: Mutex::new(TokenBucket::new(bytes_per_second, Instant::now())),
        }
    }

    /// Wait until `bytes` may be sent.
    pub(crate) async fn acquire(&self, bytes: u64) {
        let wait = self.bucket.lock().await.reserve(bytes, Instant::now());
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }
}

/// Lower this process's IO and CPU priority, where the platform has them:
/// Linux's idle IO scheduling class and a nice value of 10; macOS's throttled
/// disk IO policy and a nice value of 10; Windows' background processing mode.
/// Best effort: a refusal is logged and the import goes on at normal priority.
///
/// On Linux both settings belong to a thread, not to the process
/// (`setpriority(2)` "BUGS", `ioprio_set(2)`: `who` 0 is the calling thread),
/// and the async runtime's threads already run when the import starts, so
/// every thread of the process is lowered ([`lower_linux_thread_priority`]);
/// threads started later inherit the setting of the thread that starts them.
pub(crate) fn lower_process_priority() {
    #[cfg(target_os = "linux")]
    {
        // Twice: a thread started while the first pass ran may have been
        // started by a thread not yet lowered.
        for _ in 0..2 {
            for tid in linux_thread_ids() {
                lower_linux_thread_priority(tid);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        // setiopolicy_np(3): IOPOL_TYPE_DISK, IOPOL_SCOPE_PROCESS,
        // IOPOL_THROTTLE (<sys/resource.h>).
        unsafe extern "C" {
            fn setiopolicy_np(
                iotype: libc::c_int,
                scope: libc::c_int,
                policy: libc::c_int,
            ) -> libc::c_int;
        }
        const IOPOL_TYPE_DISK: libc::c_int = 0;
        const IOPOL_SCOPE_PROCESS: libc::c_int = 0;
        const IOPOL_THROTTLE: libc::c_int = 3;
        // SAFETY: integer arguments only.
        if unsafe { setiopolicy_np(IOPOL_TYPE_DISK, IOPOL_SCOPE_PROCESS, IOPOL_THROTTLE) } != 0 {
            tracing::debug!(
                error = %std::io::Error::last_os_error(),
                "could not lower the IO priority"
            );
        }
        // setpriority(2): raise this process's nice value to 10 (on macOS
        // the process's, for all its threads).
        // SAFETY: integer arguments only.
        if unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 10) } != 0 {
            tracing::debug!(
                error = %std::io::Error::last_os_error(),
                "could not lower the CPU priority"
            );
        }
    }
    #[cfg(windows)]
    {
        // PROCESS_MODE_BACKGROUND_BEGIN lowers the CPU, IO and memory
        // priority of the calling process
        // (https://learn.microsoft.com/windows/win32/api/processthreadsapi/nf-processthreadsapi-setpriorityclass).
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcess, PROCESS_MODE_BACKGROUND_BEGIN, SetPriorityClass,
        };
        // SAFETY: the pseudo handle of the current process, which needs no
        // closing.
        if unsafe { SetPriorityClass(GetCurrentProcess(), PROCESS_MODE_BACKGROUND_BEGIN) } == 0 {
            tracing::debug!(
                error = %std::io::Error::last_os_error(),
                "could not enter the background processing mode"
            );
        }
    }
}

/// The ids of this process's threads (`/proc/self/task`).
#[cfg(target_os = "linux")]
fn linux_thread_ids() -> Vec<libc::pid_t> {
    match std::fs::read_dir("/proc/self/task") {
        Ok(entries) => entries
            .flatten()
            .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
            .collect(),
        Err(error) => {
            tracing::debug!(%error, "could not list this process's threads");
            Vec::new()
        }
    }
}

/// The nice value [`lower_process_priority`] gives every thread.
#[cfg(target_os = "linux")]
pub(crate) const LOW_PRIORITY_NICE: libc::c_int = 10;

/// `ioprio_set(2)`'s idle class, which [`lower_process_priority`] gives every
/// thread.
#[cfg(target_os = "linux")]
pub(crate) const IOPRIO_CLASS_IDLE: libc::c_int = 3;

/// `IOPRIO_PRIO_CLASS`: the class is the value's top bits.
#[cfg(target_os = "linux")]
pub(crate) const IOPRIO_CLASS_SHIFT: libc::c_int = 13;

/// `ioprio_set(2)`'s `which` for one thread (a "process" in its terms).
#[cfg(target_os = "linux")]
pub(crate) const IOPRIO_WHO_PROCESS: libc::c_int = 1;

/// Give thread `tid` the idle IO class and nice value
/// [`LOW_PRIORITY_NICE`] (never raising a nicer thread's priority).
#[cfg(target_os = "linux")]
fn lower_linux_thread_priority(tid: libc::pid_t) {
    // ioprio_set(IOPRIO_WHO_PROCESS, tid,
    // IOPRIO_PRIO_VALUE(IOPRIO_CLASS_IDLE, 0)); see ioprio_set(2).
    // SAFETY: a raw syscall with integer arguments only.
    let result = unsafe {
        libc::syscall(
            libc::SYS_ioprio_set,
            IOPRIO_WHO_PROCESS,
            tid,
            IOPRIO_CLASS_IDLE << IOPRIO_CLASS_SHIFT,
        )
    };
    if result != 0 {
        tracing::debug!(
            tid,
            error = %std::io::Error::last_os_error(),
            "could not lower a thread's IO priority"
        );
    }
    // getpriority can legitimately return -1, so errno tells a failure.
    // SAFETY: integer arguments only; errno is this thread's.
    let current = unsafe {
        *libc::__errno_location() = 0;
        libc::getpriority(libc::PRIO_PROCESS, tid as libc::id_t)
    };
    // SAFETY: reading this thread's errno.
    if unsafe { *libc::__errno_location() } != 0 || current >= LOW_PRIORITY_NICE {
        return;
    }
    // SAFETY: integer arguments only.
    if unsafe { libc::setpriority(libc::PRIO_PROCESS, tid as libc::id_t, LOW_PRIORITY_NICE) } != 0 {
        tracing::debug!(
            tid,
            error = %std::io::Error::last_os_error(),
            "could not lower a thread's CPU priority"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn a_full_bucket_sends_one_second_at_once_then_paces() {
        let start = Instant::now();
        let mut bucket = TokenBucket::new(1000, start);
        assert_eq!(bucket.capacity(), 1000);
        assert_eq!(bucket.reserve(1000, start), Duration::ZERO);
        // Empty: the next 500 bytes wait half a second.
        assert_eq!(bucket.reserve(500, start), Duration::from_millis(500));
        // Half a second later the debt is paid; 250 more wait a quarter.
        let later = start + Duration::from_millis(500);
        assert_eq!(bucket.reserve(250, later), Duration::from_millis(250));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_request_larger_than_the_bucket_waits_for_its_excess() {
        let start = Instant::now();
        let mut bucket = TokenBucket::new(1000, start);
        assert_eq!(bucket.reserve(3000, start), Duration::from_secs(2));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_total_wait_bounds_the_rate_whatever_the_batches() {
        // Sending B bytes at `rate`, with the sender waiting as told, takes
        // at least (B - capacity) / rate: the property the import's rate
        // limit test measures on the wall clock.
        let start = Instant::now();
        for batch in [1, 7, 100, 999, 1000, 4096] {
            let mut bucket = TokenBucket::new(1000, start);
            let mut now = start;
            let mut sent = 0u64;
            while sent < 10_000 {
                now += bucket.reserve(batch, now);
                sent += batch;
            }
            let elapsed = now - start;
            let floor = Duration::from_secs_f64((sent - 1000) as f64 / 1000.0);
            assert!(
                elapsed + Duration::from_micros(1) >= floor,
                "batch {batch}: {elapsed:?} < {floor:?}"
            );
        }
    }

    /// Every thread of the process is lowered, including one that was
    /// already running (the runtime's workers are), and a thread started
    /// afterwards inherits it.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn every_thread_of_the_process_is_lowered() {
        fn priorities() -> (libc::c_int, libc::c_long) {
            // SAFETY: integer arguments only.
            let tid = unsafe { libc::gettid() };
            // SAFETY: integer arguments only.
            let nice = unsafe { libc::getpriority(libc::PRIO_PROCESS, tid as libc::id_t) };
            // SAFETY: ioprio_get(IOPRIO_WHO_PROCESS, tid).
            let ioprio = unsafe { libc::syscall(libc::SYS_ioprio_get, IOPRIO_WHO_PROCESS, tid) };
            (nice, ioprio >> IOPRIO_CLASS_SHIFT)
        }
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let earlier = std::thread::spawn(move || {
            go_rx.recv().expect("go");
            priorities()
        });
        lower_process_priority();
        go_tx.send(()).expect("send");
        let (nice, class) = earlier.join().expect("join");
        assert!(
            nice >= LOW_PRIORITY_NICE,
            "a thread started before: nice {nice}"
        );
        assert_eq!(
            class,
            libc::c_long::from(IOPRIO_CLASS_IDLE),
            "a thread started before"
        );
        let (nice, class) = std::thread::spawn(priorities).join().expect("join");
        assert!(
            nice >= LOW_PRIORITY_NICE,
            "a thread started after: nice {nice}"
        );
        assert_eq!(
            class,
            libc::c_long::from(IOPRIO_CLASS_IDLE),
            "a thread started after"
        );
        let (nice, _) = priorities();
        assert!(nice >= LOW_PRIORITY_NICE, "the calling thread: nice {nice}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn idle_time_refills_only_up_to_the_capacity() {
        let start = Instant::now();
        let mut bucket = TokenBucket::new(1000, start);
        assert_eq!(bucket.reserve(1000, start), Duration::ZERO);
        let much_later = start + Duration::from_secs(60);
        assert_eq!(bucket.reserve(1000, much_later), Duration::ZERO);
        assert_eq!(bucket.reserve(1000, much_later), Duration::from_secs(1));
    }
}
