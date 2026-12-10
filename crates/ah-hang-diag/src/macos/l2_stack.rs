// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS L2: classify from sampled stacks (≤ 3 s), combined with the
//! descriptor inventory and the L1 activity.
//!
//! A `sample(1)` run shows, for every thread, the user-space stack it spent
//! its time in. The innermost frame of a blocked thread is the system call
//! wrapper it is blocked in (`read`, `__recvfrom`, `__connect`,
//! `__psynch_mutexwait`, `kevent`, `__semwait_signal`, ...) — the macOS
//! stand-in for Linux's `/proc/<pid>/syscall`. The frames above it say which
//! descriptor a `read` is on when the program's own symbols are telling
//! (`Stdin::read`, `TcpStream::read`, `fgets`, `readpassphrase`); otherwise
//! the descriptor inventory narrows it down (a `read` in a process whose only
//! candidate descriptor is a terminal on stdin is a terminal read).
//!
//! For a running thread the question is different: is it stuck in one place
//! or moving? Its sampled stacks go through the crate's shared similarity
//! logic ([`classify_from_window`]): near-identical stacks at high CPU are a
//! busy loop, varying stacks are normal execution ([`StackVerdict::active`]).

use crate::category::BlockedCategory;
use crate::classification::{BlockedInfo, Classification};
use crate::stack::macos::{MacosStackObservation, SampledThread, loop_window, thread_window};
use crate::stack::{StackClassification, classify_from_window_with};

use super::l1_fd::{ActivityKind, activity_kind};
use super::snapshot::{ActivityDelta, ProcessSnapshot};

/// How many samples per thread feed the similarity window.
pub const STACK_WINDOW_SAMPLES: usize = 10;

/// The least share of a CPU a thread must have used, without a system call
/// in its process, to be taken as runnable throughout (held back by a loaded
/// host): below it the reading is too small to say anything.
pub const MIN_STARVED_CPU_FRACTION: f64 = 0.1;

/// From this share of a CPU on, a thread got what it wanted: no demand is
/// read into it.
const FULL_CPU_FRACTION: f64 = 0.9;

/// What a thread's dominant stack says it is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadActivity {
    /// Blocked in `read`/`readv`/`pread`, with what the frames say it reads.
    Read(ReadHint),
    /// Blocked receiving from a socket.
    Recv,
    /// Blocked in `connect`.
    Connect,
    /// Blocked in `accept`.
    Accept,
    /// Waiting in `kevent`/`select`/`poll`.
    EventWait,
    /// Sleeping (`nanosleep` → `__semwait_signal`, `usleep`).
    Sleep,
    /// Blocked acquiring a mutex or read-write lock.
    LockWait,
    /// Waiting on a condition variable or a generic wait-on-address.
    ConditionWait,
    /// Joining another thread.
    Join,
    /// Waiting for a child process.
    ChildWait,
    /// Waiting for a Mach IPC reply.
    MachMessage,
    /// An idle thread-pool worker parked by the kernel.
    IdleWorker,
    /// Executing (the innermost frame is not a blocking call).
    Executing,
}

/// What the frames above a `read` say about its descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadHint {
    /// Standard input / a terminal (`Stdin::read`, `fgets`, `readpassphrase`, ...).
    Terminal,
    /// A socket (`TcpStream`, TLS, HTTP clients, ...).
    Socket,
    /// A pipe (`ChildStdout`, `AnonPipe`, ...).
    Pipe,
    /// The frames do not say.
    Unknown,
}

/// A symbol without leading underscores and `$NOCANCEL`-style suffixes,
/// lowercased.
fn base(symbol: &str) -> String {
    let trimmed = symbol.trim_start_matches('_');
    let trimmed = trimmed.split('$').next().unwrap_or(trimmed);
    trimmed.to_ascii_lowercase()
}

fn any_frame(thread_frames: &[String], needles: &[&str]) -> bool {
    thread_frames
        .iter()
        .any(|frame| needles.iter().any(|needle| frame.contains(needle)))
}

/// Classify one thread's dominant stack.
pub fn thread_activity(thread: &SampledThread) -> ThreadActivity {
    let Some(path) = thread.dominant() else {
        return ThreadActivity::Executing;
    };
    let frames: Vec<String> =
        path.frames.iter().map(|frame| frame.symbol.to_ascii_lowercase()).collect();
    let Some(leaf) = path.leaf().map(|frame| base(&frame.symbol)) else {
        return ThreadActivity::Executing;
    };
    let join = || any_frame(&frames, &["pthread_join", "::join"]);
    match leaf.as_str() {
        "read" | "readv" | "pread" | "read_nocancel" | "pread_nocancel" => {
            let hint = if any_frame(
                &frames,
                &[
                    "stdin",
                    "getline",
                    "fgets",
                    "getchar",
                    "readline",
                    "readpassphrase",
                    "getpass",
                    "srefill",
                ],
            ) {
                ReadHint::Terminal
            } else if any_frame(
                &frames,
                &["tcpstream", "socket", "net::", "ssl", "rustls", "http"],
            ) {
                ReadHint::Socket
            } else if any_frame(&frames, &["pipe", "childstdout", "childstderr"]) {
                ReadHint::Pipe
            } else {
                ReadHint::Unknown
            };
            ThreadActivity::Read(hint)
        }
        "recvfrom" | "recvmsg" | "recv" | "recvfrom_nocancel" | "recvmsg_nocancel" => {
            ThreadActivity::Recv
        }
        "connect" | "connect_nocancel" => ThreadActivity::Connect,
        "accept" | "accept_nocancel" => ThreadActivity::Accept,
        "kevent" | "kevent64" | "kevent_qos" | "kevent_id" | "select" | "select_nocancel"
        | "pselect" | "poll" | "poll_nocancel" => ThreadActivity::EventWait,
        "semwait_signal" | "semwait_signal_nocancel" | "nanosleep" | "usleep" => {
            ThreadActivity::Sleep
        }
        "psynch_mutexwait" | "psynch_rw_rdlock" | "psynch_rw_wrlock" => ThreadActivity::LockWait,
        "ulock_wait" | "ulock_wait2" | "os_sync_wait_on_address" => {
            if join() {
                ThreadActivity::Join
            } else if any_frame(&frames, &["mutex", "rwlock", "unfair_lock", "::lock"]) {
                ThreadActivity::LockWait
            } else {
                ThreadActivity::ConditionWait
            }
        }
        "psynch_cvwait" | "semwait" => {
            if join() {
                ThreadActivity::Join
            } else {
                ThreadActivity::ConditionWait
            }
        }
        "wait4" | "wait4_nocancel" | "waitpid" | "waitid" => ThreadActivity::ChildWait,
        "mach_msg_trap" | "mach_msg2_trap" | "mach_msg_overwrite" | "mach_msg" => {
            ThreadActivity::MachMessage
        }
        "workq_kernreturn" => ThreadActivity::IdleWorker,
        _ => ThreadActivity::Executing,
    }
}

/// The L2 result.
#[derive(Debug, Clone)]
pub struct StackVerdict {
    /// The classification the stacks support, if they support one.
    pub classification: Option<Classification>,
    /// Whether the stacks show the process executing varying code at a
    /// meaningful CPU rate — making progress rather than stalled.
    pub active: bool,
}

fn thread_info(
    thread: &SampledThread,
    category: BlockedCategory,
    activity: &ThreadActivity,
) -> BlockedInfo {
    let id = u32::try_from(thread.thread_id).unwrap_or(thread.thread_id as u32);
    let mut info = BlockedInfo::new(id, category);
    if let Some(path) = thread.dominant() {
        if let Some(leaf) = path.leaf() {
            info = info.with_syscall(leaf.symbol.clone());
        }
        let callers: Vec<String> =
            path.frames.iter().skip(1).take(3).map(|f| f.symbol.clone()).collect();
        info = info.with_details(format!(
            "{activity:?} in {:.0}% of {} samples; called from {}",
            thread.dominant_share() * 100.0,
            thread.samples,
            callers.join(" ← ")
        ));
    }
    info
}

/// Classify from the stacks in `observation`, the latest `snapshot`, and the
/// L1 `delta` (when L1 ran).
pub fn classify_stacks(
    snapshot: &ProcessSnapshot,
    delta: Option<&ActivityDelta>,
    observation: &MacosStackObservation,
    stable_samples: usize,
) -> StackVerdict {
    let threads: Vec<(&SampledThread, ThreadActivity)> = observation
        .report
        .threads
        .iter()
        .map(|thread| (thread, thread_activity(thread)))
        .collect();
    let kind = delta.map(activity_kind);
    let count = |wanted: &dyn Fn(&ThreadActivity) -> bool| {
        threads.iter().filter(|(_, a)| wanted(a)).count()
    };
    let first = |wanted: &dyn Fn(&ThreadActivity) -> bool| threads.iter().find(|(_, a)| wanted(a));
    let entries = |category: BlockedCategory| -> Vec<BlockedInfo> {
        threads
            .iter()
            .map(|(thread, activity)| thread_info(thread, category, activity))
            .collect()
    };
    let verdict =
        |category: BlockedCategory, confidence: f32, evidence: Vec<String>| StackVerdict {
            classification: Some(
                Classification::new(category, confidence)
                    .with_evidence_list(evidence)
                    .with_threads(entries(category)),
            ),
            active: false,
        };

    // A running thread: stuck in one place, or moving?
    if let Some((hot_id, used)) = delta.and_then(ActivityDelta::hottest_thread_fraction) {
        // What the thread wanted, not what it got: a thread that used CPU
        // over the interval without the process making a single system call
        // never blocked — blocking takes one — so it was runnable the whole
        // time, and any share below a full CPU is the scheduler's (a loaded
        // host), not the thread's.
        let starved = delta.is_some_and(|delta| delta.syscalls == 0)
            && (MIN_STARVED_CPU_FRACTION..FULL_CPU_FRACTION).contains(&used)
            && snapshot
                .threads
                .iter()
                .find(|thread| thread.thread_id == hot_id)
                .is_none_or(|thread| !thread.run_state.is_blocked());
        let fraction = if starved { 1.0 } else { used };
        if fraction >= 0.5 {
            if let Some((thread, _)) = threads.iter().find(|(t, _)| t.thread_id == hot_id) {
                // The loop the samples spin in, if they do (its body's
                // innermost frames vary from sample to sample, the loop does
                // not); otherwise the samples as they are.
                let (window, looping) = match loop_window(thread, STACK_WINDOW_SAMPLES) {
                    Some((window, varying)) => (window, Some(varying)),
                    None => (thread_window(thread, STACK_WINDOW_SAMPLES), None),
                };
                let (class, confidence) = classify_from_window_with(
                    &window,
                    (fraction * 100.0) as f32,
                    false,
                    stable_samples,
                );
                let similarity = window.average_similarity();
                let cpu = if starved {
                    format!(
                        "thread {hot_id} used {:.0}% of a CPU without a single system call — \
                         runnable throughout, held back only by other work on the host",
                        used * 100.0
                    )
                } else {
                    format!("thread {hot_id} used {:.0}% of a CPU", used * 100.0)
                };
                let observed = match looping {
                    Some(varying) => format!(
                        "{cpu}; its {} sampled stacks all stay in one loop (the same callers in \
                         every sample, at most {varying} frame(s) of the loop's body below them)",
                        thread.samples
                    ),
                    None => format!(
                        "{cpu}; its {} sampled stacks are {:.0}% similar",
                        thread.samples,
                        similarity * 100.0
                    ),
                };
                match class {
                    StackClassification::BusyLoop => {
                        return verdict(
                            BlockedCategory::BusyLoop,
                            confidence,
                            vec![
                                observed,
                                "the same code path in every sample at high CPU: a busy loop"
                                    .to_string(),
                            ],
                        );
                    }
                    StackClassification::NormalExecution => {
                        return StackVerdict {
                            classification: Some(
                                Classification::new(BlockedCategory::Unknown, 0.3)
                                    .with_evidence(observed)
                                    .with_evidence(
                                        "varying stacks at high CPU: normal execution, not a hang",
                                    )
                                    .with_threads(entries(BlockedCategory::Unknown)),
                            ),
                            active: true,
                        };
                    }
                    StackClassification::DeadlockOrContention
                    | StackClassification::Indeterminate => {}
                }
            }
        }
    }

    if let Some((thread, _)) = first(&|a| *a == ThreadActivity::Connect) {
        let connecting = snapshot.connecting_sockets();
        return match connecting.first() {
            Some(socket) => verdict(
                BlockedCategory::Network,
                0.95,
                vec![format!(
                    "thread {} is blocked in connect(); socket {} → {} is in SYN_SENT",
                    thread.thread_id,
                    socket.local.as_deref().unwrap_or("?"),
                    socket.remote.as_deref().unwrap_or("?")
                )],
            ),
            None => verdict(
                BlockedCategory::Network,
                0.8,
                vec![format!(
                    "thread {} is blocked in connect()",
                    thread.thread_id
                )],
            ),
        };
    }

    let established = snapshot.established_sockets();
    if let Some((thread, _)) = first(&|a| *a == ThreadActivity::Recv) {
        let idle: Vec<_> = established.iter().filter(|s| s.recv_queue_bytes == 0).collect();
        let mut evidence = vec![format!(
            "thread {} is blocked receiving from a socket",
            thread.thread_id
        )];
        if let Some(socket) = idle.first() {
            evidence.push(format!(
                "connection {} → {} is established with nothing queued to read: the peer is not \
                 sending",
                socket.local.as_deref().unwrap_or("?"),
                socket.remote.as_deref().unwrap_or("?")
            ));
            return verdict(BlockedCategory::Network, 0.85, evidence);
        }
        return verdict(BlockedCategory::Network, 0.75, evidence);
    }

    if let Some((thread, ThreadActivity::Read(hint))) =
        first(&|a| matches!(a, ThreadActivity::Read(_)))
    {
        let tty = snapshot.stdin_is_tty();
        let pipes = snapshot.readable_pipes();
        let sockets = established.len();
        let reading = format!("thread {} is blocked in read()", thread.thread_id);
        let terminal = || {
            vec![
                reading.clone(),
                format!(
                    "stdin is the terminal {}: the command is waiting for interactive input",
                    snapshot.stdin_path().unwrap_or("?")
                ),
            ]
        };
        let pipe_evidence = || {
            let self_fed = pipes.iter().any(|entry| match &entry.kind {
                ah_proc_inspect::macos::libproc::MacFdKind::Pipe { peer_handle, .. } => pipes.iter().any(|other| {
                    matches!(&other.kind, ah_proc_inspect::macos::libproc::MacFdKind::Pipe { handle, .. } if handle == peer_handle)
                }),
                _ => false,
            });
            let mut evidence = vec![
                reading.clone(),
                format!(
                    "it holds {} pipe(s) with nothing buffered (fds {})",
                    pipes.len(),
                    pipes.iter().map(|e| e.fd.to_string()).collect::<Vec<_>>().join(", ")
                ),
            ];
            if self_fed {
                evidence.push("the pipe's write end is held by the process itself: no other process will write to it".to_string());
            }
            evidence
        };
        return match hint {
            ReadHint::Terminal if tty => verdict(BlockedCategory::Interactive, 0.9, terminal()),
            ReadHint::Socket if sockets > 0 => verdict(
                BlockedCategory::Network,
                0.85,
                vec![
                    reading.clone(),
                    "the read is on a connected socket that has nothing to read".to_string(),
                ],
            ),
            ReadHint::Pipe if !pipes.is_empty() => {
                verdict(BlockedCategory::WaitingForEvent, 0.8, pipe_evidence())
            }
            _ if tty && sockets == 0 && pipes.iter().all(|e| e.fd == 0) => {
                verdict(BlockedCategory::Interactive, 0.9, terminal())
            }
            _ if !pipes.is_empty() && !tty && sockets == 0 => {
                verdict(BlockedCategory::WaitingForEvent, 0.8, pipe_evidence())
            }
            _ if sockets > 0 && !tty && pipes.is_empty() => verdict(
                BlockedCategory::Network,
                0.8,
                vec![
                    reading.clone(),
                    "its only readable descriptors are connected sockets".to_string(),
                ],
            ),
            // Several candidates and no telling frame: the most likely one,
            // honestly less certain.
            _ if tty => verdict(BlockedCategory::Interactive, 0.7, terminal()),
            _ if sockets > 0 => verdict(BlockedCategory::Network, 0.7, vec![reading.clone()]),
            _ if !pipes.is_empty() => {
                verdict(BlockedCategory::WaitingForEvent, 0.7, pipe_evidence())
            }
            _ => verdict(
                BlockedCategory::FileIO,
                0.5,
                vec![
                    reading.clone(),
                    "no terminal, socket or pipe explains the read".to_string(),
                ],
            ),
        };
    }

    let lock_waits = count(&|a| *a == ThreadActivity::LockWait);
    let quiescent = matches!(kind, Some(ActivityKind::Quiescent) | None);
    if lock_waits >= 2 && quiescent {
        return verdict(
            BlockedCategory::DeadlockOrContention,
            0.9,
            vec![format!(
                "{lock_waits} threads are blocked acquiring locks (e.g. __psynch_mutexwait) and no \
                 thread makes progress: a lock cycle"
            )],
        );
    }
    if lock_waits == 1 {
        let confidence = if quiescent { 0.75 } else { 0.65 };
        return verdict(
            BlockedCategory::DeadlockOrContention,
            confidence,
            vec!["a thread is blocked acquiring a lock".to_string()],
        );
    }

    if let Some((thread, _)) = first(&|a| *a == ThreadActivity::Accept) {
        return verdict(
            BlockedCategory::Network,
            0.7,
            vec![format!(
                "thread {} is blocked in accept(): waiting for a client",
                thread.thread_id
            )],
        );
    }

    if count(&|a| *a == ThreadActivity::EventWait) > 0 {
        return if established.is_empty() {
            verdict(
                BlockedCategory::WaitingForEvent,
                0.8,
                vec![
                    "an event loop is waiting in kevent/select/poll and nothing arrives"
                        .to_string(),
                ],
            )
        } else {
            verdict(
                BlockedCategory::Network,
                0.7,
                vec![format!(
                    "an event loop is waiting in kevent/select/poll with {} idle connection(s)",
                    established.len()
                )],
            )
        };
    }

    if count(&|a| *a == ThreadActivity::MachMessage) > 0
        && count(&|a| *a == ThreadActivity::Executing) == 0
    {
        return verdict(
            BlockedCategory::ResourceWait,
            0.6,
            vec!["blocked in Mach IPC (mach_msg): waiting for another process's reply".to_string()],
        );
    }

    if count(&|a| *a == ThreadActivity::ChildWait) > 0 {
        return verdict(
            BlockedCategory::WaitingForEvent,
            0.5,
            vec!["waiting for a child process (wait4)".to_string()],
        );
    }

    if count(&|a| *a == ThreadActivity::Sleep) > 0 {
        let sleepers: Vec<_> =
            threads.iter().filter(|(_, a)| *a == ThreadActivity::Sleep).collect();
        let stable = sleepers.iter().all(|(t, _)| t.dominant_share() >= 0.9);
        return if kind == Some(ActivityKind::Polling) && stable {
            verdict(
                BlockedCategory::WaitingForEvent,
                0.75,
                vec![
                    "the same sleep call in every sample, waking up repeatedly with nothing else \
                     changing: a polling wait whose condition never becomes true; it uses no \
                     CPU, so it is not a busy loop"
                        .to_string(),
                ],
            )
        } else {
            verdict(
                BlockedCategory::WaitingForEvent,
                0.6,
                vec!["sleeping on a timer (nanosleep)".to_string()],
            )
        };
    }

    let waits_on_each_other =
        count(&|a| matches!(a, ThreadActivity::ConditionWait | ThreadActivity::Join));
    if waits_on_each_other >= 2 && waits_on_each_other == threads.len() && quiescent {
        return verdict(
            BlockedCategory::DeadlockOrContention,
            0.6,
            vec!["every thread waits on a condition variable or joins another thread: they wait on each other".to_string()],
        );
    }

    StackVerdict {
        classification: None,
        active: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stack::macos::{SampledFrame, SampledPath};

    fn thread(symbols: &[&str]) -> SampledThread {
        SampledThread {
            thread_id: 1,
            label: None,
            samples: 80,
            paths: vec![SampledPath {
                frames: symbols
                    .iter()
                    .map(|s| SampledFrame {
                        symbol: (*s).to_string(),
                        module: None,
                    })
                    .collect(),
                samples: 80,
            }],
        }
    }

    #[test]
    fn leaf_frames_map_to_thread_activities() {
        assert_eq!(
            thread_activity(&thread(&[
                "read",
                "_$LT$std..io..stdio..Stdin$u20$as$u20$std..io..Read$GT$::read::h4b74db3ec1d9a22f",
                "main"
            ])),
            ThreadActivity::Read(ReadHint::Terminal)
        );
        assert_eq!(
            thread_activity(&thread(&["read", "std::fs::File::read", "main"])),
            ThreadActivity::Read(ReadHint::Unknown)
        );
        assert_eq!(
            thread_activity(&thread(&["__recvfrom", "main"])),
            ThreadActivity::Recv
        );
        assert_eq!(
            thread_activity(&thread(&["__connect", "main"])),
            ThreadActivity::Connect
        );
        assert_eq!(
            thread_activity(&thread(&[
                "__psynch_mutexwait",
                "_pthread_mutex_firstfit_lock_wait"
            ])),
            ThreadActivity::LockWait
        );
        assert_eq!(
            thread_activity(&thread(&["__ulock_wait", "_pthread_join", "main"])),
            ThreadActivity::Join
        );
        assert_eq!(
            thread_activity(&thread(&[
                "__ulock_wait",
                "std::sys::sync::mutex::futex::Mutex::lock_contended"
            ])),
            ThreadActivity::LockWait
        );
        assert_eq!(
            thread_activity(&thread(&[
                "__semwait_signal",
                "nanosleep",
                "std::thread::sleep"
            ])),
            ThreadActivity::Sleep
        );
        assert_eq!(
            thread_activity(&thread(&["kevent", "main"])),
            ThreadActivity::EventWait
        );
        assert_eq!(
            thread_activity(&thread(&["__wait4", "main"])),
            ThreadActivity::ChildWait
        );
        assert_eq!(
            thread_activity(&thread(&["compute", "main"])),
            ThreadActivity::Executing
        );
    }
}

/// The busy loop of the run that failed under host load: one thread at 100%
/// of a CPU whose 20 samples split 16/4 between the loop's callee
/// (`black_box`) and the loop's own function — 96% "similar" as raw stacks,
/// which concluded the spin at 0.84. Judged as the loop it is, the verdict is
/// a busy loop above the documented 0.9.
#[cfg(test)]
mod loaded_host {
    use super::*;
    use crate::stack::macos::{SampleReport, SampledFrame, SampledPath};

    fn frames(symbols: &[&str]) -> Vec<SampledFrame> {
        symbols
            .iter()
            .map(|symbol| SampledFrame {
                symbol: (*symbol).to_string(),
                module: Some("hang_busyloop_cpu".to_string()),
            })
            .collect()
    }

    #[test]
    fn test_a_busy_loop_split_between_its_frames_is_concluded_above_0_9() {
        // Any real snapshot will do: the busy-loop rule decides first.
        let snapshot = ProcessSnapshot::capture(std::process::id()).expect("snapshot this process");
        let entry = ["main", "call_once", "lang_start", "start"];
        let spin: Vec<&str> = ["black_box", "spin"].iter().chain(entry.iter()).copied().collect();
        let body: Vec<&str> = ["spin"].iter().chain(entry.iter()).copied().collect();
        let observation = MacosStackObservation {
            report: SampleReport {
                threads: vec![SampledThread {
                    thread_id: 41,
                    label: None,
                    samples: 20,
                    paths: vec![
                        SampledPath {
                            frames: frames(&spin),
                            samples: 16,
                        },
                        SampledPath {
                            frames: frames(&body),
                            samples: 4,
                        },
                    ],
                }],
            },
            entitled: false,
            degraded_reason: "sample(1)".to_string(),
        };
        let delta = |cpu_share: f64, syscalls: u64| {
            let cpu_ns = (400_000_000.0 * cpu_share) as u64;
            ActivityDelta {
                interval: std::time::Duration::from_millis(400),
                cpu_ns,
                syscalls,
                context_switches: 3,
                per_thread_cpu_ns: vec![(41, cpu_ns)],
            }
        };
        let classify = |delta: &ActivityDelta| {
            classify_stacks(&snapshot, Some(delta), &observation, 3).classification
        };

        let classification = classify(&delta(1.0, 0)).expect("classified");
        assert_eq!(classification.category, BlockedCategory::BusyLoop);
        assert!(
            classification.confidence >= 0.9,
            "{} below the documented 0.9: {:?}",
            classification.confidence,
            classification.evidence
        );

        // The same spin given a quarter of a CPU on an oversubscribed host
        // (40 burners on 16 cores gave a spinner 26%): it never made a
        // system call, so it was runnable throughout — still a busy loop.
        let starved = classify(&delta(0.26, 0)).expect("classified");
        assert_eq!(
            starved.category,
            BlockedCategory::BusyLoop,
            "{:?}",
            starved.evidence
        );
        assert!(
            starved.confidence >= 0.9,
            "{}: {:?}",
            starved.confidence,
            starved.evidence
        );
        assert!(
            starved
                .evidence
                .iter()
                .any(|line| line.contains("without a single system call")),
            "{:?}",
            starved.evidence
        );
        // A thread that made system calls was not necessarily runnable: its
        // quarter of a CPU is what it used.
        let polling = classify(&delta(0.26, 500));
        assert!(
            polling.as_ref().is_none_or(|found| {
                !found.evidence.iter().any(|line| line.contains("in one loop"))
            }),
            "{polling:?}"
        );
    }
}
