// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The viewer's half of "the daemon is the single writer" for the agent
//! notification channel (`specs/Agent-Notification-Channel.md` § "The daemon is
//! the single writer"): hand a queue write to the running daemon over its
//! control socket instead of writing `daemon.sqlite` from this process.
//!
//! The daemon's half is `ah-cli`'s `daemon::queue_writer`; the contract both speak
//! is `ah_notification_routing::queue_forward`.
//!
//! ## What "the daemon is unavailable" covers
//!
//! The forwarder never starts a daemon (a publish is not worth a process, and a
//! launch that raced one up would sweep its own session row, see
//! `rest_cli::ensure_local_daemon_started`). It reports
//! [`ForwardUnavailable`], and the queue then writes directly, when there is no
//! running daemon, when the control socket cannot be dialled, when the daemon
//! predates the request (it closes the connection on the unknown union tag),
//! when it refuses the peer (a sandboxed process), or when its answer cannot be
//! read.
//!
//! ## What it does not cover
//!
//! A daemon that accepted the connection and then did not answer within
//! [`QUEUE_WRITE_DEADLINE`] is *busy*, not absent: its own database is locked.
//! Writing the same file from this process would only queue behind the same
//! lock, which is how a launch hung for minutes. That case is answered as a
//! [`RefusalKind::Failed`] refusal whose message names the cause, and the caller
//! logs it and goes on without the notification.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_notification_routing::{
    ForwardUnavailable, QueueWrite, QueueWriteForwarder, QueueWriteReply, QueueWriteRequest,
    RefusalKind,
};

/// How long a viewer waits for the daemon to perform one queue write. It equals
/// the launch's bound for waiting on the daemon database (`ah-cli`'s
/// `run_sessions::LAUNCH_DATABASE_LOCK_WAIT`, which a test there pins to this):
/// a write the daemon has not finished by then is waiting on its own database
/// lock.
pub const QUEUE_WRITE_DEADLINE: Duration = Duration::from_secs(5);

/// Forwards queue writes for one database to the daemon whose pid file is
/// `pid_file`.
#[derive(Debug)]
pub struct DaemonQueueForwarder {
    /// The database the writes are for, absolute, as the daemon compares it
    /// with the file it owns.
    database: PathBuf,
    pid_file: PathBuf,
    deadline: Duration,
}

impl DaemonQueueForwarder {
    /// A forwarder for `database` to the daemon this process resolves from its
    /// environment (`AH_DAEMON_PID_FILE`, then the default pid file).
    #[must_use]
    pub fn for_database(database: &Path) -> Self {
        Self::new(
            database,
            crate::paths::resolve_active_pid_file_path(),
            QUEUE_WRITE_DEADLINE,
        )
    }

    /// A forwarder to the daemon named by `pid_file`, giving up on an answer
    /// after `deadline`. Exposed so a test can aim it at a daemon it started.
    #[must_use]
    pub fn new(database: &Path, pid_file: PathBuf, deadline: Duration) -> Self {
        Self {
            database: std::path::absolute(database).unwrap_or_else(|_| database.to_path_buf()),
            pid_file,
            deadline,
        }
    }

    /// The control socket of the daemon the pid file names, when that daemon is
    /// alive.
    fn running_control_socket(&self) -> Result<PathBuf, ForwardUnavailable> {
        match crate::pidfile::read_pid_file_opt(&self.pid_file) {
            Ok(Some(pid_file)) if crate::pidfile::is_pid_alive(pid_file.pid) => {
                Ok(pid_file.control_sock)
            }
            Ok(_) => Err(ForwardUnavailable(format!(
                "no daemon is running (pid file {})",
                self.pid_file.display()
            ))),
            Err(error) => Err(ForwardUnavailable(format!(
                "the daemon's pid file {} cannot be read: {error:#}",
                self.pid_file.display()
            ))),
        }
    }
}

#[async_trait::async_trait]
impl QueueWriteForwarder for DaemonQueueForwarder {
    async fn forward(&self, write: QueueWrite) -> Result<QueueWriteReply, ForwardUnavailable> {
        let socket = self.running_control_socket()?;
        // A forwarded read may be held by the daemon up to its wait (the
        // long-poll, `READ_MAX_WAIT` at most), and only then answered: the
        // deadline covers the wait as well as the work.
        let deadline = match &write {
            QueueWrite::Read { wait_ms, .. } => {
                self.deadline
                    + Duration::from_millis(*wait_ms).min(ah_notification_routing::READ_MAX_WAIT)
            }
            _ => self.deadline,
        };
        let payload = serde_json::to_vec(&QueueWriteRequest::new(self.database.clone(), write))
            .map_err(|error| ForwardUnavailable(format!("encode the queue write: {error}")))?;

        // Dialling a socket whose daemon is alive answers at once or fails at
        // once; only the exchange can wait on the daemon's database, so only
        // the exchange is bounded by the deadline.
        let stream = ah_ipc::connect(&socket).await.map_err(|error| {
            ForwardUnavailable(format!(
                "the daemon's control socket {} cannot be dialled: {error}",
                socket.display()
            ))
        })?;
        let mut stream: ah_ipc::BoxedIpcStream = Box::new(stream);
        let exchange = crate::rpc::client::queue_write_on_stream(&mut stream, payload);
        let answer = match tokio::time::timeout(deadline, exchange).await {
            Ok(answer) => answer,
            Err(_elapsed) => {
                return Ok(QueueWriteReply::Refused {
                    kind: RefusalKind::Failed,
                    replaces: None,
                    message: format!(
                        "the daemon did not perform the write within {}s: its database \
                         (daemon.sqlite) is locked by another writer or is slow; the write was \
                         not retried from this process because it would wait on the same lock",
                        deadline.as_secs()
                    ),
                });
            }
        };
        let value = answer.map_err(ForwardUnavailable)?;
        serde_json::from_value::<QueueWriteReply>(value)
            .map_err(|error| ForwardUnavailable(format!("decode the daemon's reply: {error}")))
    }
}
